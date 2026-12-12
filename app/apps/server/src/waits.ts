// The server's side of `edit events` and `edit wait` (#38): nobody polls Edit to learn that something is done.
//
//   GET  /api/events?project=&since=&follow=1   the events kept (events.ts), then each as it comes: NDJSON
//   GET  /api/wait?what=&project=&task=&job=&effect=&since=   (what: render, export, review, full, task, agent, notes, idle,
//                                               import, clean, job: any row edit jobs lists, by its key)
//                                               one thing waited on: its state as it changes, the warnings and
//                                               errors on its project, then one `end` line (done, failed or none)
//   GET  /api/watches · POST /api/watches · DELETE /api/watches/{id}
//                                               the same wait held here (`edit wait … --detach`): the shell returns,
//                                               and the desktop is told when it ends; kept in <home>/watches.json
//
// A wait reads the state itself (`check`), never only the events: a client that attaches after the thing ended, or
// comes back after a restart, gets its outcome. The events wake it at once; a look every few seconds catches the
// rest. It ends as failed as soon as the thing fails, is waiting on something it can't get (a full disk, the sign-in,
// the network: the job table's `waiting`), or nothing has moved for 15 minutes. `attach` turns the store's events
// (exports, agent turns, locks, the sign-in) into the stream's, and follows the farm's tasks while anyone listens.

import * as fs from "node:fs";

import type { App } from "./app.ts";
import * as busy from "./busy.ts";
import * as cloud from "./cloud.ts";
import * as diag from "./diag.ts";
import * as effects from "./effects.ts";
import * as events from "./events.ts";
import * as exportSteps from "./export_steps.ts";
import { taskHere, tasksHere } from "./farm/here.ts";
import { backendFor } from "./farm/routes.ts";
import * as firstPrompt from "./first_prompt.ts";
import { readState, writeAtomic } from "./files.ts";
import { ApiError, bad, json } from "./http/errors.ts";
import { readJson, type RouteContext, type Router } from "./http/router.ts";
import * as jobs from "./jobs.ts";
import { join } from "./paths.ts";
import * as progress from "./progress.ts";
import * as projectState from "./project_state.ts";
import { requireLocalCli } from "./remote_support.ts";
import * as reviews from "./reviews.ts";
import type { AgentPanel } from "./seams.ts";
import { agentStep, turnStatus, workingLine } from "./turn_status.ts";
import { BUILD } from "./version.ts";
import * as writerImports from "./writer/imports.ts";
import * as writerJobs from "./writer/jobs.ts";
import * as writerReviews from "./writer/reviews.ts";
import * as writerStore from "./writer/store.ts";

export const WHATS = ["render", "renders", "export", "review", "full", "task", "agent", "notes", "feedback", "idle", "import", "script", "clean", "job"] as const;
export type What = (typeof WHATS)[number];

/** Default quiet period for `edit wait feedback` (30 minutes of no new reviewer comments/replies). */
export const DEFAULT_FEEDBACK_IDLE_MS = 30 * 60_000;

export interface Spec {
  what: What;
  project?: string;
  /** Writer script id, for `what: "script"` or Writer script review waits (`notes` / `feedback`). */
  script?: string;
  task?: string;
  /** A row `edit jobs` lists, by its key (`what: "job"`). */
  job?: string;
  effect?: string;
  /** Quiet period (ms) after the last reviewer comment/reply before `notes`/`feedback` completes (0 = immediate). */
  idleMs?: number;
  /** For `notes`/`feedback`: also count already-open reviewer notes created before `since`. */
  open?: boolean;
  /** When the wait began (ms): what ended before it, by more than `RECENT_MS`, isn't what's waited on. */
  since: number;
}

/** Where a wait stands: still to come, done, failed (or stalled), or nothing there to wait on. */
export interface Outcome {
  state: "pending" | "done" | "failed" | "none";
  line: string;
  data?: Record<string, unknown>;
}

/** What timing tests change. */
export const timing = {
  /** How often a wait looks again with no event to wake it. */
  lookMs: 3_000,
  /** A line sent with nothing else to say, so a client knows the server is there. */
  beatMs: 15_000,
  /** How often the watches held here are looked at. */
  watchMs: 10_000,
  /** How long the farm's tasks may take to first answer before "nothing to wait on" is believed. */
  farmFirstMs: 20_000,
};

/** Work that ended this long before the wait began still counts as the one waited on (`edit export` then `edit wait`). */
const RECENT_MS = 10 * 60_000;

// ---------------------------------------------------------------- the farm's tasks

export type Task = {
  taskId: string;
  shortId: string;
  kind: string;
  projectId: string | null;
  projectName: string | null;
  what: string;
  state: string;
  machine: string | null;
  progress: number;
  step: string | null;
  why: string | null;
  error: string | null;
  attempts: number;
  createdAt: number;
  startedAt: number | null;
  endedAt: number | null;
  result?: string | null;
};

const ENDED = new Set(["done", "failed", "cancelled"]);

/** The farm's tasks (yours), live from Convex while anyone listens or waits; null until it first answers. */
const farm = { tasks: null as Task[] | null, stop: null as (() => void) | null, since: 0, wanted: 0, failedAt: 0, error: null as string | null };

/** The tasks as last heard, starting to follow them when nothing does. */
function farmTasks(app: App): Task[] | null {
  farm.wanted = Date.now();
  if (farm.stop === null && Date.now() - farm.failedAt > 60_000) follow(app);
  return farm.tasks;
}

function follow(app: App): void {
  farm.since = Date.now();
  try {
    farm.stop = backendFor.make(app).watch<Task[]>(
      "tasks",
      {},
      (tasks) => {
        const before = farm.tasks;
        farm.tasks = Array.isArray(tasks) ? tasks : [];
        farm.error = null;
        if (before !== null) for (const task of farm.tasks) told(task, before.find((one) => one.taskId === task.taskId));
      },
      (error) => unfollow(error.message),
    );
  } catch (error) {
    unfollow(diag.messageOf(error));
  }
}

function unfollow(error: string | null): void {
  const stop = farm.stop;
  farm.stop = null;
  farm.tasks = null;
  if (error !== null) {
    farm.failedAt = Date.now();
    if (farm.error !== error) diag.warn("events", `following the farm's tasks: ${error}`);
    farm.error = error;
  }
  try {
    stop?.();
  } catch {
    // Already ended.
  }
}

/** A task's change, said on the stream: its state, a retry, a move, its progress by tenths. */
function told(task: Task, was: Task | undefined): void {
  const project = task.projectId;
  const data = { task: task.taskId, short: task.shortId, kind: task.kind, state: task.state };
  const name = `${task.kind} ${task.shortId}`;
  if (was === undefined) return void events.publish("task", `${name} ${task.state}${task.machine ? ` on ${task.machine}` : ""}: ${task.what}`, { project, data });
  if (was.state !== task.state) {
    const severity = task.state === "failed" ? "error" : task.state === "cancelled" || (was.state === "running" && task.state === "queued") ? "warn" : "info";
    const words = task.state === "failed" ? `failed: ${task.error ?? "?"}` : task.state === "done" ? `done${resultWords(task) ? `: ${resultWords(task)}` : ""}` : task.state === "queued" && was.state === "running" ? `back in the queue${task.why ? `: ${task.why}` : ""}` : `${task.state}${task.machine ? ` on ${task.machine}` : ""}`;
    return void events.publish("task", `${name} ${words}`, { project, severity, data });
  }
  if (task.attempts > was.attempts) return void events.publish("task", `${name} tried again (try ${task.attempts + 1})${task.error ? `: ${task.error}` : ""}`, { project, severity: "warn", data });
  if (task.machine !== was.machine && task.machine !== null) return void events.publish("task", `${name} moved to ${task.machine}`, { project, severity: "warn", data });
  if (task.state === "running") events.progress("task", task.taskId, project, task.progress, `${name} ${Math.round(task.progress * 100)}%${task.step ? ` ${task.step}` : ""}`, data);
}

