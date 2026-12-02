// `edit do` and `edit export [--review]` run on this machine (Sphe, Dec 2: work going to any free machine "by default
// it should be off and only on as an option"; #36: they went only through the farm, whose Convex side isn't deployed,
// so a whole feedback round couldn't be done with `edit` commands alone). routes.ts `createTask` sends a task here
// unless `--on <machine>` or `--anywhere` asks for the farm.
//
// A task here is the farm's own work (run.ts `executeHere`: the export made whole, the Share button's flow, a turn of
// the project's agent), held in memory with the farm's task shape, so `edit task`, `edit tasks` and `edit wait` read
// it as they read a farm task (waits.ts `latestTask`). What it starts is the app's own export, share or turn, so a
// wait that outlives a restart reads those, as the app shows them.

import type { App } from "../app.ts";
import * as diag from "../diag.ts";
import * as events from "../events.ts";
import { shortId } from "../short_id.ts";
import { executeHere } from "./run.ts";
import { type Claimed, type TaskIo, Yield } from "./worker.ts";

/** How long an ended task here is still listed, and the most kept. */
const KEEP_MS = 60 * 60_000;
const KEEP_MOST = 50;
/** The most log lines one task keeps. */
const LINES_MOST = 500;

/** A task run here, in the farm's task shape (cli_farm.ts `Task`, waits.ts `Task`). */
export interface HereTask {
  taskId: string;
  shortId: string;
  kind: "export" | "review" | "agent";
  projectId: string;
  projectName: string | null;
  what: string;
  state: "running" | "done" | "failed" | "cancelled";
  machine: string;
  pinned: null;
  progress: number;
  step: string | null;
  /** Why it runs here and not on the farm, in words; "" when it's the default. */
  why: string;
  error: string | null;
  attempts: number;
  owner: string;
  createdAt: number;
  startedAt: number;
  endedAt: number | null;
  chunks: null;
  result: string | null;
  here: true;
}

interface Held {
  task: HereTask;
  stop: AbortController;
  lines: { at: number; machine: string; line: string }[];
}

const held = new Map<string, Held>();

function forget(): void {
  const ended = [...held.values()].filter((one) => one.task.endedAt !== null).sort((a, b) => a.task.endedAt! - b.task.endedAt!);
  for (const one of ended) if (Date.now() - one.task.endedAt! > KEEP_MS || held.size > KEEP_MOST) held.delete(one.task.taskId);
}

/** The tasks run here, newest first: running, or ended within the hour. */
export function tasksHere(): HereTask[] {
  forget();
  // Newest first, the later of two made in the same millisecond too.
  return [...held.values()].reverse().map((one) => ({ ...one.task })).sort((a, b) => b.createdAt - a.createdAt);
}

/** A task here by its id, its short id, or a start of its short id (3 or more) that only one task here has. */
function find(ref: string, exactOnly = false): Held | undefined {
  const exact = held.get(ref) ?? [...held.values()].find((one) => one.task.shortId === ref);
  if (exact !== undefined || exactOnly || ref.length < 3) return exact;
  // A start two tasks here share names neither (it may be the farm's: the routes ask here first), so a cancel never stops the wrong one.
  const started = [...held.values()].filter((one) => one.task.shortId.startsWith(ref));
  return started.length === 1 ? started[0] : undefined;
}

/** One task here by its id or short id (a unique start of it), or null. */
export function taskHere(ref: string): HereTask | null {
  const one = find(ref);
  return one === undefined ? null : { ...one.task };
}

/** Its log lines after `after` (ms), as the farm's `edit task <id> logs` reads them; null when it isn't one here. */
export function linesHere(ref: string, after: number): { at: number; machine: string; line: string }[] | null {
  const one = find(ref);
  return one === undefined ? null : one.lines.filter((line) => line.at > after);
}

/**
 * Stops a task here (its export or share cancelled, its turn stopped); null when it isn't one here. Only by its id or
 * whole short id: a start of one may be the farm's task (the routes ask here first), and a stop isn't undone.
 */
export function cancelHere(ref: string): { shortId: string; state: string } | null {
  const one = find(ref, true);
  if (one === undefined) return null;
  if (one.task.state === "running") one.stop.abort(new Error("cancelled"));
  return { shortId: one.task.shortId, state: one.task.state === "running" ? "cancelled" : one.task.state };
}

