// Smooth playback: the edit rendered small in the background, so the viewer
// plays a video instead of decoding every source live. The team, Oct 31:
// "would be great if it was possible to play the video within the software,
// currently super laggy! we have too many loading frame issues and this has
// been the biggest issue we've faced"; the user watched a teammate on the
// latest nightly scrub and play and stall, every few seconds, on a long edit.
//
// It's an export of the open project on the Mac's video engine at its own size
// (the chunked encoder takes no other) and the smallest quality, with its
// sound, through the export's own chunks (crates/edit-engine/src/chunks.rs):
// in a folder of its own (the project's id with ".playback"), so a real
// export's chunks are never touched, and a re-render after an edit copies the
// chunks that didn't change and renders only the rest, seconds for a fix.
// One render at a time, in a place among the exports (exports.ts `takeTurn`):
// it waits only for an export rendering, never for the ones in line behind
// it (Sphe, Nov 3: with three queued, the edit open here got no smooth
// playback for hours), beside them on a Mac with room for two; an export
// asked for while it renders waits for it, seconds for a re-render. It
// doesn't take the Mac's foreground (`background`): imports and background
// work run on beside it, where every render after an agent turn used to stop
// the Mac's imports for minutes. The page asks for it (`POST /api/projects/{id}/playback`) once its edits settle,
// so the agent's dozens of changes in a turn don't each start one.
//
// A render is made on this Mac. Before rendering, a Mac looks in R2 under the
// picture's hash (`edit/exports/playback/<project>/<hash>.mp4`, `cloudKey`)
// and plays any render of the same picture there at once (streamed through
// this server's block cache, copied down behind it). A Mac's own render isn't
// put in R2 yet: whole, a 40-minute edit's is ~900 MB up from South Africa after
// every agent turn; it goes up chunk by chunk once renders are kept in chunks.
//
// The Mac's file is `<cache>/playback/<project>.mp4`; either way the status
// says which revision it shows (`rev`), and the viewer plays it only when
// that's the revision on screen.
//
// A script's cut renders here too, in the same one place (writer/cut_playback.ts: Sphe, Dec 9, a 4-hour script took
// 22 s to open on the phone): a render is of a key, an edit's project id or `script-<id>`, each its own `Subject`.
// A viewer's ask stops what renders unless someone else is watching it (a phone on a script while this computer
// opens an edit, or the other way): then it waits first in line behind it (`watchingOther`). The same viewer asking
// for another has moved on, and what it left stops.

import * as fs from "node:fs";

import type { App } from "./app.ts";
import * as cloud from "./cloud.ts";
import * as cloudBlocks from "./cloud_blocks.ts";
import { localPath, playbackSounds, prefetchProject, streamFromCloud } from "./cloud_media.ts";
import * as diag from "./diag.ts";
import * as memory from "./memory.ts";
import * as missingMedia from "./missing_media.ts";
import { ApiError, json, notFound } from "./http/errors.ts";
import { serveFile } from "./http/files.ts";
import type { Router } from "./http/router.ts";
import type { ExportOptions, Project } from "./model.ts";
import { encodersListed, native, planOffThread, type ExportJob } from "./native/index.ts";
import { isFile, join } from "./paths.ts";
import { duration, fps } from "./project.ts";
import { readState, writeAtomic } from "./files.ts";
import { jsonForSerde } from "./rust.ts";
import * as exportExcerpts from "./export_excerpts.ts";
import { EngineWatch, planExport } from "./exports.ts";
import * as playbackStream from "./playback_stream.ts";
import { SCRIPT_KEY, type Viewer } from "./playback_stream.ts";
import { playbackKey } from "./cloud_playback.ts";
import * as player from "./player.ts";
import * as playing from "./playing.ts";
import * as seams from "./seams.ts";
import * as thread from "./thread.ts";
import { createHash } from "node:crypto";

/** Renders kept on disk: the projects rendered last (each about 900 MB for a 40-minute edit). */
const KEEP = 3;
/** Script cuts' renders kept on disk beside them (writer/cut_playback.ts), never pushing an edit's out: the scripts rendered last. */
export const KEEP_SCRIPTS = 2;
/** An edit longer than this (seconds) is not auto-rendered after an agent turn; the viewer's own ask still renders it. */
export const AUTO_RENDER_MAX_SECONDS = 600;
/** A background render's proxy cells cut at a time (was six through `prepare`'s default: six FFmpeg streams pulling R2 at once). */
const PLAYBACK_CELLS_AT_ONCE = 2;

export interface Status {
  state: "none" | "waiting" | "rendering" | "ready" | "failed";
  /** The revision the ready file shows, or the one being rendered. */
  rev: number | null;
  /** 0–1 while rendering, the whole of it: its preparation (`note: "preparing"`) the first tenth, the encoding the rest. */
  progress: number;
  /** The file's address (with its version), when one is ready. */
  url: string | null;
  error: string | null;
  /** Rendered here in chunks: the viewer plays it a chunk at a time as each lands (playback_stream.ts), while it renders too. */
  stream: boolean;
  /** Why it waits, when it waits: for an export's place, or for the preview to rest (the viewer comes first on the link); "preparing" while its excerpts and sounds are readied before encoding starts. */
  note: "export" | "preview" | "preparing" | null;
  /** While it renders, once its first chunk can be played: an HLS playlist of the chunks made from `hls_start_frame` on, growing as each lands (playback_stream.ts `playlist`). */
  hls: string | null;
  /** The edit's frame at the playlist's time 0: the start of the chunk holding the frame asked for. */
  hls_start_frame: number | null;
  /**
   * The project's revision now: higher than `rev`, the render shows an older one (a phone asks for one then). Said
   * again on every save (a `playback` event), so a phone hears an edit made while it plays without the whole project.
   */
  project_rev: number | null;
}

