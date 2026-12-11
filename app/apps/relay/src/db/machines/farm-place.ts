// Copied from accounts' convex/editFarmPlace.ts, unchanged below this header: where the farm runs each task, as Convex
// placed them (D1_REWRITE.md: `Machines` reuses this placement function). relay-machines-d1.test.ts checks it's the same.
// ----
// Where Edit's farm runs each task (editFarm.ts): pure, so it's tested alone
// (test/farm.test.ts). A task goes to the machine that would finish it first:
// its queue's remaining work + fetching the footage it doesn't hold + the work
// itself at that machine's measured speed (Edit's export_speeds.ts, sent in its
// heartbeat). Only the task owner's own machines, up, prod, on the build the
// task asks for, with the encoder profile it needs, not draining or kicked,
// never on battery; agent and thumbnail turns only where Claude is signed in (never boat).
// A machine that failed the task already is passed over while another can
// take it. Heavy work on a machine someone is using counts the ~15 minutes it
// waits for them to stop, so a free machine is preferred.
//
// A machine with slots (Sphe, Nov 30: a boat cluster is one machine, its
// head, with a slot per worker it may run) renders that many tasks at once:
// its queue is that many lanes, each task going to the lane free first, at one
// worker's speed (its cores shared out over its slots). Every other machine
// has one slot. A boat cluster that's stopped (down, seen within
// `DORMANT_MS`, not kicked) still counts for deciding to split, as free in
// `WAKE_S`: Edit's provider wakes it once its chunks wait (farm/boat.ts).

/** A machine not heard from in this long is down (it heartbeats every ~15 s). */
export const UP_MS = 60_000;
/** A claim's lease: renewed every ~30 s by the machine running it, given back to the queue once it runs out. */
export const LEASE_MS = 90_000;
/** Failures (on different machines where it can) before a task stops with the reason. */
export const MAX_ATTEMPTS = 3;
/** Heavy work on a machine in use waits for this long of no input (Edit's headroom.ts). */
export const IDLE_WAIT_S = 15 * 60;
/** Small work on a machine whose load or memory says no now: a guess at how long until it says yes. */
export const BUSY_WAIT_S = 5 * 60;
/** Unmeasured speeds: an M4's export (42 s for 5 min of 1080p), boat's 4-vCPU x264 veryfast (355 s for the same). */
export const DEFAULT_EXPORT_SPV = 0.15;
export const SW_X264_CORE_SECONDS = 4.7;
export const DEFAULT_DOWNLOAD_BPS = 20_000_000;
/** An agent turn or a command with no estimate. */
export const DEFAULT_TURN_S = 300;
/** The most slots a machine may say it has. */
export const MAX_SLOTS = 64;
/** A stopped boat cluster: seen this recently, it's counted for a split as free once woken, in this long. */
export const DORMANT_MS = 14 * 86_400_000;
export const WAKE_S = 120;

export type Kind = "agent" | "export" | "export-chunk" | "review" | "clean" | "frames" | "clip" | "thumb" | "command";
export type Needs = "small" | "heavy";

/**
 * Exports, review copies, cleans and clips (an export of a stretch) are heavy; an agent or thumbnail turn, a command,
 * one chunk or a few frames drawn (Edit's `edit frames --on/--anywhere`) is small.
 */
export function needsOf(kind: Kind): Needs {
  return kind === "export" || kind === "review" || kind === "clean" || kind === "clip" ? "heavy" : "small";
}
/** A task that draws frames: one at a time on a machine. */
export function renders(kind: Kind): boolean {
  return kind === "export" || kind === "review" || kind === "export-chunk" || kind === "clean" || kind === "frames" || kind === "clip";
}
/** A turn of Claude's: only where Claude is signed in, never on a boat. */
export function needsClaude(kind: Kind): boolean {
  return kind === "agent" || kind === "thumb";
}
/** A task that changes its project: under the project's edit lock, one at a time per project. */
export function changesProject(kind: Kind): boolean {
  return kind === "agent";
}

