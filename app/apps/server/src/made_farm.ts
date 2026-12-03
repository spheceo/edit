// `edit frames`, `edit clip` and `edit thumb` with `--on <machine>` or `--anywhere`: the work done on another
// machine of the farm (Convex's editFarm `frames`, `clip` and `thumb` tasks), what it makes put in the cloud and
// fetched into `--out` here (cli_make.ts `bringMade`, the thumbnail's own drawing for a thumb). Only on the farm when
// asked, as `edit export` (farm/routes.ts `askedFor`); here each runs as it always has, through this machine's routes.
//
//   frames  small, one render a machine: the project brought there (no lock), the stretch drawn as PNGs by the
//           route `edit frames` uses here (`POST /api/projects/{id}/frames`, a few dozen a pass), each put up under
//           `edit/farm-snapshots/<project>/made/<task>/` as it's drawn (the farm's snapshot prefix: who may open the
//           project reads it, and R2's lifecycle rule expires it), named as here: `<prefix>f<frame, 6 digits>.png`
//   clip    heavy, one render a machine, counted at an export's speed: the stretch exported there as the Export
//           dialog's in-to-out (kept there alone, `keepLocal`, as `edit clip` here), put up under the same folder
//           with the name it gets here, and its copy there removed
//   thumb   small, only where Claude is signed in: the message (its pictures already on the thumbnail, put there
//           from here) sent to the thumbnail's Claude there, its turn followed to its end, and its drawing kept in
//           the cloud (`GET /api/thumbnails/{id}/render` there), so `edit thumb` here saves the same picture
//
// The task's result names the folder (and a clip's file); the files stay in the cloud until R2's rule takes them.
// Every wait here names what ends it.

import * as fs from "node:fs";
import * as os from "node:os";
import * as nodePath from "node:path";

import type { App } from "./app.ts";
import * as cloud from "./cloud.ts";
import { SNAPSHOT_PREFIX } from "./export_farm.ts";
import { bringHere, local, needRoom, sleep, wholeExport } from "./farm/run.ts";
import { Final, type Claimed, type TaskIo } from "./farm/worker.ts";
import { API_TOKEN_HEADER } from "./http/host.ts";
import type { Project } from "./model.ts";
import { join } from "./paths.ts";
import { fps } from "./project.ts";

/** Frames drawn in one pass there (the route takes up to 48). */
const BATCH = 24;
/** Frames put up at once. */
const UPLOADS_AT_ONCE = 6;
/** A frame's guess for placing (drawn and put up), seconds. */
const FRAME_S = 0.15;
/** The most frames one task draws (an hour of 60 fps, every frame). */
export const MOST_FRAMES = 216_000;
/** How often a thumbnail's turn is looked at, and how long it has to start, to show its pictures and to end. */
const LOOK_MS = 2_000;
const START_MS = 60_000;
const SEEN_MS = 60_000;
const TURN_MAX_MS = 3 * 3600_000;

/** How the files go up (cloud.ts `uploadFile`) and a clip is exported (run.ts `wholeExport`); replaceable in tests. */
export const madeHooks = {
  upload: (path: string, key: string, progress?: (sent: number, total: number) => void, signal?: AbortSignal) => cloud.uploadFile(path, key, progress, signal),
  export: (app: App, id: string, io: TaskIo, args: Record<string, unknown>) => wholeExport(app, id, io, args),
};

/** The folder in the cloud a task's files go in. */
export function madeFolder(project: string, short: string): string {
  return `${SNAPSHOT_PREFIX}${project}/made/${short}/`;
}

/** Whether `key` is a file a frames or clip task put up (what `GET /api/farm/made` presigns). */
export function isMadeKey(key: string): boolean {
  return /^edit\/farm-snapshots\/[A-Za-z0-9_-]{1,120}\/made\/[a-z2-7]{5}\/[^/]+$/u.test(key) && cloud.validKey(key);
}

/** A name a file may have in its folder: no slashes, not empty, not `.`/`..`. */
const fileName = (name: unknown): name is string => typeof name === "string" && name.length > 0 && name.length <= 200 && !/[/\\\u0000-\u001f]/u.test(name) && name !== "." && name !== "..";

export interface FramesArgs {
  start: number;
  end: number;
  every: number;
  prefix: string;
}
export interface ClipArgs {
  start: number;
  end: number;
  name: string;
}
export interface ThumbArgs {
  thumb: string;
  text: string;
  images: string[];
}

const whole = (n: unknown): n is number => typeof n === "number" && Number.isInteger(n) && n >= 0;

/** A frames task's request, checked: frames [start, end) every `every`, named `<prefix>f…png`. Null when it isn't one. */
export function framesArgs(given: unknown): FramesArgs | null {
  if (typeof given !== "object" || given === null) return null;
  const { start, end, every, prefix } = given as Record<string, unknown>;
  if (!whole(start) || !whole(end) || end <= start || !whole(every) || every < 1) return null;
  if (typeof prefix !== "string" || prefix.length > 80 || /[/\\]/u.test(prefix)) return null;
  if (Math.ceil((end - start) / every) > MOST_FRAMES) return null;
  return { start, end, every, prefix };
}