/** The share of a render's progress its preparation (excerpts and sound copies) takes. */
const PREPARING_SHARE = 0.1;

interface Made {
  rev: number;
  hash: string;
  stamp: string;
  /** Whether it has sound (the edit has something heard). */
  heard?: boolean;
  /** In R2 (made elsewhere), not on this Mac. */
  key?: string;
}

interface Running {
  project: string;
  rev: number;
  hash: string;
  progress: number;
  job: ExportJob | null;
  cancelled: boolean;
  stop: AbortController;
  key?: string;
  /** When it started (ms since 1970): a chunk plan older than this is another render's. */
  started: number;
  /** Whether it has sound. */
  heard?: boolean;
  /** Waiting for its place among the exports: what drops that wait. */
  waiting?: () => void;
  /** Waiting for the preview to rest before starting (the viewer comes first on the link). */
  resting?: boolean;
  /** Readying its proxy excerpts and sound copies before encoding starts. */
  preparing?: boolean;
  /** Its HLS playlist's first chunk's start (the chunk holding the frame asked for), once that chunk can be played. */
  hlsStart?: number;
  /** When it last looked for that chunk (ms since 1970). */
  hlsLooked?: number;
}

const made = new Map<string, Made>();
const failed = new Map<string, { rev: number; error: string }>();
let running: Running | null = null;
/** The newest ask per project while another render runs: [rev wanted]. */
const asked = new Map<string, number>();
/** Who asked, for the asks a viewer made (the rest are background asks). */
const askers = new Map<string, Viewer>();
/** Where the viewer's playhead was when it asked: that chunk is rendered first. */
const focus = new Map<string, number>();
/** When each revision's render was last looked at by a viewer (its stream, every few seconds while one plays it): per project, rev → ms. */
const watched = new Map<string, Map<number, number>>();
/** A render looked at this recently is still on someone's screen (a hidden tab's timers run as seldom as once a minute). */
const WATCHED_MS = 3 * 60_000;
/** When each render was last read, by whom: per key, viewer → ms. */
const readers = new Map<string, Map<Viewer, number>>();
/**
 * A render read this recently by a viewer is being watched by them: a phone's player reads its growing playlist at
 * least once a chunk (30 s at most, chunks.rs `MAX_SECONDS`), the page its stream every few seconds while it plays.
 */
export const WATCHING_MS = 60_000;

/**
 * What a render is of, by its key: an edit (its project's id, the store's), or a script's cut (`script-<id>`, said
 * here by writer/cut_playback.ts). An edit is also rendered after its agent's turns and looked for in R2; a cut only
 * when it's watched, and here only.
 */
export interface Subject {
  /** The picture now and its revision; null when it's gone. */
  live(app: App, key: string): { rev: number; project: Project } | null;
  /** Its status, said on each change. */
  said(app: App, key: string, status: Status): void;
}

const edits: Subject = {
  live: (app, id) => app.store.get(id),
  said: (app, id, status) => app.store.emit({ type: "playback", id, status }),
};
const nothing: Subject = { live: () => null, said: () => {} };
let scripts: Subject = nothing;

/** Script cuts' subject (writer/cut_playback.ts). */
export function sayScripts(subject: Subject): void {
  scripts = subject;
}

/** When `key`'s render was last read, and by whom, or null. */
export function lastRead(key: string): { viewer: Viewer; at: number } | null {
  let last: { viewer: Viewer; at: number } | null = null;
  for (const [viewer, at] of readers.get(key) ?? []) if (last === null || at > last.at) last = { viewer, at };
  return last;
}

/** The revisions `key`'s renders are of: the one made, the one kept before it, the one rendering or asked for. */
export function keptRevs(app: App, key: string): number[] {
  const revs = [record(app, key)?.rev, previousRecord(app, key)?.rev, running?.project === key ? running.rev : undefined, asked.get(key)];
  return revs.filter((rev): rev is number => rev !== undefined);
}

/** Whether `key` is an edit's (a project id), not a script's cut. */
export const isEdit = (key: string): boolean => !key.startsWith(SCRIPT_KEY);
const subjectOf = (key: string): Subject => (isEdit(key) ? edits : scripts);
const liveOf = (app: App, key: string) => subjectOf(key).live(app, key);

/**
 * Whether a viewer other than `viewer` read `current`'s render within `WATCHING_MS`: then `viewer`'s ask for
 * another waits behind it. Nobody named (a background ask, a test): no.
 */
function watchingOther(current: Running, viewer: Viewer | undefined, now = Date.now()): boolean {
  if (viewer === undefined) return false;
  for (const [who, at] of readers.get(current.project) ?? []) if (who !== viewer && now - at < WATCHING_MS) return true;
  return false;
}

/**
 * Whether the render a new one replaces (`replaced`) takes the kept one's
 * place (`kept`, keepPrevious): not while a viewer is still on the kept one
 * and none has moved to the replaced one. Back-to-back turns: an Edit V2
 * viewer pinned through both is still on the render from before the first,
 * and keeping the one between (which no one watched) deleted it under them.
 */
export function replacesKept(replaced: number, kept: number | undefined, seen: ReadonlyMap<number, number> | undefined, now = Date.now()): boolean {
  const keptAt = kept === undefined ? undefined : seen?.get(kept);
  if (keptAt === undefined || now - keptAt > WATCHED_MS) return true;
  return (seen?.get(replaced) ?? Number.NEGATIVE_INFINITY) >= keptAt;
}