export interface MachineView {
  machineId: string;
  owner: string;
  label: string;
  kind: "own" | "boat";
  env: "prod" | "dev";
  build: string;
  status: "up" | "draining" | "kicked";
  lastSeen: number;
  encoders: string[];
  claude: boolean;
  cores: number;
  /** Tasks that render at once there (a boat cluster's workers); 1 when it doesn't say. */
  slots?: number;
  power: "mains" | "battery" | "unknown";
  small: boolean;
  heavy: boolean;
  exportSpv?: number;
  chunkSpv?: number;
  downloadBps?: number;
  /** Footage held here, by project: bytes. */
  footage: Record<string, number>;
  /** Why heavy work waits there for its disk ("waiting for the disk: … needs about 20 GB free, 11 GB is"), when it does. */
  diskShort?: string;
}

export interface TaskView {
  taskId: string;
  owner: string;
  kind: Kind;
  state: string;
  projectId?: string;
  build?: string;
  encoder?: string;
  pinned?: string;
  machine?: string;
  tried: string[];
  /** Seconds of video (export, review, chunk, clip, the stretches a clean cleans) or of work (agent, thumb, frames, command). */
  estimates: { seconds: number; memoryBytes: number; footageBytes: number };
  progress?: number;
  /** An export split into chunks: it only waits on them, so it holds no time on its machine. */
  split?: boolean;
  createdAt: number;
}

export function down(m: Pick<MachineView, "lastSeen">, now: number): boolean {
  return now - m.lastSeen > UP_MS;
}

/** Why `m` can't take `t` at all, or null when it can. */
export function ineligible(m: MachineView, t: TaskView, now: number): string | null {
  if (m.owner !== t.owner) return "not yours";
  if (t.pinned !== undefined && t.pinned !== m.machineId) return `asked for another machine`;
  if (m.status === "kicked") return `${m.label} was removed`;
  if (m.status === "draining") return `${m.label} is draining`;
  if (down(m, now)) return `${m.label} is down`;
  if (m.env !== "prod") return `${m.label} runs dev Edit`;
  if (t.build !== undefined && m.build !== t.build) return `${m.label} is on ${m.build}, not ${t.build}`;
  if (t.encoder !== undefined && !m.encoders.includes(t.encoder)) return `${m.label} can't encode ${t.encoder}`;
  if (m.power === "battery") return `${m.label} is on battery`;
  if (needsClaude(t.kind) && (m.kind === "boat" || !m.claude)) return `${m.label} has no Claude signed in`;
  // Short of disk for heavy work: not chosen until it has room again, unless asked for by name (#144: --anywhere kept
  // placing an export on a Mac with 11 GB free for two hours, the reason only in the task's logs).
  if (m.diskShort !== undefined && needsOf(t.kind) === "heavy" && t.pinned !== m.machineId) return `${m.label} is ${m.diskShort}`;
  return null;
}

/** Tasks `m` renders at once. */
export function slotsOf(m: Pick<MachineView, "slots">): number {
  return Math.max(1, Math.min(MAX_SLOTS, Math.floor(m.slots ?? 1)));
}

/** Seconds `t` takes on `m` once started (on one of its slots: its cores shared out over them). */
export function workSeconds(m: MachineView, t: TaskView): number {
  const video = Math.max(0, t.estimates.seconds);
  const cores = Math.max(1, m.cores / slotsOf(m));
  // A clean (Edit's `edit clean --anywhere`) encodes its cleaned chunks in sw-x264 too: counted at a chunk's speed.
  if (t.kind === "export-chunk" || t.kind === "clean" || (t.kind === "export" && t.encoder === "sw-x264")) return video * (m.chunkSpv ?? SW_X264_CORE_SECONDS / cores);
  // A clip is an export of a stretch, in the house profile.
  if (t.kind === "export" || t.kind === "clip") return video * (m.exportSpv ?? (m.kind === "boat" ? SW_X264_CORE_SECONDS / cores : DEFAULT_EXPORT_SPV));
  // A review is an export, its copy and the upload.
  if (t.kind === "review") return video * (m.exportSpv ?? DEFAULT_EXPORT_SPV) * 1.3 + 30;
  return t.estimates.seconds > 0 ? t.estimates.seconds : DEFAULT_TURN_S;
}

