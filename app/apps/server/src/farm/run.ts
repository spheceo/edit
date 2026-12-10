// What the farm's worker (worker.ts) does with each task it claims, through
// Edit's own pipelines, as the app would ask for them (its routes on this
// server, so an export, a share and an agent turn here are the ones people
// see in the app):
//
//   export        the project brought here if it's only in the cloud (never
//                 its lock: an export works from the edit as it is), then,
//                 sent to any free machine (`edit export --anywhere`), split
//                 into chunks when that finishes sooner over the free
//                 machines (plan.ts; all chunks sw-x264, the one profile any
//                 machine makes alike), else exported whole here
//                 (either way under the watermark its next share would carry,
//                 a channel's own, unless the task names one: `markOf`)
//   export-chunk  one chunk rendered into the shared chunk cache (export_farm.ts);
//                 on a boat cluster's head, on one of its workers (boat.ts)
//   review        the review link's flow: export, share, the link
//   clean         the project brought here (no lock), its footage cleaned where it plays and put up
//                 for the machine that asked to import (clean_farm.ts `cleanOnFarm`)
//   frames, clip  the project brought here (no lock), a stretch of the edit drawn as PNGs or exported as an MP4
//                 as `edit frames`/`edit clip` do here, and put up for the machine that asked (made_farm.ts)
//   thumb         a turn of a thumbnail's Claude (the team's thumbnail, no project), its drawing kept in the
//                 cloud (made_farm.ts `thumbOnFarm`)
//   agent         a turn of the project's agent with the instruction, under the
//                 project's edit lock (waited for while someone else edits it)
//   command       an admin's run request, as remote_control.ts carries it out
//
// Every wait here names what ends it.

import type { App } from "../app.ts";
import { takeSlot } from "../agent_slots.ts";
import * as channels from "../channels.ts";
import { FROM_AFAR } from "../dev_projects.ts";
import { API_TOKEN_HEADER } from "../http/host.ts";
import * as exportFarm from "../export_farm.ts";
import * as speeds from "../export_speeds.ts";
import * as effects from "../effects.ts";
import * as exportSteps from "../export_steps.ts";
import * as seams from "../seams.ts";
import { shortId } from "../short_id.ts";
import { turnStatus, workingLine } from "../turn_status.ts";
import { BUILD } from "../version.ts";
import { clusterHere } from "./boat.ts";
import type { Backend } from "./backend.ts";
import { roomForTask } from "./disk.ts";
import * as trace from "../trace.ts";
import { CHUNK_MEMORY, clock, type PoolMachine, shouldSplit } from "./plan.ts";
import { type Claimed, Final, type TaskIo, Yield } from "./worker.ts";

/** How often a running export, share or turn is looked at. */
const POLL_MS = 2_000;
/** An export asked for that shows no sign of starting in this long has failed to start. */
const START_MS = 120_000;
/** How long an agent task waits for someone else to stop editing its project before it gives it back to the queue. */
const LOCK_WAIT_MS = 30 * 60_000;
/** How often the project's lock is asked for again while waiting. */
const LOCK_POLL_MS = 30_000;
/** How often an agent task waiting for a slot looks again. */
const SLOT_POLL_MS = 10_000;
/** A turn that hasn't ended in this long is stopped. */
const TURN_MAX_MS = 3 * 3600_000;
/** An export's whole time per second of video before anything's measured here (an M4's). */
const DEFAULT_EXPORT_SPV = 0.15;
/** Frames a second, to turn export_speeds' seconds a frame into seconds a second of video. */
const TYPICAL_FPS = 30;

/** Waits `ms`, or until `signal` stops it (then throws its reason). */
export function sleep(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    if (signal.aborted) return reject(signal.reason);
    const timer = setTimeout(() => {
      signal.removeEventListener("abort", stop);
      resolve();
    }, ms);
    const stop = () => {
      clearTimeout(timer);
      reject(signal.reason);
    };
    signal.addEventListener("abort", stop, { once: true });
  });
}

/** Whether a route call never got an answer worth trusting (a timeout or a dropped local connection), so a poll may look again. */
function passingCall(error: unknown): boolean {
  const said = error instanceof Error ? `${error.name}: ${error.message}` : String(error);
  return /operation timed out|timeout|timed out|fetch failed|connection|socket|terminated|ECONNRESET|ECONNREFUSED|UND_ERR/iu.test(said);
}