/**
 * How a render's file is laid out, bumped when that changes so a render made before is made again when it's next asked
 * for (its chunks kept, so only the join): 2, a second of picture then a second of sound (render.rs `join_chunks`),
 * which AVPlayer opens in a moment where a 37-minute render took it 16 s (Dec 9).
 */
const LAYOUT = 2;

/** What's seen and heard: the project but its script (notes and words that change nothing on screen), and the file's layout. */
export function pictureHash(project: Project): string {
  return createHash("sha256").update(`layout ${LAYOUT}\n`).update(jsonForSerde({ ...project, script: null })).digest("hex").slice(0, 16);
}

export function file(app: App, id: string): string {
  return join(app.store.cacheDir(), "playback", `${id.replace(/[^A-Za-z0-9_-]/g, "_")}.mp4`);
}

/** The render before this one, kept playable until the viewer moves on (playback_stream.ts `keepPrevious`), and what it shows. */
function previousFile(app: App, id: string): string {
  return playbackStream.previousOf(file(app, id));
}

function previousRecord(app: App, id: string): Made | undefined {
  const saved = readState(previousFile(app, id).replace(/\.mp4$/u, ".json")) as Partial<Made> | null | undefined;
  return typeof saved?.rev === "number" && typeof saved.hash === "string" && typeof saved.stamp === "string" ? (saved as Made) : undefined;
}

/** What a project's file shows, kept beside it so a restart still knows (`<project>.json`). */
function record(app: App, id: string): Made | undefined {
  const known = made.get(id);
  if (known !== undefined) return known;
  const saved = readState(file(app, id).replace(/\.mp4$/u, ".json")) as Partial<Made> | null | undefined;
  if (typeof saved?.hash !== "string" || typeof saved.stamp !== "string" || typeof saved.rev !== "number") return undefined;
  const found: Made = { rev: saved.rev, hash: saved.hash, stamp: saved.stamp, ...(typeof saved.key === "string" ? { key: saved.key } : {}), ...(typeof saved.heard === "boolean" ? { heard: saved.heard } : {}) };
  made.set(id, found);
  return found;
}

/** Whether the render `done` is there to play: in R2, or a file here. */
function present(app: App, id: string, done: Made | undefined): done is Made {
  return done !== undefined && (done.key !== undefined || isFile(file(app, id)));
}

/** Where a picture's render lives in R2, whichever Mac made it (under edit/exports/: the relay keeps an installed Edit's cloud exports there). */
export function cloudKey(id: string, hash: string): string {
  return `edit/exports/playback/${id.replace(/[^A-Za-z0-9_-]/g, "_")}/${hash}.mp4`;
}

/**
 * A render in R2 copied to this Mac behind the stream, so playback stops
 * leaning on the network once it's down (580 MB for 26 minutes): played from
 * the file when it's whole and still this picture's, streamed from R2 before.
 */
async function fetchLocal(app: App, id: string, key: string): Promise<void> {
  const local = file(app, id).replace(/\.mp4$/u, `.${key.split("/").pop() ?? "cloud.mp4"}`);
  // The whole render (hundreds of MB) waits for the viewer to rest: the video
  // element already streams it by ranges, so fetching it at open buys little
  // and saturated the link on nightly-50. Superseded while waiting: no download.
  await cloudBlocks.waitForViewerRest();
  if (made.get(id)?.key !== key) return;
  try {
    await cloud.download(key, local);
  } catch (error) {
    diag.warn("playback", `${id}: smooth playback stays streamed (${diag.messageOf(error)})`);
    return;
  }
  if (made.get(id)?.key !== key) fs.rmSync(local, { force: true });
}

/** This Mac's copy of a render from R2, when it's whole. */
function localCopy(app: App, id: string, key: string): string | null {
  const local = file(app, id).replace(/\.mp4$/u, `.${key.split("/").pop() ?? "cloud.mp4"}`);
  return isFile(local) ? local : null;
}

/** The finished render's file here and its stamp, when there is one to read (storyboard.ts). */
export function readyFile(app: App, id: string): { path: string; stamp: string } | null {
  const done = record(app, id);
  if (!present(app, id, done)) return null;
  const path = done.key !== undefined ? localCopy(app, id, done.key) : file(app, id);
  return path === null || !isFile(path) ? null : { path, stamp: done.stamp };
}

/** Whether an export renders here (a registry without turns: the render waits for it). */
function exporting(app: App): boolean {
  return app.exports.localRunning?.() ?? app.exports.running();
}

/**
 * The render's place among the exports (`takeTurn`): its release, once it has
 * one, or null when it was cancelled first. Meanwhile it's "waiting".
 */
async function turn(app: App, current: Running): Promise<(() => void) | null> {
  let given: ((release: () => void) => void) | undefined;
  const ready = new Promise<() => void>((resolve) => { given = resolve; });
  let taken: ReturnType<NonNullable<typeof app.exports.takeTurn>> | undefined;
  // An export someone asks for while this renders takes the place: this render stops and is asked again, so it
  // carries on from its chunks once the export is done (Nov 20: Export sat at 0% behind it on a one-encoder Mac).
  const giveWay = () => {
    if (current.cancelled) return;
    diag.info("playback", `${current.project}: smooth playback gives its place to an export; it carries on after`);
    if (!asked.has(current.project)) asked.set(current.project, current.rev);
    stop(current);
  };
  // `takeTurn`'s second argument is the registry's (ExportRegistry.takeTurn); seams.Exports doesn't name it yet.
  const exports = app.exports as typeof app.exports & { takeTurn?: (ready: (release: () => void) => void, giveWay?: () => void) => { release: (() => void) | null; cancel: () => void } };
  try {
    taken = exports.takeTurn?.((one) => given!(one), giveWay);
  } catch (error) {
    // A registry without turns (a stub's).
    if (!seams.isUnavailable(error)) throw error;
  }
  if (taken === undefined) {
    while (exporting(app) && !current.cancelled) {
      const first = current.waiting === undefined;
      await new Promise<void>((resolve) => {
        const timer = setTimeout(resolve, hooks.waitMs);
        current.waiting = () => {
          clearTimeout(timer);
          resolve();
        };
        if (first) publish(app, current.project);
      });
    }
    current.waiting = undefined;
    return current.cancelled ? null : () => {};
  }
  const { release, cancel } = taken;
  if (release !== null) return release;
  const dropped = new Promise<null>((resolve) => {
    current.waiting = () => {
      cancel();
      resolve(null);
    };
  });
  diag.info("playback", `${current.project}: smooth playback waits for the export rendering`);
  publish(app, current.project);
  const got = await Promise.race([ready, dropped]);
  current.waiting = undefined;
  // Given just as it was cancelled: handed straight back.
  if (got !== null && current.cancelled) {
    got();
    return null;
  }
  if (got !== null) publish(app, current.project);
  return got;
}