/** What a done task made, in words: its link, its file, what it said. */
function resultWords(task: Task): string {
  const result = resultOf(task);
  return [result.url, typeof result.version === "number" ? `v${result.version}` : undefined, result.path, result.said].filter((one) => typeof one === "string" && one !== "").join(" ");
}

function resultOf(task: Task): Record<string, unknown> {
  try {
    const value = JSON.parse(task.result ?? "null") as unknown;
    return typeof value === "object" && value !== null ? (value as Record<string, unknown>) : {};
  } catch {
    return {};
  }
}

/** A task as a wait reads it. */
function taskOutcome(task: Task): Outcome {
  const data = { task: task.taskId, short: task.shortId, ...resultOf(task) };
  if (task.state === "done") return { state: "done", line: resultWords(task) || `${task.kind} ${task.shortId} done`, data };
  if (task.state === "failed") return { state: "failed", line: `${task.kind} ${task.shortId} failed: ${task.error ?? "?"}`, data };
  if (task.state === "cancelled") return { state: "failed", line: `${task.kind} ${task.shortId} was cancelled`, data };
  // An agent's turn: its line (turn_status.ts), no fraction (#44); a farm machine on an older build still says 10%.
  if (task.state === "running" && task.kind === "agent") return { state: "pending", line: `${task.kind} ${task.shortId} on ${task.machine ?? "?"}: ${agentStep(task)}`, data };
  if (task.state === "running") return { state: "pending", line: `${task.kind} ${task.shortId} on ${task.machine ?? "?"}: ${Math.round(task.progress * 100)}%${task.step ? ` ${progress.withoutShare(task.step)}` : ""}${eta(task)}`, data: { ...data, progress: task.progress } };
  return { state: "pending", line: `${task.kind} ${task.shortId} ${task.state === "placed" ? `next on ${task.machine ?? "?"}` : (task.why ?? "waiting for a machine")}`, data };
}

/** " · about 6 min left", at its pace since it started; "" before there's enough to tell. */
function eta(task: Task): string {
  const words = task.state === "running" && task.kind !== "agent" ? progress.leftWords(task.progress, task.startedAt) : "";
  return words === "" ? "" : ` · ${words}`;
}

/** The newest of a project's tasks of a kind, on the farm or run here (farm/here.ts), when it's still going or ended near when the wait began. */
function latestTask(app: App, kind: string, project: string, since: number): Task | null {
  const tasks = [...tasksHere(), ...(farmTasks(app) ?? [])];
  const found = tasks.filter((task) => task.kind === kind && task.projectId === project).sort((a, b) => b.createdAt - a.createdAt)[0];
  if (found === undefined) return null;
  return !ENDED.has(found.state) || (found.endedAt ?? 0) >= since - RECENT_MS ? found : null;
}

/** Whether the farm hasn't answered yet, so "nothing running" may only be not knowing yet. */
function farmUnheard(): boolean {
  return farm.tasks === null && farm.stop !== null && Date.now() - farm.since < timing.farmFirstMs;
}

/** One task, by id or short id: the list's, else asked (at most every 10 s). */
const asked = new Map<string, { at: number; task: Task | null; error: string | null }>();
async function oneTask(app: App, ref: string): Promise<Task | null> {
  const here = taskHere(ref);
  if (here !== null) return here;
  const listed = (farmTasks(app) ?? []).find((task) => task.taskId === ref || task.shortId === ref || (ref.length >= 3 && task.shortId.startsWith(ref)));
  if (listed !== undefined) return listed;
  const was = asked.get(ref);
  if (was !== undefined && Date.now() - was.at < 10_000) {
    if (was.error !== null) throw new Error(was.error);
    return was.task;
  }
  try {
    const task = await backendFor.make(app).query<Task | null>("task", { task: ref });
    asked.set(ref, { at: Date.now(), task, error: null });
    return task;
  } catch (error) {
    asked.set(ref, { at: Date.now(), task: null, error: diag.messageOf(error) });
    throw error;
  }
}

// ---------------------------------------------------------------- checks

/** A job table row stopped short (`waiting` on something other than its turn at the encoder), or still for 15 minutes: the stall a wait ends on. */
function stalled(job: jobs.Job | undefined, what: string): Outcome | null {
  if (job === undefined) return null;
  if (job.state === "waiting" && job.until !== "encoder") return { state: "failed", line: `${what} is waiting: ${job.why ?? job.step ?? "?"}${job.retry_at ? ` (tried again by itself at ${events.clock(job.retry_at)})` : ""}`, data: { job: job.key, why: job.why ?? null } };
  if (job.state === "failed") return { state: "failed", line: `${what} failed: ${job.error ?? "?"}`, data: { job: job.key } };
  if (job.state === "running" && Date.now() - job.updated_ms > jobs.STILL_MS.value) return { state: "failed", line: `${what} has stalled: nothing moved for ${Math.round((Date.now() - job.updated_ms) / 60_000)} min${job.step ? ` (at ${job.step})` : ""}`, data: { job: job.key } };
  return null;
}

/** A live job row in words: where it is, how far, and its time left at its own measured pace (jobs.ts chunkProgress). */
function jobLine(job: jobs.Job, what: string): string {
  const now = jobs.chunkProgress(job);
  const share = typeof job.args.percent === "number" ? job.args.percent / 100 : now?.fraction;
  const chunks = now?.chunks === undefined ? "" : `, ${now.chunks.done} of ${now.chunks.total} chunks`;
  return `${what}: ${job.state === "queued" ? "queued" : (job.step ?? job.state)}${share === undefined ? "" : ` ${Math.round(share * 100)}%`}${chunks}${now?.eta_s === undefined ? "" : ` · ${progress.about(now.eta_s * 1000)} left`}`;
}

/** A live job row's progress and seconds left, where it measures them. */
function jobProgress(job: jobs.Job): { progress?: number; eta_s?: number } {
  const now = jobs.chunkProgress(job);
  const share = typeof job.args.percent === "number" ? job.args.percent / 100 : now?.fraction;
  return { ...(share === undefined ? {} : { progress: share }), ...(now?.eta_s === undefined ? {} : { eta_s: now.eta_s }) };
}

/** A review's versions as the cloud has them, looked at once in 15 s per project. */
const versionsSeen = new Map<string, { at: number; versions: { n: number; deleted?: boolean; meta?: Record<string, unknown> | null }[] | null; url: string | null }>();
async function cloudVersions(project: string): Promise<{ versions: { n: number; deleted?: boolean; meta?: Record<string, unknown> | null }[] | null; url: string | null }> {
  const was = versionsSeen.get(project);
  if (was !== undefined && Date.now() - was.at < 15_000) return was;
  const review = (await cloud.query("reviews:get", { sourceId: project })) as { url?: unknown; versions?: { n: number; deleted?: boolean; meta?: Record<string, unknown> | null }[] } | null;
  const seen = { at: Date.now(), versions: review?.versions ?? null, url: typeof review?.url === "string" ? review.url : null };
  versionsSeen.set(project, seen);
  return seen;
}

function sizeOf(bytes: number): string {
  return bytes >= 1e9 ? `${(bytes / 1e9).toFixed(1)} GB` : `${Math.round(bytes / 1e6)} MB`;
}

/**
 * A project's agent here: working, or how its last turn ended (its last words, or its error). With `since` (a wait's
 * start), a last turn begun more than `RECENT_MS` before it, or none at all, isn't the one waited on: nothing to wait on.
 */