/** One of this server's own routes, as the app calls it; a refusal throws its message. */
export async function local<T>(app: App, method: string, path: string, body?: unknown): Promise<T> {
  const answer = await fetch(`http://127.0.0.1:${app.port}${path}`, {
    method,
    // The task's span rides along: what the route starts (an export, a turn) is under it in the timings (trace.ts).
    headers: { [FROM_AFAR]: "1", ...(app.apiToken ? { [API_TOKEN_HEADER]: app.apiToken } : {}), ...trace.headers(), ...(body === undefined ? {} : { "content-type": "application/json" }) },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    signal: AbortSignal.timeout(120_000),
  });
  const text = await answer.text();
  let value: unknown = null;
  try {
    value = text === "" ? null : JSON.parse(text);
  } catch {
    value = text;
  }
  if (!answer.ok) {
    const said = typeof value === "object" && value !== null && typeof (value as { error?: unknown }).error === "string" ? (value as { error: string }).error : text.slice(0, 300);
    throw new Error(said || `HTTP ${answer.status} from ${path}`);
  }
  return value as T;
}

/** The project here, brought from the cloud first when it's only there (no lock taken). */
export async function bringHere(app: App, id: string): Promise<void> {
  if (app.store.get(id) !== null) return;
  try {
    await seams.cloudProjects.fetch(app, id);
  } catch (error) {
    if (/no such project/i.test(String(error))) throw new Final(`The project ${id} is gone.`);
    throw error;
  }
  if (app.store.get(id) === null) throw new Error(`The project ${id} isn't on ${app.machine} or in the cloud.`);
}

const parse = (args: string): Record<string, unknown> => {
  try {
    const value = JSON.parse(args) as unknown;
    return typeof value === "object" && value !== null ? (value as Record<string, unknown>) : {};
  } catch {
    return {};
  }
};

export interface RunDeps {
  backend: Backend;
  machineId: string;
}

/**
 * A task as a job in the timings (trace.ts): `task-<short id>-a<attempt>`, its project, what it waited on (the edit lock, an agent
 * slot) and what it started (the export, share or turn) nested under it, on the farm and here alike.
 */
export async function timed<T>(task: Claimed, where: string, work: () => Promise<T>): Promise<T> {
  // Each attempt a job of its own (`task-<short id>-a<n>`), here or on the farm: its short id is the key, so `edit timeline
  // <short id>` shows the latest attempt and lists the others.
  const attempt = (task.attempts ?? 0) + 1;
  const span = trace.job("task", `${task.kind} task`, {
    id: `task-${task.shortId}-a${attempt}`,
    key: task.shortId,
    ...(task.projectId === undefined || task.projectId === null ? {} : { subject: task.projectId }),
    ...(task.projectName === undefined ? {} : { title: task.projectName }),
    attrs: { task: task.taskId, short: task.shortId, where, attempt },
    parent: null,
  });
  try {
    const result = await trace.within(span, work);
    span.end();
    return result;
  } catch (error) {
    span.fail(error);
    throw error;
  }
}

export async function execute(app: App, deps: RunDeps, task: Claimed, io: TaskIo): Promise<unknown> {
  return timed(task, "the farm", () => executeOne(app, deps, task, io));
}

async function executeOne(app: App, deps: RunDeps, task: Claimed, io: TaskIo): Promise<unknown> {
  switch (task.kind) {
    case "export":
      return exportTask(app, deps, task, io);
    case "export-chunk":
      return chunkTask(app, task, io);
    case "review":
      return reviewTask(app, task, io);
    case "clean":
      await bringHere(app, task.projectId!);
      return (await import("../clean_farm.ts")).cleanOnFarm(app, task, io);
    case "frames":
      return (await import("../made_farm.ts")).framesOnFarm(app, task, io);
    case "clip":
      return (await import("../made_farm.ts")).clipOnFarm(app, task, io);
    case "thumb":
      return (await import("../made_farm.ts")).thumbOnFarm(app, task, io);
    case "agent":
      return agentTask(app, task, io);
    case "command": {
      const { run } = await import("../remote_control.ts");
      const payload = parse(task.args).payload;
      return { said: await run(app, typeof payload === "string" ? payload : "", task.ownerName ?? "An admin") };
    }
  }
}

/**
 * A task run on this machine, as `edit do` and `edit export` are unless sent to the farm (here.ts): an export made
 * whole here (the export's own queue and room checks), the Share button's flow, or a turn of the project's agent with
 * the instruction as the person typed it, as the app's chat sends it.
 */