/** A clip task's request, checked: frames [start, end), its file's name. */
export function clipArgs(given: unknown): ClipArgs | null {
  if (typeof given !== "object" || given === null) return null;
  const { start, end, name } = given as Record<string, unknown>;
  if (!whole(start) || !whole(end) || end <= start || !fileName(name) || !/\.mp4$/iu.test(name)) return null;
  return { start, end, name };
}

/** A thumb task's request, checked: the thumbnail, the message and the pictures put on it from the asking machine. */
export function thumbArgs(given: unknown): ThumbArgs | null {
  if (typeof given !== "object" || given === null) return null;
  const { thumb, text, images } = given as Record<string, unknown>;
  if (typeof thumb !== "string" || !/^[A-Za-z0-9_-]{1,120}$/u.test(thumb)) return null;
  if (typeof text !== "string" || text.trim() === "" || text.length > 20_000) return null;
  if (!Array.isArray(images) || images.length > 8 || !images.every((one) => typeof one === "string" && one.length <= 200)) return null;
  return { thumb, text: text.trim(), images: images as string[] };
}

/** The frames a request draws, in order. */
export function framesOf(args: FramesArgs): number[] {
  const out: number[] = [];
  for (let frame = args.start; frame < args.end; frame += args.every) out.push(frame);
  return out;
}

/** What placing a frames or clip task counts: a frame's work each, or the stretch's seconds of video; the footage it may fetch. */
export function madeEstimates(project: Project, kind: "frames" | "clip", args: FramesArgs | ClipArgs): { seconds: number; memoryBytes: number; footageBytes: number } {
  let footageBytes = 0;
  for (const one of project.media) footageBytes += one.cloud?.size ?? 0;
  if (kind === "frames") return { seconds: Math.max(1, Math.round(framesOf(args as FramesArgs).length * FRAME_S)), memoryBytes: 1e9, footageBytes };
  return { seconds: Math.round(((args.end - args.start) / Math.max(1, fps(project))) * 10) / 10, memoryBytes: 2e9, footageBytes };
}

const parsed = (task: Claimed): unknown => {
  try {
    return JSON.parse(task.args) as unknown;
  } catch {
    return null;
  }
};