function turnNow(app: App, project: string, since?: number): Outcome {
  let turn: ReturnType<NonNullable<AgentPanel["turn"]>> | undefined;
  try {
    turn = (app.agents as AgentPanel).turn?.(project);
  } catch {
    turn = undefined;
  }
  if (turn?.running === true) return { state: "pending", line: `the agent is ${workingLine(turnStatus(app, project))}` };
  const entries = turn?.entries ?? [];
  const asked = entries.findLastIndex((entry) => entry.kind === "user");
  if (since !== undefined && (asked < 0 || (entries[asked]!.at ?? 0) < since - RECENT_MS)) return { state: "none", line: "no agent turn of it is running or just ended (edit do starts one)" };
  const after = entries.slice(asked + 1);
  const error = after.findLast((entry) => entry.kind === "error");
  const said = after.findLast((entry) => entry.kind === "assistant" || entry.kind === "text");
  if (error !== undefined && (said === undefined || after.indexOf(error) > after.indexOf(said))) return { state: "failed", line: `the agent's turn ended with an error: ${(error.text ?? "").slice(0, 300)}` };
  return { state: "done", line: said?.text ? `the agent's turn ended: ${said.text.replace(/\s+/gu, " ").slice(0, 400)}` : "the agent isn't working on it", data: { said: said?.text ?? null } };
}

/** Human-readable minutes/seconds for feedback quiet windows ("30m", "1h 15m", "45s"). */
function quietWords(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.round(s / 60);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  const rem = m % 60;
  return rem === 0 ? `${h}h` : `${h}h ${rem}m`;
}

/**
 * Checks review feedback for either an Edit project (`spec.project`) or a Writer script (`spec.script`).
 * When `idleMs > 0` (default 30m for `feedback`, opt-in `--idle` for `notes`), waits until at least one relevant
 * open reviewer comment exists AND no new reviewer comments or replies have landed for `idleMs` (overnight jobs).
 */
export function checkFeedback(app: App, spec: Spec, now = Date.now()): Outcome {
  const home = app.store.home;
  const idleMs = spec.idleMs ?? (spec.what === "feedback" ? DEFAULT_FEEDBACK_IDLE_MS : 0);
  const includeOpen = spec.open === true;
  type Item = { id: string; parentId: string | null; status: string; fromApp: boolean; author: string; text: string; createdAt: number; updatedAt: number };
  let items: Item[];
  let url: string | null = null;
  let hasReview = false;
  if (spec.script !== undefined) {
    const data = writerStore.dataDir(home);
    let scriptReview: { url?: string } | undefined;
    try {
      scriptReview = writerStore.read(writerStore.scriptDir(data, spec.script)).review ?? undefined;
    } catch {
      return { state: "none", line: `no Writer script ${spec.script}` };
    }
    hasReview = scriptReview !== undefined;
    url = scriptReview?.url ?? null;
    items = writerReviews
      .notesOf(data, spec.script)
      .filter((n) => n.deleted !== true)
      .map((n) => ({
        id: n.id,
        parentId: n.parentId ?? null,
        status: n.status,
        fromApp: n.fromApp === true,
        author: n.author,
        text: n.text,
        createdAt: n.createdAt,
        updatedAt: n.updatedAt || n.createdAt,
      }));
  } else {
    const project = spec.project ?? "";
    const state = reviews.read(home);
    hasReview = state.shared[project] !== undefined;
    url = state.shared[project]?.url ?? null;
    items = Object.values(state.notes)
      .filter((n) => n.project === project)
      .map((n) => ({
        id: n.id,
        parentId: n.parentId ?? null,
        status: n.status,
        fromApp: n.fromApp === true,
        author: n.author,
        text: n.text,
        createdAt: n.createdAt,
        updatedAt: n.updatedAt || n.createdAt,
      }));
  }
  const reviewerItems = items.filter((n) => !n.fromApp);
  // Any reviewer reply since `since` counts as fresh activity on its parent thread too.
  const freshReplyParents = new Set(reviewerItems.filter((n) => n.parentId !== null && n.createdAt >= spec.since).map((n) => n.parentId!));
  const roots = reviewerItems.filter(
    (n) => n.parentId === null && n.status === "open" && (includeOpen || n.createdAt >= spec.since || freshReplyParents.has(n.id)),
  );
  if (roots.length === 0) {
    if (!hasReview) return { state: "none", line: spec.script !== undefined ? "that script has no review link yet (edit script share makes one)" : "it has no review link here (edit export --review makes one)" };
    return {
      state: "pending",
      line: idleMs > 0 ? `waiting for feedback (will wait ${quietWords(idleMs)} of quiet after the last comment)` : "no new notes yet (Edit looks every 2 minutes)",
    };
  }
  const rootIds = new Set(roots.map((n) => n.id));
  // Latest reviewer activity across the matched open threads (root notes + any reviewer replies on them).
  const active = reviewerItems.filter((n) => rootIds.has(n.id) || (n.parentId !== null && rootIds.has(n.parentId)) || n.createdAt >= spec.since);
  const lastAt = active.reduce((max, n) => Math.max(max, n.createdAt, n.updatedAt), 0);
  const who = [...new Set(roots.map((n) => n.author).filter((a) => a !== ""))].join(", ") || "reviewer";
  const quietMs = Math.max(0, now - lastAt);
  if (idleMs > 0 && quietMs < idleMs) {
    const leftMs = idleMs - quietMs;
    return {
      state: "pending",
      line: `${roots.length} note${roots.length === 1 ? "" : "s"} from ${who} (last ${quietWords(quietMs)} ago); waiting ${quietWords(leftMs)} more of quiet`,
      data: { notes: roots.map((n) => n.id), count: roots.length, lastAt, quietMs, remainingMs: leftMs, url },
    };
  }
  const firstText = roots[0]!.text.replace(/\s+/gu, " ").slice(0, 200);
  return {
    state: "done",
    line: `${roots.length} ${includeOpen ? "open" : "new"} note${roots.length === 1 ? "" : "s"} from ${who}${idleMs > 0 ? ` (quiet ${quietWords(quietMs)})` : ""}: “${firstText}”${roots.length > 1 ? " …" : ""}`,
    data: { notes: roots.map((n) => n.id), count: roots.length, authors: [...new Set(roots.map((n) => n.author))], lastAt, quietMs, url },
  };
}

/** What an export or share of `project` still waits on of its graphics (effects.ts `graphicsWait`), or null when nothing. */
function pendingGraphics(app: App, project: string): effects.GraphicsWait | null {
  try {
    const wait = effects.graphicsWait(app, project);
    return wait !== null && wait.graphics.some((one) => one.state !== "done") ? wait : null;
  } catch {
    // Effects not here (tests' apps without them): said as before.
    return null;
  }
}

/** Effect names in a wait's line: a few in full, then a count instead of a line of dozens (#177). */
export function effectNames(names: readonly string[]): string {
  if (names.length <= 5) return names.join(", ");
  return `${names.slice(0, 3).join(", ")} and ${names.length - 3} more (${names.length} effects)`;
}