export async function executeHere(app: App, task: Claimed, io: TaskIo): Promise<unknown> {
  return timed(task, "here", () => executeHereOne(app, task, io));
}

async function executeHereOne(app: App, task: Claimed, io: TaskIo): Promise<unknown> {
  switch (task.kind) {
    case "export": {
      const id = task.projectId!;
      const args = parse(task.args);
      await bringHere(app, id);
      const options = typeof args.options === "object" && args.options !== null ? (args.options as Record<string, unknown>) : {};
      await needRoom(app, id, false, options);
      return wholeExport(app, id, io, { ...args, watermark: (await markOf(app, id, args)) ?? "" });
    }
    case "review":
      return reviewTask(app, task, io);
    case "agent":
      return agentTask(app, task, io, false);
    default:
      throw new Final(`A ${task.kind} task runs only on the farm.`);
  }
}

// ---------------------------------------------------------------- exports

/** Seconds an export of `videoSeconds` takes whole here, as this machine's exports have gone. */
function wholeHere(app: App, videoSeconds: number): number {
  const spf = speeds.read(app.store.home).export_spf;
  return videoSeconds * (spf === undefined ? DEFAULT_EXPORT_SPV : spf * TYPICAL_FPS);
}

async function exportTask(app: App, deps: RunDeps, task: Claimed, io: TaskIo): Promise<unknown> {
  const id = task.projectId!;
  const args = parse(task.args);
  await bringHere(app, id);
  const options = typeof args.options === "object" && args.options !== null ? (args.options as Record<string, unknown>) : {};
  await needRoom(app, id, false, options);
  const mark = await markOf(app, id, args);
  // Split over the free machines only when it was sent to any of them (`edit export --anywhere`); one sent to a named machine runs whole there.
  const split = args.anywhere === true ? await splitPlan(app, deps, task, io) : null;
  if (split !== null) {
    const settings = { ...app.native.exportDefaults(), ...options, ...(mark === undefined ? {} : { extra: { watermark: mark } }) };
    let planned: Awaited<ReturnType<typeof exportFarm.planChunks>> | null = null;
    try {
      planned = await exportFarm.planChunks(app, id, settings, "sw-x264");
    } catch (error) {
      io.log(`exporting whole: the chunks couldn't be planned (${String((error as Error).message ?? error)})`);
    }
    if (planned !== null) return splitExport(app, deps, task, io, planned);
  }
  return wholeExport(app, id, io, { ...args, watermark: mark ?? "" });
}

/** Room on the disk for the export (and a review copy) before it starts (disk.ts); short, it goes back to the queue, saying why. */
export async function needRoom(app: App, id: string, review: boolean, options: Record<string, unknown> = {}): Promise<void> {
  const why = await roomForTask(app, app.store.get(id)!.project, review, options);
  if (why !== null) throw new Yield(`Waiting for ${why}`);
}

/**
 * The watermark an export task carries, as the export route resolves it (channels.watermarkOf): the one the task names
 * ("" none), else the one its next share would carry (reviews.ts `nextWatermarkOf`: a channel's project its own).
 */
async function markOf(app: App, id: string, args: Record<string, unknown>): Promise<string | undefined> {
  const project = app.store.get(id)!.project;
  const named = typeof args.watermark === "string" ? args.watermark : undefined;
  const picked = named !== undefined ? named || undefined : await (await import("../reviews.ts")).nextWatermarkOf(app.store.home, project);
  return channels.watermarkOf(project, picked);
}

/** Whether to split (a decision, logged) — null to export whole. */
async function splitPlan(app: App, deps: RunDeps, task: Claimed, io: TaskIo): Promise<true | null> {
  const video = task.estimates.seconds;
  if (video <= 0) return null;
  let pool: PoolMachine[];
  try {
    pool = await deps.backend.query<PoolMachine[]>("pool", { machineId: deps.machineId, projectId: task.projectId, footageBytes: task.estimates.footageBytes, build: BUILD, encoder: "sw-x264" });
  } catch (error) {
    io.log(`exporting whole: the farm's machines couldn't be read (${(error as Error).message})`);
    return null;
  }
  const decision = shouldSplit(pool, video, wholeHere(app, video));
  io.log(
    decision.split
      ? `splitting: about ${clock(decision.splitSeconds)} over ${decision.machines} machines, against ${clock(decision.wholeSeconds)} whole here`
      : `exporting whole here: about ${clock(decision.wholeSeconds)}${Number.isFinite(decision.splitSeconds) ? ` (split: ${clock(decision.splitSeconds)} over ${decision.machines})` : ""}`,
  );
  return decision.split ? true : null;
}

