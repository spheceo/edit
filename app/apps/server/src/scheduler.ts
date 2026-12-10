// Machine-wide heavy-work scheduling (#115, #118, #123): the work that can
// fill the cores or memory at once — footage cleans, effect renders, exports
// and agent turns — is counted together, not each kind left to its own cap.
//
// The machine's heavy-work budget is decided from its cores and memory
// (`heavyBudget`): an 8 GB Air one heavy job, a larger laptop two, a big
// workstation three or at most four. Effect renders already take one render
// slot (render_turns.ts) and agent turns their memory cap (agent_slots.ts);
// this module adds what neither can see: every other kind of heavy work. A
// turn waiting on its own project's work (`whileWaiting`, turn_status.ts) does not
// count while it waits: on a one-slot machine it would otherwise hold the only
// heavy-work slot against the very render it waits for (#142). A
// clean waits for the machine's one clean turn (`takeCleanTurn`), and starts
// only inside the machine-wide budget; queued cleans of the project already
// being worked on go first, so Edit finishes one active project rather than
// thrashing four. A background render is held out of the render slot while
// the budget is full, and while memory is short with an agent turn waiting
// for it; one already drawing gives way at its next chunk end. Renders a
// person waits on (an export's, a tool's) are urgent and are never held back.
//
// Agent turns waiting for memory are noted here (`noteAgentMemoryWait`) so a
// waiting turn can say exactly what it is behind, with the work's own ETA
// when it measures one, and `edit status` can show the machine's load and the
// heavy jobs competing for it.

import * as os from "node:os";

import * as diag from "./diag.ts";
import * as jobs from "./jobs.ts";
import { waitsNow } from "./turn_status.ts";
import * as projectPause from "./project_pause.ts";

export type HeavyKind = "clean" | "render" | "export" | "agent";

export interface HeavyWork {
  id: string;
  kind: HeavyKind;
  project: string;
  /** What it is in a line ("cleaning Case", "rendering Lower third"). */
  label: string;
  since_ms: number;
  /** Progress its owner measures, 0–1 and seconds left; either or both may be unknown. */
  progress?: number;
  eta_s?: number;
}

export interface HeavySnapshot {
  budget: number;
  used: number;
  full: boolean;
  entries: HeavyWork[];
  counts: Record<HeavyKind, number>;
  /** Projects whose agent turn has lately been refused a slot for memory. */
  memoryWaits: string[];
}

/** The most heavy jobs this machine runs at once, by its cores and memory. */
export function heavyBudget(cores = os.cpus().length, memoryBytes = os.totalmem()): number {
  const byCores = cores <= 8 ? 1 : cores <= 16 ? 2 : cores <= 32 ? 3 : 4;
  const byMemory = Math.max(1, Math.min(4, Math.floor(memoryBytes / (8 * 2 ** 30))));
  return Math.max(1, Math.min(4, Math.min(byCores, byMemory)));
}

/** Heavy work registered while it actively holds the machine (not queued for its turn). */
const active = new Map<string, HeavyWork>();
/** Agent turns lately refused for memory, by project: refreshed every slot poll, so a stale one expires. */
const memoryWaits = new Map<string, number>();
/** The agent-memory wait lives this long without another refusal (the farm polls every ten seconds). */
const MEMORY_WAIT_MS = 35_000;

const listeners = new Set<() => void>();
let memoryTimer: ReturnType<typeof setTimeout> | null = null;
let reconsiderTimer: ReturnType<typeof setTimeout> | null = null;
let reconsiderWanted = false;
let nowHook = () => Date.now();
let budgetHook = heavyBudget;

function changed(): void {
  for (const listener of [...listeners]) listener();
}