export function status(app: App, id: string): Status {
  const live = liveOf(app, id);
  const done = record(app, id);
  const ready = present(app, id, done) ? done : undefined;
  // A save that changed nothing seen (a note, the chat) keeps the render.
  if (live !== null && ready !== undefined && ready.rev !== live.rev && ready.hash === pictureHash(live.project)) ready.rev = live.rev;
  // Not `playback.mp4`: Cloudflare takes a path ending in `.mp4` for a file it may cache, drops a phone's Range and
  // reads the whole render from here before it answers (Dec 9, through the tunnel: a 201 MB script cut took 15 s to
  // start, where the exports' file route started in 1–3 s).
  const url = ready === undefined ? null : `${playbackStream.urlBase(id)}/playback/file?v=${ready.stamp}`;
  // While another revision renders or waits, the file there shows an older
  // picture: no url, so nothing plays it as this one (JJ, Nov 2: "I've made
  // changes to the window screen rather than the paper, but on the screen, it
  // still shows the paper thing": the status gave the new rev with the old file).
  const none = { hls: null, hls_start_frame: null, project_rev: live?.rev ?? null };
  if (running?.project === id && running.resting === true) return { state: "waiting", rev: running.rev, progress: 0, url: running.rev === ready?.rev ? url : null, error: null, stream: false, note: "preview", ...none };
  if (running?.project === id && running.waiting !== undefined) return { state: "waiting", rev: running.rev, progress: 0, url: running.rev === ready?.rev ? url : null, error: null, stream: false, note: "export", ...none };
  if (running?.project === id) {
    const start = running.hlsStart;
    const hls = start === undefined ? none : { ...none, hls: `${playbackStream.urlBase(id)}/playback/live.m3u8?rev=${running.rev}&from=${start}`, hls_start_frame: start };
    return { state: "rendering", rev: running.rev, progress: running.progress, url: running.rev === ready?.rev ? url : null, error: null, stream: true, note: running.preparing === true ? "preparing" : null, ...hls };
  }
  if (asked.has(id)) return { state: "waiting", rev: asked.get(id)!, progress: 0, url: asked.get(id) === ready?.rev ? url : null, error: null, stream: false, note: null, ...none };
  if (ready !== undefined) return { state: "ready", rev: ready.rev, progress: 1, url, error: null, stream: ready.key === undefined, note: null, ...none };
  const lost = failed.get(id);
  if (lost !== undefined) return { state: "failed", rev: lost.rev, progress: 0, url: null, error: lost.error, stream: false, note: null, ...none };
  return { state: "none", rev: null, progress: 0, url: null, error: null, stream: false, note: null, ...none };
}

function publish(app: App, id: string): void {
  subjectOf(id).said(app, id, status(app, id));
}

/**
 * Renders project `id` as it is now, unless the file already shows it. A
 * render of an older revision stops (its chunks are kept for this one); one
 * of another project stops too (the viewer moved on).
 */
export function request(app: App, id: string, frame?: number, viewer?: Viewer): Status {
  const live = liveOf(app, id);
  if (live === null) throw notFound("no such project");
  const hash = pictureHash(live.project);
  const done = record(app, id);
  if (present(app, id, done) && done.hash === hash) {
    done.rev = live.rev;
    return status(app, id);
  }
  if (running !== null && running.project === id && running.hash === hash) return status(app, id);
  // Someone else watches what renders now: this waits first in line behind it, the rest of the line kept. Else what
  // renders stops, and the line goes but for other viewers' asks, which keep their places ahead of this one.
  const behind = running !== null && running.project !== id && watchingOther(running, viewer);
  const line = [...asked].filter(([one]) => one !== id);
  const others = line.filter(([one]) => viewer !== undefined && askers.has(one) && askers.get(one) !== viewer);
  asked.clear();
  if (!behind) for (const [one, rev] of others) asked.set(one, rev);
  asked.set(id, live.rev);
  if (behind) for (const [one, rev] of line) asked.set(one, rev);
  for (const one of askers.keys()) if (!asked.has(one)) askers.delete(one);
  if (viewer !== undefined) askers.set(id, viewer);
  else askers.delete(id);
  if (behind) diag.info("playback", `${id}: smooth playback waits behind ${running!.project}'s, which someone else is watching`);
  if (frame !== undefined && Number.isFinite(frame) && frame >= 0) {
    focus.set(id, Math.floor(frame));
    // The viewer plays live from here until the render's chunk lands: its proxies read ahead from the playhead.
    if (isEdit(id)) void prefetchProject(app, id, Math.floor(frame)).catch(() => {});
  }
  if (running === null) void next(app);
  else if (!behind) stop(running);
  publish(app, id);
  return status(app, id);
}