type Planned = Awaited<ReturnType<typeof exportFarm.planChunks>>;

/** Chunks to the farm, waited for, then joined here. */
async function splitExport(app: App, deps: RunDeps, task: Claimed, io: TaskIo, planned: Planned): Promise<unknown> {
  const total = planned.chunks.reduce((sum, c) => sum + Math.max(0, c.to - c.from), 0) || 1;
  const missing = planned.chunks.filter((c) => !c.cached);
  if (missing.length > 0) {
    const chunks = missing.map((c) => {
      const taskId = crypto.randomUUID();
      const seconds = Math.max(0, c.to - c.from);
      return {
        taskId,
        shortId: shortId(taskId),
        chunkKey: c.key,
        what: `${clock(c.from)}–${clock(c.to)}`,
        args: JSON.stringify({ snapshotKey: planned.snapshotKey, chunk: c }),
        estimates: { seconds, memoryBytes: CHUNK_MEMORY, footageBytes: Math.round(planned.footageBytes * (seconds / total)) },
      };
    });
    await deps.backend.mutation("split", { machineId: deps.machineId, taskId: task.taskId, encoder: "sw-x264", build: BUILD, chunks });
    io.log(`${chunks.length} chunks to render (${planned.chunks.length - chunks.length} already in the cache)`);
    io.waiting(true);
    await chunksDone(deps.backend, task.taskId, io);
    io.waiting(false);
  }
  io.progress(0.95, "joining the chunks");
  const done = await exportFarm.assemble(app, planned.snapshotKey, planned.chunks.map((c) => c.key), io.signal);
  return { path: done.path, chunks: planned.chunks.length };
}

/** Ends when every chunk of `taskId` is done; the export's cancel or failure (its renewal refused) stops it first. */
function chunksDone(backend: Backend, taskId: string, io: TaskIo): Promise<void> {
  return new Promise((resolve, reject) => {
    let stop = () => {};
    const quit = () => {
      stop();
      reject(io.signal.reason);
    };
    if (io.signal.aborted) return quit();
    io.signal.addEventListener("abort", quit, { once: true });
    stop = backend.watch<{ children: { state: string; progress: number }[] }>(
      "task",
      { task: taskId },
      (task) => {
        const live = task.children.filter((c) => c.state !== "cancelled");
        const done = live.filter((c) => c.state === "done").length;
        io.progress(live.length === 0 ? 0 : (live.reduce((sum, c) => sum + (c.state === "done" ? 1 : c.progress), 0) / live.length) * 0.9, `${done} of ${live.length} chunks`);
        if (live.length > 0 && done === live.length) {
          io.signal.removeEventListener("abort", quit);
          stop();
          resolve();
        }
      },
      (error) => {
        io.signal.removeEventListener("abort", quit);
        reject(error);
      },
    );
  });
}

async function chunkTask(app: App, task: Claimed, io: TaskIo): Promise<unknown> {
  const args = parse(task.args) as { snapshotKey?: string; chunk?: exportFarm.PlannedChunk };
  if (typeof args.snapshotKey !== "string" || args.chunk === undefined) throw new Final("The chunk's request is incomplete.");
  const began = performance.now();
  io.progress(0, "rendering");
  const cluster = clusterHere(app);
  if (cluster !== null) await cluster.render(app, args.snapshotKey, args.chunk, io);
  else await exportFarm.renderChunk(app, args.snapshotKey, args.chunk, "sw-x264", io.signal);
  const seconds = (performance.now() - began) / 1000;
  speeds.noteChunk(app.store.home, args.chunk.to - args.chunk.from, seconds);
  return { key: args.chunk.key, seconds: Math.round(seconds * 10) / 10 };
}

type ExportRow = { state: string; progress: number; path: string; error?: string; waiting?: string; phase?: string };

/**
 * The project exported whole here, as its Export button does (or, with a range in its options, `edit clip`'s stretch,
 * to `path`, kept here alone with `keepLocal`); ends when its row says done, failed or cancelled, or the task is
 * stopped (the export's Cancel is sent).
 */