/** A folder of its own for the task's files there, removed as it ends. */
async function scratch<T>(task: Claimed, work: (dir: string) => Promise<T>): Promise<T> {
  const dir = fs.mkdtempSync(join(os.tmpdir(), `edit-${task.kind}-${task.shortId}-`));
  try {
    return await work(dir);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

/** `edit frames --on/--anywhere` there: the stretch drawn as `edit frames` draws it here, each frame put up as it's drawn. */
export async function framesOnFarm(app: App, task: Claimed, io: TaskIo): Promise<{ folder: string; count: number }> {
  const args = framesArgs(parsed(task));
  if (args === null || task.projectId === undefined) throw new Final("The frames task's request is incomplete.");
  const id = task.projectId;
  await bringHere(app, id);
  const folder = madeFolder(id, task.shortId);
  const wanted = framesOf(args);
  return scratch(task, async (dir) => {
    let up = 0;
    for (let at = 0; at < wanted.length; at += BATCH) {
      if (io.signal.aborted) throw io.signal.reason;
      const batch = wanted.slice(at, at + BATCH);
      io.progress(up / wanted.length, `frame ${batch[0]}, ${up} of ${wanted.length} up`);
      const { files } = await local<{ files: string[] }>(app, "POST", `/api/projects/${encodeURIComponent(id)}/frames`, { frames: batch, dir, prefix: args.prefix });
      // A few at once: each is its own small upload.
      for (let i = 0; i < files.length; i += UPLOADS_AT_ONCE) {
        await Promise.all(
          files.slice(i, i + UPLOADS_AT_ONCE).map(async (file) => {
            await madeHooks.upload(file, folder + nodePath.basename(file), undefined, io.signal);
            fs.rmSync(file, { force: true });
            up++;
          }),
        );
        io.progress(up / wanted.length, `${up} of ${wanted.length} frames up`);
      }
    }
    return { folder, count: wanted.length };
  });
}

/** `edit clip --on/--anywhere` there: the stretch exported as `edit clip` exports it here, then put up and its copy there removed. */
export async function clipOnFarm(app: App, task: Claimed, io: TaskIo): Promise<{ folder: string; name: string; bytes: number }> {
  const args = clipArgs(parsed(task));
  if (args === null || task.projectId === undefined) throw new Final("The clip task's request is incomplete.");
  const id = task.projectId;
  await bringHere(app, id);
  const options = { range: [args.start, args.end], chapters: [] };
  await needRoom(app, id, false, options);
  const folder = madeFolder(id, task.shortId);
  return scratch(task, async (dir) => {
    // Its export's own bar for the first 90%, the upload the rest.
    const share: TaskIo = { ...io, progress: (fraction, step) => io.progress(Math.min(1, Math.max(0, fraction)) * 0.9, step) };
    const { path } = await madeHooks.export(app, id, share, { options, path: join(dir, args.name), keepLocal: true });
    const bytes = fs.statSync(path).size;
    io.progress(0.9, "putting it up");
    await madeHooks.upload(path, folder + args.name, (sent, total) => io.progress(0.9 + (total > 0 ? (sent / total) * 0.1 : 0), "putting it up"), io.signal);
    fs.rmSync(path, { force: true });
    return { folder, name: args.name, bytes };
  });
}

type ThumbView = { thumb: { id: string; images: { id: string }[]; design: { layers: unknown[] }; run: { state: string; startedAt: number; step?: string; error?: string; said?: string } | null; chat: { role: string; at: number; text: string }[] } };

/** A local route's bytes (the thumbnail's drawing), refused as `local` is. */
async function localBytes(app: App, path: string): Promise<void> {
  const answer = await fetch(`http://127.0.0.1:${app.port}${path}`, { headers: app.apiToken ? { [API_TOKEN_HEADER]: app.apiToken } : {}, signal: AbortSignal.timeout(120_000) });
  await answer.arrayBuffer();
  if (!answer.ok) throw new Error(`the thumbnail's drawing: HTTP ${answer.status}`);
}

/**
 * `edit thumb --on/--anywhere` there: the message sent to the thumbnail's Claude once its copy there shows the
 * pictures put on it, the turn followed to its end (the task stopped: the turn too), and its drawing kept in the cloud.
 */
export async function thumbOnFarm(app: App, task: Claimed, io: TaskIo): Promise<{ thumb: string; said: string }> {
  const args = thumbArgs(parsed(task));
  if (args === null) throw new Final("The thumbnail task's request is incomplete.");
  const at = `/api/thumbnails/${encodeURIComponent(args.thumb)}`;
  const seenFrom = Date.now();
  // The thumbnail and its pictures, as the asking machine put them: its copy here can be a moment behind the cloud's.
  // Ends when they show, after SEEN_MS (a thumbnail gone, or pictures that never came), or the task stops.
  for (;;) {
    const found = await local<ThumbView>(app, "GET", at).catch((error: unknown) => {
      if (/deleted/iu.test(String(error))) return null;
      throw error;
    });
    if (found !== null && args.images.every((image) => found.thumb.images.some((one) => one.id === image))) break;
    if (Date.now() - seenFrom > SEEN_MS) throw new Final(found === null ? "The thumbnail is gone." : "Its pictures didn't reach the thumbnail.");
    io.progress(0, "waiting for the thumbnail");
    await sleep(LOOK_MS, io.signal);
  }
  const asked = Date.now();
  try {
    await local(app, "POST", `${at}/chat`, { text: args.text, images: args.images });
  } catch (error) {
    // Already being worked on, or a message it won't take: said, not tried again elsewhere.
    throw new Final(error instanceof Error ? error.message : String(error));
  }
  const stop = () => void local(app, "POST", `${at}/stop`, {}).catch(() => {});
  io.signal.addEventListener("abort", stop, { once: true });
  try {
    // Ends when the turn started with this message has ended, after TURN_MAX_MS, or the task stops.
    for (;;) {
      await sleep(LOOK_MS, io.signal);
      const { thumb } = await local<ThumbView>(app, "GET", at);
      const run = thumb.run;
      const ours = run !== null && run.startedAt >= asked - 2_000;
      if (!ours) {
        if (Date.now() - asked > START_MS) throw new Error(`Claude didn't start within ${START_MS / 1000} s.`);
        io.progress(0, "starting");
        continue;
      }
      if (run.state === "queued" || run.state === "running") {
        io.progress(0, run.state === "queued" ? "waiting its turn" : (run.step ?? "working"));
        if (Date.now() - asked > TURN_MAX_MS) throw new Error(`The turn didn't end in ${TURN_MAX_MS / 3600_000} hours.`);
        continue;
      }
      if (run.state === "failed") throw new Error(`Claude's turn failed: ${run.error ?? "?"}`);
      if (run.state === "stopped") throw new Error("Claude's turn was stopped.");
      const said = [...thumb.chat].reverse().find((turn) => turn.role === "claude" && turn.at >= asked - 5_000)?.text ?? run.said ?? "";
      // Its drawing kept in the cloud, so the asking machine saves this very picture.
      if (thumb.design.layers.length > 0) {
        io.progress(0.95, "keeping its drawing");
        await localBytes(app, `${at}/render`);
      }
      return { thumb: args.thumb, said: said.slice(0, 4000) };
    }
  } finally {
    io.signal.removeEventListener("abort", stop);
  }
}