/** Stops a render, or its wait for a place. */
function stop(current: Running): void {
  current.cancelled = true;
  current.stop.abort();
  current.job?.cancel();
  current.waiting?.();
}

// Memory nearly out: a render under way stops and is asked again, as when it gives way to an export (`giveWay`); it
// waits for its place until memory comes back (export_capacity.ts), then carries on from its chunks.
memory.whenShort("smooth playback's render", (why) => {
  const current = running;
  if (why !== "tight" || current === null || current.cancelled || current.job === null) return false;
  diag.info("playback", `${current.project}: smooth playback stops while memory is nearly out; it carries on after`);
  if (!asked.has(current.project)) asked.set(current.project, current.rev);
  stop(current);
  return true;
});

/** Asked in the background (an agent's turn over, a watched script's revision): queued behind what's asked, never stopping a render or dropping an ask. */
export function requestQuietly(app: App, id: string): void {
  const live = liveOf(app, id);
  if (live === null) return;
  if (isEdit(id) && !editWanted(id, live.project)) return;
  const hash = pictureHash(live.project);
  const done = record(app, id);
  if (present(app, id, done) && done.hash === hash) return;
  if (running !== null && running.project === id && running.hash === hash) return;
  if (!asked.has(id)) asked.set(id, live.rev);
  if (running === null) void next(app);
}

/** Whether an edit is rendered after its agent's turn: not one Edit.app's window draws, nor a long one. */
function editWanted(id: string, project: Project): boolean {
  // Drawn by Edit.app's window: it plays the edit live on its own clock, and a render here would only take the
  // encoder from the exports (the Nov 8 audit's finding 4).
  if (player.isNative(id)) return false;
  // A long edit is not auto-rendered on the team's Macs after every turn (a
  // 29-minute 1080p render encoding in the background on 16 GB made the Mac
  // laggy, nightly-50); the viewer's own ask still renders it when watched.
  const seconds = duration(project) / fps(project);
  if (seconds > AUTO_RENDER_MAX_SECONDS) {
    diag.info("playback", `${project.name}: not auto-rendering ${Math.round(seconds / 60)} minutes of smooth playback after a turn; it renders when watched`);
    return false;
  }
  return true;
}

async function next(app: App): Promise<void> {
  if (running !== null) return;
  const first = asked.entries().next();
  if (first.done === true) return;
  const [id] = first.value;
  const live = liveOf(app, id);
  if (live === null) {
    asked.delete(id);
    return void next(app);
  }
  const project = live.project;
  asked.delete(id);
  askers.delete(id);
  const current: Running = { project: id, rev: live.rev, hash: pictureHash(project), progress: 0, job: null, cancelled: false, stop: new AbortController(), started: Date.now() };
  running = current;
  failed.delete(id);
  publish(app, id);
  const started = performance.now();
  try {
    // Its record and file live here whichever way it's found or made.
    fs.mkdirSync(join(app.store.cacheDir(), "playback"), { recursive: true });
    const key = cloudKey(id, current.hash);
    // A render of this very picture in R2 is played as it is: opened on a new Mac, it plays at once. A script's cut
    // isn't put there or looked for.
    let found = false;
    if (isEdit(id) && (await hooks.inCloud(key))) {
      current.key = key;
      found = true;
    } else {
      // No render until the preview has rested: its cell cuts and encoding
      // otherwise pull the same link (and CPU) the viewer is waiting on.
      current.resting = true;
      publish(app, id);
      const rested = await hooks.waitForRest(() => current.cancelled);
      // Nor while a play is on, the page's or Edit.app's window's (kenobi, Nov 17: two of its chunks ran through a
      // cold play's first 30 s).
      const idle = rested && (await playing.whenIdle(() => current.cancelled));
      current.resting = false;
      if (!idle || current.cancelled) return;
      publish(app, id);
      // Its place among the exports, then the render; given back however it ends.
      const release = await turn(app, current);
      if (release !== null) {
        try {
          // The render this one replaces stays playable for a viewer still on it (a turn's changes swap in when they're ready),
          // unless the one kept from before is the one still watched.
          const before = record(app, id);
          const kept = isFile(previousFile(app, id)) ? previousRecord(app, id)?.rev : undefined;
          if (before !== undefined && before.key === undefined && before.rev !== current.rev && replacesKept(before.rev, kept, watched.get(id))
            && playbackStream.keepPrevious(app, id, file(app, id), previousFile(app, id))) {
            writeAtomic(previousFile(app, id).replace(/\.mp4$/u, ".json"), JSON.stringify(before));
          }
          await render(app, project, current);
        } finally {
          release();
        }
      }
    }
    if (!current.cancelled) {
      const stamp = `${current.hash}-${Date.now().toString(36)}`;
      const before = made.get(id);
      made.set(id, { rev: current.rev, hash: current.hash, stamp, ...(current.key !== undefined ? { key: current.key } : {}), ...(current.heard !== undefined ? { heard: current.heard } : {}) });
      writeAtomic(file(app, id).replace(/\.mp4$/u, ".json"), JSON.stringify(made.get(id)));
      if (current.key !== undefined) {
        fs.rmSync(file(app, id), { force: true });
        const old = before?.key;
        if (old !== undefined && old !== current.key) fs.rmSync(file(app, id).replace(/\.mp4$/u, `.${old.split("/").pop() ?? ""}`), { force: true });
        void fetchLocal(app, id, current.key);
      } else keepRecent(app);
      // The render it replaces in R2 goes from there (another Mac's of this picture is the same key, kept).
      if (before?.key !== undefined && before.key !== key) void cloud.remove([before.key]).catch(() => {});
      const frames = duration(project);
      const how = found ? "found in the cloud" : "rendered here";
      diag.info("playback", `${project.name}: smooth playback of ${frames} frames ${how} in ${diag.human(performance.now() - started)}`);
    }
  } catch (error) {
    if (!current.cancelled) {
      const message = diag.messageOf(error);
      failed.set(id, { rev: current.rev, error: message });
      diag.warn("playback", `${project.name}: smooth playback couldn't render: ${message}`);
    }
  } finally {
    // Only its own place given back (a test's `resetForTests` may have taken it from a render stuck in the engine).
    if (running === current) running = null;
    publish(app, id);
    void next(app);
  }
}