export async function wholeExport(app: App, id: string, io: TaskIo, args: Record<string, unknown>): Promise<{ path: string }> {
  const began = Date.now();
  const body = {
    ...(typeof args.options === "object" && args.options !== null ? { options: args.options } : {}),
    ...(typeof args.watermark === "string" ? { watermark: args.watermark } : {}),
    ...(typeof args.path === "string" ? { path: args.path } : {}),
    ...(args.keepLocal === true ? { keepLocal: true } : {}),
  };
  const asked = await local<{ path?: string; cancelled?: boolean }>(app, "POST", `/api/projects/${encodeURIComponent(id)}/export`, body);
  if (asked?.cancelled === true) throw new Yield("The export was cancelled on this machine.");
  const cancel = () => void local(app, "POST", `/api/projects/${encodeURIComponent(id)}/export/cancel`, {}).catch(() => {});
  io.signal.addEventListener("abort", cancel, { once: true });
  try {
    let seen = false;
    for (;;) {
      await sleep(POLL_MS, io.signal);
      const row = exportSteps.exportNow(app, id) as ExportRow | null;
      const fresh = freshRow(app, id, began);
      if (row !== null && (row.state === "queued" || row.state === "running")) seen = true;
      if (row !== null) io.progress(row.progress, row.phase ?? row.waiting ?? row.state);
      // A finished row counts once it's this export's: seen going, or updated since it was asked for.
      if (row !== null && (seen || fresh)) {
        if (row.state === "done") return { path: row.path };
        if (row.state === "failed") throw new Error(row.error ?? "The export failed.");
        if (row.state === "cancelled") throw new Yield("The export was cancelled on this machine.");
      }
      if (!seen && Date.now() - began > START_MS) throw new Error("The export didn't start.");
    }
  } finally {
    io.signal.removeEventListener("abort", cancel);
  }
}

/** Whether this project's export row in the registry changed since `since`. */
function freshRow(app: App, id: string, since: number): boolean {
  try {
    const row = (app.exports.activity?.() ?? []).find((one) => one.id === id);
    return row !== undefined && row.updated_ms >= since;
  } catch {
    return false;
  }
}

// ---------------------------------------------------------------- review links

type ReviewView = { sharing: string | null; share: { state: string; step?: string | null; started: number; url?: string; version?: number; error?: string; target?: { replace?: boolean; unchanged?: true } } | null; review: { url: string } | null };

/** A share's steps after its export: its review copy, the copy's check, the upload, the link. */
const AFTER_EXPORT = new Set(["review copy", "copy check", "uploading", "publishing", "published"]);

/**
 * How far a share is (0–1): its export's bar for the first 80%, 85% once the export is made, 100% once it's up; while
 * it waits (for room, for the encoder, for the line) where it last was (#37: a share waiting for room read 85% before a
 * frame was made, then "started again at 0%" as its export began).
 */
export function shareProgress(exporting: { state: string; progress: number } | null, share: { state: string; step?: string | null }, shown: number): number {
  if (share.state === "done") return 1;
  if (exporting?.state === "running") return Math.max(0, Math.min(1, exporting.progress)) * 0.8;
  if (share.step !== undefined && share.step !== null && AFTER_EXPORT.has(share.step)) return 0.85;
  return shown;
}

/** The Share button's flow; ends when the share started here is done or failed, or the task is stopped (its Cancel sent). */
async function reviewTask(app: App, task: Claimed, io: TaskIo): Promise<unknown> {
  const id = task.projectId!;
  await bringHere(app, id);
  await needRoom(app, id, true);
  const began = Date.now() - 1_000;
  const asked = parse(task.args);
  await local(app, "POST", `/api/projects/${encodeURIComponent(id)}/share`, { ...(typeof asked.into === "string" ? { into: asked.into } : {}) });
  const cancel = () => void local(app, "POST", `/api/projects/${encodeURIComponent(id)}/share/cancel`, {}).catch(() => {});
  io.signal.addEventListener("abort", cancel, { once: true });
  try {
    let shown = 0;
    for (;;) {
      await sleep(POLL_MS, io.signal);
      const view = await local<ReviewView>(app, "GET", `/api/projects/${encodeURIComponent(id)}/review`);
      const share = view.share;
      if (share === null || share.started < began) continue;
      const exporting = exportSteps.exportNow(app, id) as ExportRow | null;
      shown = shareProgress(exporting, share, shown);
      // Before its export: which graphics it waits on and where each is, said with the share's own line (#73).
      const graphics = exporting?.state === "running" || !(await import("../reviews.ts")).beforeExport(app.store.home, id) ? null : effects.graphicsWait(app, id);
      const pending = graphics !== null && graphics.graphics.some((one) => one.state !== "done") ? graphics : null;
      io.progress(shown, `${view.sharing ?? share.state}${pending === null ? "" : ` · ${effects.graphicsWaitLine(pending)}`}`);
      if (share.state === "done") return { url: share.url ?? view.review?.url ?? null, version: share.version ?? null, said: (await import("../reviews.ts")).shareSaid(share.target), ...(share.target?.replace === true ? { replaced: true } : {}) };
      if (share.state === "failed") throw new Error(share.error ?? "The share failed.");
    }
  } finally {
    io.signal.removeEventListener("abort", cancel);
  }
}