/** Seconds to fetch the footage of `t`'s project that `m` doesn't hold. */
export function fetchSeconds(m: MachineView, t: TaskView): number {
  if (t.projectId === undefined || t.kind === "agent" || t.kind === "thumb" || t.kind === "command") return 0;
  const missing = Math.max(0, t.estimates.footageBytes - (m.footage[t.projectId] ?? 0));
  return missing / (m.downloadBps ?? DEFAULT_DOWNLOAD_BPS);
}

/** Seconds before `m` would start something new because of the person using it. */
export function waitSeconds(m: MachineView, t: TaskView): number {
  if (needsOf(t.kind) === "heavy") return m.heavy ? 0 : IDLE_WAIT_S;
  return m.small ? 0 : BUSY_WAIT_S;
}

/** Seconds until each of `m`'s slots is free of what it holds now: what runs there (what's left of it) and what's placed there, each on the slot free first. */
export function lanes(m: MachineView, tasks: TaskView[]): number[] {
  const free = Array.from({ length: slotsOf(m) }, () => 0);
  for (const t of tasks) {
    if (t.machine !== m.machineId || t.split === true) continue;
    if (t.state !== "running" && t.state !== "placed") continue;
    const left = 1 - Math.min(1, Math.max(0, t.progress ?? 0));
    const at = soonest(free);
    free[at] = free[at]! + workSeconds(m, t) * left + (t.state === "placed" ? fetchSeconds(m, t) : 0);
  }
  return free;
}

/** The slot free first. */
function soonest(free: number[]): number {
  let best = 0;
  for (let i = 1; i < free.length; i++) if (free[i]! < free[best]!) best = i;
  return best;
}

/** Seconds until `m` could start something new: its slot free first. */
export function queueSeconds(m: MachineView, tasks: TaskView[]): number {
  return Math.min(...lanes(m, tasks));
}

/** A stopped boat cluster that would come back when woken (see the top). */
export function dormant(m: Pick<MachineView, "kind" | "status" | "lastSeen">, now: number): boolean {
  return m.kind === "boat" && m.status === "up" && down(m, now) && now - m.lastSeen <= DORMANT_MS;
}

export interface Placement {
  machine: string | null;
  /** Seconds from now until it would be done there. */
  finishIn?: number;
  /** Why nothing can take it, when nothing can. */
  why?: string;
}

/**
 * Places every waiting task (`waiting`: queued or placed, oldest first) given what runs now: each on the machine where
 * it would finish first, counting what's been placed before it. Running tasks stay where they are.
 */
export function place(machines: MachineView[], waiting: TaskView[], running: TaskView[], now: number): Map<string, Placement> {
  const queue = new Map<string, number[]>();
  for (const m of machines) queue.set(m.machineId, lanes(m, running));
  const out = new Map<string, Placement>();
  for (const t of [...waiting].sort((a, b) => a.createdAt - b.createdAt)) {
    const open = machines.filter((m) => ineligible(m, t, now) === null);
    const untried = open.filter((m) => !t.tried.includes(m.machineId));
    const candidates = untried.length > 0 ? untried : open;
    let best: { m: MachineView; at: number; lane: number } | null = null;
    for (const m of candidates) {
      const free = queue.get(m.machineId) ?? [0];
      const lane = soonest(free);
      const at = free[lane]! + waitSeconds(m, t) + fetchSeconds(m, t) + workSeconds(m, t);
      if (best === null || at < best.at - 1e-9 || (Math.abs(at - best.at) <= 1e-9 && m.machineId < best.m.machineId)) best = { m, at, lane };
    }
    if (best === null) {
      out.set(t.taskId, { machine: null, why: whyNone(machines, t, now) });
      continue;
    }
    queue.get(best.m.machineId)![best.lane] = best.at;
    out.set(t.taskId, { machine: best.m.machineId, finishIn: best.at });
  }
  return out;
}

/** What the person reads while a task waits for a machine. */
export function whyNone(machines: MachineView[], t: TaskView, now: number): string {
  const mine = machines.filter((m) => m.owner === t.owner);
  if (mine.length === 0) return "No machine of yours runs Edit's farm yet: open the newest Edit on one.";
  const reasons = [...new Set(mine.map((m) => ineligible(m, t, now)).filter((one): one is string => one !== null && one !== "asked for another machine"))];
  return reasons.length === 0 ? "Waiting for a machine." : `Waiting: ${reasons.slice(0, 4).join("; ")}.`;
}