/** One project's effect renders as a wait reads them (`render`): all of them, or one by name. */
function renderProject(app: App, project: string, effect: string | undefined, start = true): Outcome {
  const all = effects.renderStates(app, project);
  const mine = effect === undefined ? all : all.filter((one) => one.name === effect);
  if (effect !== undefined && mine.length === 0) return { state: "none", line: `the ${effect} effect isn't on the timeline` };
  if (mine.length === 0) return { state: "done", line: "no effects on the timeline to render" };
  const failed = mine.find((one) => one.state !== null && (one.state.startsWith("its render failed") || one.state.startsWith("not made yet")));
  if (failed !== undefined) return { state: "failed", line: `${failed.name}: ${failed.state}`, data: { effect: failed.name } };
  if (mine.every((one) => one.fresh)) {
    // A forced redraw leaves the render already in the edit current while its replacement draws (#147): an explicit
    // wait on the render follows that replacement. An export doesn't have to (effects.ts `waitForRenders`): what it
    // would use is current already.
    const active = mine.filter((one) => one.state !== null && !one.state.startsWith("its render failed") && !one.state.startsWith("not made yet"));
    if (active.length > 0) {
      return { state: "pending", line: effects.renderingLine(project, new Set(active.map((one) => one.name))) ?? `${effectNames(active.map((one) => one.name))} rendering again`, data: { count: active.length } };
    }
    const notes = mine.flatMap((one) => (one.note === undefined ? [] : [`${one.name}: ${one.note}`]));
    return {
      state: "done",
      line: `${effectNames(mine.map((one) => one.name))} rendered: what plays and exports is current${notes.length === 0 ? "" : ` (${notes.join("; ")})`}`,
      data: { effects: mine.map((one) => one.name), ...(notes.length === 0 ? {} : { notes }) },
    };
  }
  const waiting = mine.filter((one) => !one.fresh);
  // Start any waiting renders that aren't currently queued/running so `edit wait render` never sits idle (#53).
  if (start && waiting.some((one) => one.state === null)) effects.ensureRendering(app, project, effect);
  return { state: "pending", line: effects.renderingLine(project, new Set(waiting.map((one) => one.name))) ?? `${effectNames(waiting.map((one) => one.name))} waiting to render`, data: { count: waiting.length } };
}

/** How far back a project's last change makes it worth scanning for stale effects; older projects with no render in flight aren't walked. */
const RENDER_SCAN_RECENT_MS = 3 * 86_400_000;

/** Every project's effect renders as `edit wait renders` reads them: done only when none is stale or under way. */
function rendersEverywhere(app: App, now = Date.now()): Outcome {
  const active = new Set(effects.renderingProjects());
  const rows = app.store
    .visible()
    .filter((one) => active.has(one.id) || now - one.modified_ms < RENDER_SCAN_RECENT_MS)
    .map((one) => ({ id: one.id, name: one.name }));
  for (const id of active) if (!rows.some((one) => one.id === id)) rows.push({ id, name: id });
  const pending: string[] = [];
  const failed: string[] = [];
  let effectsCount = 0;
  for (const row of rows) {
    const outcome = renderProject(app, row.id, undefined, false);
    if (outcome.state === "failed") failed.push(`${row.name}: ${outcome.line}`);
    else if (outcome.state === "pending") {
      effectsCount += typeof outcome.data?.count === "number" ? outcome.data.count : 0;
      pending.push(`${row.name}: ${outcome.line}`);
    }
  }
  if (failed.length > 0) return { state: "failed", line: failed[0]!, data: { failed } };
  if (pending.length === 0) return { state: "done", line: rows.length === 0 ? "no projects here to render" : "every project's effects are rendered" };
  const shown = pending.slice(0, 3).join("; ");
  return { state: "pending", line: `${effectsCount} effect${effectsCount === 1 ? "" : "s"} rendering or queued in ${pending.length} project${pending.length === 1 ? "" : "s"}: ${shown}${pending.length > 3 ? `; and ${pending.length - 3} more` : ""}`, data: { projects: pending.length, effects: effectsCount } };
}