/** Tests: as a fresh run, whatever a test before left rendering (stopped, its place taken from it). */
export function resetForTests(): void {
  if (running !== null) stop(running);
  running = null;
  for (const map of [made, failed, asked, askers, focus, watched, readers]) map.clear();
}

/** The render's export: the project's own size (the chunked encoder takes no other), smallest quality, with sound. */
function playbackOptions(): ExportOptions {
  return {
    ...native().exportDefaults(),
    format: "h264",
    range: null,
    shape: "original",
    fill: "black",
    size: null,
    fps: null,
    quality: "small",
    target_mb: null,
    hardware: true,
    wait_for_smoothing: false,
    audio: true,
    loudness: null,
    chapters: [],
  };
}

async function render(app: App, project: Project, current: Running): Promise<void> {
  const output = file(app, project.id);
  const edit = isEdit(project.id);
  if (edit) await seams.cloudMedia.restoreStills(app, project);
  if (current.cancelled) return;
  const options = playbackOptions();
  // Its own chunk folder and file, so the real export's are never touched. The project as JSON for the engine, here
  // (37 ms for the longest real edit on mandalorian, Nov 21): said, so a hold of the thread here names itself.
  thread.note(`smooth playback: ${project.name} as JSON for its render`);
  const playable = edit ? missingMedia.playable(app.store.home, project) : project;
  const own = { ...playable, id: `${project.id}.playback` };
  const input = { json: jsonForSerde(own) };
  // Planned by reference to the revision it renders, and kept (exports.ts `planExport`, Nov 21): sent as JSON, the
  // plan alone kept the server's thread for a fifth of a second on a long edit. Its own id names only its chunks.
  // Either way off the thread where it can be: the encoders listed first (a process's first plan ran FFmpeg on the
  // thread for them, 0.7 s on mandalorian), and one sent as JSON planned on the addon's pool (`planOffThread`).
  await encodersListed();
  if (current.cancelled) return;
  thread.note(`smooth playback: planning ${project.name}'s render`);
  // A script's cut isn't a revision the addon holds: sent as JSON.
  const { plan } = edit && playable === project ? planExport(project, options, current.rev) : await planOffThread(input, options);
  if (current.cancelled) return;
  if (plan.end <= plan.start) throw new ApiError(400, "nothing on the timeline to play");
  current.heard = plan.audio;
  // The proxies it reads, cut to this Mac first as an export's originals are
  // (export_excerpts.ts): AVFoundation reads them, where FFmpeg read each clip
  // again over this server's preview URL (Nov 3: the 16-Year-Old rendered at 48 fps).
  // Footage whose whole copy is here already (the players' own, local_previews.ts) is read from it, all of it one
  // excerpt; the rest cut straight from R2, never through this server (cloud_media.ts `renderExcerpts`).
  current.preparing = project.media.some((media) => {
    const key = media.kind === "video" ? playbackKey(media.path) : null;
    return key !== null && !isFile(localPath(app.store.cacheDir(), key));
  });
  publish(app, project.id);
  const excerpts = await seams.cloudMedia.renderExcerpts(own, plan.start, plan.end, app.store.cacheDir(), () => current.cancelled, { atOnce: PLAYBACK_CELLS_AT_ONCE, behindViewer: true, restMaxMs: 60_000, signal: current.stop.signal }).catch((error: unknown) => {
    // Stopped for a newer revision: nothing went wrong (JJ's Mac, Nov 5: 15 such warnings in a day).
    if (!current.cancelled) diag.warn("playback", `${project.name}: its proxies are read over the preview URL (${diag.messageOf(error)})`);
    return [];
  });
  // Its sound from copies on this Mac, as an export's, never decoded over the network (playbackSounds).
  // Said as it goes (the first tenth of the progress): never a long wait at 0.
  const sounds = plan.audio ? await playbackSounds(project, plan.start, plan.end, app.store.cacheDir(), () => current.cancelled, current.stop.signal, (done, total) => {
    current.progress = PREPARING_SHARE * (total > 0 ? done / total : 1);
    publishSoon(app, project.id);
  }) : {};
  current.preparing = false;
  current.progress = PREPARING_SHARE;
  if (current.cancelled) return;
  const unpin = exportExcerpts.pin(excerpts.map((one) => one.path));
  // The viewer's playhead's chunk first, then on from there (the viewer plays each as it lands).
  const at = focus.get(project.id);
  focus.delete(project.id);
  let job: ExportJob;
  // Stopped when it stands still, and never waited on for ever once stopped (exports.ts EngineWatch, Nov 20): it holds
  // an export's place, and a render stuck in the engine held it, and every export behind it, until Edit quit.
  const watch = new EngineWatch(`${project.name}'s smooth playback`, () => current.cancelled);
  try {
    job = native().ExportJob.start({ project: input, options, plan: at === undefined ? plan : { ...plan, focus: at }, output, cacheDir: app.store.cacheDir(), sounds, excerpts, background: true }, (progress) => {
      const whole = PREPARING_SHARE + (1 - PREPARING_SHARE) * progress;
      if (whole !== current.progress) watch.move();
      current.progress = whole;
      findPlayable(app, current, at ?? 0);
      publishSoon(app, project.id);
    });
  } catch (error) {
    unpin();
    throw error;
  }
  current.job = job;
  if (current.cancelled) job.cancel();
  let how: "ended" | "abandoned";
  try {
    how = await watch.wait(job);
  } catch (error) {
    if (current.cancelled) return;
    if (watch.stalled) throw new Error("its render stopped moving; it's made again when watched");
    throw error;
  } finally {
    unpin();
  }
  if (current.cancelled) return;
  if (how === "abandoned" || watch.stalled) throw new Error("its render stopped moving; it's made again when watched");
}