// ---------------------------------------------------------------- agent turns

type CloudStatus = { cloud: boolean; writable?: boolean; holder?: string | null };
type Chat = { running: boolean; entries: { kind: string; text?: string; send_id?: string }[]; queue?: { send_id?: string }[] };

/** An agent task's model, effort and budget (`edit do --model --effort --budget`), as its arguments carry them. */
export function turnArgs(args: Record<string, unknown>): { model?: string; effort?: string; budget?: number; holdNarration?: boolean } {
  const model = typeof args.model === "string" && /^[\w.:[\]-]{1,80}$/u.test(args.model) ? args.model : undefined;
  const effort = typeof args.effort === "string" && /^[a-z]{1,10}$/u.test(args.effort) ? args.effort : undefined;
  const budget = typeof args.budget === "number" && Number.isFinite(args.budget) && args.budget > 0 ? args.budget : undefined;
  const holdNarration = args.hold_narration === true ? true : undefined;
  return { ...(model === undefined ? {} : { model }), ...(effort === undefined ? {} : { effort }), ...(budget === undefined ? {} : { budget }), ...(holdNarration === undefined ? {} : { holdNarration }) };
}

/**
 * A turn of the project's agent with the instruction, under its edit lock; ends when the turn does (or the task is
 * stopped: the turn too). `farmed`: sent from the farm, so the chat says whose it is; run here, it's as typed.
 */