/** Where what's waited on stands now. */
export async function check(app: App, spec: Spec): Promise<Outcome> {
  const home = app.store.home;
  const project = spec.project ?? "";
  switch (spec.what) {
    case "render":
      return renderProject(app, project, spec.effect);
    case "renders": {
      if (spec.project === undefined) return rendersEverywhere(app);
      const outcome = renderProject(app, project, undefined);
      if (outcome.state === "done" && outcome.line === "no effects on the timeline to render") return { state: "none", line: "it has no effects on the timeline to render" };
      return outcome;
    }
    case "export": {
      const task = latestTask(app, "export", project, spec.since);
      if (task !== null) return taskOutcome(task);
      // A failure from before the wait began (by more than RECENT_MS) isn't this export's, as for a share below.
      const job = jobs.get(home, jobs.keyOf("export", project));
      const stop = stalled(job, "the export");
      if (stop !== null && !(job?.state === "failed" && job.updated_ms < spec.since - RECENT_MS)) return stop;
      const row = app.exports.activity?.().find((one) => one.id === project);
      // One held for its graphics' renders before it starts (export_steps.ts) is the newest, and isn't on the export line yet.
      const held = exportSteps.exportNow(app, project);
      if (held?.state === "queued" && row?.state !== "queued" && row?.state !== "running") {
        // Its graphics, each with where it is and why, and a time left only from their own measured pace (#73).
        const graphics = pendingGraphics(app, project);
        return { state: "pending", line: graphics !== null ? `queued: ${effects.graphicsWaitLine(graphics)}` : `queued${held.waiting ? `: ${held.waiting}` : ""}`, data: { progress: 0, ...(graphics === null ? {} : { graphics: graphics.graphics, eta_s: graphics.eta_s }) } };
      }
      if (row !== undefined && (row.state === "queued" || row.state === "running")) {
        const left = row.eta_s === undefined ? null : row.eta_s * 1000;
        return { state: "pending", line: row.state === "queued" ? `queued${row.waiting ? `: ${row.waiting}` : ""}${left ? ` · ${progress.about(left)} left` : ""}` : `exporting ${Math.round(row.progress * 100)}%${row.phase ? ` · ${row.phase}` : ""}${left ? ` · ${progress.about(left)} left` : ""}`, data: { progress: row.progress, ...(row.eta_s === undefined ? {} : { eta_s: row.eta_s }) } };
      }
      if (row !== undefined && row.updated_ms >= spec.since - RECENT_MS) {
        if (row.state === "done") return { state: "done", line: row.path, data: { path: row.path } };
        return { state: "failed", line: row.state === "cancelled" ? "the export was cancelled" : `the export failed: ${row.error ?? "?"}` };
      }
      return farmUnheard() ? { state: "pending", line: "looking at the farm's tasks" } : { state: "none", line: "no export of it is running or just ended (edit export starts one)" };
    }
    case "review": {
      const task = latestTask(app, "review", project, spec.since);
      if (task !== null) return taskOutcome(task);
      const job = jobs.get(home, reviews.shareKey(project));
      const stop = stalled(job, "the share");
      if (stop !== null && !(job?.state === "failed" && job.updated_ms < spec.since - RECENT_MS)) return stop;
      if (job !== undefined && jobs.live(job)) {
        const line = reviews.shareNow(home, project).line ?? `sharing: ${job.step ?? job.state}`;
        // Before its export: the graphics it waits on, each with where it is and why (#73: "0%" for over an hour said none of it).
        const graphics = !reviews.beforeExport(home, project) || app.exports.runningFor?.(project) != null ? null : pendingGraphics(app, project);
        return graphics === null ? { state: "pending", line } : { state: "pending", line: `${line} · ${effects.graphicsWaitLine(graphics)}`, data: { graphics: graphics.graphics, eta_s: graphics.eta_s } };
      }
      if (job?.state === "done" && job.updated_ms >= spec.since - RECENT_MS) {
        const shared = reviews.read(home).shared[project];
        // Which it did, said (#81): a new version, or the latest gone over in place (no notes on it), its number kept.
        const published = (job.args as { published?: { version?: number; replaced?: true; unchanged?: true } }).published;
        const version = published?.version ?? shared?.versions.at(-1)?.n;
        const said = reviews.shareSaid(published?.replaced === true ? { replace: true } : published?.unchanged === true ? { unchanged: true } : undefined);
        return { state: "done", line: `${shared?.url ?? "on the link"}${version === undefined ? "" : ` v${version} ${said}`}`, data: { url: shared?.url ?? null, version: version ?? null, said, ...(published?.replaced === true ? { replaced: true } : {}) } };
      }
      return farmUnheard() ? { state: "pending", line: "looking at the farm's tasks" } : { state: "none", line: "no share of it is running or just ended (edit export --review starts one)" };
    }
    case "full": {
      const task = latestTask(app, "review", project, spec.since);
      if (task !== null && !ENDED.has(task.state)) return { state: "pending", line: `the review isn't up yet: ${taskOutcome(task).line}` };
      if (task?.state === "failed" || task?.state === "cancelled") return taskOutcome(task);
      const share = jobs.get(home, reviews.shareKey(project));
      if (share !== undefined && jobs.live(share) && share.state !== "waiting") return { state: "pending", line: `the review isn't up yet: ${reviews.shareNow(home, project).line ?? share.step ?? "sharing"}` };
      // Every language's file, each its own row (reviews.ts `fullBehind`): one still going is what's waited on.
      const fulls = jobs.list(home, "full").filter((one) => one.project === project).sort((a, b) => b.started_ms - a.started_ms);
      const full = fulls.find((one) => jobs.live(one)) ?? fulls[0];
      const stop = stalled(full, "the full-quality upload") ?? stalled(share?.state === "waiting" ? share : undefined, "the share");
      if (stop !== null) return stop;
      if (full !== undefined && jobs.live(full)) {
        const moving = progress.pending(project, ["upload"])[0];
        const left = progress.remainingMs(project, ["upload"]);
        return {
          state: "pending",
          line: moving !== undefined && moving.total > 0 ? `the full-quality file going up: ${sizeOf(moving.done)} of ${sizeOf(moving.total)} (${Math.round((moving.done / moving.total) * 100)}%)${left ? ` · ${progress.about(left)} left` : ""}` : "the full-quality file going up",
          ...(moving !== undefined && moving.total > 0 ? { data: { progress: moving.done / moving.total } } : {}),
        };
      }
      // A review task just sent may not be heard yet: the version up now would read as the one waited on.
      if (farmUnheard()) return { state: "pending", line: "looking at the farm's tasks" };
      // The review page's own word, wherever the share ran: its newest version's file named, or why it isn't.
      const { versions, url } = await cloudVersions(project);
      const newest = (versions ?? []).filter((one) => one.deleted !== true).sort((a, b) => b.n - a.n)[0];
      if (newest === undefined) return { state: "none", line: "it has no review link yet (edit export --review makes one)" };
      const meta = newest.meta ?? {};
      if (typeof meta.fullKey === "string") return { state: "done", line: `the full-quality file is up for Download (v${newest.n})${url ? `: ${url}` : ""}`, data: { url, version: newest.n } };
      const upload = (meta.fullUpload ?? null) as { sent?: number; total?: number; failed?: string } | null;
      if (upload?.failed) return { state: "failed", line: `v${newest.n}'s full-quality file didn't go up: ${upload.failed}`, data: { url, version: newest.n } };
      if (upload !== null && typeof upload.sent === "number" && typeof upload.total === "number" && upload.total > 0) return { state: "pending", line: `the full-quality file going up from another machine: ${sizeOf(upload.sent)} of ${sizeOf(upload.total)}`, data: { progress: upload.sent / upload.total } };
      return { state: "pending", line: `v${newest.n}'s full-quality file isn't up yet` };
    }
    case "task": {
      const task = await oneTask(app, spec.task ?? "");
      if (task === null) return { state: "none", line: `no task ${spec.task ?? ""} (edit tasks lists them)` };
      return taskOutcome(task);
    }
    case "agent": {
      const task = latestTask(app, "agent", project, spec.since);
      if (task !== null && !ENDED.has(task.state)) return taskOutcome(task);
      const turn = turnNow(app, project, spec.since);
      if (turn.state === "pending") return turn;
      if (task !== null) return taskOutcome(task);
      // An `edit do` just sent may not be heard yet: the turn that ended before it would read as the one waited on.
      if (farmUnheard()) return { state: "pending", line: "looking at the farm's tasks" };
      // A new project's first message still to go (its import, or an agent slot): its turn is the one to come.
      const first = firstPrompt.waitingAll(app).find((one) => one.project === project);
      if (first !== undefined) return { state: "pending", line: first.why === null ? "its first message waits for its import" : `its first message waits for an agent slot: ${first.why}` };
      return turn;
    }
    case "notes":
    case "feedback": {
      return checkFeedback(app, spec);
    }
    case "script": {
      const scriptId = spec.script ?? spec.project ?? "";
      const data = writerStore.dataDir(home);
      let loaded: ReturnType<typeof writerStore.read>;
      try {
        loaded = writerStore.read(writerStore.scriptDir(data, scriptId));
      } catch {
        return { state: "none", line: `no Writer script ${scriptId} (edit scripts lists them)` };
      }
      if (writerImports.importing(scriptId)) {
        return { state: "pending", line: `importing ${loaded.title}${loaded.stage ? `: ${loaded.stage}` : ""}` };
      }
      // Its first build is asked the moment the import is ready, before its job file exists: wait for it too.
      if (loaded.firstBuild !== undefined) {
        return { state: "pending", line: `starting ${loaded.title}'s build` };
      }
      // The durable table is the same one `edit jobs` reads: an import or writer job still live there counts even
      // when this run hasn't carried it into memory yet (research and transcription included).
      const importingJob = jobs.get(home, jobs.keyOf("script", scriptId));
      if (importingJob !== undefined && jobs.live(importingJob)) {
        return { state: "pending", line: `importing ${loaded.title}: ${importingJob.step ?? loaded.stage ?? "under way"}` };
      }
      const durableWriter = jobs.get(home, writerJobs.durableKey(scriptId));
      if (durableWriter !== undefined && jobs.live(durableWriter)) {
        return { state: "pending", line: durableWriter.step ?? `working on ${loaded.title}` };
      }
      const share = writerReviews.shareState(scriptId);
      if (share.sharing) {
        // Its stage, as the dialog says it ("waiting for its preview: going up: 120 MB of 480 MB", #88); it read "[object Object]".
        return { state: "pending", line: `sharing ${loaded.title}: ${share.sharing.stage ?? "under way"}` };
      }
      const job = writerJobs.status(data, scriptId);
      if (job?.running === true) {
        return { state: "pending", line: job.stage || `working on ${loaded.title}` };
      }
      if (share.shareFailed && share.shareFailed.at >= spec.since - RECENT_MS) {
        return { state: "failed", line: `share failed: ${share.shareFailed.error}` };
      }
      if (job !== null && !job.running && (job.finishedAt ?? 0) >= spec.since - RECENT_MS) {
        if (job.error) return { state: "failed", line: job.error };
        const proposals = (loaded.proposals ?? []).length;
        const report = (job.report ?? "").replace(/\s+/gu, " ").trim();
        return {
          state: "done",
          line: report || `${loaded.title} done${proposals > 0 ? ` (${proposals} proposal${proposals === 1 ? "" : "s"} pending)` : ""}`,
          data: { report: job.report ?? null, proposals, revision: loaded.revision, url: loaded.review?.url ?? null, version: loaded.review?.version ?? null },
        };
      }
      if (loaded.review !== undefined && loaded.review !== null && (loaded.review.sharedAt ?? 0) >= spec.since - RECENT_MS) {
        return {
          state: "done",
          line: `${loaded.review.url} v${loaded.review.version}`,
          data: { url: loaded.review.url, version: loaded.review.version, revision: loaded.revision },
        };
      }
      return { state: "none", line: `no build, revision, or share of ${loaded.title} is running or just ended` };
    }
    case "import": {
      // A script's import (`edit new --wait`, #39): in, or asking the person something (that ends it: it waits on them).
      const live = app.store.get(project);
      if (live === null) return { state: "none", line: "it isn't on this machine" };
      const state = await projectState.stateOf(app, project, null);
      const asked = state?.questions[0];
      if (asked !== undefined) return { state: "failed", line: `it asks: ${asked.asks} (edit answer ${state!.short} ${asked.id} <${asked.answers}>)`, data: { questions: state!.questions } };
      const job = state?.import ?? null;
      if (job === null) return (live.project.script?.blocks.length ?? 0) > 0 ? { state: "done", line: "imported" } : { state: "none", line: "it has no import (edit new makes one)" };
      if (job.state === "done") return { state: "done", line: `imported: ${job.total} file${job.total === 1 ? "" : "s"} in and laid out` };
      if (job.state === "failed") return { state: "failed", line: job.line };
      return { state: "pending", line: job.line, ...(job.total > 0 ? { data: { progress: job.done / job.total } } : {}) };
    }
    case "clean": {
      // A project's removal of burned-in text, logos and watermarks (clean.ts, its `clean:` row), here or on the farm (#98).
      const job = jobs.get(home, jobs.keyOf("clean", project));
      const off = job === undefined ? jobs.crossedOffLately(jobs.keyOf("clean", project)) : undefined;
      if (off !== undefined && off.at >= spec.since - RECENT_MS) return off.cancelled ? { state: "failed", line: "the removal was cancelled" } : { state: "done", line: "the removal is done" };
      if (job === undefined || (!jobs.live(job) && job.updated_ms < spec.since - RECENT_MS)) return { state: "none", line: "no removal of it is running or just ended (edit clean remove starts one)" };
      if (job.state === "done") return { state: "done", line: `the removal is done${job.step ? `: ${job.step}` : ""}`, data: { job: job.key } };
      if (job.state === "given_up") return { state: "failed", line: `the removal was given up: ${job.given_up ?? "?"}`, data: { job: job.key } };
      const stop = stalled(job, "the removal");
      if (stop !== null) return stop;
      return { state: "pending", line: jobLine(job, "removing"), data: { job: job.key, ...jobProgress(job) } };
    }
    case "job": {
      // Any row edit jobs lists, by its key: those with a wait of their own (an export, a share, a removal) are sent
      // there by the command (cli_wait.ts), the rest are waited on here.
      const key = spec.job ?? "";
      const job = jobs.get(home, key);
      if (job !== undefined) {
        if (job.state === "done") return { state: "done", line: `${key} done${job.step ? `: ${job.step}` : ""}`, data: { job: key } };
        if (job.state === "given_up") return { state: "failed", line: `${key} was given up: ${job.given_up ?? "?"}`, data: { job: key } };
        const stop = stalled(job, key);
        if (stop !== null) return stop;
        return { state: "pending", line: jobLine(job, key), data: { job: key, ...jobProgress(job) } };
      }
      const shown = jobs.shownNow().find((one) => one.key === key);
      if (shown !== undefined) return { state: "pending", line: `${key}: ${shown.why ?? shown.step ?? shown.state}${shown.eta_s === undefined ? "" : ` · ${progress.about(shown.eta_s * 1000)} left`}`, data: { job: key } };
      const off = jobs.crossedOffLately(key);
      if (off !== undefined) return off.cancelled ? { state: "failed", line: `${key} was cancelled` } : { state: "done", line: `${key} ended: crossed off the list as it finished`, data: { job: key } };
      return { state: "none", line: `no job ${key} (edit jobs lists them)` };
    }
    case "idle": {
      let running: string[] = [];
      try {
        running = [...busy.runningNow(app), ...effects.drawing()];
      } catch (error) {
        running = [`(couldn't tell: ${diag.messageOf(error)})`];
      }
      return running.length === 0 ? { state: "done", line: "nothing running on this machine" } : { state: "pending", line: `running: ${running.join("; ")}` };
    }
  }
}