/** Whether the chunk holding frame `from` can be played yet (its HLS playlist's first): looked at once a second at most, until it can. */
function findPlayable(app: App, current: Running, from: number): void {
  if (current.hlsStart !== undefined || current.cancelled || Date.now() - (current.hlsLooked ?? 0) < 1000) return;
  current.hlsLooked = Date.now();
  const first = playbackStream.playable(app, current.project, file(app, current.project), current.heard ?? true, current.started, from)?.chunks[0];
  if (first === undefined) return;
  current.hlsStart = first.start;
  publish(app, current.project);
}

/** Only the KEEP renders made last stay; the others' files go (their next render starts over). */
function keepRecent(app: App): void {
  const dir = join(app.store.cacheDir(), "playback");
  let names: string[] = [];
  try {
    // A kept previous render (keepPrevious) isn't one of the renders kept: it goes with its project's.
    names = fs.readdirSync(dir).filter((name) => name.endsWith(".mp4") && !name.includes(".partial") && !name.endsWith(".previous.mp4"));
  } catch {
    return;
  }
  const dated = names.map((name) => {
    try { return { name, at: fs.statSync(join(dir, name)).mtimeMs }; } catch { return { name, at: 0 }; }
  }).sort((a, b) => b.at - a.at);
  // Edits' and scripts' each kept by their own count.
  const gone = [...dated.filter(({ name }) => isEdit(name)).slice(KEEP), ...dated.filter(({ name }) => !isEdit(name)).slice(KEEP_SCRIPTS)];
  for (const { name } of gone) {
    for (const gone of [name, name.replace(/\.mp4$/u, ".json"), name.replace(/\.mp4$/u, ".previous.mp4"), name.replace(/\.mp4$/u, ".previous.json"), name.replace(/\.mp4$/u, ".previous.manifest.json"), name.replace(/\.mp4$/u, ".cuts.json")]) fs.rmSync(join(dir, gone), { force: true });
    for (const [id] of made) if (file(app, id).endsWith(`/${name}`)) made.delete(id);
  }
}

let soon: ReturnType<typeof setTimeout> | undefined;
/** Progress at most twice a second. */
function publishSoon(app: App, id: string): void {
  if (soon !== undefined) return;
  soon = setTimeout(() => {
    soon = undefined;
    publish(app, id);
  }, 500);
}

/**
 * How long an agent's turn has been over before its edit is made smooth (a
 * follow-up turn may start meanwhile), whether R2 has a render at a key, and
 * how often a wait for an export looks again. Tests change them.
 */
export const hooks = {
  afterTurnMs: 45_000,
  /** How often a render waiting on an export looks again, with a registry that has no turns (ms). */
  waitMs: 10_000,
  inCloud: async (key: string): Promise<boolean> => cloud.enabled() && (await cloud.head(key).catch(() => null)) !== null,
  /** Until the preview rests (no viewer miss on R2 for `cloud_blocks.viewerHooks.restMs`); false when stopped. Tests replace it. */
  waitForRest: (stop: () => boolean): Promise<boolean> => cloudBlocks.waitForViewerRest(stop),
};

/**
 * Follows exports (a registry without turns: a render waiting for one looks
 * again when it ends). And the agent: when its turn is over (and no follow-up has started), the
 * edit is made smooth by itself, so it plays smoothly when someone opens it
 * (the user, Oct 31: "too many loading frame issues… the biggest issue"; a
 * 40-minute edit was only rendered once someone sat watching it): here, behind
 * any export. Never on a trial server.
 */
export function start(app: App): void {
  const turns = new Map<string, number>();
  app.store.subscribe((event) => {
    // Each save's revision, said in a few bytes (`project_rev`): the project's own event is the whole project.
    if (event.type === "project" && typeof event.id === "string") {
      publish(app, event.id);
      return;
    }
    if (event.type === "agent" && event.event === "status" && typeof event.project === "string" && process.env.EDIT_TRIALS !== "1") {
      // A sub-agent's turns (the fresh-eyes pass, `<project>~review`) are the project's: it's rendered after them.
      const project = event.project.split("~")[0]!;
      const turn = (turns.get(project) ?? 0) + 1;
      turns.set(project, turn);
      if (event.running !== false) return;
      setTimeout(() => {
        if (turns.get(project) !== turn || app.store.get(project) === null) return;
        requestQuietly(app, project);
      }, hooks.afterTurnMs).unref?.();
      return;
    }
    if (event.type !== "export") return;
    if (event.state !== "running" && event.state !== "queued") void next(app);
  });
}

/** What playback_stream.ts serves for revision `rev` of `id`: the render under way, or the one made, when it's that revision's and made here; noted as watched. */
const lookup: playbackStream.Lookup = (app, id, rev, viewer) => {
  const found = served(app, id, rev);
  if (found !== null) {
    const now = Date.now();
    if (viewer !== undefined) readers.set(id, (readers.get(id) ?? new Map<Viewer, number>()).set(viewer, now));
    const seen = watched.get(id) ?? new Map<number, number>();
    for (const [one, at] of seen) if (now - at > WATCHED_MS) seen.delete(one);
    watched.set(id, seen.set(rev, now));
  }
  return found;
};