async function agentTask(app: App, task: Claimed, io: TaskIo, farmed = true): Promise<unknown> {
  const id = task.projectId!;
  const given = parse(task.args).instruction;
  const instruction = typeof given === "string" ? given.trim() : "";
  if (instruction === "") throw new Final("The agent task has no instruction.");
  // The turn runs on Claude's side (and the lock is only waited for): the person coming back here doesn't give it up.
  io.waiting(true);
  const project = encodeURIComponent(id);
  const client = `farm-${task.taskId}`;
  // Opening takes the lock (and brings a cloud-only project here); held as long as it's said to be open.
  const open = (heartbeat: boolean) => local<CloudStatus>(app, "POST", `/api/projects/${project}/cloud/open`, { client, heartbeat });
  let status = await open(false).catch((error: unknown) => {
    if (/no such project/i.test(String(error))) throw new Final(`The project ${id} is gone.`);
    throw error;
  });
  const waitedFrom = Date.now();
  // Ends when the lock is ours (or the project isn't a cloud one), after LOCK_WAIT_MS (given back), or the task stops.
  const span = trace.current();
  while (status.cloud && status.writable === false) {
    if (Date.now() - waitedFrom > LOCK_WAIT_MS) throw new Yield(`${status.holder ?? "Someone"} kept editing it for ${LOCK_WAIT_MS / 60_000} minutes.`);
    io.progress(0, `waiting for ${status.holder ?? "someone"} to stop editing it`);
    span?.waiting("the edit lock");
    await sleep(LOCK_POLL_MS, io.signal);
    status = await open(false);
  }
  span?.working();
  const keep = setInterval(() => void open(true).catch(() => {}), 20_000);
  keep.unref?.();
  const stopTurn = () => void local(app, "POST", `/api/projects/${project}/agent/stop`, {}).catch(() => {});
  io.signal.addEventListener("abort", stopTurn, { once: true });
  // One message an attempt: a retry (here or on another machine, whose chat came from the cloud) is a new message.
  const sendId = `${task.taskId}-${task.attempts ?? 0}`;
  const { model, effort, budget, holdNarration } = turnArgs(parse(task.args));
  try {
    // This machine's agent turns at their most (agent_slots.ts): it waits for one to end, saying so. The slot is held
    // from here until the message is in (its turn running, or queued behind the project's own) or refused.
    let slot = takeSlot(app, id);
    while ("why" in slot) {
      io.progress(0, `waiting for an agent slot: ${slot.why}`);
      span?.waiting("an agent slot");
      await sleep(SLOT_POLL_MS, io.signal);
      slot = takeSlot(app, id);
    }
    span?.working();
    const by = task.ownerName ?? "Someone";
    try {
      if (holdNarration === true) await local(app, "POST", `/api/projects/${project}/narration-hold`, { hold: true });
      await local(app, "POST", `/api/projects/${project}/agent`, { text: farmed ? `${by} (from the farm): ${instruction}` : instruction, send_id: sendId, ...(model === undefined ? {} : { model }), ...(effort === undefined ? {} : { effort }), ...(budget === undefined ? {} : { budget_usd: String(budget) }) });
    } finally {
      slot.release();
    }
    // No fraction while the turn runs: it has no measure of how far it is (#44: a fixed 10%, and a time left worked out
    // from it that grew ~9 minutes a minute). Its step is turn_status.ts's line instead: how long, the agent's latest words.
    const began = Date.now();
    let step = "working";
    let last: string | null = null;
    io.progress(0, step);
    let started = false;
    // Ends when the turn with this message is over, after TURN_MAX_MS, or the task stops.
    let pollTrouble: string | null = null;
    for (;;) {
      await sleep(POLL_MS, io.signal);
      let chat: Chat;
      try {
        chat = await local<Chat>(app, "GET", `/api/projects/${project}/agent`);
        pollTrouble = null;
      } catch (error) {
        // A poll that never got an answer says nothing about the turn, which runs on its own (#115): look again.
        // Only an error entry in the chat, a turn that never starts, or the turn's own time limit fails the task.
        if (!passingCall(error)) throw error;
        const said = error instanceof Error ? error.message : String(error);
        if (pollTrouble !== said) io.log(`the agent's progress check didn't answer (${said}); looking again`);
        pollTrouble = said;
        if (Date.now() - began > TURN_MAX_MS) throw new Error(`The turn didn't end in ${TURN_MAX_MS / 3600_000} hours.`);
        continue;
      }
      const at = chat.entries.findIndex((entry) => entry.send_id === sendId);
      const queued = (chat.queue ?? []).some((one) => one.send_id === sendId);
      const now = turnStatus(app, id);
      const line = queued ? "queued behind the turn running on it" : now.running && at >= 0 ? workingLine(now, Date.now(), began) : step;
      if (line !== step) io.progress(0, (step = line));
      // Its milestones in the task's log too (`edit task <id> logs`), each once it's whole: when the agent has gone on to
      // words that aren't merely more of it (they stream in).
      if (now.running && at >= 0 && now.last !== null && now.last !== last) {
        if (last !== null && !now.last.startsWith(last.replace(/…$/u, ""))) io.log(`the agent: ${last}`);
        last = now.last;
      }
      const after = at < 0 ? [] : chat.entries.slice(at + 1);
      if (at >= 0 && chat.running) started = true;
      const answered = after.some((entry) => entry.kind === "assistant" || entry.kind === "error");
      if (at >= 0 && !queued && !chat.running && (started || answered)) {
        const error = after.find((entry) => entry.kind === "error");
        if (error !== undefined) throw new Error(error.text ?? "The agent's turn failed.");
        const said = after.filter((entry) => entry.kind === "assistant" && entry.text).map((entry) => entry.text!);
        // What it ran on and spent, for `edit task <id>` once it's done (#47).
        const used = seams.agentPanel(app).turnUse?.(id) ?? null;
        return { said: said.at(-1) ?? "", ...(used === null ? {} : { model: used.model, effort: used.effort, budget_usd: used.budget_usd, spent_usd: used.spent_usd }) };
      }
      if (!started && !queued && Date.now() - began > START_MS) throw new Error("The agent's turn didn't start.");
      if (Date.now() - began > TURN_MAX_MS) throw new Error(`The turn didn't end in ${TURN_MAX_MS / 3600_000} hours.`);
    }
  } finally {
    clearInterval(keep);
    io.signal.removeEventListener("abort", stopTurn);
    await local(app, "POST", `/api/projects/${project}/cloud/close`, { client, heartbeat: false }).catch(() => {});
  }
}