/** A wait's spec from a request's query or body, refused when it doesn't name what it needs. */
export function specOf(given: Record<string, unknown>): Spec {
  const what = given.what;
  if (typeof what !== "string" || !(WHATS as readonly string[]).includes(what)) throw bad(`wait for one of: ${WHATS.join(", ")}`);
  const text = (name: string) => (typeof given[name] === "string" && given[name] !== "" ? (given[name] as string) : undefined);
  const project = text("project");
  const script = text("script");
  const task = text("task");
  const job = text("job");
  if (what === "task" && task === undefined) throw bad("Name the task.");
  if (what === "job" && job === undefined) throw bad("Name the job (its key, as edit jobs lists it).");
  if (what === "script" && script === undefined && project === undefined) throw bad("Name the script.");
  if (what === "notes" || what === "feedback") {
    if (project === undefined && script === undefined) throw bad("Name the project or Writer script.");
  } else if (what !== "task" && what !== "job" && what !== "idle" && what !== "script" && what !== "renders" && project === undefined) {
    throw bad("Name the project.");
  }
  const since = Number(given.since);
  const idleRaw = given.idle_ms ?? given.idleMs;
  const idleNum = idleRaw === undefined || idleRaw === "" ? undefined : Number(idleRaw);
  const open = given.open === true || given.open === "1" || given.open === "true";
  return {
    what: what as What,
    ...(project === undefined ? {} : { project }),
    ...(script === undefined ? {} : { script }),
    ...(task === undefined ? {} : { task }),
    ...(job === undefined ? {} : { job }),
    ...(text("effect") === undefined ? {} : { effect: text("effect")! }),
    ...(idleNum !== undefined && Number.isFinite(idleNum) && idleNum >= 0 ? { idleMs: idleNum } : {}),
    ...(open ? { open: true } : {}),
    since: Number.isFinite(since) && since > 0 ? since : Date.now(),
  };
}

/** How long a wait goes on not being able to tell (the relay down, the farm not answering) before it ends as failed. */
const UNTELLABLE_MS = 3 * 60_000;

/**
 * `check`, with what keeps it from telling ended as a failure: at once when it needs a sign-in (nothing comes of
 * waiting until someone signs in), after `UNTELLABLE_MS` of anything else. `since` holds when it first couldn't.
 */
export async function checked(app: App, spec: Spec, since: { at: number | null }): Promise<Outcome> {
  try {
    const outcome = await check(app, spec);
    since.at = null;
    return outcome;
  } catch (error) {
    const said = diag.messageOf(error);
    since.at ??= Date.now();
    if (/sign in/iu.test(said)) return { state: "failed", line: `can't tell without a sign-in: ${said}` };
    if (Date.now() - since.at > UNTELLABLE_MS) return { state: "failed", line: `couldn't tell for ${Math.round((Date.now() - since.at) / 60_000)} min: ${said}` };
    return { state: "pending", line: `can't tell: ${said}` };
  }
}

/** Whether an event should wake a wait on `spec`. */
function wakes(event: events.EditEvent, spec: Spec): boolean {
  if (spec.what === "idle") return true;
  if (spec.what === "renders" && spec.project === undefined) return event.kind === "render" || event.kind === "task" || event.kind === "machine";
  if (spec.what === "task") return event.kind === "task" && (event.data?.task === spec.task || event.data?.short === spec.task);
  if (spec.what === "job") return event.project?.id === (spec.job ?? "").split(":")[1];
  return event.project?.id === spec.project;
}