function served(app: App, id: string, rev: number): ReturnType<playbackStream.Lookup> {
  const fps = liveOf(app, id)?.project.settings.fps ?? 30;
  if (running?.project === id && running.waiting === undefined && running.rev === rev) return { output: file(app, id), heard: running.heard ?? true, fps, since: running.started };
  const done = record(app, id);
  // The finished render, also while the next renders (a viewer still on it plays on), or the one before it.
  if (present(app, id, done) && done.key === undefined) {
    // A save that changed nothing seen keeps the render (status's rule).
    const live = liveOf(app, id);
    const current = done.rev === rev || (live !== null && live.rev === rev && done.hash === pictureHash(live.project));
    if (current) return { output: file(app, id), heard: done.heard ?? true, fps, since: null };
  }
  const previous = previousRecord(app, id);
  if (previous !== undefined && previous.rev === rev && isFile(previousFile(app, id))) return { output: previousFile(app, id), heard: previous.heard ?? true, fps, since: null, previous: true };
  return null;
}

/** A render's chunk routes under `base` (an edit's under its project; writer/cut_playback.ts's under its script). */
export function streamRoutes(router: Router<App>, base?: string, keyOf?: (id: string) => string, guard?: (app: App, id: string) => void): void {
  playbackStream.routes(router, lookup, (app, id) => liveOf(app, id)?.project.settings.fps ?? 30, (app, id) => file(app, id), base, keyOf, guard);
}

/** The ask's frame, from its body (none: from the start). */
export async function askedFrame(given: Request): Promise<number | undefined> {
  try {
    const body = (await given.json()) as { frame?: unknown };
    if (typeof body.frame === "number") return body.frame;
  } catch {
    // No body: from the start.
  }
  return undefined;
}

/** Who asks: a phone through the tunnel, or this computer's own page. */
export const viewerOf = (door: boolean | undefined): Viewer => (door === true ? "remote" : "here");

/**
 * The finished render of `id` as a file, a range at a time. `v` is the render asked for (status's url): a player
 * reads it a range at a time (the phone's AVPlayer through its tunnel, Dec 9), so a newer render joined meanwhile
 * must never answer its ranges with another file's bytes. The one before is served while it's kept; older than that,
 * 410 says to ask the status again.
 */
export async function servePlayback(app: App, id: string, given: Request): Promise<Response> {
  const done = record(app, id);
  const asked = new URL(given.url).searchParams.get("v");
  if (asked !== null && asked !== done?.stamp) {
    if (previousRecord(app, id)?.stamp === asked && isFile(previousFile(app, id))) {
      const response = serveFile(given, previousFile(app, id));
      response.headers.set("cache-control", "private, max-age=86400");
      return response;
    }
    if (present(app, id, done)) throw new ApiError(410, "a newer smooth playback replaced this one: ask for it again");
  }
  if (!present(app, id, done)) throw notFound("no smooth playback yet");
  if (done.key !== undefined) {
    const here = localCopy(app, id, done.key);
    if (here !== null) {
      const response = serveFile(given, here);
      response.headers.set("cache-control", "private, max-age=86400");
      return response;
    }
    const streamed = await streamFromCloud(given, { proxy: done.key }, "proxy");
    if (streamed === null) throw new ApiError(503, "smooth playback needs Edit's cloud connection");
    return streamed;
  }
  const response = serveFile(given, file(app, id));
  // Each render is a new address (`v`), so a version may be kept.
  response.headers.set("cache-control", "private, max-age=86400");
  return response;
}

export function routes(router: Router<App>): void {
  streamRoutes(router);
  router
    .get("/api/projects/{id}/playback", ({ app, params }) => json(status(app, params.id ?? "")))
    // The edit's sections as the desktop's timeline band shows them (edit-core's sections.rs: Intro 1/2, B-roll, Story,
    // Outro, worked out from where the script's blocks sit), for a phone's player: frames of the timeline, which a
    // render's frames are (it plays the whole edit from frame 0). `rev` says which revision; a render's `rev` may lag it.
    .get("/api/projects/{id}/sections", ({ app, params }) => {
      const live = app.store.get(params.id ?? "");
      if (live === null) throw notFound("no such project");
      const found = native().sections({ json: jsonForSerde(live.project) });
      // A render covers the in to out points when they're set (export.rs `plan`): its frame 0 is this timeline frame.
      const { mark_in: markIn, mark_out: markOut } = live.project;
      const duration = live.project.clips.reduce((end, clip) => Math.max(end, clip.start + clip.duration), 0);
      const first = markIn == null && markOut == null ? 0 : Math.min(Math.max(markIn ?? 0, 0), Math.max(duration - 1, 0));
      const last = markOut == null ? duration : Math.min(markOut + 1, duration);
      return json({
        rev: live.rev,
        fps: live.project.settings.fps,
        render_start_frame: last > first ? first : 0,
        sections: found.parts.map((part) => ({ label: part.label, kind: part.kind, start_frame: part.start, end_frame: part.end })),
      });
    })
    .post("/api/projects/{id}/playback", async ({ app, params, request: given, door }) => json(request(app, params.id ?? "", await askedFrame(given), viewerOf(door))))
    .get("/api/projects/{id}/playback/file", ({ app, params, request: given }) => servePlayback(app, params.id ?? "", given))
    // The address before Dec 9, for a page still holding one.
    .get("/api/projects/{id}/playback.mp4", ({ app, params, request: given }) => servePlayback(app, params.id ?? "", given));
}