/** Starts `kind` on `project` here, said on the event stream; answers at once, as the farm's `create` does. */
export function runHere(app: App, given: { kind: HereTask["kind"]; projectId: string; projectName: string | null; what: string; args: Record<string, unknown>; why: string }): HereTask {
  const taskId = crypto.randomUUID();
  const now = Date.now();
  const task: HereTask = {
    taskId,
    shortId: shortId(taskId),
    kind: given.kind,
    projectId: given.projectId,
    projectName: given.projectName,
    what: given.what,
    state: "running",
    machine: app.machine,
    pinned: null,
    progress: 0,
    step: null,
    why: given.why,
    error: null,
    attempts: 0,
    owner: "",
    createdAt: now,
    startedAt: now,
    endedAt: null,
    chunks: null,
    result: null,
    here: true,
  };
  const stop = new AbortController();
  const one: Held = { task, stop, lines: [] };
  held.set(taskId, one);
  forget();
  const name = `${task.kind} ${task.shortId}`;
  const data = () => ({ task: taskId, short: task.shortId, kind: task.kind, state: task.state, here: true });
  const log = (line: string) => {
    one.lines.push({ at: Date.now(), machine: app.machine, line });
    if (one.lines.length > LINES_MOST) one.lines.shift();
    diag.info("farm", `${name} here: ${line}`);
  };
  const io: TaskIo = {
    signal: stop.signal,
    progress: (fraction, step) => {
      task.progress = Math.max(0, Math.min(1, fraction));
      task.step = step ?? null;
      events.progress("task", taskId, task.projectId, task.progress, `${name} ${Math.round(task.progress * 100)}%${task.step ? ` ${task.step}` : ""}`, data());
    },
    log,
    waiting: () => {},
  };
  log(`running on ${app.machine}${given.why === "" ? "" : `: ${given.why}`}`);
  events.publish("task", `${name} running on this machine${given.why === "" ? "" : ` (${given.why})`}: ${task.what}`, { project: task.projectId, data: data() });
  const claimed: Claimed = {
    taskId,
    shortId: task.shortId,
    owner: "",
    kind: task.kind,
    projectId: task.projectId,
    ...(task.projectName === null ? {} : { projectName: task.projectName }),
    what: task.what,
    args: JSON.stringify(given.args),
    needs: task.kind === "agent" ? "small" : "heavy",
    estimates: { seconds: 0, memoryBytes: 0, footageBytes: 0 },
    attempts: 0,
  };
  const end = (state: HereTask["state"], fields: Partial<HereTask>) => {
    Object.assign(task, fields, { state, endedAt: Date.now() });
    if (state === "done") task.progress = 1;
    const words = state === "done" ? `done${task.result ? `: ${resultWords(task.result)}` : ""}` : state === "cancelled" ? "cancelled" : `failed: ${task.error ?? "?"}`;
    log(words);
    events.publish("task", `${name} ${words}`, { project: task.projectId, severity: state === "failed" ? "error" : state === "cancelled" ? "warn" : "info", data: data() });
  };
  // Ends when the export, share or turn it started does, fails, or is stopped (cancelHere).
  void executeHere(app, claimed, io).then(
    (result) => end("done", { result: JSON.stringify(result ?? null) }),
    (error: unknown) => {
      if (stop.signal.aborted) return end("cancelled", {});
      // What the farm gives back to its queue (no room for it, the lock held by someone else for half an hour) has no
      // queue here: it ends, saying why.
      const said = diag.messageOf(error);
      end("failed", { error: error instanceof Yield && said.startsWith("Waiting for ") ? `not started: ${said.slice("Waiting for ".length)}` : said });
    },
  );
  return { ...task };
}

/** What a done task made, in words: its link, its file, what it said. */
function resultWords(result: string): string {
  try {
    const value = JSON.parse(result) as Record<string, unknown> | null;
    return [value?.url, typeof value?.version === "number" ? `v${value.version}` : undefined, value?.path, value?.said].filter((one) => typeof one === "string" && one !== "").join(" ");
  } catch {
    return "";
  }
}

/** Tests: nothing held. */
export function resetForTests(): void {
  for (const one of held.values()) one.stop.abort(new Error("cancelled"));
  held.clear();
}