// ---------------------------------------------------------------- streams

/** An NDJSON stream: `start` sends lines and returns its cleanup; a line every `beatMs` when nothing else went. */
function stream(start: (send: (value: unknown) => void, close: () => void) => () => void): Response {
  let cleanup: (() => void) | null = null;
  let beat: ReturnType<typeof setInterval> | null = null;
  let closed = false;
  const body = new ReadableStream<Uint8Array>({
    start(controller) {
      const encoder = new TextEncoder();
      let sentAt = Date.now();
      const close = () => {
        if (closed) return;
        closed = true;
        if (beat !== null) clearInterval(beat);
        cleanup?.();
        try {
          controller.close();
        } catch {
          // Closed by the client already.
        }
      };
      const send = (value: unknown) => {
        if (closed) return;
        try {
          controller.enqueue(encoder.encode(`${JSON.stringify(value)}\n`));
          sentAt = Date.now();
        } catch {
          close();
        }
      };
      beat = setInterval(() => {
        if (Date.now() - sentAt >= timing.beatMs) send({ beat: Date.now() });
      }, Math.min(timing.beatMs, 5_000));
      beat.unref?.();
      send({ hello: { pid: process.pid, build: BUILD } });
      cleanup = start(send, close);
      if (closed) cleanup();
    },
    cancel() {
      closed = true;
      if (beat !== null) clearInterval(beat);
      cleanup?.();
    },
  });
  return new Response(body, { headers: { "content-type": "application/x-ndjson; charset=utf-8", "cache-control": "no-store" } });
}

function events_(context: RouteContext<App>): Response {
  const project = context.query.get("project") || null;
  const since = Number(context.query.get("since") ?? "") || Date.now() - 10 * 60_000;
  const live = context.query.get("follow") === "1";
  const app = context.app;
  return stream((send, close) => {
    for (const event of events.recent(since, project)) send({ event });
    if (!live) {
      close();
      return () => {};
    }
    // The farm's tasks said while someone listens.
    farmTasks(app);
    const following = setInterval(() => farmTasks(app), 30_000);
    following.unref?.();
    const stop = events.subscribe((event) => {
      if (events.matches(event, project)) send({ event });
    });
    return () => {
      clearInterval(following);
      stop();
    };
  });
}

function wait(context: RouteContext<App>): Response {
  const spec = specOf(Object.fromEntries(context.query));
  const app = context.app;
  return stream((send, close) => {
    let said = "";
    let looking = false;
    let again = false;
    let ended = false;
    const untold = { at: null as number | null };
    const look = () => {
      if (ended) return;
      if (looking) return void (again = true);
      looking = true;
      void checked(app, spec, untold)
        .then((outcome) => {
          if (outcome.state === "pending") {
            if (outcome.line !== said) send({ status: outcome });
            said = outcome.line;
            return;
          }
          ended = true;
          send({ end: outcome });
          close();
        })
        .finally(() => {
          looking = false;
          if (again) {
            again = false;
            look();
          }
        });
    };
    const stop = events.subscribe((event) => {
      const mine = wakes(event, spec);
      // What goes wrong around it (its project's, or the machine's own: memory, the sign-in, the server stopping) is
      // heard at once, not only what it's waiting on.
      if ((mine || event.project === null) && (event.severity !== "info" || event.kind === "server")) send({ event });
      if (mine) look();
    });
    const timer = setInterval(look, timing.lookMs);
    timer.unref?.();
    look();
    return () => {
      ended = true;
      clearInterval(timer);
      stop();
    };
  });
}

// ---------------------------------------------------------------- watches

export interface Watch {
  id: string;
  spec: Spec;
  notify: boolean;
  /** When it gives up (ms), if it was given a timeout. */
  until?: number;
  made: number;
  /** Where it stood when last looked at. */
  line?: string;
}

function watchesFile(home: string): string {
  return join(home, "watches.json");
}

export function readWatches(home: string): Watch[] {
  const value = readState(watchesFile(home), (message) => diag.warn("events", message));
  return Array.isArray(value) ? (value as Watch[]).filter((one) => typeof one?.id === "string" && typeof one.spec?.what === "string") : [];
}

function writeWatches(home: string, watches: Watch[]): void {
  try {
    fs.mkdirSync(home, { recursive: true });
    writeAtomic(watchesFile(home), JSON.stringify(watches, null, 1));
  } catch (error) {
    diag.warn("events", `couldn't keep the watches: ${diag.messageOf(error)}`);
  }
}

/** What a watch is of, in words: "review of Boyfriends". */
function watchTitle(app: App, spec: Spec): string {
  const name =
    spec.project !== undefined
      ? (app.store.get(spec.project)?.project.name ?? spec.project)
      : spec.script !== undefined
        ? (() => {
            try {
              return writerStore.read(writerStore.scriptDir(writerStore.dataDir(app.store.home), spec.script)).title;
            } catch {
              return spec.script;
            }
          })()
        : null;
  return spec.what === "task" ? `task ${spec.task ?? ""}` : spec.what === "job" ? `job ${spec.job ?? ""}` : spec.what === "idle" ? "this machine going idle" : spec.what === "renders" && spec.project === undefined ? "every project's renders" : `${spec.what}${spec.effect ? ` (${spec.effect})` : ""} of ${name ?? "?"}`;
}

const looking = new Set<string>();
/** Each watch's first moment it couldn't tell (`checked`). */
const untellable = new Map<string, { at: number | null }>();

/** Looks at every watch held here; one that ended is told (the desktop, the stream) and let go. */
export async function lookAtWatches(app: App, only?: (watch: Watch) => boolean): Promise<void> {
  const home = app.store.home;
  for (const watch of readWatches(home)) {
    if ((only !== undefined && !only(watch)) || looking.has(watch.id)) continue;
    looking.add(watch.id);
    try {
      let untold = untellable.get(watch.id);
      if (untold === undefined) untellable.set(watch.id, (untold = { at: null }));
      let outcome = await checked(app, watch.spec, untold);
      if (outcome.state === "pending" && watch.until !== undefined && Date.now() > watch.until) outcome = { state: "failed", line: `timed out; still ${outcome.line}` };
      const title = watchTitle(app, watch.spec);
      if (outcome.state === "pending") {
        if (outcome.line !== watch.line) {
          const kept = readWatches(home);
          const one = kept.find((other) => other.id === watch.id);
          if (one !== undefined) {
            one.line = outcome.line;
            writeWatches(home, kept);
          }
        }
        continue;
      }
      writeWatches(home, readWatches(home).filter((other) => other.id !== watch.id));
      untellable.delete(watch.id);
      const ok = outcome.state === "done";
      events.publish("watch", `${title}: ${ok ? "" : outcome.state === "none" ? "nothing to wait for: " : "failed: "}${outcome.line}`, { project: watch.spec.project ?? null, severity: ok ? "info" : "error", data: { watch: watch.id, state: outcome.state } });
      if (watch.notify) events.notify(ok ? `Edit: ${title} done` : `Edit: ${title} failed`, outcome.line);
    } finally {
      looking.delete(watch.id);
    }
  }
}

function addWatch(app: App, spec: Spec, notify: boolean, until?: number): Watch {
  const watch: Watch = { id: crypto.randomUUID().slice(0, 8), spec, notify, made: Date.now(), ...(until === undefined ? {} : { until }) };
  writeWatches(app.store.home, [...readWatches(app.store.home), watch]);
  return watch;
}

// ---------------------------------------------------------------- the store's events

/** Each project's last export state and the agent's running, so a change is said once. */
const lastExport = new Map<string, string>();
const lastHolder = new Map<string, string | null>();
let signedIn: boolean | null = null;