/** Wakes render-slot waiters when memory or heavy-work contention may have changed. */
export function onSchedulerChange(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Registers (or replaces) heavy work actively holding the machine. */
export function noteHeavy(work: HeavyWork): void {
  active.set(work.id, { ...work });
  changed();
  pumpCleans();
}

/** Updates a registered heavy job's progress or ETA. */
export function updateHeavy(id: string, patch: Partial<Pick<HeavyWork, "progress" | "eta_s" | "label">>): void {
  const found = active.get(id);
  if (found === undefined) return;
  active.set(id, { ...found, ...patch });
}

/** Unregisters heavy work (its chunk turn, render turn or clean ended). */
export function clearHeavy(id: string): void {
  if (!active.delete(id)) return;
  changed();
  pumpCleans();
}

/** Notes that `project`'s agent turn was refused a slot because memory is short. */
export function noteAgentMemoryWait(project: string): void {
  memoryWaits.set(project, nowHook() + MEMORY_WAIT_MS);
  // A cancelled wait stops polling rather than clearing itself: when its heartbeat expires, renders held for it wake.
  if (memoryTimer !== null) clearTimeout(memoryTimer);
  memoryTimer = setTimeout(() => {
    memoryTimer = null;
    memoryWaiting();
    changed();
  }, MEMORY_WAIT_MS + 100);
  memoryTimer.unref?.();
  changed();
}

/** Notes that `project`'s agent slot wait is over (a slot was taken, or it asked for a non-memory reason). */
export function clearAgentMemoryWait(project: string): void {
  if (!memoryWaits.delete(project)) return;
  changed();
}

function memoryWaiting(now = nowHook()): string[] {
  for (const [project, until] of memoryWaits) if (until <= now) memoryWaits.delete(project);
  return [...memoryWaits.keys()];
}

function exportRows(home: string | null): HeavyWork[] {
  if (home === null) return [];
  return jobs
    .list(home)
    .filter((job) => job.kind === "export" && job.state === "running")
    .map((job) => ({ id: job.key, kind: "export" as const, project: job.project, label: job.step === undefined ? `export of ${job.project}` : `export of ${job.project} (${job.step})`, since_ms: job.started_ms }));
}

/**
 * The heavy work holding this machine now: what this process registered, the agent turns its caller says run here,
 * and running export rows in the job table (exports.ts keeps its own machinery). Queued work isn't counted.
 */
export function heavySnapshot(home: string | null, agentsRunning: readonly string[] = [], now = nowHook()): HeavySnapshot {
  const entries = [
    ...active.values(),
    ...agentsRunning
      .filter((project) => !waitsNow(project))
      .map((project) => ({ id: `agent:${project}`, kind: "agent" as const, project, label: `agent turn on ${project}`, since_ms: now })),
    ...exportRows(home),
  ];
  const seen = new Set<string>();
  const unique = entries.filter((one) => {
    if (seen.has(one.id)) return false;
    seen.add(one.id);
    return true;
  });
  const counts: Record<HeavyKind, number> = { clean: 0, render: 0, export: 0, agent: 0 };
  for (const one of unique) counts[one.kind] += 1;
  const budget = budgetHook();
  return { budget, used: unique.length, full: unique.length >= budget, entries: unique.sort((a, b) => a.since_ms - b.since_ms), counts, memoryWaits: memoryWaiting(now) };
}

const seconds = (eta: number): string => (eta < 90 ? `${Math.max(1, Math.round(eta))} s` : eta < 5400 ? `${Math.round(eta / 60)} min` : `${(eta / 3600).toFixed(1)} h`);

/** `entries` in a short line, with the longest measured ETA when any measures one. */
export function heavyWords(entries: readonly HeavyWork[], most = 3): string {
  const shown = entries.slice(0, most).map((one) => one.label);
  const more = entries.length > shown.length ? `, and ${entries.length - shown.length} more` : "";
  const eta = entries.map((one) => one.eta_s).filter((one): one is number => typeof one === "number" && one > 0).sort((a, b) => b - a)[0];
  return `${shown.join(", ")}${more}${eta === undefined ? "" : `; the longest has about ${seconds(eta)} left`}`;
}

/** What a memory-blocked agent turn is behind, appended to agent_slots.ts's plain memory line. */
export function memoryWaitDetail(home: string | null, agentsRunning: readonly string[] = []): string {
  const snapshot = heavySnapshot(home, agentsRunning);
  const work = snapshot.entries.filter((one) => one.kind !== "agent");
  if (work.length === 0) return "";
  return `; waiting behind ${heavyWords(work)}`;
}

/**
 * Looks again in a few seconds when a render is held back. Agent turns and exports end without a scheduler event;
 * this is what keeps a held render's wait finite: it ends as that heavy work ends (found here), not on a hidden poll
 * of the server thread. One hold rearms it; a tick on which nothing is still held lets it stop.
 */
function askReconsider(): void {
  reconsiderWanted = true;
  if (reconsiderTimer !== null) return;
  reconsiderTimer = setTimeout(() => {
    reconsiderTimer = null;
    reconsiderWanted = false;
    changed();
    pumpCleans();
    if (reconsiderWanted) askReconsider();
  }, 5_000);
  reconsiderTimer.unref?.();
}

// A resumed project's held renders and cleans are looked at again now, not at the next unrelated change.
projectPause.onRelease(() => {
  changed();
  pumpCleans();
});

/** Why a background render may not have the machine now, or null when it may (`self` ignored while it already holds a turn). */
export function holdRender(home: string | null, agentsRunning: readonly string[], urgent: boolean, self?: string, project?: string): string | null {
  if (project !== undefined && projectPause.paused(project)) return "the project's agent work is paused; it starts when resumed";
  if (urgent) return null;
  const waiting = memoryWaiting();
  const snapshot = heavySnapshot(home, agentsRunning);
  const entries = snapshot.entries.filter((one) => one.id !== self);
  let why: string | null = null;
  if (waiting.length > 0) {
    const work = entries.filter((one) => one.kind !== "agent");
    why = `memory is short here and ${waiting.length === 1 ? "an agent turn waits" : `${waiting.length} agent turns wait`} for it${work.length === 0 ? "" : `; this render gives way at a chunk end behind ${heavyWords(work)}`}`;
  } else {
    const used = entries.length;
    if (used >= snapshot.budget) why = `the machine's heavy-work budget is full (${used} of ${snapshot.budget}: ${heavyWords(entries)}); it starts as one ends`;
  }
  if (why !== null) {
    // The deadlock's shape (#142): a render of the agent's own project held behind that agent's heavy-work count.
    // A turn properly waiting no longer counts (heavySnapshot), so one still counted here is either working — or
    // waiting through a path that forgot whileWaiting, which is exactly the case worth hearing about.
    if (project !== undefined && entries.some((one) => one.kind === "agent" && one.project === project)) {
      const key = `${project}|${self ?? "render"}`;
      if (!deadlockNotes.has(key)) {
        deadlockNotes.add(key);
        diag.warn("scheduler", `${project}: an agent turn counts as heavy work while a render of its own project waits for the budget; if that turn is waiting on this render they deadlock (the wait must go through whileWaiting)`);
      }
    }
    askReconsider();
  } else if (project !== undefined) {
    for (const key of [...deadlockNotes]) if (key.startsWith(`${project}|`)) deadlockNotes.delete(key);
  }
  return why;
}

/** Suspected agent/render deadlocks already said, by project and render. */
const deadlockNotes = new Set<string>();

// ---------------------------------------------------------------------------
// The one clean turn on the machine.

interface CleanWaiter {
  id: string;
  home: string | null;
  project: string;
  label: string;
  since: number;
  agentsRunning: () => readonly string[];
  grant: (lease: CleanLease) => void;
  fail: (error: Error) => void;
}

export interface CleanLease {
  release: () => void;
}

const cleanLine: CleanWaiter[] = [];
let cleanHeld: { id: string; project: string; release: () => void } | null = null;
let cleanTimer: ReturnType<typeof setTimeout> | null = null;

function activeProjects(entries: readonly HeavyWork[]): Set<string> {
  return new Set(entries.map((one) => one.project));
}

/** The next clean to run: one of a project already holding heavy work first (finish it), then the oldest. */
export function chooseClean<T extends { project: string; since: number }>(waiting: readonly T[], busyProjects: ReadonlySet<string>): T | null {
  return [...waiting].sort((a, b) => Number(busyProjects.has(b.project)) - Number(busyProjects.has(a.project)) || a.since - b.since)[0] ?? null;
}

function pumpCleans(): void {
  if (cleanHeld !== null || cleanLine.length === 0) return;
  // Every waiter answers its own machine's job table and agent count.
  for (let at = 0; at < cleanLine.length; at++) {
    const waiter = cleanLine[at]!;
    if (projectPause.paused(waiter.project)) continue;
    const snapshot = heavySnapshot(waiter.home, waiter.agentsRunning());
    if (snapshot.used >= snapshot.budget) continue;
    // A paused project's waiter is never next, so it can't hold every other project's clean behind it.
    const next = chooseClean(cleanLine.filter((one) => one.home === waiter.home && !projectPause.paused(one.project)), activeProjects(snapshot.entries));
    if (next !== waiter) continue;
    cleanLine.splice(at, 1);
    const id = `clean:${waiter.project}`;
    let released = false;
    const release = () => {
      if (released) return;
      released = true;
      cleanHeld = null;
      clearHeavy(id);
    };
    cleanHeld = { id: waiter.id, project: waiter.project, release };
    noteHeavy({ id, kind: "clean", project: waiter.project, label: waiter.label, since_ms: nowHook() });
    waiter.grant({ release });
    return;
  }
  armCleanTimer();
}

function armCleanTimer(): void {
  if (cleanTimer !== null || cleanLine.length === 0) return;
  // Agent and export ends are not events here; while a clean waits the budget is looked at again every few seconds.
  // The wait itself names what ends it: an agent turn, export, clean or render ending (or its own cancel).
  cleanTimer = setTimeout(() => {
    cleanTimer = null;
    pumpCleans();
    if (cleanLine.length > 0) armCleanTimer();
  }, 5_000);
  cleanTimer.unref?.();
}

/**
 * The machine's one clean turn, within the machine-wide heavy-work budget. The promise answers when the clean before
 * it (or the agent turn, export or render filling the budget) ends; `cancelCleanTurn` ends the wait as cancelled.
 */
export function takeCleanTurn(request: { id: string; home: string | null; project: string; label: string; agentsRunning: () => readonly string[] }): Promise<CleanLease> {
  return new Promise<CleanLease>((grant, fail) => {
    cleanLine.push({ ...request, since: nowHook(), grant, fail });
    pumpCleans();
  });
}

/** Cancels a clean's wait for the machine's clean turn (nothing once it holds it). */
export function cancelCleanTurn(id: string): void {
  const at = cleanLine.findIndex((one) => one.id === id);
  if (at < 0) return;
  const [waiter] = cleanLine.splice(at, 1);
  waiter!.fail(new Error("cancelled"));
}

/** What the clean queue looks like, for tests and status. */
export function cleanQueue(): { running: string | null; waiting: { id: string; project: string; since: number }[] } {
  return { running: cleanHeld?.project ?? null, waiting: cleanLine.map((one) => ({ id: one.id, project: one.project, since: one.since })) };
}

/** Test seams. */
export function resetScheduler(hooks: { now?: () => number; budget?: () => number } = {}): void {
  active.clear();
  memoryWaits.clear();
  deadlockNotes.clear();
  for (const waiter of cleanLine.splice(0)) waiter.fail(new Error("cancelled"));
  if (cleanHeld !== null) cleanHeld.release();
  cleanHeld = null;
  if (cleanTimer !== null) clearTimeout(cleanTimer);
  cleanTimer = null;
  if (memoryTimer !== null) clearTimeout(memoryTimer);
  memoryTimer = null;
  if (reconsiderTimer !== null) clearTimeout(reconsiderTimer);
  reconsiderTimer = null;
  reconsiderWanted = false;
  nowHook = hooks.now ?? (() => Date.now());
  budgetHook = hooks.budget ?? heavyBudget;
}