/** A store event's field as words ("" when it isn't any). */
const words = (value: unknown): string => (typeof value === "string" ? value : "");

/** The store's events (what the app's pages hear) said on the stream: exports, turns, locks, the sign-in. */
function fromStore(app: App, event: Record<string, unknown>): void {
  const id = typeof event.id === "string" ? event.id : typeof event.project === "string" ? event.project : null;
  switch (event.type) {
    case "export": {
      if (id === null) return;
      const state = words(event.state);
      const was = lastExport.get(id);
      const waiting = typeof event.waiting === "string" ? event.waiting : "";
      lastExport.set(id, `${state}:${waiting}`);
      if (state === "running") {
        const share = typeof event.progress === "number" ? event.progress : 0;
        if (was?.startsWith("running") !== true) events.publish("export", "exporting", { project: id });
        events.progress("export", `export:${id}`, id, share, `exporting ${Math.round(share * 100)}%${typeof event.phase === "string" ? ` · ${event.phase}` : ""}`);
        return;
      }
      if (was === `${state}:${waiting}`) return;
      if (state === "queued") events.publish("export", waiting ? `export queued: ${waiting}` : "export queued", { project: id, severity: /room|disk|space|full/iu.test(waiting) ? "warn" : "info" });
      else if (state === "done") events.publish("export", `export done: ${words(event.path)}`, { project: id, data: { path: event.path ?? null } });
      else if (state === "failed") events.publish("export", `export failed: ${words(event.error) || "?"}`, { project: id, severity: "error" });
      else if (state === "cancelled") events.publish("export", "export cancelled", { project: id, severity: "warn" });
      return;
    }
    case "agent": {
      if (id === null || id === "" || event.event !== "status") return;
      if (event.running === true) return void events.publish("agent", "the agent's turn started", { project: id });
      const outcome = turnNow(app, id);
      events.publish("agent", outcome.state === "pending" ? "the agent's turn ended" : outcome.line, { project: id, severity: outcome.state === "failed" ? "error" : "info", data: { ended: true } });
      return;
    }
    case "cloud": {
      if (id === null) return;
      const status = (event.status ?? {}) as { holder?: string | null; lock?: string };
      if (status.lock === undefined) return;
      const holder = status.lock === "held" ? "this machine" : (status.holder ?? null);
      if (!lastHolder.has(id)) return void lastHolder.set(id, holder);
      if (lastHolder.get(id) === holder) return;
      lastHolder.set(id, holder);
      events.publish("lock", holder === null ? "the edit lock was let go" : holder === "this machine" ? "editing it here now (lock taken)" : `${holder} is editing it now (read-only here)`, { project: id, severity: holder !== null && holder !== "this machine" ? "warn" : "info" });
      return;
    }
    case "cloud-lost":
    case "cloud-conflict":
      if (id !== null) events.publish("lock", words(event.message) || "the lock changed hands", { project: id, severity: "warn" });
      return;
    case "review-missed":
      if (id !== null) events.publish("notes", words(event.message) || "notes came in late", { project: id, severity: "warn" });
      return;
    case "account": {
      const account = (event.account ?? {}) as { signed_in?: boolean; person?: { email?: string } | null; problem?: string | null };
      const now = account.signed_in === true;
      if (signedIn !== null && signedIn !== now) events.publish("account", now ? `signed in as ${account.person?.email ?? "?"}` : `signed out${account.problem ? `: ${account.problem}` : ""}`, { severity: now ? "info" : "error" });
      signedIn = now;
      return;
    }
  }
}

const attached = new WeakSet<object>();
let watchTimer: ReturnType<typeof setInterval> | null = null;

/** Starts the stream's side of this Edit: names, the store's events, the watches held here, the farm while heard. */
export function attach(app: App): void {
  if (attached.has(app)) return;
  attached.add(app);
  events.naming.name = (id) => app.store.get(id)?.project.name ?? null;
  app.store.subscribe((event) => {
    try {
      fromStore(app, event as unknown as Record<string, unknown>);
    } catch (error) {
      diag.warn("events", diag.messageOf(error));
    }
  });
  // A watch is woken by its project's events (a beat later, so what's said has landed), and looked at every so often.
  let soon: ReturnType<typeof setTimeout> | null = null;
  const woken = new Set<string>();
  events.subscribe((event) => {
    if (event.kind === "watch") return;
    for (const watch of readWatches(app.store.home)) if (wakes(event, watch.spec)) woken.add(watch.id);
    if (woken.size === 0 || soon !== null) return;
    soon = setTimeout(() => {
      soon = null;
      const ids = new Set(woken);
      woken.clear();
      void lookAtWatches(app, (watch) => ids.has(watch.id));
    }, 500);
    soon.unref?.();
  });
  if (watchTimer !== null) clearInterval(watchTimer);
  watchTimer = setInterval(() => {
    const watches = readWatches(app.store.home);
    if (watches.length > 0) {
      if (watches.some((watch) => ["export", "review", "full", "task", "agent"].includes(watch.spec.what))) farmTasks(app);
      void lookAtWatches(app);
    }
    // Nobody listening or waiting for two minutes: the farm's tasks aren't followed.
    if (farm.stop !== null && Date.now() - farm.wanted > 120_000 && events.listening() <= 1) unfollow(null);
  }, timing.watchMs);
  watchTimer.unref?.();
}

/** For tests: forget what was followed and said. */
export function resetForTests(): void {
  unfollow(null);
  farm.failedAt = 0;
  farm.error = null;
  asked.clear();
  versionsSeen.clear();
  lastExport.clear();
  lastHolder.clear();
  signedIn = null;
  if (watchTimer !== null) clearInterval(watchTimer);
  watchTimer = null;
}

/** For tests: the farm's tasks as if Convex had answered. */
export function farmForTests(tasks: Task[] | null): void {
  const before = farm.tasks;
  farm.tasks = tasks;
  // null: followed but not heard from yet (`farmUnheard`).
  if (tasks === null) farm.since = Date.now();
  if (before !== null && tasks !== null) for (const task of tasks) told(task, before.find((one) => one.taskId === task.taskId));
  farm.stop ??= () => {};
  farm.wanted = Date.now();
}

export function routes(router: Router<App>): void {
  router
    .get("/api/events", (context) => events_(context))
    .get("/api/wait", (context) => wait(context))
    .get("/api/watches", ({ app }) => json({ watches: readWatches(app.store.home).map((watch) => ({ ...watch, title: watchTitle(app, watch.spec) })) }))
    .post("/api/watches", async (context) => {
      // Held here and told on this desktop: asked from this machine's command only.
      requireLocalCli(context);
      const given = await readJson<Record<string, unknown>>(context);
      const spec = specOf(given ?? {});
      const until = typeof given.until === "number" && given.until > Date.now() ? given.until : undefined;
      const watch = addWatch(context.app, spec, given.notify === true, until);
      // Looked at once now: one already over is said at once.
      void lookAtWatches(context.app, (one) => one.id === watch.id);
      return json({ ...watch, title: watchTitle(context.app, spec) });
    })
    .delete("/api/watches/{id}", (context) => {
      requireLocalCli(context);
      const home = context.app.store.home;
      const all = readWatches(home);
      const found = all.filter((watch) => watch.id === context.params.id || watch.id.startsWith(context.params.id ?? "-"));
      if (found.length !== 1) throw new ApiError(404, found.length === 0 ? `no watch ${context.params.id} (edit watches lists them)` : `"${context.params.id}" matches ${found.length} watches`);
      writeWatches(home, all.filter((watch) => watch.id !== found[0]!.id));
      return json({ removed: found[0]!.id });
    });
}
