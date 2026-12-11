// Footage of cloud projects: originals and playback proxies live on R2.
// Browser playback forwards ranges without a disk copy. Native tools read a
// credential-free loopback input backed by the same ranges; media keys use
// the immutable cloud object, independent of this machine's port.
// Images and compact analysis can be cached locally. Proxies made here are
// temporary upload inputs and are removed only after upload acknowledgement.
//
// Cloud mode is on when `cloud.enabled()` (a relay token is set); without it
// nothing here runs and media work as before.
//
// Sources (the keys of Convex's footage registry, `edit:getMedia` /
// `putMedia`, one record per thing on R2, shared by every project and
// machine, so nothing is uploaded or encoded twice):
// - `drive:<file id>`: a Google Drive file, whole.
// - `drive:<file id>#<start ms>-<end ms>`: an excerpt of one (a script uses
//   minutes of hours of footage): `start` is the keyframe it begins on, both
//   in whole milliseconds of the Drive file.
// - `sha256:<hex>`: a file from a disk (added files, browser uploads,
//   voice-over takes, library sounds, stills), by its content.
// - `youtube:<video id>` and `youtube:<video id>#<start ms>-<end ms>`: a
//   YouTube video (downloaded here with yt-dlp, `youtube.ts`) and its
//   excerpts, as Drive's; keys `edit/{originals,excerpts,proxies,analysis}/youtube/<id>/…`.
//
// R2 keys (all under `edit/`):
// - `edit/originals/drive/<file id>/<name>` and `edit/originals/sha256/<hex>/<name>`:
//   full-quality originals, as they came.
// - `edit/excerpts/drive/<file id>/<start ms>-<end ms>.<ext>`: full-quality
//   excerpts (picture copied, sound AAC 192k: what `script.cut` makes).
// - `edit/proxies/drive/<file id>.mp4`, `edit/proxies/drive/<file id>/<start ms>-<end ms>.mp4`,
//   `edit/proxies/sha256/<hex>.mp4`: proxies (the addon's `makeCloudProxy`:
//   ≤1080p H.264 at 4 Mbit/s with half-second keyframes, no B-frames, BT.709,
//   AAC 160k stereo; ~31 MB a minute). The proxy is also the media's preview
//   (linked, not encoded again) and what transcription, the watcher, frame
//   grabs and the agent's looks read.
// - `edit/analysis/<source path>/<file>`: analysis that costs money to redo
//   (transcript, faces, seats, the watcher's answers), beside the source.
//
// Sounds and pictures (no proxy needed: they're small) keep their own file as
// `path`, and their `proxy` is the original's key.
//
// This machine's copy of a key is `<cache>/cloud/<key without edit/>`
// (`localPath`), so another machine finds (or fetches) the same file in its
// own cache for images; video and sound stream. `ensureLocal` prepares
// playback metadata and shared analysis. Exports read originals (`forExport`);
// other renders read the preview's copy here or R2's, never the preview path (`renderExcerpts`).
// Scratch files (an excerpt between cutting and uploading) live in
// `<cache>/cloud/tmp` and are removed when done or failed.
//
// Fixed while porting (not in the Rust): when a media's `path` becomes its
// proxy (an upload made here: `importLocal` of a file analysed before, or the
// backfill of one), its analysis stayed under the original's cache key, so
// the transcript, the watcher's answers, faces and seats it had paid for were
// orphaned. `carryAnalysis` copies them to the proxy's cache folder (the
// watcher's answers with the old key named in `watch/keys.json`, which the
// watcher reads: its answers are named by the media key), and the next
// `shareAnalysis` puts them in the cloud.

import * as fs from "node:fs";
import { createHash, randomUUID } from "node:crypto";
import { serving, type Router } from "./http/router.ts";

import type { App } from "./app.ts";
import * as cloudBlocks from "./cloud_blocks.ts";
import * as localFirst from "./local_first.ts";
import * as localPreviews from "./local_previews.ts";
import * as masters from "./masters.ts";
import * as playing from "./playing.ts";
import * as storage from "./storage.ts";
import * as exportExcerpts from "./export_excerpts.ts";
import * as filePins from "./file_pins.ts";
import { prepLine } from "./export_prep.ts";
import * as speeds from "./export_speeds.ts";
import { openedTimes } from "./opened.ts";
import * as mp4 from "./mp4_index.ts";
import * as pieces from "./proxy_pieces.ts";
import * as cloud from "./cloud.ts";
import * as effectCloud from "./effect_cloud.ts";
import { PLAYBACK_ROUTE, playbackKey, playbackPath } from "./cloud_playback.ts";
import * as diag from "./diag.ts";
import * as trace from "./trace.ts";
import * as encoder from "./encoder.ts";
import * as log from "./hearing_log.ts";
import * as sharedWords from "./shared_words.ts";
import { serveFile } from "./http/files.ts";
import * as endpoints from "./endpoints.ts";
import { copyFile, ioMessage, nextFileId, nowMs, writeAtomic } from "./files.ts";
import { NoRoom } from "./failure.ts";
import { isBug } from "./guard.ts";
import * as jobs from "./jobs.ts";
import * as steps from "./import_steps.ts";
import { forgetKeyVerdict, keyIsThere, mediaHooks, mediaKey } from "./media.ts";
import { Semaphore } from "./semaphore.ts";
import * as finished from "./finished.ts";
import * as wake from "./wake.ts";
import * as youtube from "./youtube.ts";
import * as posts from "./posts.ts";
import type { Clip, Media, Probe, Project } from "./model.ts";
import { native, type ExportExcerpt } from "./native/index.ts";
import { canonical, extension, fileStem, isFile, join, parent } from "./paths.ts";
import { libraryKindOf, mediaOf } from "./project.ts";
import { charCount, debugStr, takeChars, trim } from "./rust.ts";
import * as seams from "./seams.ts";
import type { Excerpt, Made, Original, Originals } from "./seams.ts";
import * as tools from "./tools.ts";
import { stableStringify } from "./stable.ts";
import { serialize, type Transcript } from "./transcribe.ts";
import { THIS_MACHINE } from "./machine.ts";
import { agentView, NotHeldHere, type Background } from "./store.ts";

/**
 * A media's cloud proxy: footage's from the addon (the preview's picture and
 * the sound); a sound-only file's is its sound alone, 160 kbit/s AAC in an
 * MP4 (Serial Predator's Tarrytown_PD_call.m4a failed its import: "only
 * footage gets a cloud proxy").
 *
 * Held on the hardware encoder while it runs (encoder.ts). From a file on this
 * disk it's bounded by `LIMITS.proxy` (import_steps.ts): past it the step fails,
 * saying whether an export or another encode had the encoder too (then the file
 * waits for it to be free instead of failing). Read over the network (a presigned
 * URL) it runs for as long as its output grows (`whileMoving`: stopped only after
 * five minutes with nothing new, the time a lid was shut given back), as cuts over
 * the network do (honest council change 5a, Nov 21): a 1.2 GB recording read at
 * ~1 Mbit/s needs about 2.7 hours, and a limit of at most 55 minutes stopped it
 * every time while the encode, which can't be stopped, kept reading R2 beside each
 * retry. It's made under a name of its own and moved to `out` only when a step
 * still waiting on it sees it finish: one that answers late, with nobody waiting,
 * never leaves a file a retry takes as made.
 */
export async function makeProxy(source: string, probe: Probe, out: string): Promise<void> {
  const what = "Making the footage's proxy";
  let one: Making | undefined;
  const work = async (signal: AbortSignal) => {
    const running = proxiesMaking.get(out);
    if (running !== undefined) diag.info("cloud", `${out}: its proxy's encode from an earlier try is still going (it can't be stopped), so it's waited on rather than started again beside it`);
    const mine = (one = running ?? startProxy(source, probe, out, signal));
    mine.waiting += 1;
    try {
      await mine.made;
      // Stopped meanwhile: what it wrote goes (`leftBehind`), never taken as made.
      if (signal.aborted) return;
      // Another step waiting on the same encode moved it into place first: made (failing here, its caller removed it, Nov 21 audit).
      if (mine.moved && isFile(out)) return;
      if (!isFile(mine.temp)) throw new Error(probe.kind === "audio" ? "the sound's proxy wasn't made" : "the proxy wasn't made");
      fs.renameSync(mine.temp, out);
      mine.moved = true;
    } finally {
      mine.waiting -= 1;
      leftBehind(mine);
    }
  };
  if (!/^https?:\/\//u.test(source)) {
    await steps.encoding(what, steps.LIMITS.proxy(probe.duration), work);
    return;
  }
  // Its turn on the encoder first, as any background encode's (encoder.ts): it can't be stopped once going.
  const hold = await encoder.turn(what);
  try {
    await steps.whileMoving(what, () => (one === undefined ? 0 : writtenBy(one.temp)), work);
  } finally {
    hold.release();
  }
}

/** A proxy encode under way: where it writes, when it ends, and how many steps wait on it now. */
interface Making {
  temp: string;
  made: Promise<void>;
  waiting: number;
  settled: boolean;
  /** Moved to its output by a step that waited on it. */
  moved: boolean;
}

/**
 * The addon's proxy encodes under way, by their output (Nov 21): it can't be stopped, so a retry of a step that was
 * stopped waits on the one still running instead of starting a second beside it, reading the same file from R2 twice
 * over a slow line. The sound's own FFmpeg is stopped with its step, so it's never kept here.
 */
const proxiesMaking = new Map<string, Making>();

function startProxy(source: string, probe: Probe, out: string, signal: AbortSignal): Making {
  const temp = out.replace(/(\.[^./]+)?$/, (ext) => `.making-${process.pid}-${nextFileId()}${ext}`);
  const made =
    probe.kind !== "audio"
      ? native().makeCloudProxy(source, probe, temp)
      : tools
          .run([
            tools.ffmpeg(), "-hide_banner", "-nostdin", "-v", "error", "-y",
            "-protocol_whitelist", tools.protocols(source), ...tools.urlArgs(source),
            "-i", source, "-vn", "-c:a", "aac", "-b:a", "160k", "-ac", "2", "-f", "mp4", temp,
          ], { signal })
          .then(
            () => undefined,
            (error: unknown) => {
              throw new Error(`the sound's proxy: ${diag.scrub(diag.messageOf(error))}`);
            },
          );
  const one: Making = { temp, made, waiting: 0, settled: false, moved: false };
  const settle = () => {
    one.settled = true;
    if (proxiesMaking.get(out) === one) proxiesMaking.delete(out);
    leftBehind(one);
  };
  made.then(settle, settle);
  if (probe.kind !== "audio") proxiesMaking.set(out, one);
  return one;
}

/** An encode that ended with no step waiting on it any more: what it wrote goes. */
function leftBehind(one: Making): void {
  if (one.settled && one.waiting === 0) fs.rmSync(one.temp, { force: true });
}

/**
 * What an encode writing `temp` has written so far: the file itself, or the engine's own partial beside it (media.rs
 * `make_cloud_proxy` writes `<stem>.<pid>-<n>.partial.mp4` and renames it at the end), so a step watching it sees it
 * grow. A listing of one folder every few seconds.
 */
function writtenBy(temp: string): number {
  const dir = parent(temp);
  const name = temp.slice((dir?.length ?? -1) + 1);
  const stem = `${name.replace(/\.[^.]+$/u, "")}.`;
  let total = 0;
  try {
    for (const entry of fs.readdirSync(dir ?? ".")) if (entry === name || entry.startsWith(stem)) total += sizeOf(join(dir ?? ".", entry));
  } catch {
    return total;
  }
  return total;
}

export { isLocalCopy } from "./media.ts";
export type { Made, Original } from "./seams.ts";

const HOUR = 3600;
/** Proxies fetched at once. */
const PARALLEL = 3;
/** Analysis files fetched at once per source (each a few KB). */
const ANALYSIS_AT_ONCE = 8;
/** How long the shared-analysis fetch waits for the viewer to rest before going anyway (ms). */
const ANALYSIS_REST_MAX_MS = 60_000;
const playbackPorts = new Map<string, number>();
const previewPath = (cache: string, key: string) => playbackPath(key, playbackPorts.get(cache) ?? 7700);
/** Whether `key` is a local-first working copy's (local_first.ts). */
export const isWorkingKey = (key: string): boolean => localFirst.isWorkingKey(key);
/** A cloud media's `path` here: this server's loopback address of `key` (local_first.ts). */
export const previewOf = previewPath;

/** Install before the store loads projects: native tools read the same cloud ranges as the browser. */
/** Where cloud previews' blocks are kept (cloud_blocks.ts), once playback is configured. */
let playbackBlocks: string | null = null;

/** This Mac's pieced proxies (proxy_pieces.ts): where they're kept and what reads them, by cache. */
const piecesContexts = new Map<string, pieces.Context>();

/** What a pieced proxy's pieces are made from: the original's file while it's on this Mac and unchanged, else R2's. */
function originalFor(cache: string, key: string): Promise<string> {
  const here = localOriginal(cache, key);
  return here !== null ? Promise.resolve(here) : getUrl(key, 6 * HOUR);
}

/** Where `media`'s full-quality picture is read from here: its original on this Mac, else R2's (a presigned URL), else its own file. */
export function originalInput(cache: string, media: Pick<Media, "path" | "cloud">): Promise<string> {
  const key = media.cloud?.original;
  return key !== undefined && key !== "" && cloud.validKey(key) ? originalFor(cache, key) : Promise.resolve(media.path);
}

// ---------------------------------------------------------------------------
// Renders read footage here, or straight from R2, never through this server.
//
// A cloud media's `path` is this server's preview path (`playbackPath`): the
// window's player and the agent's frames read through it. Renders read it the
// same way, so every byte of what's beneath an effect, a smooth-playback render
// and a motion sample went through this server's one thread (Dec 3: four
// Cuffed & Caught renders at once, the server's heap and GC on the edge). The
// path stays as it is (the engine keys chunks, waveforms and analysis by it, so
// nothing made before is made again); the engine is handed excerpts named by
// it instead (export_excerpts.ts): its whole copy here, else its 30 s cells,
// kept here and cut straight from R2. What a render reads (the proxy, an
// original) stays its path's choice: only where the bytes come from changes.
// A pieced proxy (proxy_pieces.ts) has no object in R2 and is still read, and
// cut, through the preview path, as is footage when the cloud can't sign.

/** Where a render reads the bytes behind `media`'s path, and how. */
export type RenderSource = { how: "file" | "here" | "cloud" | "stream"; path: string };

/**
 * Where a render reads `media` from: its own path when that isn't the preview path (`file`: its own file, or an
 * original's URL already), the preview's whole copy on this machine (`here`), else R2's object (`cloud`: a presigned
 * URL, `sign`ed only then), else the preview path itself (`stream`: a pieced proxy, or nothing could sign).
 */
export async function renderSource(cache: string, media: Pick<Media, "path">, sign: (key: string) => Promise<string> = (key) => getUrl(key, 6 * HOUR)): Promise<RenderSource> {
  const key = playbackKey(media.path);
  if (key === null) return { how: "file", path: media.path };
  const here = localPath(cache, key);
  if (isFile(here)) return { how: "here", path: here };
  if (pieces.baseOf(key) !== null || !cloud.enabled()) return { how: "stream", path: media.path };
  try {
    return { how: "cloud", path: await sign(key) };
  } catch (error) {
    diag.warn("cloud", `signing ${key} for a render: ${diag.messageOf(error)}; it's read through the preview path`);
    return { how: "stream", path: media.path };
  }
}

/**
 * What a render of frames `start..end` of `project` reads its cloud footage from (see above): a whole-file excerpt
 * of each preview here, and cells of the rest cut here from R2 (or kept from before). Media read from their own
 * files need none. Pinned by the caller for as long as its render reads them (`exportExcerpts.pin`).
 */
export async function renderExcerpts(
  project: Project,
  start: number,
  end: number,
  cache: string,
  cancelled: () => boolean = () => false,
  options: { atOnce?: number; behindViewer?: boolean; restMaxMs?: number; signal?: AbortSignal; sign?: (key: string) => Promise<string> } = {},
): Promise<ExportExcerpt[]> {
  const { sign, ...cutting } = options;
  const used = new Set(usedMedia(project, start, end));
  const whole: ExportExcerpt[] = [];
  const urls = new Map<string, string>();
  const keys = new Map<string, string>();
  // Each media's source, looked for once and only for a cell that isn't here yet.
  const sources = new Map<string, Promise<RenderSource>>();
  for (const media of project.media) {
    if (media.kind !== "video" || !used.has(media.id)) continue;
    const key = playbackKey(media.path);
    if (key === null) continue;
    const here = localPath(cache, key);
    if (isFile(here)) {
      // Its whole copy, one excerpt, never cut again (V2 Cops Found 3 Bodies' render cut 2 GB of excerpts from copies already here, Nov 15).
      whole.push({ object: exportExcerpts.objectOf(media.path), from: 0, to: exportExcerpts.TO_THE_END, path: here });
      continue;
    }
    urls.set(media.id, media.path);
    keys.set(media.id, key);
  }
  if (urls.size === 0) return whole;
  const reads = async (id: string): Promise<string | null> => {
    const path = urls.get(id);
    if (path === undefined) return null;
    let source = sources.get(id);
    if (source === undefined) {
      source = renderSource(cache, { path }, sign);
      sources.set(id, source);
    }
    return (await source).path;
  };
  const cut = await exportExcerpts.prepare(project, start, end, cache, urls, keys, cancelled, { ...cutting, reads });
  return [...whole, ...cut];
}

/** This Mac's pieced proxies' context (where pieces are kept, how they're made): for native_preview.ts. */
export function piecesHere(cache: string): pieces.Context {
  return piecesContext(cache);
}

function piecesContext(cache: string): pieces.Context {
  let context = piecesContexts.get(cache);
  if (context === undefined) {
    context = pieces.cloudContext(cache, (key) => localPath(cache, key), (key) => originalFor(cache, key), fetchKey, () => false);
    piecesContexts.set(cache, context);
  }
  return context;
}

export function configurePlayback(app: App): void {
  keepHashesIn(join(app.store.home, "hashes.json"));
  playbackPorts.set(app.store.cacheDir(), app.port);
  playbackBlocks = join(app.store.cacheDir(), "cloud", "blocks");
  const cache = app.store.cacheDir();
  // How many whole copies come down beside a play goes by the line's measured speed (cloud_blocks.ts `fillsWhilePlaying`).
  cloudBlocks.laneHooks.downloadBytesPerSecond = () => speeds.read(app.store.home).download_bps ?? null;
  // And the blocks themselves say how fast the line is, whether or not the footage dialog ever showed here.
  cloudBlocks.laneHooks.measured = (bytes, seconds) => speeds.noteDownload(app.store.home, bytes, seconds);
  // A project the editor says is open keeps its footage as work (storage.ts `footageFloor`), as the cleaner keeps it.
  storage.openHooks.isOpen = (id) => Date.now() - (openedTimes(app.store.home)[id] ?? 0) < 10 * 60_000;
  piecesContexts.set(cache, pieces.cloudContext(cache, (key) => localPath(cache, key), (key) => originalFor(cache, key), fetchKey, () => app.exports.localRunning?.() ?? false));
  // A pieced proxy's thumbnails, waveform and censored stretches come from its original: reading the proxy would make every piece.
  mediaHooks.analysisInput = async (source) => {
    const base = pieces.baseOf(playbackKey(source) ?? "");
    if (base === null) return null;
    return originalFor(cache, (await pieces.layoutOf(piecesContext(cache), base)).original);
  };
  // The censor check reads a streamed preview's whole copy here, never the stream (media.ts `censorLater`).
  mediaHooks.censorInput = (source) => {
    const key = playbackKey(source);
    if (key === null || pieces.baseOf(key) !== null) return null;
    return localPreviews.whenHere(key, localPath(cache, key));
  };
  app.store.setMediaResolver((project) => {
    for (const media of project.media) {
      // A picture whose path is another computer's (a project made on another Mac, or on Linux): its copy here,
      // fetched from the cloud if it isn't yet (Instagram Reels opened on Linux, Nov 8: 122 of its pictures were
      // the Mac's /Users/… paths, and render_frame couldn't decode them).
      if (media.kind === "image" && media.cloud != null && !isFile(media.path) && cloud.validKey(media.cloud.original)) {
        const key = media.cloud.original;
        const here = localPath(app.store.cacheDir(), key);
        if (media.path !== here) media.path = here;
        if (!isFile(here)) void fetchKey(key, here).catch((error: unknown) => diag.warn("cloud", `fetching the picture ${media.name}: ${diag.messageOf(error)}`));
        continue;
      }
      if (media.kind === "image" || media.cloud == null) continue;
      const key = streamKey(media.cloud, "proxy");
      if (key === null) continue; // An upload still needs its local source.
      const path = playbackPath(key, app.port);
      if (media.path === path) continue;
      carryAnalysis(app.store.cacheDir(), media.path, path);
      // Small, rebuildable metadata survives the move too; never copy a video.
      const from = app.media.paths(media.path);
      const to = app.media.paths(path);
      for (const name of ["peaks", "thumbs", "thumbsMeta"] as const) {
        if (!isFile(to[name]) && isFile(from[name])) {
          fs.mkdirSync(parent(to[name])!, { recursive: true });
          fs.copyFileSync(from[name], to[name]);
        }
      }
      media.path = path;
    }
  });
}

/**
 * What this module uses of the script package (its seam), here so tests can
 * stand in for it before it lands.
 */
export const scriptParts = {
  safeName: (name: string): string => seams.script.safeName(name),
  clock: (seconds: number): string => seams.script.clock(seconds),
  excerptExtension: (ext: string): string => seams.script.excerptExtension(ext),
  resolve: (file: string, scratch: string) => seams.script.resolve(file, scratch),
  bearerFor: (url: string): Promise<string | null> => seams.script.bearerFor(url),
  durationOf: (path: string): Promise<number> => seams.script.durationOf(path),
  keyframeBefore: (path: string, time: number): Promise<number> => seams.script.keyframeBefore(path, time),
  spans: (ranges: [number, number][], duration: number): [number, number][] => seams.script.spans(ranges, duration),
  cut: (source: string, start: number, to: number, out: string): Promise<void> => seams.script.cut(source, start, to, out),
};

// ---------------------------------------------------------------------------
// The footage registry (Convex, `edit:` functions through the relay).

/** A registry record (`edit:getMedia`). */
export interface Record_ {
  source: string;
  name: string;
  originalKey: string;
  originalReady: boolean;
  proxyKey: string | null;
  proxyReady: boolean;
  size: number;
  duration: number | null;
}

export type { Record_ as Record };

function typeName(value: unknown): string {
  if (typeof value === "boolean") return `boolean \`${value}\``;
  if (typeof value === "number") return Number.isInteger(value) ? `integer \`${value}\`` : `floating point \`${value}\``;
  if (typeof value === "string") return `string ${JSON.stringify(value)}`;
  if (Array.isArray(value)) return "sequence";
  if (value === null) return "null";
  return "map";
}

/** A record as serde reads it (camelCase, every field defaulted); throws serde's complaint. */
export function readRecord(value: unknown): Record_ {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new Error(`invalid type: ${typeName(value)}, expected struct Record`);
  }
  const fields = value as Record<string, unknown>;
  const text = (key: string): string => {
    const given = fields[key];
    if (given === undefined) return "";
    if (typeof given !== "string") throw new Error(`invalid type: ${typeName(given)}, expected a string`);
    return given;
  };
  const flag = (key: string): boolean => {
    const given = fields[key];
    if (given === undefined) return false;
    if (typeof given !== "boolean") throw new Error(`invalid type: ${typeName(given)}, expected a boolean`);
    return given;
  };
  const optionalText = (key: string): string | null => {
    const given = fields[key];
    if (given === undefined || given === null) return null;
    if (typeof given !== "string") throw new Error(`invalid type: ${typeName(given)}, expected a string`);
    return given;
  };
  const number = (key: string): number | null => {
    const given = fields[key];
    if (given === undefined || given === null) return null;
    if (typeof given !== "number") throw new Error(`invalid type: ${typeName(given)}, expected f64`);
    return given;
  };
  if (fields.size === null) throw new Error("invalid type: null, expected f64");
  return {
    source: text("source"),
    name: text("name"),
    originalKey: text("originalKey"),
    originalReady: flag("originalReady"),
    proxyKey: optionalText("proxyKey"),
    proxyReady: flag("proxyReady"),
    size: number("size") ?? 0,
    duration: number("duration"),
  };
}

export function readyProxy(record: Record_ | null): string | null {
  if (record === null) return null;
  const key = record.proxyKey;
  return key !== null && record.proxyReady && cloud.validKey(key) ? key : null;
}

export function readyOriginal(record: Record_ | null): string | null {
  if (record === null) return null;
  return record.originalReady && cloud.validKey(record.originalKey) ? record.originalKey : null;
}

export async function getRecord(source: string): Promise<Record_ | null> {
  const value = await cloud.query("edit:getMedia", { source });
  if (value === null || value === undefined) return null;
  try {
    return readRecord(value);
  } catch (error) {
    throw new Error(`the footage registry answered oddly: ${diag.messageOf(error)}`);
  }
}

/**
 * A folder master the registry doesn't have ready yet: still going up from the Mac that started the edit (Start the
 * edit sends it behind the edit, writer/handoff.ts `nameShared`). Trouble that passes (Nov 21): it was the person's
 * (`NeedsPerson`), so on another Mac the file waited for someone to "finish syncing", and nothing woke it once the
 * upload landed. Now the file waits in the job table and is tried again by itself. Its words read as passing on their
 * own too (failure.ts's PASSING: "network"), since a job keeps only the words across a restart.
 */
export class MasterNotUpYet extends Error {
  override readonly name = "MasterNotUpYet";
  constructor() {
    super("The folder master is still going up over the network from the Mac that started the edit; Edit tries again by itself once it's there.");
  }
}

/** Writer's full-quality folder master, already shared in the registry. */
export async function registeredOriginal(source: string, expectedKey?: string): Promise<Original> {
  if (!/^sha256:[a-fA-F0-9]{64}$/u.test(source)) throw new Error("invalid shared master source");
  const record = await getRecord(source);
  if (record === null || !record.originalReady || !cloud.validKey(record.originalKey)) throw new MasterNotUpYet();
  if (expectedKey !== undefined && record.originalKey !== expectedKey) throw new Error("Writer's folder master does not match its shared original. Sync the script again.");
  return { file: source, source, key: record.originalKey, name: record.name, size: record.size };
}

export async function listRecords(sources: string[]): Promise<Record_[]> {
  const value = await cloud.query("edit:listMedia", { sources });
  const out: Record_[] = [];
  for (const record of Array.isArray(value) ? value : []) {
    if (record === null) continue;
    try {
      out.push(readRecord(record));
    } catch {
      // Skipped, as serde's `.ok()` skips it.
    }
  }
  return out;
}

/** Upserts a record by `fields.source` (a new one needs name, originalKey, size). */
async function putRecord(fields: Record<string, unknown>): Promise<void> {
  await cloud.mutation("edit:putMedia", fields);
}



// ---------------------------------------------------------------------------
// Sources, keys and local copies.

export function driveIdOk(id: string): boolean {
  return id !== "" && id.length <= 200 && /^[A-Za-z0-9_-]+$/.test(id);
}

function millis(seconds: number): number {
  return Math.max(Math.round(seconds * 1000), 0);
}

/** An excerpt's source: of a Drive file id, or of a source (`youtube:<id>`). */
export function excerptSource(file: string, start: number, end: number): string {
  const base = file.includes(":") ? file : `drive:${file}`;
  return `${base}#${millis(start)}-${millis(end)}`;
}

/** A whole source's place in keys: `drive/<id>`, `youtube/<id>`. */
function sourcePath(source: string): string {
  const colon = source.indexOf(":");
  return `${source.slice(0, colon)}/${source.slice(colon + 1)}`;
}

/** The proxy's key for a source (see the notes at the top). */
export function proxyKey(source: string): string | null {
  let key: string;
  const kind = ["drive:", "youtube:", "post:"].find((prefix) => source.startsWith(prefix));
  if (kind !== undefined) {
    const rest = source.slice(kind.length);
    const hash = rest.indexOf("#");
    const id = hash >= 0 ? rest.slice(0, hash) : rest;
    if (kind === "youtube:" && youtube.idOf(`youtube:${id}`) === null) return null;
    // A post's id is its link in base64url (posts.ts).
    if (kind === "post:" && posts.urlOf(`post:${id}`) === null) return null;
    const dir = `edit/proxies/${kind.slice(0, -1)}`;
    key = hash >= 0 ? `${dir}/${id}/${rest.slice(hash + 1)}.mp4` : `${dir}/${id}.mp4`;
  } else if (source.startsWith("sha256:")) {
    key = `edit/proxies/sha256/${source.slice("sha256:".length)}.mp4`;
  } else if (finished.reviewOf(source.split("#")[0]!) !== null) {
    // A finished video of ours: played whole, so one proxy per version.
    const at = finished.reviewOf(source.split("#")[0]!)!;
    key = `edit/proxies/review/${at.project}/${at.version}.mp4`;
  } else {
    return null;
  }
  return cloud.validKey(key) ? key : null;
}

const CONTROL = /^\p{Cc}$/u;

/** A file name fit for a key's last segment (and a file here). */
export function segment(name: string): string {
  const cleaned = [...scriptParts.safeName(name)].filter((char) => !CONTROL.test(char) && char !== "\\" && char !== "/").join("");
  const trimmed = trim(cleaned);
  if (charCount(trimmed) <= 120) return trimmed;
  // Long names keep their extension.
  const ext = extension(trimmed);
  const kept = ext !== null && ext.length + 1 <= 10 ? `.${ext}` : "";
  const stem = trim(takeChars(trimmed, 110));
  return `${stem}${kept}`;
}

/** A file extension fit for a key: letters and digits, else mp4. */
export function extensionOf(name: string): string {
  const ext = extension(name)?.toLowerCase();
  return ext !== undefined && ext !== "" && ext.length <= 8 && /^[a-z0-9]+$/.test(ext) ? ext : "mp4";
}

/** This machine's copy of `key`: `<cache>/cloud/<key without edit/>`. */
export function localPath(cache: string, key: string): string {
  return join(cache, "cloud", key.startsWith("edit/") ? key.slice("edit/".length) : key);
}

/** The cache a scratch folder (`scratchDir`) is in. */
export const cacheOfScratch = (scratch: string): string => scratch.replace(/\/cloud\/tmp\/?$/u, "");

/** `<cache>/cloud/tmp`, for files on their way up; anything left there by a run that died over half a day ago is removed. */
export function scratchDir(cache: string): string {
  const dir = join(cache, "cloud", "tmp");
  try {
    fs.mkdirSync(dir, { recursive: true });
  } catch (error) {
    throw new Error(ioMessage(error));
  }
  let names: string[] = [];
  try {
    names = fs.readdirSync(dir);
  } catch {
    names = [];
  }
  for (const name of names) {
    try {
      if (Date.now() - fs.statSync(join(dir, name)).mtimeMs > 12 * HOUR * 1000) fs.rmSync(join(dir, name), { recursive: true, force: true });
    } catch {
      // Gone already.
    }
  }
  return dir;
}

/** A scratch file's name (removed with `rmSync` when done). */
function scratchFile(dir: string, ext: string): string {
  return join(dir, `${process.pid}-${nowMs()}-${nextFileId()}.${ext}`);
}

/** `text` with every URL replaced: presigned URLs are credentials, never shown or logged. */
export const scrub = diag.scrub;

function getUrl(key: string, lasting: number, signal?: AbortSignal): Promise<string> {
  return cloud.presign(key, "GET", lasting, false, signal);
}

/** Probes the object at a presigned URL (the addon scrubs its errors). */
function probeUrl(url: string): Promise<Probe> {
  return native().probe(url);
}

/** Downloads in progress, by destination: a second ask for the same file waits for the first and finds it. */
const fetching = new Map<string, Promise<void>>();

/** Waits for `pending` or stops waiting as soon as `signal` aborts. */
function raceAbort(pending: Promise<void>, signal: AbortSignal): Promise<void> {
  if (signal.aborted) return Promise.resolve();
  return new Promise<void>((resolve) => {
    const done = () => {
      signal.removeEventListener("abort", done);
      resolve();
    };
    signal.addEventListener("abort", done, { once: true });
    void pending.finally(done);
  });
}

/** A file here with something in it: an empty one is a copy that went wrong, never footage (Nov 23: one stopped a project's exports). */
function hasBytes(path: string): boolean {
  try {
    const stat = fs.statSync(path);
    return stat.isFile() && stat.size > 0;
  } catch {
    return false;
  }
}

/** Downloads `key` to `local` unless it's there already, one download per file at a time. An empty copy here is fetched again, and an empty object refused. */
export async function fetchKey(key: string, local: string, signal?: AbortSignal): Promise<void> {
  if (signal?.aborted) throw new Error("cancelled");
  for (;;) {
    const running = fetching.get(local);
    if (running === undefined) break;
    // Only to wait it out: that fetch's own caller hears how it ended, and this one looks again.
    if (signal === undefined) {
      await running.catch(() => {});
    } else {
      await raceAbort(running.catch(() => {}), signal);
      if (signal.aborted) throw new Error("cancelled");
    }
  }
  if (hasBytes(local)) return;
  fs.rmSync(local, { force: true });
  const job = cloud.download(key, local, undefined, signal);
  fetching.set(local, job);
  try {
    await job;
    if (!hasBytes(local)) {
      fs.rmSync(local, { force: true });
      throw new Error(`${key} is empty in the cloud, so it has to be brought in again`);
    }
    // Counted now, not at the cleaner's next walk (storage.ts's ledger).
    storage.ledger.note(local);
  } finally {
    if (fetching.get(local) === job) fetching.delete(local);
  }
}

/**
 * Where this machine has a cloud original's very file (it was imported from
 * here), so an export reads it from the disk with AVFoundation instead of
 * fetching it from the cloud: a 29-minute subtitled video's sound alone took
 * 3.5 minutes over the network. `<cache>/cloud/local-originals.json`, key →
 * the file, its size and modification time; machine-local, never shared.
 * The user's file is only ever read.
 */
export interface LocalOriginal {
  path: string;
  size: number;
  mtime_ms: number;
  /** When an export last read it (or it was noted): copies Edit downloaded go a few days after. */
  used_ms?: number;
}

function localOriginalsFile(cache: string): string {
  return join(cache, "cloud", "local-originals.json");
}

export function readLocalOriginals(cache: string): Record<string, LocalOriginal> {
  try {
    const value = JSON.parse(fs.readFileSync(localOriginalsFile(cache), "utf8")) as unknown;
    return typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, LocalOriginal>) : {};
  } catch {
    return {};
  }
}

/** Notes that `path` (on this machine) is the original stored at `key`. */
export function rememberLocalOriginal(cache: string, key: string, path: string): void {
  try {
    const stat = fs.statSync(path);
    const known = readLocalOriginals(cache);
    known[key] = { path, size: stat.size, mtime_ms: stat.mtimeMs, used_ms: Date.now() };
    fs.mkdirSync(join(cache, "cloud"), { recursive: true });
    writeAtomic(localOriginalsFile(cache), JSON.stringify(known, null, 1));
  } catch (error) {
    diag.warn("cloud", `couldn't note ${path} as the original of ${key}: ${diag.messageOf(error)}`);
  }
}

/** Replaces the notes (cache_cleanup.ts drops the copies it removes). */
export function writeLocalOriginals(cache: string, known: Record<string, LocalOriginal>): void {
  fs.mkdirSync(join(cache, "cloud"), { recursive: true });
  writeAtomic(localOriginalsFile(cache), JSON.stringify(known, null, 1));
}

/**
 * The file on this machine that is still the original at `key` (same size and
 * modification time), if any; `use`: an export reads it now (noted, so a
 * copy Edit downloaded stays while it's used).
 */
export function localOriginal(cache: string, key: string, use = false): string | null {
  const known = readLocalOriginals(cache);
  const entry = known[key];
  if (entry === undefined || typeof entry.path !== "string") return null;
  try {
    const stat = fs.statSync(entry.path);
    if (!(stat.isFile() && stat.size > 0 && stat.size === entry.size && stat.mtimeMs === entry.mtime_ms)) return null;
  } catch {
    return null;
  }
  if (use) {
    try {
      entry.used_ms = Date.now();
      writeLocalOriginals(cache, known);
    } catch {
      // Only a note.
    }
  }
  return entry.path;
}

/** The SHA-256 of a file, in lowercase hex. */
/**
 * The SHA-256 of the file at `path` (its cloud identity), read whole: off
 * this server's thread, the next 8 MB read while the last is hashed (1.7
 * GB/s from the internal disk; an external drive's own speed, 120 MB/s for
 * a USB disk, where blocking reads froze the server for the 8 minutes of a
 * 54 GB file, Nov 4). One hashed before (same path, size, times and inode)
 * isn't read again.
 */
export async function sha256File(path: string): Promise<string> {
  let stat: fs.Stats;
  try {
    stat = fs.statSync(path);
  } catch (error) {
    throw new Error(ioMessage(error));
  }
  const known = rememberedHash(path, stat);
  if (known !== null) return known;
  const hasher = new Bun.CryptoHasher("sha256");
  let handle: fs.promises.FileHandle;
  try {
    handle = await fs.promises.open(path, "r");
  } catch (error) {
    throw new Error(ioMessage(error));
  }
  try {
    const size = 8 << 20;
    const buffers = [Buffer.allocUnsafe(size), Buffer.allocUnsafe(size)];
    let position = 0;
    let which = 0;
    let reading = handle.read(buffers[0]!, 0, size, 0);
    for (;;) {
      const { bytesRead } = await reading;
      if (bytesRead === 0) break;
      const got = buffers[which]!;
      position += bytesRead;
      which ^= 1;
      reading = handle.read(buffers[which]!, 0, size, position);
      hasher.update(got.subarray(0, bytesRead));
    }
  } catch (error) {
    throw new Error(ioMessage(error));
  } finally {
    await handle.close();
  }
  const hex = hasher.digest("hex");
  rememberHash(path, stat, hex);
  return hex;
}

/** Hashes made on this Mac, by path (`<home>/hashes.json`; configurePlayback says where): a re-import reads nothing. */
let hashFile: string | null = null;
const HASHES_KEPT = 2000;
type Hashed = { size: number; mtimeMs: number; ctimeMs: number; ino: number; hex: string; at: number };

/**
 * The hashes kept, read from their file once and kept here after (Dec 5, #78: the file, up to 2,000 entries, was read
 * and parsed again for every file a review or an import asked the hash of, "parse ← readHashes" in a 17.1 s hold of
 * GET /api/projects/{id}/review). Only this server writes it.
 */
let hashesRead: { file: string; all: Record<string, Hashed> } | null = null;
function readHashes(): Record<string, Hashed> {
  if (hashFile === null) return {};
  if (hashesRead?.file === hashFile) return hashesRead.all;
  let all: Record<string, Hashed> = {};
  try {
    const read = JSON.parse(fs.readFileSync(hashFile, "utf8")) as unknown;
    if (read !== null && typeof read === "object" && !Array.isArray(read)) all = read as Record<string, Hashed>;
  } catch {
    // None kept yet, or unreadable: made again as files are hashed.
  }
  hashesRead = { file: hashFile, all };
  return all;
}

function rememberedHash(path: string, stat: fs.Stats): string | null {
  const one = readHashes()[path];
  return one !== undefined && one.size === stat.size && one.mtimeMs === stat.mtimeMs && one.ctimeMs === stat.ctimeMs && one.ino === stat.ino ? one.hex : null;
}

function rememberHash(path: string, stat: fs.Stats, hex: string): void {
  if (hashFile === null) return;
  const all = readHashes();
  all[path] = { size: stat.size, mtimeMs: stat.mtimeMs, ctimeMs: stat.ctimeMs, ino: stat.ino, hex, at: Date.now() };
  const kept = Object.fromEntries(Object.entries(all).sort((a, b) => b[1].at - a[1].at).slice(0, HASHES_KEPT));
  hashesRead = { file: hashFile, all: kept };
  try {
    writeAtomic(hashFile, JSON.stringify(kept));
  } catch (error) {
    diag.warn("cloud", `keeping the hash of ${path}: ${ioMessage(error)}`);
  }
}

/** Where hashes are kept (null: nowhere, every file read again). */
export function keepHashesIn(file: string | null): void {
  hashFile = file;
  hashesRead = null;
}

function sizeOf(path: string): number {
  try {
    return fs.statSync(path).size;
  } catch {
    return 0;
  }
}

/** The thrown error's text (a bug's thrown on). */
function failure(error: unknown): string {
  if (isBug(error)) throw error;
  return diag.messageOf(error);
}

/**
 * Uploads a local original (unless it's up already) while its proxy is made
 * at `local` (unless it's here already), then uploads the proxy, recording
 * each in the registry as it's done. A proxy made here is removed again when
 * anything fails, so a failure leaves nothing behind.
 */
/**
 * An import's uploads, left to finish after the import answered: the
 * original (when the cloud hasn't it) and the proxy made here (when the
 * cloud hasn't it), then the registry told they're ready.
 */
export interface Upload {
  file: string;
  source: string;
  size: number;
  duration: number;
  originalKey: string;
  uploadOriginal: boolean;
  /** The proxy's key and this machine's copy, when it goes up too. */
  proxy: string | null;
  local: string | null;
  /** `file` is Edit's own copy (a browser upload): removed once it's all up, never before. */
  removeAfter?: boolean;
  /**
   * The original's name, when the import didn't ask the registry (a local-first import: local_first.ts): told with
   * its key once it's up, unless the registry knows the source under another key.
   */
  name?: string;
}

/** Uploads imports left running, by the file imported: whether they all went up. */
const uploading = new Map<string, { key: string; home: string; upload: Upload; done: Promise<boolean>; landed: boolean }>();
/** One at a time, beside whatever else uses the network. */
const uploadSlot = new Semaphore(1);

/**
 * Resolves once the uploads importing `file` started are done (at once when
 * there are none): true when they all went up, false when one failed (it's
 * tried again when Edit starts).
 */
/** The imports' uploads going on now: the file, where it goes, and whether the original goes too. */
export function uploadsNow(): { file: string; originalKey: string; uploadOriginal: boolean; proxy: string | null }[] {
  return [...uploading.values()].map(({ upload }) => ({ file: upload.file, originalKey: upload.originalKey, uploadOriginal: upload.uploadOriginal, proxy: upload.proxy }));
}

/** Whether an upload of `file` is still going (cache_cleanup leaves its copy alone). */
export function uploadingNow(file: string): boolean {
  return uploading.has(file);
}

export function uploaded(file: string): Promise<boolean> {
  return uploading.get(file)?.done ?? Promise.resolve(true);
}

/** The bytes of `file` up so far, by its upload under way now (0 while it waits its turn or isn't going). */
const upSent = new Map<string, number>();
/** Every byte the imports' uploads sent this run, one at a time in their slot: a count that grows while the slot moves. */
let slotSent = 0;

/** How much of `file` is up, by the upload going now (`uploadLater`). */
export function sentOf(file: string): number {
  return upSent.get(file) ?? 0;
}

/**
 * A count that grows while `file`'s upload, or the one ahead of it in the slot, sends bytes (one goes at a time); still
 * while it's put off in the job table or not going at all. What a wait on it (`waitGoingUp`) reads as moving.
 */
export function upMoving(file: string): number {
  return uploading.has(file) ? slotSent + sentOf(file) : 0;
}

/** Waits on `file`'s upload landing, at whichever try (the table's own), by file. */
const landedWaits = new Map<string, Set<{ resolve: () => void; reject: (error: unknown) => void }>>();

/**
 * Resolves once an upload of `file` (`uploadLater`) lands, at this try or a later one the job table starts by itself
 * after putting it off (jobs.ts `putOff`: its passing waits); rejects once it's crossed off because its file is gone.
 * Nothing loops here: what ends the wait is the table's upload. (Nov 21: Script mode's upload behind an import asked
 * every ten minutes for ever and sent it again outside the table.)
 */
export function landed(file: string): Promise<void> {
  return new Promise<void>((resolve, reject) => {
    let waits = landedWaits.get(file);
    if (waits === undefined) landedWaits.set(file, (waits = new Set()));
    waits.add({ resolve, reject });
  });
}

function tellLanded(file: string, error: unknown | null): void {
  const waits = landedWaits.get(file);
  if (waits === undefined) return;
  landedWaits.delete(file);
  for (const wait of waits) {
    if (error === null) wait.resolve();
    else wait.reject(error);
  }
}

/**
 * Removes `file` (Edit's own copy of a browser upload) once its upload is
 * safely in the cloud: now if nothing is uploading it, else when that
 * upload succeeds, here or after a restart. A failed upload keeps it, as
 * the only copy of the original.
 */
export function removeWhenUploaded(file: string): void {
  const running = uploading.get(file);
  if (running === undefined) {
    fs.rmSync(file, { force: true });
    return;
  }
  running.upload.removeAfter = true;
  // Noted with the job, so a restart's retry removes it too (and, its original up already, doesn't send that again).
  jobs.begin(running.home, "upload", "-", { ...running.upload, ...(running.landed ? { uploadOriginal: false } : {}) }, running.upload.source);
}

/**
 * Starts `upload` in the background, noted in `<home>/jobs.json` so a
 * restart carries on with it; a failure is logged and put off, so it's
 * tried again by itself.
 */
export function uploadLater(home: string, upload: Upload): void {
  // The same footage imported again while its upload goes on: that one carries it (two sent it twice, and the
  // first to end crossed off the job both were noted under).
  const running = uploading.get(upload.file)?.upload;
  if (running !== undefined && running.originalKey === upload.originalKey && running.uploadOriginal === upload.uploadOriginal && (upload.proxy === null || running.proxy === upload.proxy)) return;
  // A local-first working copy goes up on a row of its own, beside its original's (local_first.ts): under the source's
  // row it took the original's place, so a restart carried on with one of them and either ending crossed off both.
  const key = jobs.begin(home, "upload", "-", { ...upload }, localFirst.isWorkingKey(upload.proxy) ? `${upload.source}#working-up` : upload.source);
  // Not in R2 until it lands, at this try or a later one (a put-off upload stays on its way).
  if (upload.uploadOriginal) cloud.goingUp(upload.originalKey);
  // `landed`: its original is in R2 (the job's own flags stay as asked: a second ask for the same upload matches them).
  const entry = { key, home, upload, done: Promise.resolve(true), landed: false };
  // A job in the timings (`edit timings --category upload`) under what imported it (an import's footage, a drop):
  // its wait for the imports' one upload at a time, then its upload (bytes, MB/s, parts asked again).
  const span = trace.job("upload", upload.uploadOriginal ? "import's upload" : "working copy's upload", { key, subject: upload.source, silent: true, attrs: { bytes: upload.size } });
  entry.done = trace
    .within(span, async () => {
      const release = await trace.wait("the imports' upload slot", () => uploadSlot.acquire());
      try {
        await trace.timed("cloud", "cloud: upload import", "upload", upload.file, () =>
          runUpload(upload, () => jobs.progressed(home, key), () => jobs.beat(home, key), () => {
            // Up: a retry of the row (the proxy's, after a restart) neither sends it nor counts it as not up again.
            entry.landed = true;
            jobs.patch(home, key, { uploadOriginal: false });
          }),
        );
      } finally {
        release();
      }
    })
    .then(
      () => {
        span.end();
        jobs.end(home, key);
        if (upload.removeAfter === true) fs.rmSync(upload.file, { force: true });
        tellLanded(upload.file, null);
        return true;
      },
      (error: unknown) => {
        // Its file gone (the only thing that can't change): crossed off. Anything else (offline, signed out, the relay
        // down) is put off and tried again by itself on failure.ts's schedule (jobs.ts putOff), or at the next start.
        const gone = (upload.uploadOriginal && !entry.landed && !isFile(upload.file)) || (upload.local !== null && !isFile(upload.local));
        span.fail(error);
        diag.error("cloud", `uploading ${upload.file}: ${scrub(failure(error))}${gone ? " (its file is gone: not tried again)" : ""} (${span.id})`);
        if (gone) {
          jobs.end(home, key);
          tellLanded(upload.file, new Error("its copy here is gone"));
          if (upload.uploadOriginal && !entry.landed) cloud.upEnded(upload.originalKey, false);
        } else jobs.putOff(home, key, `its upload failed: ${scrub(failure(error))}`);
        return false;
      },
    )
    .finally(() => {
      if (uploading.get(upload.file) === entry) uploading.delete(upload.file);
      upSent.delete(upload.file);
    });
  uploading.set(upload.file, entry);
}

/**
 * `progressed`: said once a big original's upload sends a part past those already up (it resumes; cloud.ts). `moving`:
 * at every report (jobs.ts `beat`, at most every 30 s a row), so an hour's upload is never listed as still (Nov 21,
 * audit I14.e: beaten only at its first reports, a long upload read "running, nothing noted for N min" in the log and in
 * each Mac's report).
 */
async function runUpload(upload: Upload, progressed: () => void, moving: () => void = () => {}, originalUp: () => void = () => {}): Promise<void> {
  if (upload.uploadOriginal) {
    // Up already, whole (the same footage imported again while its first upload went on: the 10-hour trial,
    // Nov 4, sent 58 GB twice): the key is its content's, so it isn't sent again.
    const there = await cloud.head(upload.originalKey).catch((error: unknown) => {
      diag.warn("cloud", `${upload.originalKey}: couldn't ask R2 whether it's up already, so it's sent: ${diag.messageOf(error)}`);
      return null;
    });
    if (there?.size === upload.size) {
      cloud.forgetUpload(upload.originalKey);
    } else {
      // The first report is what's up already; any later one is new.
      let reports = 0;
      let before = 0;
      await cloud.uploadFile(
        upload.file,
        upload.originalKey,
        (sent) => {
          if (++reports === 2) progressed();
          else moving();
          upSent.set(upload.file, sent);
          if (reports > 1) slotSent += Math.max(sent - before, 0);
          before = sent;
        },
        undefined,
        true,
      );
    }
    if (upload.name === undefined) await putRecord({ source: upload.source, originalReady: true, size: upload.size, duration: upload.duration });
    else {
      // A local-first import didn't ask the registry (local_first.ts): told now that it's up, unless it knows this
      // source under another key (imported on another computer meanwhile), whose record is left as it is.
      const record = await getRecord(upload.source);
      if (record === null) await putRecord({ source: upload.source, name: upload.name, originalKey: upload.originalKey, originalReady: true, size: upload.size, duration: upload.duration });
      else if (record.originalKey === upload.originalKey) await putRecord({ source: upload.source, originalReady: true, size: upload.size, duration: upload.duration });
    }
    // In R2 now, whatever becomes of the proxy's upload after it: what waited for it there goes.
    originalUp();
    cloud.upEnded(upload.originalKey, true);
  }
  if (upload.proxy !== null && upload.local !== null) {
    await cloud.uploadFile(upload.local, upload.proxy, moving, undefined, true);
    // There now, said without asking: a look at its status mid-upload isn't answered "not in the cloud" (media.ts).
    keyIsThere(upload.proxy);
    // A local-first working copy is its project's media's own key, never the registry's proxy: the registry's is shared
    // by every project on today's path, which would then play the 720p copy instead of making its own (local_first.ts).
    if (!localFirst.isWorkingKey(upload.proxy)) await putRecord({ source: upload.source, proxyKey: upload.proxy, proxyReady: true });
    // The proxy stays here once it's up: it's this Mac's whole copy, what the
    // native player and the agent's renders read (local_previews.ts), and the
    // cache's budget lets it go like any other (cache_cleanup.ts). Removed,
    // it was fetched back down the moment the project played.
  }
}

/**
 * Every original the job table has going up from here, noted as not in R2 yet (cloud.ts `goingUp`), as the server
 * starts. A job put off until later still protects its local copy until the upload is complete.
 */
export function noteOriginalsGoingUp(home: string): void {
  for (const job of jobs.list(home, "upload")) {
    const args = job.args as Partial<Upload>;
    if (jobs.live(job) && args.uploadOriginal === true && typeof args.originalKey === "string") cloud.goingUp(args.originalKey);
  }
}

/** A noted upload a restart cut short (jobs.ts), started again while its files are still here. */
export function resumeUpload(home: string, args: Record<string, unknown>): void {
  // A short import's pieces behind it (`piecesBehind`): the ones not made or not up yet.
  if (typeof args.pieces === "string" && typeof args.cache === "string") {
    void piecesBehind(home, args.cache, args.pieces);
    return;
  }
  // A local-first working copy being made behind its import (local_first.ts).
  if (typeof args.working === "string") {
    localFirst.resume(home, args);
    return;
  }
  const upload = args as unknown as Upload;
  if (typeof upload.file !== "string" || typeof upload.source !== "string" || typeof upload.originalKey !== "string") {
    throw new jobs.Gone("not an upload");
  }
  const gone = upload.uploadOriginal && !isFile(upload.file) ? upload.file : upload.local !== null && !isFile(upload.local) ? upload.local : null;
  if (gone !== null) {
    tellLanded(upload.file, new Error("its copy here is gone"));
    // Never going up from here now: nothing waits for it (noted as going up at the start).
    if (upload.uploadOriginal) cloud.upEnded(upload.originalKey, false);
    throw new jobs.Gone(`${gone} is gone`);
  }
  uploadLater(home, upload);
}

/** Each short import's pieces being made behind it now (`piecesBehind`), by source. */
const piecesGoing = new Map<string, Promise<void>>();

/**
 * Every piece of `source`'s pieced proxy made here (or brought from R2 where another Mac made it) and put in the
 * cloud, behind the import of a short file that answered with its first piece (`putHashed`; Nov 21: its whole proxy
 * was made before the answer, over two minutes for 14.6 minutes of footage on a MacBook Air). One piece at a time,
 * giving way to any piece someone waits on, and waiting while a local export holds the encoder (proxy_pieces.ts
 * `fill`). Its own `upload` row in the job table says what it's on and notes each piece, so a restart carries on with
 * what isn't made or up yet (`resumeUpload`); a failure, or a disk too full for the next piece, waits and is tried
 * again by itself (jobs.ts `wait`), and a pieced proxy gone from here and the cloud crosses it off.
 */
export function piecesBehind(home: string, cache: string, source: string): Promise<void> {
  const running = piecesGoing.get(source);
  if (running !== undefined) return running;
  const key = jobs.begin(home, "upload", "-", { pieces: source, cache }, `${source}#pieces`, "making its pieces");
  const done: Promise<void> = makeEveryPiece(home, key, cache, source)
    .then(
      () => jobs.end(home, key),
      (error: unknown) => {
        if (error instanceof jobs.Gone) {
          diag.warn("pieces", `${source}: ${diag.messageOf(error)}; its pieces aren't made behind the import`);
          jobs.end(home, key);
          return;
        }
        diag.warn("pieces", `${source}: its pieces behind the import: ${scrub(failure(error))}; tried again by itself`);
        jobs.wait(home, key, error);
      },
    )
    .finally(() => {
      if (piecesGoing.get(source) === done) piecesGoing.delete(source);
    });
  piecesGoing.set(source, done);
  return done;
}

async function makeEveryPiece(home: string, key: string, cache: string, source: string): Promise<void> {
  const context = piecesContext(cache);
  const base = pieces.baseKey(source);
  let layout: pieces.Layout;
  try {
    layout = await pieces.layoutOf(context, base);
  } catch (error) {
    // Neither here nor in the cloud (its cache cleared before it was ever put up): nothing to make pieces of.
    if ((await context.head(pieces.layoutKeyOf(base)).catch(() => undefined)) === null) throw new jobs.Gone(`${base} has no layout here or in the cloud`);
    throw error;
  }
  let exportSaid = false;
  for (const n of pieces.missingHere(context, base, layout)) {
    if (storage.spare(cache, PIECE_ROOM, storage.footageFloor(cache, base)) < 0) throw new NoRoom(PIECE_ROOM, "The disk is too full for the footage's next piece");
    // The fill waits while an export holds the encoder: the row says so, then says it's making pieces again.
    if (context.exporting() !== exportSaid) {
      exportSaid = !exportSaid;
      jobs.step(home, key, exportSaid ? "waiting for the export to end" : "making its pieces");
    }
    // Getting further only when a piece was really made (Nov 21, audit I8.a: said after every fill, which forgave the
    // row's waits, so a piece that failed each time waited a minute every time, an encode a minute for good). The fill
    // logs a piece's failure and goes on, as playback's own filling needs; nothing made, the throw below waits longer each time.
    if ((await fillHooks.fill(context, [{ base, seconds: (n * layout.perPiece) / layout.fps }], () => false)) > 0) jobs.progressed(home, key);
  }
  if (exportSaid) jobs.step(home, key, "making its pieces");
  const left = pieces.missingHere(context, base, layout);
  if (left.length > 0) throw new Error(`piece${left.length === 1 ? "" : "s"} ${left.join(", ")} of ${layout.pieces} weren't made (the log says why)`);
  // Up as its whole proxy went up, one file at a time; each one's share under way is waited on, never sent twice.
  // Further only for a piece this try sent: the ones up already counted too, so a piece whose upload kept failing
  // waited a minute every time (Nov 21 audit).
  for (let n = 0; n < layout.pieces; n++) {
    let sent = false;
    for (const one of pieces.pieceKeys(base, layout, n)) if (await pieces.upNow(context, one)) sent = true;
    if (sent) jobs.progressed(home, key);
  }
}

async function publish(
  file: string,
  probe: Probe,
  source: string,
  originalKey: string,
  uploadOriginal: boolean,
  proxy: string,
  local: string,
  later: string | null = null,
): Promise<void> {
  if (later !== null) {
    // The import needs only the proxy here: the uploads go on after it answers.
    if (!isFile(local)) {
      await trace.timed("cloud", "cloud: make proxy", "make proxy", source, async () => {
        if (parent(local) !== null) fs.mkdirSync(parent(local)!, { recursive: true });
        try {
          await makeProxy(file, probe, local);
        } catch (error) {
          fs.rmSync(local, { force: true });
          throw error;
        }
      });
    }
    uploadLater(later, { file, source, size: sizeOf(file), duration: probe.duration, originalKey, uploadOriginal, proxy, local });
    return;
  }
  const makeHere = !isFile(local);
  const settle = (work: Promise<void>) => work.then(() => null, (error: unknown) => error);
  const [sent, proxied] = await Promise.all([
    settle(uploadOriginal ? cloud.uploadFile(file, originalKey) : Promise.resolve()),
    settle(
      makeHere
        ? trace.timed("cloud", "cloud: make proxy", "make proxy", source, async () => {
            if (parent(local) !== null) fs.mkdirSync(parent(local)!, { recursive: true });
            await makeProxy(file, probe, local);
          })
        : Promise.resolve(),
    ),
  ]);
  try {
    if (sent !== null) throw sent;
    if (uploadOriginal) {
      await putRecord({ source, originalReady: true, size: sizeOf(file), duration: probe.duration });
    }
    if (proxied !== null) throw proxied;
    await cloud.uploadFile(local, proxy);
    await putRecord({ source, proxyKey: proxy, proxyReady: true });
    // Kept, as `runUpload` keeps it.
  } catch (error) {
    if (makeHere) fs.rmSync(local, { force: true });
    throw error;
  }
}

// ---------------------------------------------------------------------------
// Files from a disk (`import.importPaths`).

/**
 * Puts a file from this machine in the cloud (deduplicated by content) and
 * returns the media to add: footage as its proxy (made here, or fetched when
 * the cloud has it already), a sound or picture as the file itself. The file
 * is never changed or removed.
 */
export function importLocal(cache: string, path: string, probe: Probe, name: string, as?: As): Promise<Made> {
  // Footage answers once its pieced proxy is playable (its first piece, made beside the hash); the rest of its
  // proxy and the uploads carry on behind (`piecesBehind`, `uploadLater`), so an import never waits for minutes of
  // encoding or gigabytes to go up.
  return putLocal(cache, path, probe, name, probe.kind !== "video", parent(cache), as);
}

/**
 * What an import already knows of a file it hands over (import.ts): the source's content hash, which stays its
 * registry source whatever is stored (`sha256:<hex>`), and the key it's stored under: the source's master
 * (masters.ts, Dec 6), whose file is `path`, or the source's own key as before.
 */
export interface As {
  hex: string;
  key: string;
}

/**
 * Whether a file from a disk gets a pieced proxy (proxy_pieces.ts): every video an import answers before its uploads
 * (`later`) from two minutes long (`PIECED_BEHIND_FROM`), and otherwise one of `PIECED_FROM` or more. Until Nov 21 a disk's file under 20
 * minutes had its whole proxy made before the import answered: on a MacBook Air three files of about 14.6 minutes
 * kept the file browser busy 2 min 14 s, 2 min 17 s and 2 min 23 s, while a 20.75-minute one answered in 13.6 s.
 */
function piecedFromDisk(probe: Probe, later: string | null): boolean {
  return probe.kind === "video" && ((later !== null && probe.duration >= PIECED_BEHIND_FROM) || probe.duration >= PIECED_FROM);
}

/**
 * Under two minutes a file's whole proxy is still made before the import answers, as it always was: that is at most
 * about 20 s on the slowest Mac the team has (the MacBook Air made 14.6 minutes in 2 min 14 s to 2 min 23 s, about
 * 9.5 s a minute of footage), and it keeps every short clip (a script's excerpts, the agent's cut-ins, Edit's own
 * renders) on the one whole-file path the player, the thumbnails and other Macs already read. From two minutes the
 * wait is what someone feels, and the file is pieced.
 */
const PIECED_BEHIND_FROM = 120;

/**
 * `importLocal`; `own`: the file goes up as it is and is its own proxy
 * (sounds, pictures, short renders Edit made), else it gets a proxy. With
 * `later` (the data folder), footage's uploads finish in the background.
 */
async function putLocal(cache: string, path: string, probe: Probe, name: string, own: boolean, later: string | null = null, as?: As): Promise<Made> {
  // A pieced proxy's first piece made while the file is read for its hash (proxy_pieces.ts): playable once it's known.
  const first = !own && piecedFromDisk(probe, later) ? pieces.startFirst(piecesContext(cache), path, probe) : null;
  try {
    return await putHashed(cache, path, probe, name, own, later, first, as);
  } finally {
    // Taken by the pieced proxy, or not wanted (a whole proxy was there already).
    first?.discard();
  }
}

async function putHashed(cache: string, path: string, probe: Probe, name: string, own: boolean, later: string | null, first: pieces.FirstPiece | null, as?: As): Promise<Made> {
  const hex = as?.hex ?? (await sha256File(path));
  const source = `sha256:${hex}`;
  const size = sizeOf(path);
  const record = await getRecord(source);
  const known = record !== null && cloud.validKey(record.originalKey) ? record.originalKey : null;
  const originalKey = known ?? as?.key ?? `edit/originals/sha256/${hex}/${segment(name)}`;
  if (record === null) await putRecord({ source, name, originalKey, size });
  const needOriginal = readyOriginal(record) === null;
  if (own) {
    if (needOriginal) await cloud.uploadFile(path, originalKey);
    if (needOriginal || readyProxy(record) === null) {
      await putRecord({ source, originalReady: true, proxyKey: originalKey, proxyReady: true, duration: probe.duration });
    }
    const made = probe.kind === "image" ? path : previewPath(cache, originalKey);
    log.knownAs([source, originalKey, made], name);
    carryAnalysis(cache, path, made);
    return { path: made, name, probe, cloud: { source, original: originalKey, proxy: originalKey, size } };
  }
  // Exports read this very file while it's here; elsewhere, its sound copy.
  rememberLocalOriginal(cache, originalKey, path);
  if (probe.has_audio) shareSound(cache, path, originalKey);
  const ready = readyProxy(record);
  // A pieced proxy made a piece at a time (proxy_pieces.ts), read from this file while it's here; its upload goes on
  // behind. A short file's other pieces are all made behind the answer too (`piecesBehind`), the work its whole proxy
  // was before the answer: a long one's are made as they're read (`fillPieces`), as before.
  if (ready === null && piecedFromDisk(probe, later)) {
    const layout = await pieces.tryCreate(piecesContext(cache), source, originalKey, probe, first);
    if (layout !== null) {
      if (later !== null && probe.duration < PIECED_FROM) void piecesBehind(later, cache, source);
      if (needOriginal && later !== null) {
        uploadLater(later, { file: path, source, size, duration: probe.duration, originalKey, uploadOriginal: true, proxy: null, local: null });
      } else if (needOriginal) {
        await cloud.uploadFile(path, originalKey);
        await putRecord({ source, originalReady: true, size, duration: probe.duration });
      }
      const pieced = pieces.proxyKeyOf(source);
      const made = previewPath(cache, pieced);
      log.knownAs([source, pieced, originalKey, made], name);
      carryAnalysis(cache, path, made);
      return { path: made, name, probe, cloud: { source, original: originalKey, proxy: pieced, size } };
    }
  }
  const proxy = ready ?? proxyKey(source);
  if (proxy === null) throw new Error("no proxy key");
  const local = localPath(cache, proxy);
  if (ready !== null) {
    if (needOriginal && later !== null) {
      uploadLater(later, { file: path, source, size, duration: probe.duration, originalKey, uploadOriginal: true, proxy: null, local: null });
    } else if (needOriginal) {
      await cloud.uploadFile(path, originalKey);
      await putRecord({ source, originalReady: true, size });
    }
  } else {
    await publish(path, probe, source, originalKey, needOriginal, proxy, local, later);
  }
  const made = previewPath(cache, proxy);
  log.knownAs([source, proxy, originalKey, made], name);
  carryAnalysis(cache, path, made);
  return { path: made, name, probe, cloud: { source, original: originalKey, proxy, size } };
}

// ---------------------------------------------------------------------------
// Google Drive footage (`script.start` in cloud mode).

/** The protocols a Drive download may use (and be redirected to): curl's `--proto` for Google calls. */
function googleProtocols(): string[] {
  return endpoints.googleProto() === "=http,https" ? ["http:", "https:"] : ["https:"];
}

/**
 * Puts Drive file `file` on R2, streamed from Drive straight into the upload
 * (no copy on this disk), unless the registry has it already.
 * `progress(bytes, total, name)` as it goes.
 */
export async function driveOriginal(
  file: string,
  scratch: string,
  progress: (bytes: number, total: number | null, name: string) => void,
  letGo: () => void = () => {},
): Promise<Original> {
  if (!driveIdOk(file)) throw new steps.NeedsPerson(`${debugStr(file)} isn't a Drive file id`);
  const source = `drive:${file}`;
  const record = await getRecord(source);
  const ready = readyOriginal(record);
  if (record !== null && ready !== null) {
    const size = Math.max(Math.trunc(record.size), 0);
    progress(size, size, record.name);
    return { file, source, key: ready, name: record.name, size };
  }
  // On its way up from a script's import here (writer/streamed.ts): waited for, not copied again beside it.
  const behind = await waitGoingUp(source, progress, letGo);
  if (behind !== null) return behind;
  const [url, head] = await scriptParts.resolve(file, join(scratch, `.probe-${file}`));
  const name = scriptParts.safeName(head.name ?? `${file}.mp4`);
  const key = record !== null && cloud.validKey(record.originalKey) ? record.originalKey : `edit/originals/drive/${file}/${segment(name)}`;
  if (record === null) await putRecord({ source, name, originalKey: key, size: head.total ?? 0 });
  progress(0, head.total, name);
  // Copied in the cloud where the relay can (it finishes without this Mac),
  // else streamed through this Mac as before.
  const size =
    (await driveInTheCloud(file, key, (sent) => progress(sent, head.total, name), head.total)) ??
    (await streamDrive(url, key, head.total, (sent) => progress(sent, head.total, name)));
  let duration: number | null = null;
  try {
    duration = await scriptParts.durationOf(await getUrl(key, HOUR));
  } catch {
    duration = null;
  }
  const done: Record<string, unknown> = { source, originalReady: true, size };
  if (duration !== null) done.duration = duration;
  await putRecord(done);
  return { file, source, key, name, size };
}

// ---------------------------------------------------------------------------
// Originals going up behind a script's import (writer/streamed.ts, Nov 18):
// the import reads its copy here at once, and the original reaches R2 by the
// relay's copy or this Mac's upload while the import goes on. Edit mode on
// this Mac waits for one rather than copying it a second time beside it.

/** How far an original going up from here has got: its bytes up, a count that grows while its way up moves, its size and name. */
export interface GoingUp {
  sent: () => number;
  moved: () => number;
  total: number | null;
  name: string;
}

/** Originals on their way up from this Mac's imports, by source: each resolves once the registry has it ready. */
const goingUp = new Map<string, { done: Promise<Original>; watch: GoingUp }>();

/** Notes that `source`'s original is on its way up from here: `done` resolves once the registry has it ready; `watch` says how far it's got. */
export function goingUpBehind(source: string, done: Promise<Original>, watch: GoingUp = { sent: () => 0, moved: () => 0, total: null, name: source }): void {
  const entry = { done, watch };
  goingUp.set(source, entry);
  const forget = () => {
    if (goingUp.get(source) === entry) goingUp.delete(source);
  };
  done.then(forget, forget);
}

/**
 * The original of `source` once its upload from here is done (null: none going, or it failed, so the caller copies it
 * as before). Its download slot let go first (`letGo`): it brings no bytes down. Waited on only while its way up moves
 * (`whileMoving`: this Mac's upload sending bytes, or the one ahead of it in the slot, or the relay's copy counting up),
 * its bytes up said as it goes; five minutes with nothing new (on an 8 Mbit/s uplink a part of the upload lands every
 * few seconds, so that's a line that's gone or an upload put off; a lid closed starts the clock again) and it fails as
 * trouble that passes, so the file waits in the job table and is tried again by itself (Nov 21: an unbounded wait that
 * said nothing until it was over).
 */
async function waitGoingUp(source: string, progress: (bytes: number, total: number | null, name: string) => void, letGo: () => void = () => {}): Promise<Original | null> {
  const pending = goingUp.get(source);
  if (pending === undefined) return null;
  letGo();
  const { watch } = pending;
  diag.info("cloud", `${source}: waiting for its original, on its way up from a script's import on ${THIS_MACHINE}`);
  const one = await steps.whileMoving(
    `${watch.name} going up from ${THIS_MACHINE}`,
    () => {
      progress(watch.sent(), watch.total, watch.name);
      return watch.moved();
    },
    () => pending.done.then(
      (up): Original | null => up,
      () => null,
    ),
  );
  if (one !== null) progress(one.size, one.size, one.name);
  return one;
}

/** Drive file `file` copied to `key` by the relay, without this Mac: its size, or null when the relay can't or stopped (`driveInTheCloud`). */
export function copyInTheCloud(file: string, key: string, total: number | null, progress: (sent: number) => void = () => {}): Promise<number | null> {
  return driveInTheCloud(file, key, progress, total);
}

/** The registry told `source`'s original is whole at its key. */
export async function originalIsReady(source: string, size: number, duration: number | null): Promise<void> {
  const done: Record<string, unknown> = { source, originalReady: true, size };
  if (duration !== null) done.duration = duration;
  await putRecord(done);
}

/**
 * Puts YouTube video `file` (`youtube:<id>`) on R2 unless the registry has
 * it: downloaded whole into `scratch` with yt-dlp, uploaded, and the local
 * copy returned (`local`) for the excerpts to be cut from; the caller removes
 * it. `progress(bytes, total, name)` as it downloads.
 */
export async function youtubeOriginal(
  home: string,
  file: string,
  scratch: string,
  progress: (bytes: number, total: number | null, name: string) => void,
  letGo: () => void = () => {},
  converting?: masters.Tell,
): Promise<[Original, string | null]> {
  const id = youtube.idOf(file);
  if (id === null) throw new steps.NeedsPerson(`${debugStr(file)} isn't a YouTube video`);
  const source = file;
  const record = await getRecord(source);
  const ready = readyOriginal(record);
  if (record !== null && ready !== null) {
    const size = Math.max(Math.trunc(record.size), 0);
    progress(size, size, record.name);
    return [{ file, source, key: ready, name: record.name, size }, null];
  }
  const behind = await waitGoingUp(source, progress, letGo);
  if (behind !== null) return [behind, null];
  const dir = join(scratch, `youtube-${id}`);
  const got = await youtube.download(home, id, dir, progress);
  const name = scriptParts.safeName(got.name);
  const asCame = record !== null && cloud.validKey(record.originalKey) ? record.originalKey : `edit/originals/youtube/${id}/${segment(name)}`;
  // Stored as its master (masters.ts), made in the download's folder (the caller clears it once the excerpts are cut
  // from it); the download itself is kept here as the source and sent up behind under its own key. A record from
  // before masters, whose original never landed, keeps its key: the video goes up as it came.
  const landed =
    record === null || masters.isMasterKey(record.originalKey)
      ? await trace.timed("cloud", "cloud: youtube master", "youtube master", source, () =>
          masters.land({ source, originalKey: asCame, file: got.path, name, out: join(dir, `master${masters.MASTER_SUFFIX}`), own: true, keep: true, home, cache: cacheOfScratch(scratch), ...(converting === undefined ? {} : { tell: converting }) }),
        )
      : null;
  const [path, key, size] = landed === null ? [got.path, asCame, got.size] : [landed.path, landed.key, landed.size];
  if (record === null) await putRecord({ source, name, originalKey: key, size });
  await trace.timed("cloud", "cloud: upload youtube", "upload youtube", source, () => cloud.uploadFile(path, key));
  let duration: number | null = null;
  try {
    duration = await scriptParts.durationOf(path);
  } catch {
    duration = null;
  }
  const done: Record<string, unknown> = { source, originalReady: true, size };
  if (duration !== null) done.duration = duration;
  await putRecord(done);
  return [{ file, source, key, name, size }, path];
}

/**
 * Puts post `file` (`post:<url>`, posts.ts: an Instagram reel, an X or
 * TikTok video) among the originals unless the registry has it: downloaded
 * whole once, as a YouTube video is, the local copy returned for its proxy.
 */
export async function postOriginal(
  home: string,
  file: string,
  scratch: string,
  progress: (bytes: number, total: number | null, name: string) => void,
): Promise<[Original, string | null]> {
  const url = posts.urlOf(file);
  if (url === null) throw new Error(`${debugStr(file)} isn't a post`);
  const source = file;
  const record = await getRecord(source);
  const ready = readyOriginal(record);
  if (record !== null && ready !== null) {
    const size = Math.max(Math.trunc(record.size), 0);
    progress(size, size, record.name);
    return [{ file, source, key: ready, name: record.name, size }, null];
  }
  const got = await posts.download(home, url, join(scratch, `post-${Bun.hash(url).toString(16)}`), progress);
  const name = scriptParts.safeName(got.name);
  const key = record !== null && cloud.validKey(record.originalKey) ? record.originalKey : `edit/originals/posts/${Bun.hash(url).toString(16)}/${segment(name)}`;
  if (record === null) await putRecord({ source, name, originalKey: key, size: got.size });
  await trace.timed("cloud", "cloud: upload post", "upload post", source, () => cloud.uploadFile(got.path, key));
  let duration: number | null = null;
  try {
    duration = await scriptParts.durationOf(got.path);
  } catch {
    duration = null;
  }
  const done: Record<string, unknown> = { source, originalReady: true, size: got.size };
  if (duration !== null) done.duration = duration;
  await putRecord(done);
  return [{ file, source, key, name, size: got.size }, got.path];
}

/**
 * Puts finished video `file` (`review:<project>/<version>`, finished.ts) among
 * the originals unless the registry has it: its review's full-quality file
 * fetched once and kept as an original (a review's files are only lent for an
 * hour at a time; an export reads an original for hours), the local copy
 * returned for its proxy, the caller removing it.
 */
export async function reviewOriginal(
  file: string,
  scratch: string,
  progress: (bytes: number, total: number | null, name: string) => void,
): Promise<[Original, string | null]> {
  const at = finished.reviewOf(file);
  if (at === null) throw new Error(`${debugStr(file)} isn't a finished video`);
  const source = file;
  const record = await getRecord(source);
  const ready = readyOriginal(record);
  if (record !== null && ready !== null) {
    const size = Math.max(Math.trunc(record.size), 0);
    progress(size, size, record.name);
    return [{ file, source, key: ready, name: record.name, size }, null];
  }
  const full = await finished.fullFile(file);
  const ext = /\.(mov|m4v)$/i.exec(full.key)?.[1]?.toLowerCase() ?? "mp4";
  const name = scriptParts.safeName(`${full.title} v${at.version}.${ext}`);
  const dir = join(scratch, `review-${at.project}-${at.version}`);
  const local = join(dir, name);
  await trace.timed("cloud", "cloud: fetch finished video", "fetch finished video", source, () => cloud.download(full.key, local, (done, total) => progress(done, total ?? null, name)));
  const size = sizeOf(local);
  const key = record !== null && cloud.validKey(record.originalKey) ? record.originalKey : `edit/originals/review/${at.project}/${at.version}/${segment(name)}`;
  if (record === null) await putRecord({ source, name, originalKey: key, size });
  await trace.timed("cloud", "cloud: keep finished video", "keep finished video", source, () => cloud.uploadFile(local, key));
  let duration: number | null = null;
  try {
    duration = await scriptParts.durationOf(local);
  } catch {
    duration = null;
  }
  const done: Record<string, unknown> = { source, originalReady: true, size };
  if (duration !== null) done.duration = duration;
  await putRecord(done);
  return [{ file, source, key, name, size }, local];
}

/** Commentary needs scenes, not whole streams. Existing cloud originals and
 * exact excerpts are reused; otherwise yt-dlp fetches bounded padded ranges. */
const youtubeRanges = new Map<string, Promise<Excerpt>>();
const youtubeRangeSlots = new Semaphore(2);

export async function youtubeExcerpts(home: string, cache: string, file: string, ranges: [number, number][], progress: (bytes: number, total: number | null, name: string) => void = () => {}): Promise<Excerpt[]> {
  const id = youtube.idOf(file);
  if (id === null) throw new Error("not a YouTube source");
  const whole = await getRecord(file); const originalKey = readyOriginal(whole);
  if (whole !== null && originalKey !== null) return driveExcerpts(cache, { file, source: file, key: originalKey, name: whole.name, size: whole.size }, ranges);
  const spans = scriptParts.spans(ranges, Number.MAX_SAFE_INTEGER);
  const out: Excerpt[] = [];
  for (const [from, to] of spans) {
    const source = excerptSource(file, from, to);
    // A timed-out caller may retry a subset, or another project may ask for
    // the same scene. Share the download AND publication before touching its
    // scratch directory; batch-level MCP deduplication alone isn't enough.
    const flightKey = `${cache}|${source}`;
    const existing = youtubeRanges.get(flightKey);
    if (existing !== undefined) { out.push(await existing); continue; }
    const flight = youtubeRangeSlots.with(async (): Promise<Excerpt> => {
      const record = await getRecord(source); const original = readyOriginal(record); const proxyReady = readyProxy(record);
      if (record !== null && original !== null && proxyReady !== null) {
        const probe = await probeUrl(await getUrl(original, HOUR));
        return { path: previewPath(cache, proxyReady), from, to: Math.min(to, from + probe.duration), cloud: { path: previewPath(cache, proxyReady), name: record.name, probe, cloud: { source, original, proxy: proxyReady, size: record.size } } };
      }
      const dir = join(scratchDir(cache), `youtube-range-${id}-${millis(from)}-${millis(to)}`);
      try {
        const got = await youtube.downloadRange(home, id, [from, to], dir, progress);
        const asCame = `edit/excerpts/youtube/${id}/${millis(from)}-${millis(to)}.mp4`;
        // Stored as its master (masters.ts); YouTube itself is where its source is had again.
        const mastered = join(dir, `excerpt${masters.MASTER_SUFFIX}`);
        const [file, key] = (await excerptMaster(got.path, mastered, { key: asCame }, got.name)) ? [mastered, masters.masterKeyOf(asCame)] : [got.path, asCame];
        const probe = await native().probe(file);
        const size = sizeOf(file);
        const proxy = proxyKey(source); if (proxy === null) throw new Error("no excerpt proxy key");
        await putRecord({ source, name: got.name, originalKey: key, size });
        await publish(file, probe, source, key, true, proxy, localPath(cache, proxy));
        const path = previewPath(cache, proxy);
        return { path, from, to: Math.min(to, from + probe.duration), cloud: { path, name: got.name, probe, cloud: { source, original: key, proxy, size } } };
      } finally { fs.rmSync(dir, { recursive: true, force: true }); }
    });
    youtubeRanges.set(flightKey, flight);
    try { out.push(await flight); } finally { if (youtubeRanges.get(flightKey) === flight) youtubeRanges.delete(flightKey); }
  }
  return out;
}

/** How often a cloud copy is asked how far it's got, and how long it may sit still before this Mac takes over. */
export const jobTiming = { poll: 2000, stall: 10 * 60_000, sleep: (ms: number) => Bun.sleep(ms) };

/**
 * Drive file `file` copied to R2 `key` by the relay's cloud job
 * (apps/relay/src/jobs.ts), following its progress; the bytes stored, or
 * null when the relay can't (an older relay, no Google sign-in there, the
 * job failed or stood still), so this Mac streams it instead.
 */
async function driveInTheCloud(file: string, key: string, progress: (sent: number) => void, total: number | null = null): Promise<number | null> {
  let id: string;
  try {
    const started = await cloud.relayJson("jobs/drive", { file, key });
    if (typeof started.id !== "string") return null;
    id = started.id;
  } catch (error) {
    const message = diag.messageOf(error);
    if (!/\b404\b|not found|not configured/i.test(message)) diag.warn("cloud", `copying ${file} in the cloud: ${scrub(message)}; streaming it through ${THIS_MACHINE}`);
    return null;
  }
  diag.info("cloud", `copying Drive file ${file} to the cloud there (job ${id})`);
  // Every clock here counts only the time this Mac was awake (Nov 21): a lid shut for more than ten minutes during a
  // relay copy read as the copy standing still on waking (the Wi-Fi not up yet, the first ask failed), so this Mac took
  // over a copy that was fine and streamed it through its own uplink (8 Mbit/s on a home line, no resume: a 6 GB file
  // with a drop each hour never lands). Time away is a wake (wake.ts), or a gap between two asks over five times the
  // poll's period with none heard (the process frozen, its timers napped); either moves every clock forward by as much.
  let away = 0;
  /** When the last stretch of time away counted here ended, so a wake heard just after the same gap isn't counted twice. */
  let countedUntil = Number.NEGATIVE_INFINITY;
  const awake = () => Date.now() - away;
  const heard = wake.onWake((sleptMs) => {
    const now = Date.now();
    if (now - countedUntil < 5_000) return;
    away += sleptMs;
    countedUntil = now;
  });
  let last = -1;
  let moved = awake();
  // Bounded in all (import_steps.ts), in time awake: a copy that never ends is taken over by this Mac.
  const deadline = awake() + steps.LIMITS.relayCopy(total);
  let unreachableSince: number | null = null;
  const takeOver = async (why: string): Promise<null> => {
    diag.warn("cloud", `the cloud copy of ${file} ${why}; streaming it through ${THIS_MACHINE}`);
    try {
      await cloud.relayJson("jobs/cancel", { id, key });
    } catch {
      // It stops on its own.
    }
    return null;
  };
  try {
    for (;;) {
      let status: Record<string, unknown> | null;
      try {
        status = await cloud.relayJson("jobs/status", { id, key });
        unreachableSince = null;
      } catch (error) {
        // The relay unreachable for a moment: the job carries on there. Taken over only once it has been unreachable
        // for the full time while this Mac was awake; meanwhile nothing it hasn't said is read as standing still.
        diag.warn("cloud", `asking about job ${id}: ${scrub(diag.messageOf(error))}`);
        unreachableSince ??= awake();
        if (awake() - unreachableSince > steps.LIMITS.relayUnreachable) return await takeOver(`couldn't be asked about for ${Math.round(steps.LIMITS.relayUnreachable / 60_000)} minutes (the relay didn't answer)`);
        status = null;
      }
      if (status !== null) {
        const state = String(status.status);
        const bytes = typeof status.bytes === "number" ? status.bytes : null;
        if (state === "complete") {
          const size = bytes ?? 0;
          progress(size);
          return size;
        }
        if (state === "errored" || state === "terminated" || state === "unknown") {
          diag.warn("cloud", `the cloud copy of ${file} ${state === "unknown" ? "was lost" : `failed (${String(status.error ?? state)})`}; streaming it through ${THIS_MACHINE}`);
          return null;
        }
        // Only forward: the parts' list empties as they're joined into the file.
        if (bytes !== null && bytes > last) {
          last = bytes;
          moved = awake();
          progress(bytes);
        }
        // Standing still by the relay's own count, as it answered just now.
        if (awake() - moved > jobTiming.stall) return await takeOver(`stood still for ${jobTiming.stall / 60_000} minutes`);
      }
      if (awake() > deadline) return await takeOver(`ran past ${Math.round(steps.LIMITS.relayCopy(total) / 60_000)} minutes`);
      const before = Date.now();
      await jobTiming.sleep(jobTiming.poll);
      const after = Date.now();
      if (after - before > 5 * jobTiming.poll && countedUntil < before) {
        away += after - before - jobTiming.poll;
        countedUntil = after;
      }
    }
  } finally {
    heard();
  }
}

/**
 * A Drive download as a source: an early end (the transfer failed) is an
 * error, so a cut-off download never completes an upload. Redirects are
 * followed only to the protocols Google calls may use.
 */
async function driveSource(url: string, stall: cloud.Stall): Promise<cloud.Source> {
  const allowed = googleProtocols();
  let target = url;
  let response: Response | null = null;
  const stopped = (why: string) => new Error(`the Drive download stopped (${scrub(why)})`);
  for (let hop = 0; hop <= 50; hop++) {
    if (!allowed.includes(new URL(target).protocol)) throw stopped(`Protocol "${new URL(target).protocol.slice(0, -1)}" not supported or disabled in libcurl`);
    try {
      // The team's sign-in for Drive's API only (a file read with it), never sent on past a redirect.
      const bearer = await scriptParts.bearerFor(target);
      response = await fetch(target, { redirect: "manual", signal: stall.signal, ...(bearer === null ? {} : { headers: { authorization: `Bearer ${bearer}` } }) });
    } catch (error) {
      throw stopped(stall.why(error));
    }
    const location = response.headers.get("location");
    if (response.status >= 300 && response.status < 400 && location !== null) {
      // The redirect's own body is never read: letting it go may fail on a closed socket, which changes nothing.
      await response.body?.cancel().catch(() => {});
      target = new URL(location, target).toString();
      continue;
    }
    break;
  }
  stall.connected();
  if (response === null || (response.status >= 300 && response.status < 400)) throw stopped("Maximum (50) redirects followed");
  if (response.status >= 400) {
    // As above: the error is the status, thrown next.
    await response.body?.cancel().catch(() => {});
    throw stopped(`The requested URL returned error: ${response.status}`);
  }
  const body = response.body;
  if (body === null) return { read: async () => null };
  const inner = cloud.streamSource(body as ReadableStream<Uint8Array>);
  return {
    async read(max) {
      try {
        const chunk = await inner.read(max);
        if (chunk !== null) stall.moved(chunk.length);
        return chunk;
      } catch (error) {
        throw stopped(stall.why(error));
      }
    },
  };
}

/**
 * Streams `url` (Drive) into R2 at `key`; the bytes stored. A short or failed
 * download aborts the upload (nothing is stored).
 */
async function streamDrive(url: string, key: string, total: number | null, progress: (sent: number) => void): Promise<number> {
  const stall = new cloud.Stall(20_000);
  let sent: number;
  try {
    const source = await driveSource(url, stall);
    sent = await cloud.uploadStream(source, key, total, (bytes) => progress(bytes));
  } catch (error) {
    // The download failing before the first byte reads as the upload's read failing, as curl's did.
    const message = failure(error);
    throw new Error(message.startsWith("the Drive download stopped") ? `reading the upload: ${message}` : message);
  } finally {
    stall.stop();
  }
  if (total !== null && total !== sent) {
    try {
      await cloud.remove([key]);
    } catch {
      // Overwritten by the retry.
    }
    throw new Error("The download ended early. Retry to start it again.");
  }
  return sent;
}

/**
 * The media a script plays from Drive file `original`: an excerpt per span
 * the `ranges` need (cut from R2 through a presigned URL, so only those bytes
 * are fetched), or the whole file when it's mostly used, as `script.excerpts`
 * does on a disk. Each is on R2 at full quality with its proxy; only the
 * proxies are kept here.
 */
export async function driveExcerpts(
  cache: string,
  original: Original,
  ranges: [number, number][],
  input: string | null = null,
  onCut: (done: number, total: number) => void = () => {},
): Promise<Excerpt[]> {
  // A copy still on this disk (a YouTube download on its way up) is cut from here; one this call brought down whole
  // (`copied`) goes once its excerpts are cut.
  let copied: string | null = null;
  // The cloud's address as FFmpeg reads it: through this Mac's reader (`readerFor`), so it fetches only what it needs.
  let reader: Reader | null = null;
  try {
    let url = input;
    if (url === null && !readsInPlace(original.name)) {
      url = await wholeHere(cache, original).then(
        (copy) => (copied = copy),
        (error: unknown) => {
          if (isBug(error)) throw error;
          diag.warn("cloud", `${original.name}: downloading it here to read: ${scrub(diag.messageOf(error))}; read from the cloud instead`);
          return null;
        },
      );
    }
    if (url === null) {
      url = await getUrl(original.key, 6 * HOUR);
      reader = await readerFor(original, url);
    }
    // Read here even when the registry knows it: a URL FFmpeg can't read would
    // otherwise only show as keyframes not found (excerpts from the start).
    let duration: number;
    try {
      duration = await scriptParts.durationOf(reader?.url ?? url);
    } catch (error) {
      // Too slow to read in place (a slow line): the rest is read from the whole file brought here.
      if (isBug(error) || input !== null || copied !== null || !cutsBetterHere(error)) throw error;
      diag.warn("cloud", `${original.name}: ${scrub(diag.messageOf(error)).replace(/\.$/u, "")}; it's read from a copy downloaded here`);
      url = copied = await wholeHere(cache, original);
      reader?.release();
      reader = null;
      duration = await scriptParts.durationOf(url);
    }
    return await excerptsOf(cache, original, ranges, url, input !== null || copied !== null, duration, onCut, reader);
  } finally {
    reader?.release();
    if (copied !== null) fs.rmSync(copied, { force: true });
  }
}

/**
 * Whether a file is read from the cloud's address where it is: an MP4 or MOV's index is read once and an excerpt
 * fetches only its own bytes, and a sound file is small. Any other container (an AVI, MKV or TS) comes down whole
 * first (Nov 20, JJ's "34-Year-Old Woman": two 100 MB DVR AVIs, read in place over his ~1 Mbit/s line, had their
 * length, keyframe and proxy past their time on every try for 19 hours; the same read takes 3 s on a fast line).
 */
export function readsInPlace(name: string): boolean {
  return ["mp4", "m4v", "mov", "m4a", "mp3", "wav", "aac"].includes(extensionOf(name));
}

/**
 * `original`'s excerpts (or itself whole), read from `url`: the cloud's address (FFmpeg given `reader`'s for it), or a
 * copy on this disk (`onDisk`).
 */
async function excerptsOf(
  cache: string,
  original: Original,
  ranges: [number, number][],
  url: string,
  onDisk: boolean,
  duration: number,
  onCut: (done: number, total: number) => void,
  reader: Reader | null = null,
): Promise<Excerpt[]> {
  const spans = scriptParts.spans(ranges, duration);
  const used = spans.reduce((sum, [from, to]) => sum + (to - from), 0);
  if (spans.length === 0 || used >= duration * 0.6) {
    const made = await wholeMedia(cache, original, url);
    return [{ path: made.path, from: 0, to: duration, cloud: made }];
  }
  const stem = takeChars(fileStem(original.name) ?? "footage", 40);
  const ext = scriptParts.excerptExtension(extensionOf(original.name));
  // A few at once: each is mostly waiting on R2 (a keyframe, the cut, two uploads), then a short proxy encode.
  const out: Excerpt[] = new Array(spans.length);
  let next = 0;
  let done = 0;
  // Where the excerpts are cut from: the cloud's address, or, once a cut there couldn't be made (`cutsBetterHere`),
  // the original downloaded here whole, for this excerpt and every one after: a file that's there and reads is never
  // handed to the person for how the cloud serves it.
  let source = url;
  let here: Promise<string> | null = null;
  // Cut from the cloud's address one at a time (their uploads and proxies still go on beside the next cut): three at
  // once shared the line three ways, so each took three times as long to finish and every one a stop threw away was
  // three times the bytes (Nov 21, the bad-day run's no-room case; JJ's 8 Mbit/s line). From a file here, three.
  const overTheLine = new Semaphore(1);
  const one = async (index: number, from: string) => {
    const [at, to] = spans[index]!;
    const through = from === url && reader !== null ? reader : null;
    const start = await scriptParts.keyframeBefore(through?.url ?? from, at);
    const made = await trace.timed("cloud", "cloud: excerpt", "excerpt", `${original.name} ${scriptParts.clock(start)}–${scriptParts.clock(to)}`, () =>
      excerptMedia(cache, original, through?.at(start, to) ?? from, start, to, stem, ext, through === null ? undefined : (cut) => overTheLine.with(cut), through === null ? undefined : () => through.bytes(start, to)),
    );
    out[index] = { path: made.path, from: start, to, cloud: made };
  };
  onCut(0, spans.length);
  const worker = async () => {
    while (next < spans.length) {
      const index = next++;
      const from = source;
      try {
        await one(index, from);
      } catch (error) {
        if (isBug(error) || from !== url || onDisk || !cutsBetterHere(error)) throw error;
        if (here === null) {
          diag.warn("cloud", `${original.name}: ${scrub(diag.messageOf(error)).replace(/\.$/u, "")}; its excerpts are cut from a copy downloaded here`);
          here = wholeHere(cache, original);
        }
        let local: string;
        try {
          local = await here;
        } catch (failed) {
          if (isBug(failed)) throw failed;
          diag.warn("cloud", `${original.name}: downloading it here to cut its excerpts: ${scrub(diag.messageOf(failed))}`);
          // What went wrong in the cloud is what's said (and tried again by itself).
          throw error;
        }
        source = local;
        await one(index, local);
      }
      onCut(++done, spans.length);
    }
  };
  try {
    await Promise.all(Array.from({ length: Math.min(EXCERPTS_AT_ONCE, spans.length) }, worker));
  } finally {
    const copy = here === null ? null : await (here as Promise<string>).catch(() => null);
    if (copy !== null) fs.rmSync(copy, { force: true });
  }
  return out;
}

/**
 * Whether an excerpt the cloud's address couldn't give is cut from the
 * original downloaded here instead: its keyframe or its cut past their time
 * (a slow line reading a file whose index is at its end), or the cut not the
 * stretch asked (FFmpeg reading it over the network). A dropped connection is
 * tried again as it is, and a file that's gone is the person's.
 */
export function cutsBetterHere(error: unknown): boolean {
  if (error instanceof steps.StepTimedOut) return !error.shared;
  return /came out wrong|Couldn't cut an excerpt/u.test(diag.messageOf(error));
}

/**
 * Drive file `original` downloaded whole into the scratch folder (resuming a partial a stopped try left), when there's
 * room. It's kept only while its excerpts are cut, so it needs Edit's least free space after it (15 GB), not the
 * tenth of the disk kept for what stays (Nov 19, JJ's Midland recording: 5.5 GB refused on a 1 TB Mac with 50 GB free).
 */
async function wholeHere(cache: string, original: Original): Promise<string> {
  const dir = scratchDir(cache);
  const short = () => -storage.spare(dir, original.size, storage.KEEP_FREE_LEAST_BYTES);
  if (short() > 0) await storage.askForRoomAsync(storage.freeBytes(dir) + short());
  if (short() > 0) {
    throw new Error(`There isn't room on ${THIS_MACHINE} for ${original.name} (${(original.size / 1e9).toFixed(1)} GB) to cut its excerpts here.`);
  }
  const dest = join(dir, `whole-${original.key.split("/").slice(-2).join("-")}`);
  const held = storage.claim(original.size);
  try {
    await trace.timed("cloud", "cloud: original here to cut", "original here to cut", original.key, () => cloud.download(original.key, dest));
  } finally {
    held.release();
  }
  return dest;
}

// ---------------------------------------------------------------------------
// The cloud's address as FFmpeg reads it for excerpts: through a reader on this Mac.
//
// Nov 21, the bad-day run's no-room case, on Linux and on a Mac: 98 to 109 MB fetched for 20 MB of excerpts. FFmpeg
// reads an address in open-ended ranges (`bytes=N-`) and drops each one when it seeks, and every byte the line had
// handed over by then was paid for and thrown away. For an Axon-shaped file (its index at its end) the length probe
// and each cut read its start (0.3 to 0.5 MB thrown away), its index (0.6 MB, again for every cut), its first pictures
// (2.8 MB thrown away), then the excerpt and about 4 MB past its end: 18 MB fetched for a 10 MB excerpt, 3.8 more for
// the probe. FFmpeg is given this reader's address instead, which answers an open-ended read with only what's known
// to be needed: the index whole (fetched once a file and kept in memory: the probe's, the keyframe's and every cut's
// reads of it come from here), the stretch of samples the cut reads (from that index), and anything else in small
// pieces that grow while the reads run on. Where an answer ends FFmpeg asks again from there (its `-reconnect`, as
// after a dropped line, at once), FFmpeg 8 and 9 both. Past the excerpt only a piece is read, and the index only once.
// Measured on the bad-day run's Axon file (two excerpts, unthrottled loopback): 42.0 MB fetched before, 23.1 after,
// for 22.3 MB of excerpts and index. The reader is a route on Edit's own port (Nov 30: one port per Edit, nothing else
// listening), its answers streamed as FFmpeg takes them.

/** An open-ended read outside what's known to be needed is answered this much at a time: the most one drop throws away. */
const READER_PIECE = 256 * 1024;
/** Pieces read one after another grow to this (a file with no index to say what's needed: a sound file). */
const READER_PIECE_MOST = 8 * 1024 * 1024;
/** Stretches a cut needs this close together are read as one. */
const READER_GAP = 64 * 1024;
/** An index this big or bigger isn't kept (it's read through as asked; a 52-minute Axon file's is 5 MB). */
const READER_INDEX_MOST = 64 * 1024 * 1024;
/** The small pieces kept a file (its start, its first pictures: every open reads them), the least lately used let go first. */
const READER_PIECES_KEPT = 4 * 1024 * 1024;
/**
 * Files whose index is kept after their excerpts are cut (a retry reads it from here), and the most their indexes take
 * in all: past either, the least lately used no cut is reading let go first.
 */
const READER_FILES = 8;
const READER_KEPT_MOST = 64 * 1024 * 1024;

interface Kept {
  at: number;
  bytes: Uint8Array;
  /** Part of the index: kept while the file is. */
  index: boolean;
  /** When it was kept, against the file's other pieces. */
  seq: number;
}

interface Layout {
  size: number;
  type: string;
  moov: [number, number] | null;
}

interface ReadFile {
  /** The cloud's address, signed again at each `readerFor`. */
  url: string;
  users: number;
  /** The object's size, its type as the cloud says it, and where its index box lies ([start, end)), from its boxes' headers (`layoutOf`). */
  layout: Promise<Layout> | null;
  index: mp4.Mp4Index | null;
  /** In memory, sorted by where they start. */
  kept: Kept[];
  seq: number;
  /** Where the last open-ended answer outside the known ended, and how big it was (`reach`). */
  next: number;
  piece: number;
  /** The stretches each cut reads, by its window. */
  windows: Map<string, [number, number][]>;
}

/** What `readerFor` gives: the address to read the file at, one for a cut of `from..to` seconds, and its letting go. */
interface Reader {
  url: string;
  at(from: number, to: number): string;
  /** The bytes a cut of `from..to` seconds reads from the cloud, from the file's index; null while it hasn't been read (or there is none). */
  bytes(from: number, to: number): number | null;
  release(): void;
}

/** Files by id: a hash of the key with this process's own secret, so the reader answers only addresses it gave. */
const readFiles = new Map<string, ReadFile>();
const readerSecret = randomUUID();
/** A process with no Edit server listening (a test): the reader answers on a listener of its own, else on Edit's port. */
let ownReader: number | null = null;

/** How long the reader waits on the cloud to say a file's layout (`layoutOf`): a hook for its test. */
export const readerTiming = { layoutMs: 30_000 };

/** The reader's address for `original` (read from `url`, R2's signed address), held until `release`. */
export async function readerFor(original: Original, url: string): Promise<Reader> {
  const id = createHash("sha256").update(`${readerSecret}\u0000${original.key}`).digest("hex").slice(0, 32);
  let file = readFiles.get(id);
  if (file === undefined) {
    file = { url, users: 0, layout: null, index: null, kept: [], seq: 0, next: -1, piece: READER_PIECE / 2, windows: new Map() };
  } else {
    readFiles.delete(id);
  }
  // The most lately used last; files no cut is reading let go past the few kept.
  readFiles.set(id, file);
  file.url = url;
  file.users++;
  let kept = 0;
  for (const one of readFiles.values()) for (const piece of one.kept) kept += piece.bytes.length;
  for (const [other, one] of readFiles) {
    if (readFiles.size <= READER_FILES && kept <= READER_KEPT_MOST) break;
    if (one.users > 0) continue;
    for (const piece of one.kept) kept -= piece.bytes.length;
    readFiles.delete(other);
  }
  const port = serving.port ?? (ownReader ??= startOwnReader());
  // The name kept, so what FFmpeg says (and a test) still names the file.
  const base = `http://127.0.0.1:${port}${READER_ROUTE.replace("{id}", id).replace("{name}", encodeURIComponent(original.name.split(/[\\/]/u).pop() || "footage"))}`;
  let released = false;
  const held = file;
  return {
    url: base,
    at: (from, to) => `${base}?from=${from}&to=${to}`,
    bytes: (from, to) => (held.index === null ? null : windowOf(held, `${Number(from)}-${Number(to)}`).reduce((sum, [a, b]) => sum + (b - a), 0)),
    release() {
      if (released) return;
      released = true;
      // Its index stays for a retry; the small pieces go (a few hundred kB, read again if it's cut again).
      if (--held.users === 0) held.kept = held.kept.filter((piece) => piece.index);
    },
  };
}

function startOwnReader(): number {
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch: (request) => {
      const id = /^\/api\/cloud\/reader\/([^/]+)\//u.exec(new URL(request.url).pathname)?.[1];
      return id === undefined ? new Response(null, { status: 404 }) : answerRead(request, id);
    },
  });
  // Never what keeps the process alive.
  server.unref();
  return server.port!;
}

/** A read of the cloud's address failed before or while it answered: what FFmpeg would have seen from R2's. */
class Upstream extends Error {
  constructor(
    message: string,
    readonly status: number | null,
  ) {
    super(message);
  }
}

/** A bounded read of the cloud's address, `from..to` (inclusive): its answer, 206 or thrown. */
async function upstream(url: string, from: number, to: number, signal?: AbortSignal): Promise<Response> {
  let answer: Response;
  try {
    answer = await fetch(url, { headers: { range: `bytes=${from}-${to}` }, signal });
  } catch (error) {
    throw new Upstream(`couldn't read the footage in the cloud: ${diag.messageOf(error)}`, null);
  }
  if (answer.status !== 206) {
    await answer.body?.cancel().catch(() => {});
    throw new Upstream(`the cloud answered ${answer.status}`, answer.status);
  }
  return answer;
}

/**
 * The object's size and where its index lies, from the headers of its top-level boxes (16 bytes each, as
 * keyframe_index.ts walks them): one round trip a box, a few a file, and once a file. A file that isn't an MP4 or
 * MOV (a sound file) has no index to say: its size only.
 */
function layoutOf(file: ReadFile): Promise<Layout> {
  file.layout ??= (async () => {
    let size: number | null = null;
    let type = "application/octet-stream";
    let moov: [number, number] | null = null;
    let at = 0;
    // A time limit for all of it (a few 16-byte reads): a cloud that took the request and never answered held every
    // cut waiting on this file for good, the reads after it joining the same wait (Nov 21 audit).
    const signal = AbortSignal.timeout(readerTiming.layoutMs);
    for (let boxes = 0; boxes < 64; boxes++) {
      const answer = await upstream(file.url, at, at + 15, signal);
      const head = new Uint8Array(await answer.arrayBuffer().catch((error: unknown) => {
        throw new Upstream(`couldn't read the footage in the cloud: ${diag.messageOf(error)}`, null);
      }));
      if (size === null) {
        size = Number(/\/(\d+)$/u.exec(answer.headers.get("content-range") ?? "")?.[1] ?? NaN);
        // What FFmpeg was told by the cloud's own address (a hint to what the file is).
        type = answer.headers.get("content-type") ?? type;
      }
      if (!Number.isFinite(size)) throw new Upstream("the cloud didn't say the footage's size", null);
      if (head.length < 8) break;
      const view = new DataView(head.buffer, head.byteOffset, head.byteLength);
      let length = view.getUint32(0);
      const box = String.fromCharCode(...head.subarray(4, 8));
      if (length === 1 && head.length >= 16) length = Number(view.getBigUint64(8));
      else if (length === 0) length = size - at;
      if (length < 8 || box === "moof" || (boxes === 0 && !["ftyp", "moov", "mdat", "wide", "free", "skip", "pnot"].includes(box))) break;
      if (box === "moov") {
        if (length < READER_INDEX_MOST) moov = [at, at + length];
        break;
      }
      at += length;
      if (at + 8 > size) break;
    }
    if (size === null) throw new Upstream("the cloud didn't say the footage's size", null);
    return { size, type, moov };
  })().catch((error: unknown) => {
    // Asked again by the next read (a dropped line comes back).
    file.layout = null;
    throw error;
  });
  return file.layout;
}

/** The stretches (sorted, apart) a cut of `from..to` seconds reads: its samples' bytes, a second either side, from the index. */
function windowOf(file: ReadFile, window: string | null): [number, number][] {
  if (file.index === null || window === null) return [];
  const known = file.windows.get(window);
  if (known !== undefined) return known;
  const [from, to] = window.split("-").map(Number) as [number, number];
  const out: [number, number][] = [];
  // Its head (an index at a file's end says the file's start) left out: only the samples.
  for (const [a, b] of mp4.rangesFor({ ...file.index, head: 0 }, Math.max(from - 1, 0), to + 1)) {
    if (b <= a) continue;
    const last = out.at(-1);
    if (last !== undefined && a - last[1] < READER_GAP) last[1] = Math.max(last[1], b);
    else out.push([a, b]);
  }
  file.windows.set(window, out);
  return out;
}

/** Where an open-ended read from `from` is answered to (inclusive): the end of the index or the cut's stretch it's in, else a piece. */
function reach(file: ReadFile, layout: Layout, from: number, window: [number, number][]): number {
  const known: [number, number][] = layout.moov === null ? [...window] : [layout.moov, ...window];
  for (const [a, b] of known) {
    if (from >= a && from < b) {
      file.next = b;
      file.piece = READER_PIECE / 2;
      return Math.min(b, layout.size) - 1;
    }
  }
  // Read on from where the last piece ended: a bigger one; anywhere else, a small one. Never into what's known.
  file.piece = from === file.next ? Math.min(file.piece * 2, READER_PIECE_MOST) : READER_PIECE;
  let end = from + file.piece;
  for (const [a] of known) if (a > from) end = Math.min(end, a);
  end = Math.min(end, layout.size);
  file.next = end;
  return end - 1;
}

/** The kept piece holding byte `at`, and the start of the first one after it. */
function keptAt(file: ReadFile, at: number): { piece: Kept | null; after: number } {
  let after = Number.POSITIVE_INFINITY;
  for (const piece of file.kept) {
    if (at >= piece.at && at < piece.at + piece.bytes.length) return { piece, after };
    if (piece.at > at) {
      after = piece.at;
      break;
    }
  }
  return { piece: null, after };
}

/**
 * Keeps `bytes` (read at `at`) in memory; the index parsed once it's all here. Two reads at once (a keyframe's and a
 * cut's) may keep the same bytes twice: harmless, and let go with the file.
 */
function keepPiece(file: ReadFile, at: number, bytes: Uint8Array, moov: [number, number] | null): void {
  if (bytes.length === 0) return;
  const index = moov !== null && at >= moov[0] && at < moov[1];
  const piece: Kept = { at, bytes, index, seq: ++file.seq };
  file.kept.push(piece);
  file.kept.sort((a, b) => a.at - b.at);
  // The small pieces past their share: the least lately kept go first.
  let small = file.kept.reduce((sum, one) => sum + (one.index ? 0 : one.bytes.length), 0);
  while (small > READER_PIECES_KEPT) {
    let oldest: Kept | null = null;
    for (const one of file.kept) if (!one.index && one !== piece && (oldest === null || one.seq < oldest.seq)) oldest = one;
    if (oldest === null) break;
    small -= oldest.bytes.length;
    file.kept.splice(file.kept.indexOf(oldest), 1);
  }
  if (moov === null || file.index !== null || !index) return;
  // The index all here: read once, what the cuts' stretches come from.
  const whole = new Uint8Array(moov[1] - moov[0]);
  let filled = moov[0];
  for (const one of file.kept) {
    if (!one.index) continue;
    const from = Math.max(one.at, moov[0]);
    const to = Math.min(one.at + one.bytes.length, moov[1]);
    if (to <= from) continue;
    whole.set(one.bytes.subarray(from - one.at, to - one.at), from - moov[0]);
    // Sorted by where they start: the index is whole once they leave no gap to its end.
    if (from <= filled) filled = Math.max(filled, to);
  }
  if (filled < moov[1]) return;
  const parsed = mp4.fromMoov(whole);
  if (typeof parsed === "string") {
    diag.info("cloud", `a cut's footage has no index to read (${parsed}): read in pieces`);
    return;
  }
  file.index = parsed;
  file.windows.clear();
}

/** The reader's route on Edit's own port: `/api/cloud/reader/<file's id>/<its name>`. */
export const READER_ROUTE = "/api/cloud/reader/{id}/{name}";

/** The reader answers on Edit's own port, as a route (`readerRoutes`). */
export function readerRoutes(router: Router<App>): void {
  router.get(READER_ROUTE, ({ request, params }) => answerRead(request, params.id ?? ""));
}

/**
 * One read FFmpeg asks of the reader: a bounded range as asked (the keyframe's reads of the index), an open-ended
 * one to where `reach` says, from what's kept and the cloud's address. A read of the cloud that fails before the
 * answer starts is passed on as it came (its status; 502 when the cloud never answered), and one that fails while it's
 * sent drops the connection: FFmpeg sees what it saw from R2's own address and does what it did (tries again, or fails).
 */
export async function answerRead(request: Request, id: string): Promise<Response> {
  const file = readFiles.get(id);
  if (file === undefined) return new Response(null, { status: 404 });
  const address = new URL(request.url);
  const from0 = address.searchParams.get("from");
  const to0 = address.searchParams.get("to");
  const window = from0 !== null && to0 !== null && Number.isFinite(Number(from0)) && Number.isFinite(Number(to0)) ? `${Number(from0)}-${Number(to0)}` : null;
  const asked = /^bytes=(\d+)-(\d*)$/u.exec(request.headers.get("range") ?? "bytes=0-");
  if (asked === null) return new Response(null, { status: 416 });
  const failed = (error: unknown) =>
    error instanceof Upstream && error.status !== null ? new Response(null, { status: error.status }) : new Response(scrub(diag.messageOf(error)), { status: 502 });
  let layout: Layout;
  try {
    layout = await layoutOf(file);
  } catch (error) {
    return failed(error);
  }
  const from = Number(asked[1]);
  if (from >= layout.size) return new Response(null, { status: 416, headers: { "content-range": `bytes */${layout.size}` } });
  const stretches = windowOf(file, window);
  const end = asked[2] !== "" ? Math.min(Number(asked[2]), layout.size - 1) : reach(file, layout, from, stretches);
  // FFmpeg gone (it seeked elsewhere): what's being read for it stops.
  const gone = new AbortController();
  request.signal.addEventListener("abort", () => gone.abort(), { once: true });
  const parts = readStretch(file, layout, from, end, stretches, gone.signal);
  // The first part read before the answer starts, so a cloud that fails first is answered as it failed.
  let first: IteratorResult<Uint8Array> | null;
  try {
    first = await parts.next();
  } catch (error) {
    gone.abort();
    return failed(error);
  }
  const body = new ReadableStream<Uint8Array>({
    async pull(controller) {
      try {
        const next = first ?? (await parts.next());
        first = null;
        if (next.done) controller.close();
        else controller.enqueue(next.value);
      } catch (error) {
        // Dropped midway: the connection goes with it, and FFmpeg asks again from where it got to.
        controller.error(error);
      }
    },
    cancel() {
      gone.abort();
      void parts.return(undefined).catch(() => {});
    },
  });
  return new Response(body, {
    status: 206,
    headers: {
      "content-type": layout.type,
      "content-length": String(end - from + 1),
      "content-range": `bytes ${from}-${end}/${layout.size}`,
      "accept-ranges": "bytes",
      // FFmpeg seeks by opening the address again: no stale keep-alive connection behind it.
      connection: "close",
    },
  });
}

/**
 * The bytes `from..end` (inclusive), from what's kept and the cloud's address, as they come. The index, and a small
 * piece (never a cut's own stretch, megabytes read once), are kept as they pass, even when FFmpeg leaves midway.
 */
async function* readStretch(file: ReadFile, layout: Layout, from: number, end: number, stretches: [number, number][], signal: AbortSignal): AsyncGenerator<Uint8Array> {
  let at = from;
  while (at <= end) {
    const { piece, after } = keptAt(file, at);
    if (piece !== null) {
      const stop = Math.min(end + 1, piece.at + piece.bytes.length);
      yield piece.bytes.subarray(at - piece.at, stop - piece.at);
      at = stop;
      continue;
    }
    const upto = Math.min(end, after - 1);
    const answer = await upstream(file.url, at, upto, signal);
    const keeping = (layout.moov !== null && at >= layout.moov[0] && at < layout.moov[1]) || (upto - at < READER_PIECES_KEPT && !stretches.some(([a, b]) => at >= a && at < b));
    const chunks: Uint8Array[] = [];
    const begun = at;
    const body = answer.body?.getReader();
    try {
      for (;;) {
        let read: Awaited<ReturnType<ReadableStreamDefaultReader<Uint8Array>["read"]>> | undefined;
        try {
          read = await body?.read();
        } catch {
          // The cloud dropped it mid-answer: what came is kept, and FFmpeg asks again.
          break;
        }
        if (read === undefined || read.done) break;
        // Never past what was asked (and FFmpeg told).
        const bytes = read.value.subarray(0, Math.max(0, upto - at + 1));
        if (bytes.length === 0) break;
        if (keeping) chunks.push(bytes);
        at += bytes.length;
        yield bytes;
      }
    } finally {
      void body?.cancel().catch(() => {});
      if (keeping && chunks.length > 0) keepPiece(file, begun, joinBytes(chunks), layout.moov);
    }
    // Short: dropped as R2's own would have been.
    if (at <= upto) throw new Upstream("the cloud's answer ended early", null);
  }
}

function joinBytes(chunks: Uint8Array[]): Uint8Array {
  if (chunks.length === 1) return chunks[0]!;
  const out = new Uint8Array(chunks.reduce((sum, one) => sum + one.length, 0));
  let at = 0;
  for (const one of chunks) {
    out.set(one, at);
    at += one.length;
  }
  return out;
}

/** Excerpts of one file made at once from a file here (from the cloud's address, one at a time: `excerptsOf`). */
export const EXCERPTS_AT_ONCE = 3;
/**
 * Files at least this long (seconds) get a pieced proxy when read from R2 (a Drive file's) or put up by the backfill;
 * a shorter one's whole proxy is made instead. A disk's file an import answers is pieced whatever its length
 * (`piecedFromDisk`), and under this its pieces are all made behind the answer (`piecesBehind`).
 */
const PIECED_FROM = 1200;

/** The whole Drive file as one media: its proxy made straight from R2. */
async function wholeMedia(cache: string, original: Original, url: string): Promise<Made> {
  const probe = await probeUrl(url);
  const record = await getRecord(original.source);
  const ready = readyProxy(record);
  // A long file's proxy made a piece at a time as it's read (proxy_pieces.ts),
  // unless a whole one is there already; the whole one, as before, when that
  // can't be made. The registry keeps no pieced key (a Mac on an older build
  // makes its own whole proxy).
  if (ready === null && probe.kind === "video" && probe.duration >= PIECED_FROM) {
    const layout = await pieces.tryCreate(piecesContext(cache), original.source, original.key, probe);
    if (layout !== null) {
      const proxy = pieces.proxyKeyOf(original.source);
      return { path: previewPath(cache, proxy), name: original.name, probe, cloud: { source: original.source, original: original.key, proxy, size: original.size } };
    }
  }
  const proxy = ready ?? proxyKey(original.source);
  if (proxy === null) throw new Error("no proxy key");
  const local = localPath(cache, proxy);
  if (ready === null) {
    const madeHere = !isFile(local);
    try {
      if (madeHere) {
        await trace.timed("cloud", "cloud: make proxy", "make proxy", original.source, async () => {
          if (parent(local) !== null) fs.mkdirSync(parent(local)!, { recursive: true });
          await makeProxy(url, probe, local);
        });
      }
      await cloud.uploadFile(local, proxy);
      await putRecord({ source: original.source, proxyKey: proxy, proxyReady: true });
      // Kept, as `runUpload` keeps it.
    } catch (error) {
      if (madeHere) fs.rmSync(local, { force: true });
      throw error;
    }
  }
  return {
    path: previewPath(cache, proxy),
    name: original.name,
    probe,
    cloud: { source: original.source, original: original.key, proxy, size: original.size },
  };
}

/**
 * One excerpt (`start`..`end` seconds of the Drive file) as media: reused
 * when the registry has it, else cut into a scratch file, uploaded with its
 * proxy, and the scratch file removed.
 */
async function excerptMedia(
  cache: string,
  original: Original,
  url: string,
  start: number,
  end: number,
  stem: string,
  ext: string,
  /** Runs the cut itself (one at a time over the line: `excerptsOf`). */
  cutting: (cut: () => Promise<void>) => Promise<void> = (cut) => cut(),
  /** The bytes the cut reads from the cloud, when the reader's index says (`Reader.bytes`). */
  fromCloud: () => number | null = () => null,
): Promise<Made> {
  const source = excerptSource(original.file, start, end);
  const name = `${stem} ${scriptParts.clock(start)}-${scriptParts.clock(end)}.${ext}`;
  const record = await getRecord(source);
  const readyKey = readyOriginal(record);
  const readyProxyKey = readyProxy(record);
  if (record !== null && readyKey !== null && readyProxyKey !== null) {
    // Its full-quality file says what the media is (the proxy is smaller).
    const probe = await probeUrl(await getUrl(readyKey, HOUR));
    return {
      path: previewPath(cache, readyProxyKey),
      name: record.name,
      probe,
      cloud: { source, original: readyKey, proxy: readyProxyKey, size: Math.max(Math.trunc(record.size), 0) },
    };
  }
  const key = `edit/excerpts/${sourcePath(original.source)}/${millis(start)}-${millis(end)}.${ext}`;
  const proxy = proxyKey(source);
  if (proxy === null) throw new Error("no proxy key");
  const local = localPath(cache, proxy);
  const scratch = scratchFile(scratchDir(cache), ext);
  // The room is looked at before a byte is fetched (Nov 21): the file's index already says how big this excerpt is, so a
  // full disk no longer costs a whole fetch of it to find out (the bad-day run's no-room case: 30 MB fetched into a
  // disk with 12 MB free, then all of it again once there was room). What it needs here: the excerpt itself and its
  // proxy, at the proxy's most (4 Mbit/s). Where the index can't say, the cut finds out as before.
  const reads = fromCloud();
  if (reads !== null && reads > 0) {
    const need = reads + Math.ceil(((end - start) * 4_000_000) / 8);
    // By the rule work is admitted by (storage.ts `admit`): what's free, less what's promised, must stay above the
    // floor writes keep once this is written. The wait for room is ended by that same rule (`jobs.roomCheck`).
    if (Number.isFinite(storage.freeBytes(scratchDir(cache))) && storage.spare(scratchDir(cache), need, storage.WORK_FLOOR_BYTES) < 0) {
      const mb = Math.ceil(need / 1e6);
      throw new NoRoom(mb * 1e6, `Needs ${mb >= 1000 ? `${(mb / 1000).toFixed(1)} GB` : `${mb} MB`} free on this computer to cut the footage's excerpts: make room, and Edit goes on by itself.`);
    }
  }
  const mastered = `${scratch}${masters.MASTER_SUFFIX}`;
  try {
    await cutting(() => trace.timed("cloud", "cloud: cut excerpt", "cut excerpt", source, () => scriptParts.cut(url, start, end, scratch)));
    // Cut from an original R2 keeps as it came (a Drive file, Script mode's recording): the excerpt is stored as its
    // master (masters.ts), the original being its kept source. One cut from a master is a master already.
    const [file, stored] = (await excerptMaster(scratch, mastered, original, name)) ? [mastered, masters.masterKeyOf(key)] : [scratch, key];
    const probe = await native().probe(file);
    const size = sizeOf(file);
    await putRecord({ source, name, originalKey: stored, size });
    await publish(file, probe, source, stored, true, proxy, local);
    return { path: previewPath(cache, proxy), name, probe, cloud: { source, original: stored, proxy, size } };
  } finally {
    fs.rmSync(scratch, { force: true });
    fs.rmSync(mastered, { force: true });
  }
}

/** Whether excerpt `cut` of `original` was made a master at `out` (a video cut from an original that isn't one). */
async function excerptMaster(cut: string, out: string, original: { key: string }, name: string): Promise<boolean> {
  if (masters.isMasterKey(original.key) || (await native().probe(cut)).kind !== "video") return false;
  return (await trace.timed("cloud", "cloud: excerpt master", "excerpt master", name, () => masters.shrink(cut, out, name))) !== null;
}

// ---------------------------------------------------------------------------
// Archived projects: their big
// files freed, and brought back from their sources on restore.

/** What a media's cache folder keeps when its project is archived: the analysis (it cost money, and makes a restore free). */
const keptOnArchive = (name: string) =>
  ANALYSIS.includes(name) || name === "watch" || name === WATCH_KEYS || ["cloud-shared.json", "text-v1.json", "cuts-v1.json", "censor-v1.bin", "loudness-v1.bin"].includes(name);

/**
 * Frees project `id`'s footage on this machine once it's archived: its
 * proxies and downloads in Edit's own folders (never a user's file outside
 * them) and the previews made from them, unless another project here that
 * isn't archived uses the same file; the analysis stays. Returns the bytes freed.
 */
export function archiveHere(app: App, id: string, archived: Set<string>): number {
  const live = app.store.get(id);
  if (live === null) return 0;
  const home = app.store.home;
  const ours = [app.store.cacheDir(), join(home, "media"), join(home, "uploads")].map((dir) => `${dir}/`);
  const elsewhere = new Set<string>();
  for (const summary of app.store.list()) {
    if (summary.id === id || archived.has(summary.id)) continue;
    for (const media of app.store.get(summary.id)?.project.media ?? []) elsewhere.add(media.path);
  }
  let freed = 0;
  const remove = (path: string) => {
    try {
      const stat = fs.statSync(path);
      fs.rmSync(path, { recursive: true, force: true });
      freed += stat.isDirectory() ? 0 : stat.size;
    } catch {
      // Gone already.
    }
  };
  for (const media of live.project.media) {
    if (media.kind === "image" || elsewhere.has(media.path) || !ours.some((dir) => media.path.startsWith(dir))) continue;
    // Its previews, thumbnails and peaks go (found by the file, so before it goes); what was heard and seen stays.
    const dir = parent(app.media.paths(media.path).transcript);
    remove(media.path);
    if (dir === null) continue;
    let names: string[] = [];
    try {
      names = fs.readdirSync(dir);
    } catch {
      names = [];
    }
    for (const name of names) if (!keptOnArchive(name)) remove(join(dir, name));
  }
  setNoFootage(home, id, true);
  diag.info("cloud", `${id}: archived here, ${Math.round(freed / 1e6)} MB freed`);
  return freed;
}

/**
 * Brings an archived project's cloud footage back from where it came from:
 * each Drive or YouTube recording downloaded to R2 again (the registry says
 * it isn't there), and each excerpt cut at the same bounds, so its keys, its
 * proxy here and the project's media are what they were. Media that came
 * from a disk can't come back and are returned, by name.
 */
export async function restoreHere(app: App, id: string, progress: (bytes: number, total: number | null, name: string) => void = () => {}): Promise<string[]> {
  const live = app.store.get(id);
  if (live === null) throw new Error("no such project");
  const home = app.store.home;
  const cache = app.store.cacheDir();
  const lost: string[] = [];
  const originals = fetchedOriginals(home, cache);
  try {
    for (const media of live.project.media) {
      const source = media.cloud?.source;
      if (source === undefined || isFile(media.path)) continue;
      const found = /^(drive|youtube|post):([^#]+)(?:#(\d+)-(\d+))?$/u.exec(source);
      if (found === null) {
        lost.push(media.name);
        continue;
      }
      await originals.remake(media, fileOfSource(source.split("#")[0]!)!, progress);
    }
  } finally {
    await originals.done();
  }
  setNoFootage(home, id, false);
  return lost;
}

/** What a source is fetched by (`script.footageFile`'s form): a Drive file's id, else the source itself; null for a disk's file. */
export function fileOfSource(base: string): string | null {
  if (base.startsWith("drive:")) return base.slice("drive:".length);
  return youtube.idOf(base) !== null || posts.urlOf(base) !== null || finished.reviewOf(base) !== null ? base : null;
}

/**
 * Each source's original fetched once (from Drive or a finished video to R2,
 * or a YouTube video or post downloaded here first and put back) unless the
 * registry has it, and media made from it again (`remake`) at their own
 * bounds, so their keys and proxies are what they were. `done` removes the
 * downloads kept here for cutting.
 */
function fetchedOriginals(home: string, cache: string) {
  const scratch = scratchDir(cache);
  const originals = new Map<string, Promise<[Original, string | null]>>();
  // Whole Drive copies brought down once to cut restored excerpts locally when there's room (not cutting straight from R2).
  const driveLocals = new Map<string, Promise<string | null>>();
  const originalOf = (file: string, progress: (bytes: number, total: number | null, name: string) => void) => {
    let found = originals.get(file);
    if (found === undefined) {
      found =
        youtube.idOf(file) !== null
          ? youtubeOriginal(home, file, scratch, progress)
          : posts.urlOf(file) !== null
            ? postOriginal(home, file, scratch, progress)
          : finished.reviewOf(file) !== null
            ? reviewOriginal(file, scratch, progress)
            : driveOriginal(file, scratch, progress).then((one): [Original, null] => [one, null]);
      originals.set(file, found);
    }
    return found;
  };
  const localForExcerpts = (file: string, original: Original): Promise<string | null> => {
    let found = driveLocals.get(file);
    if (found === undefined) {
      found =
        original.size > 0 && storage.spare(scratch, original.size, storage.KEEP_FREE_LEAST_BYTES) >= 0
          ? wholeHere(cache, original).catch((error: unknown) => {
              if (isBug(error)) throw error;
              diag.warn("cloud", `${original.name}: couldn't bring it here to cut restored excerpts (${scrub(diag.messageOf(error))}); cutting from R2`);
              return null;
            })
          : Promise.resolve(null);
      driveLocals.set(file, found);
    }
    return found;
  };
  return {
    /** `media` made again from `file` (its own source's, or a replacement for it): the whole file, or the excerpt its source's bounds name. */
    async remake(media: Media, file: string, progress: (bytes: number, total: number | null, name: string) => void): Promise<Made> {
      const [original, local] = await originalOf(file, progress);
      const bounds = /#(\d+)-(\d+)$/u.exec(media.cloud?.source ?? "");
      if (bounds === null) {
        const url = local ?? (await getUrl(original.key, 6 * HOUR));
        return wholeMedia(cache, original, url);
      }
      const cutFrom = local ?? (await localForExcerpts(file, original)) ?? (await getUrl(original.key, 6 * HOUR));
      const ext = extension(media.cloud!.original) ?? "mp4";
      return excerptMedia(cache, original, cutFrom, Number(bounds[1]) / 1000, Number(bounds[2]) / 1000, takeChars(fileStem(original.name) ?? "footage", 40), ext);
    },
    async done(): Promise<void> {
      // A YouTube download is on R2 again: its copy here goes.
      for (const pending of originals.values()) {
        const [, local] = await pending.catch((): [null, null] => [null, null]);
        if (local !== null) fs.rmSync(parent(local) ?? local, { recursive: true, force: true });
      }
      for (const pending of driveLocals.values()) {
        const file = await pending.catch(() => null);
        if (file !== null) fs.rmSync(file, { force: true });
      }
    },
  };
}

// ---------------------------------------------------------------------------
// Footage the footage sweep cleared (mamagi's footage.ts): brought back from
// its sources (archive.ts `bringBack`).

/**
 * A project's footage as the footage sweep counts it (mamagi footagePlan.ts
 * `footageOf`, the same rule): each medium imported from a source with a
 * proxy of its own, not a render, sound, picture, library sound or coded
 * effect that went up as itself. By source (`drive:<id>`, an excerpt's `#…`
 * left off), in the project's order.
 */
export function footageBySource(project: Project): Map<string, Media[]> {
  const out = new Map<string, Media[]>();
  for (const media of project.media) {
    const cloudMedia = media.cloud;
    if (cloudMedia == null || cloudMedia.proxy === undefined || cloudMedia.proxy === cloudMedia.original) continue;
    if (media.library != null || media.effect != null || (media.kind !== "video" && media.kind !== "audio")) continue;
    const base = cloudMedia.source.split("#")[0]!;
    out.set(base, [...(out.get(base) ?? []), media]);
  }
  return out;
}

/** A source whose footage can't be fetched again as it was: by its name, and why. */
export interface Unfetchable {
  source: string;
  name: string;
  why: string;
}

/**
 * The footage of `id` that isn't in the cloud and can't be fetched again
 * from where it came from: a file from someone's disk, a Drive file deleted
 * or no longer shared, a YouTube video taken down, a review link deleted.
 * A source that can't be asked about now is taken as there (fetching it says
 * if it isn't). YouTube is asked through the proxy first, sparingly.
 */
export async function unfetchable(app: App, id: string): Promise<Unfetchable[]> {
  const live = app.store.get(id);
  if (live === null) throw new Error("no such project");
  const groups = footageBySource(live.project);
  const records = new Map((await listRecords([...groups.values()].flat().map((media) => media.cloud!.source).concat([...groups.keys()]))).map((record) => [record.source, record]));
  const scratch = scratchDir(app.store.cacheDir());
  const out: Unfetchable[] = [];
  for (const [base, media] of groups) {
    // Still there (another project kept it): nothing to fetch.
    if (media.every((one) => readyOriginal(records.get(one.cloud!.source) ?? null) !== null)) continue;
    const name = records.get(base)?.name ?? media[0]!.name;
    const file = fileOfSource(base);
    if (file === null) {
      out.push({ source: base, name, why: base.startsWith("sha256:") ? "It came from someone's disk, so it can't be downloaded again." : "Edit doesn't know where it came from." });
      continue;
    }
    try {
      if (base.startsWith("drive:")) await scriptParts.resolve(file, join(scratch, `.check-${file}`));
      else if (youtube.idOf(base) !== null) await youtube.ask(app.store.home, youtube.idOf(base)!, ["--skip-download", "--no-warnings", "--print", "id"], ["proxy", "straight"], (asked) => asked.code === 0, { area: "footage", sparing: true, timeoutMs: 30_000 });
      else if (finished.reviewOf(base) !== null) await finished.fullFile(base);
    } catch (error) {
      if (error instanceof steps.NeedsPerson) out.push({ source: base, name, why: diag.messageOf(error) });
      else if (error instanceof youtube.Unanswered && error.gone) out.push({ source: base, name, why: "YouTube doesn't have this video any more." });
      else if (finished.reviewOf(base) !== null) out.push({ source: base, name, why: "Its review link is gone." });
    }
  }
  return out;
}

/** How one source is going as it's brought back. */
export type BackStep = { state: "downloading"; bytes: number; total: number | null } | { state: "cutting"; done: number; total: number } | { state: "done" } | { state: "failed"; error: string };

/**
 * Fetches `id`'s footage again, each source in `files` from `file` (its own,
 * or the replacement the person gave: a Drive or YouTube link to the same
 * video), and puts each of its media back as it was made: a replacement's
 * new keys saved in the project, the timeline untouched. `step(source, …)`
 * as each goes; one that fails says so and the rest carry on.
 */
export async function fetchFootageAgain(app: App, id: string, files: { source: string; file: string }[], step: (source: string, now: BackStep) => void): Promise<void> {
  const live = app.store.get(id);
  if (live === null) throw new Error("no such project");
  const groups = footageBySource(live.project);
  const originals = fetchedOriginals(app.store.home, app.store.cacheDir());
  try {
    for (const { source, file } of files) {
      const media = groups.get(source) ?? [];
      try {
        const made = new Map<string, Made>();
        for (const one of media) {
          made.set(one.id, await originals.remake(one, file, (bytes, total) => step(source, { state: "downloading", bytes, total })));
          if (media.length > 1) step(source, { state: "cutting", done: made.size, total: media.length });
        }
        await app.store.update(id, "cloud", (project) => {
          for (const one of project.media) {
            const again = made.get(one.id);
            if (again === undefined || again.cloud === null) continue;
            one.cloud = again.cloud;
            one.path = again.path;
          }
        });
        for (const again of made.values()) for (const key of [again.cloud?.original, again.cloud?.proxy]) if (key !== undefined) forgetKeyVerdict(key);
        step(source, { state: "done" });
      } catch (error) {
        if (isBug(error)) throw error;
        step(source, { state: "failed", error: diag.messageOf(error) });
      }
    }
  } finally {
    await originals.done();
  }
}

// ---------------------------------------------------------------------------
// Opening a cloud project here.

/** The R2 key playback streams for a cloud medium: its proxy (sound and light views use it too). */
export function streamKey(cloudMedia: { proxy?: string } | null | undefined, kind: string): string | null {
  if (cloudMedia === null || cloudMedia === undefined) return null;
  if (kind !== "proxy" && kind !== "audio" && kind !== "light") return null;
  const key = cloudMedia.proxy ?? null;
  return key !== null && cloud.validKey(key) ? key : null;
}

/** Signed streaming URLs by key, kept until an hour before they lapse: a block read costs R2's round trip, not the relay's too. */
const signedStreams = new Map<string, { url: string; until: number }>();

/**
 * The URL a proxy's 2 MiB blocks are read from (`edge`, cloud_blocks.ts), or R2's own for any other read.
 * Blocks go through the relay's edge cache when the relay has one (its media.ts, on media.spheceo.com since
 * Nov 3; R2's own URL otherwise): measured from South Africa on a 2.6 GB proxy, a block took 1.2–1.4 s from R2,
 * 0.55–0.9 s the first time through the edge and 55–92 ms after, also for another Mac's signature.
 * The edge answers bounded ranges of up to 8 MiB only, so FFmpeg's and any open-ended reads keep R2's URL.
 */
async function streamingUrl(key: string, viaEdge = false): Promise<string> {
  const kept = `${viaEdge ? "edge" : "r2"} ${key}`;
  const known = signedStreams.get(kept);
  if (known !== undefined && Date.now() < known.until) return known.url;
  const url = viaEdge ? await cloud.presign(key, "GET", 6 * HOUR, true) : await getUrl(key, 6 * HOUR);
  signedStreams.set(kept, { url, until: Date.now() + 5 * HOUR * 1000 });
  return url;
}

/** Forgets `key`'s signed URLs (a lapsed or refused one is signed again). */
function forgetStreams(key: string) {
  signedStreams.delete(`edge ${key}`);
  signedStreams.delete(`r2 ${key}`);
}

/**
 * A proxy's bytes from this Mac's own copy, while it's here: the copy an
 * import made (kept after its upload lands, until the cache's budget lets it
 * go) or the whole preview fetched for the native player (local_previews.ts). The import answers once the proxy is made, so the
 * media's analysis started at once and read it through R2 before it was
 * there: the thumbnails, waveform and censor check of every such import
 * failed with a 404 (Nov 3, Robyn in custody on the old path). Footage that's
 * its own proxy (an `edit/originals/` key: maps, interview cuts, most sound)
 * is served from its whole copy too, the same bytes as R2's. Null when
 * there's no whole copy here (it's read from R2).
 */
export function fromLocalCopy(request: Request, cache: string, key: string): Response | null {
  const local = localPath(cache, key);
  if (!isFile(local)) return null;
  const response = serveFile(request, local);
  response.headers.set("cache-control", "no-cache");
  return response;
}

/**
 * A cloud medium's bytes for the preview, read from R2 by this server (the
 * range asked, passed through): never a redirect, since the bucket has no
 * CORS policy for the page (Repack proxies it for the same reason), so the
 * page's read of a redirect failed every time, its decoder retried in silence
 * and the preview sat on "Loading frame…" until the file happened to come
 * down (Oct 24). Null when it has no proxy in the cloud.
 */
export async function streamFromCloud(request: Request, cloudMedia: { proxy?: string } | null | undefined, kind: string): Promise<Response | null> {
  const key = streamKey(cloudMedia, kind);
  if (key === null) return null;
  // A proxy made on this Mac and still here (its upload behind the import): read from here.
  if (playbackBlocks !== null) {
    const here = fromLocalCopy(request, parent(parent(playbackBlocks)!)!, key);
    if (here !== null) return here;
  }
  if (!cloud.enabled()) return null;
  // A pieced proxy (proxy_pieces.ts) is answered from its pieces, made as they're read.
  const pieced = pieces.baseOf(key);
  if (pieced !== null && playbackBlocks !== null) {
    const context = piecesContext(parent(parent(playbackBlocks)!)!);
    // The page's reads (not the preview path's, FFmpeg's) are answered 503 past 15 s, and ask again. A
    // background render's (`behind`) are made like the fill's pieces, giving way to anyone waiting.
    const url = new URL(request.url);
    const native = url.pathname === PLAYBACK_ROUTE;
    return pieces.serve(context, request, pieced, native ? null : 15_000, url.searchParams.get("behind") !== "1").catch((error: unknown) => {
      diag.warn("pieces", `reading ${key}: ${diag.scrub(diag.messageOf(error))}`);
      return new Response(diag.scrub(diag.messageOf(error)), { status: 503, headers: { "retry-after": "5" } });
    });
  }
  const range = request.headers.get("range");
  // The page's bounded reads come from big blocks read once and kept a while (cloud_blocks.ts); anything else straight from R2.
  if (playbackBlocks !== null) {
    // The page's player reads it now: the whole file comes next, so the rest of it is read here.
    if (/^\/api\/projects\/[^/]+\/media\//u.test(new URL(request.url).pathname)) localPreviews.fetchNow(key, localPath(parent(parent(playbackBlocks)!)!, key));
    // Through the edge, and R2's own URL too where the edge is slow to answer a read someone waits on.
    const source = Object.assign(() => streamingUrl(key, true), { direct: () => streamingUrl(key) });
    const served = await cloudBlocks.serve(playbackBlocks, key, range, source).catch((error: unknown) => {
      diag.warn("cloud", `reading ${key} in blocks: ${diag.messageOf(error)}`);
      forgetStreams(key);
      return null;
    });
    if (served !== null) return served;
  }
  // Straight to R2 (no block to serve it): the page waited on the link, so it counts as a viewer miss too.
  cloudBlocks.noteViewerMiss();
  for (let attempt = 0; ; attempt++) {
    const answer = await fetch(await streamingUrl(key), { headers: range === null ? {} : { range }, signal: request.signal });
    // A signature that lapsed early (a clock off): signed again, once.
    if (answer.status === 403 && attempt === 0) {
      void answer.body?.cancel();
      forgetStreams(key);
      continue;
    }
    const headers = new Headers({ "cache-control": "no-cache" });
    for (const name of ["content-type", "content-length", "content-range", "accept-ranges", "etag", "last-modified"]) {
      const value = answer.headers.get(name);
      if (value !== null) headers.set(name, value);
    }
    return new Response(answer.body, { status: answer.status, headers });
  }
}

/** The fill of pieces under way per project, and the frame it began from. */
const fills = new Map<string, { from: number; stopped: boolean }>();

/** Whether project `id`'s long videos' pieces are being brought here now (`fillPieces`). */
export function filling(id: string): boolean {
  return fills.has(id);
}

/** About what a piece of a long video takes on the disk (a minute of a 1080p proxy, with room to spare). */
const PIECE_ROOM = 150_000_000;

/** Seams for tests. */
export const fillHooks = {
  fill: (context: pieces.Context, wants: { base: string; seconds: number }[], stop: () => boolean): Promise<number> => pieces.fill(context, wants, stop),
};

/**
 * Brings the pieces of every pieced proxy (proxy_pieces.ts: a video of 20
 * minutes or more) that project `id`'s timeline plays onto this Mac, in the
 * timeline's order from frame `from`, behind the viewer; one fill a project
 * (asked again from the same frame while one runs: nothing; from another: the
 * older stops). For the page's player and Edit.app's window alike: from
 * Nov 9 to 10 a project the window drew got none (the block prefetch was
 * turned off for it, and this was inside it), so on a Mac without the footage
 * each minute of a long video came from R2 at the moment it was first played.
 */
export function fillPieces(app: App, id: string, from = 0): void {
  if (playbackBlocks === null || !cloud.enabled()) return;
  const live = app.store.get(id);
  if (live === null) return;
  const running = fills.get(id);
  if (running !== undefined) {
    if (running.from === from) return;
    running.stopped = true;
  }
  const project = live.project;
  const fps = project.settings.fps > 0 ? project.settings.fps : 30;
  const wants: { base: string; seconds: number }[] = [];
  // The pieces the timeline plays in the next minute from `from` (the playhead, as a play warms every 5 s): they come
  // during a play however slow the line, as the next minute's whole copies do (local_previews.ts `SOON_SECONDS`).
  const soon: { base: string; seconds: number }[] = [];
  for (const clip of [...project.clips].sort((a, b) => a.start - b.start)) {
    if ((clip.type !== "video" && clip.type !== "audio") || clip.start + clip.duration <= from) continue;
    const media = mediaOf(project, clip.media);
    const base = pieces.baseOf(streamKey(media?.cloud, "proxy") ?? "");
    if (base === null) continue;
    const speed = clip.speed ?? 1;
    // Half a piece of the source at a time (a fast clip passes through more of it): every piece it plays, once.
    const step = Math.max(1, Math.floor((pieces.PIECE_SECONDS / 2 / Math.max(speed, 1)) * fps));
    for (let frame = Math.max(clip.start, from); frame < clip.start + clip.duration; frame += step) {
      const want = { base, seconds: (clip.source_in ?? 0) + ((frame - clip.start) / fps) * speed };
      (frame < from + SOON_PIECES_SECONDS * fps ? soon : wants).push(want);
    }
  }
  if (wants.length === 0 && soon.length === 0) {
    fills.delete(id);
    return;
  }
  const mine = { from, stopped: false };
  fills.set(id, mine);
  const stop = () => mine.stopped;
  const cache = app.store.cacheDir();
  const floorKey = (soon[0] ?? wants[0])!.base;
  // Behind the viewer like the block prefetch: making pieces reads R2 too, so it starts only once the viewer rests.
  // While a play is shown the next minute's pieces still come; the rest come only where the line has room beside the
  // play (cloud_blocks.ts `fillsAllowed`), else wait between pieces until it has, or the play stops or holds (until
  // Nov 20 every piece waited for a pause). It stops where a piece would take the disk under its floor (storage.ts
  // `footageFloor`: the open project's footage down to the work's floor), as whole copies do.
  const thin = () => playing.showing() && cloudBlocks.fillsAllowed() === 0;
  void (async () => {
    for (;;) {
      if (!(await cloudBlocks.waitForViewerRest(stop))) return;
      let paused = false;
      let full = false;
      const enough = (later: boolean) => () => {
        if (mine.stopped) return true;
        if (later && thin()) return (paused = true);
        if (storage.spare(cache, PIECE_ROOM, storage.footageFloor(cache, floorKey)) < 0) return (full = true);
        return false;
      };
      // At rest, one fill in the timeline's order; beside a play on a thin line, the next minute's first, on their own.
      const first = thin() ? soon : [];
      const rest = first.length > 0 ? wants : [...soon, ...wants];
      if (first.length > 0) await fillHooks.fill(piecesContext(cache), first, enough(false));
      if (!full && !mine.stopped && rest.length > 0) await fillHooks.fill(piecesContext(cache), rest, enough(true));
      if (full) diag.info("pieces", `${id}: its long videos' pieces stream on, the disk too full to keep them`);
      if (!paused || mine.stopped) return;
      while (!mine.stopped && thin()) await Bun.sleep(playing.hooks.pollMs);
    }
  })()
    .catch((error: unknown) => diag.warn("pieces", `${id}: ${diag.messageOf(error)}`))
    .finally(() => {
      if (fills.get(id) === mine) fills.delete(id);
    });
}

/** Seconds of the timeline from the playhead whose long videos' pieces come during a play however slow the line. */
const SOON_PIECES_SECONDS = 60;

/**
 * Projects being got ready to open on this Mac (footage_ready.ts, while its dialog is up): the frames its first step
 * brings (`head`), until when that holds (the dialog asks again every second; one closed lets it lapse).
 */
export const preparing = new Map<string, { head: number; until: number }>();

/** Where each project's viewer last was (a frame: playback_ready.ts `warm`), so an open's prefetch orders from there. */
const viewerAt = new Map<string, number>();
/** How many files each project's last prefetch said were queued. */
const queuedSaid = new Map<string, number>();

/** Where the edit's parts start (intro, cut-ins, story, outro: frames), where a person often jumps to. */
function partStarts(project: Project): number[] {
  try {
    return native()
      .sections(project as never)
      .parts.map((part) => part.start);
  } catch {
    return [];
  }
}

/**
 * The footage project `id`'s timeline plays, brought here from frame `from` on (where its viewer last was, else
 * the start): each file whole, in the order a person is likely to watch from there (local_previews.ts
 * `fetchInPlayheadOrder`: the next half minute, the edit's start, each part's start, then on), and a long video's
 * pieces (`fillPieces`). For both players: Edit.app's window reads the same whole copies (native_preview.ts), and
 * until Nov 16 a jump in it moved only the one file it was reading up. Until Nov 15 this read 2 MiB blocks of the
 * next ten minutes of the timeline (and at most 600 MB) behind the viewer, and nothing further. How many files were
 * queued.
 */
export async function prefetchProject(app: App, id: string, from?: number): Promise<number> {
  if (playbackBlocks === null || !cloud.enabled()) return 0;
  const at = from ?? viewerAt.get(id) ?? 0;
  if (from !== undefined) viewerAt.set(id, from);
  // A long video's pieces are the one footage form both players read, so they come down for either.
  fillPieces(app, id, at);
  const live = app.store.get(id);
  if (live === null) return 0;
  // Being watched here: its footage is work, kept down to the work's floor (storage.ts `footageFloor`).
  storage.noteOpenFootage(id, footageKeys(live.project));
  // Being got ready to open (footage_ready.ts): its first minutes first, in the timeline's order, the graphics last.
  const getting = preparing.get(id);
  const head = getting !== undefined && getting.until > Date.now() ? getting.head : undefined;
  const queued = localPreviews.fetchInPlayheadOrder(app.store.cacheDir(), live.project, at, head === undefined ? partStarts(live.project) : [], head);
  // Said when it changes, not at every warm (every 5 s of a play).
  if (queued > 0 && queuedSaid.get(id) !== queued) {
    queuedSaid.set(id, queued);
    diag.info("cloud", `${id}: ${queued} files of its footage queued to come down whole as the disk has room, from frame ${at}`);
  }
  return queued;
}

/** Every stream key `project`'s footage is read by, and each long video's base (its pieces'). */
function footageKeys(project: Project): string[] {
  const out: string[] = [];
  for (const media of project.media) {
    const key = streamKey(media.cloud, "proxy");
    if (key === null) continue;
    out.push(key);
    const base = pieces.baseOf(key);
    if (base !== null) out.push(base);
  }
  return out;
}

/** Where cloud previews' 2 MiB blocks are kept (cloud_blocks.ts), once playback is configured. */
export function blocksRoot(): string | null {
  return playbackBlocks;
}

/**
 * A cloud preview's whole copy for the players (local_previews.ts), through its 2 MiB blocks in the fill's lane
 * (cloud_blocks.ts `fetchWhole`), so a copy coming down never takes the link from a read someone waits on; as one
 * read where playback isn't configured.
 */
export function fetchWholeCopy(key: string, local: string, room?: (left: number, size: number) => boolean): Promise<void> {
  if (playbackBlocks === null) return fetchKey(key, local);
  return cloudBlocks.fetchWhole(playbackBlocks, key, local, () => streamingUrl(key, true), room);
}

/** What `key`'s blocks are read from (the relay's edge, else R2), for a read ahead of the viewer (playback_ready.ts). */
export function blockUrl(key: string): cloudBlocks.BlockSource {
  return Object.assign(() => streamingUrl(key, true), { direct: () => streamingUrl(key) });
}

/**
 * The cloud stills a render of `project` reads, fetched again where the cache
 * dropped them: they're downloaded when a project opens, but the cleaner
 * evicts `cloud/originals` past the budget, and every frame with one then
 * failed ("ImageIO couldn't decode the image", Oct 31: the 16-Year-Old
 * edit's Windows screens, which the agent could no longer look at). Only
 * files in this cache's own cloud folder; a failed fetch leaves the render
 * to say why.
 */
export async function restoreStills(app: App, project: Project): Promise<void> {
  const own = join(app.store.cacheDir(), "cloud");
  const gone = project.media.filter((media) => media.kind === "image" && media.cloud != null && media.path.startsWith(own) && !isFile(media.path));
  if (gone.length === 0) return;
  // Bounded: with the relay away a render says what's missing in seconds, not minutes (the fetch carries on).
  let timer: ReturnType<typeof setTimeout> | undefined;
  const waited = new Promise<void>((resolve) => (timer = setTimeout(resolve, RESTORE_WAIT_MS)));
  const fetched = Promise.all(
    gone.map((media) => {
      const key = media.cloud!.proxy ?? media.cloud!.original;
      if (!cloud.validKey(key)) return Promise.resolve();
      return trace.timed("cloud", "cloud: fetch image again", "fetch image again", key, () => fetchKey(key, media.path)).catch((error: unknown) => diag.warn("cloud", `${media.name}: ${failure(error)}`));
    }),
  );
  await Promise.race([fetched, waited]);
  clearTimeout(timer);
}

/** How long a render waits for `restoreStills`. */
const RESTORE_WAIT_MS = 20_000;

/** Prepares cloud playback locations and cached analysis; only still images are downloaded. */
export function ensureLocal(app: App, id: string): Promise<void> {
  // One at a time per project: a second ask (another open, a pull) shares it.
  const running = ensuring.get(id);
  if (running !== undefined) return running;
  const done = ensureLocalNow(app, id).finally(() => ensuring.delete(id));
  ensuring.set(id, done);
  return done;
}

/** `ensureLocal`s under way, by project. */
const ensuring = new Map<string, Promise<void>>();

async function ensureLocalNow(app: App, id: string): Promise<void> {
  let fetched: string | null = null;
  try {
    await preparePlayback(app, id);
  } catch (error) {
    fetched = failure(error);
  }
  // Shared analysis is keyed by the streamed input, without requiring a video file.
  await fetchAnalysis(app, id);
  // Music and sound effects say so on the media, not just by their path (never transcribed).
  await seams.library.tagSounds(app, id).catch((error: unknown) => diag.warn("library", `${id}: its music and sound effects weren't tagged: ${diag.messageOf(error)}`));
  const live = app.store.get(id);
  const left = live === null ? [] : stranded(live.project);
  const one = left.length === 1;
  const missing =
    left.length === 0
      ? null
      : `${left.length} ${one ? "file isn't" : "files aren't"} on this machine and not in the cloud (${left.join(", ")}): open the project on the machine that made ${one ? "it" : "them"} so ${one ? "it" : "they"} upload${one ? "s" : ""}`;
  cloudProjectsOf(app)?.setMissing(id, missing);
  if (missing !== null) diag.warn("cloud", `${id}: ${missing}`);
  if (fetched === null && missing === null) return;
  if (fetched === null) throw new Error(missing!);
  if (missing === null) throw new Error(fetched);
  throw new Error(`${fetched}; ${missing}`);
}

/**
 * Resolves cloud playback keys and this machine's inputs. Still images use
 * ImageIO and need a local copy; video and audio never fetch their proxies.
 * Media replaced during the lookup are resolved again for their new source.
 */
async function preparePlayback(app: App, id: string, round = 0): Promise<void> {
  const live = app.store.get(id);
  if (live === null) throw new Error("no such project");
  const cache = app.store.cacheDir();
  // Media whose file isn't here: (media id, name, source, proxy key if known).
  const missing: [string, string, string, string | null][] = [];
  for (const media of live.project.media) {
    if (media.cloud == null || (media.kind === "image" && isFile(media.path))) continue;
    if (playbackKey(media.path) === media.cloud.proxy) continue;
    missing.push([media.id, media.name, media.cloud.source, media.cloud.proxy ?? null]);
  }
  if (missing.length === 0) return;
  const enabled = cloud.enabled();
  // A proxy another machine finished after this project was saved.
  const unknown = missing.filter(([, , , proxy]) => proxy === null).map(([, , source]) => source);
  let records: Record_[] = [];
  if (enabled && unknown.length > 0) {
    try {
      records = await listRecords(unknown);
    } catch (error) {
      diag.warn("cloud", `listing proxies: ${failure(error)}`);
      records = [];
    }
  }
  // A media whose upload another machine hasn't finished has no proxy yet.
  const unready: string[] = [];
  const jobs: [string, string, string, string][] = [];
  for (const [media, name, source, proxy] of missing) {
    let key = proxy ?? readyProxy(records.find((record) => record.source === source) ?? null);
    if (key !== null && !cloud.validKey(key)) key = null;
    if (key === null) {
      unready.push(name);
      continue;
    }
    const item = mediaOf(live.project, media);
    jobs.push([media, key, item?.kind === "image" ? localPath(cache, key) : playbackPath(key, app.port), source]);
  }
  // Three at a time; the ones already in this machine's cache cost nothing.
  const results: ({ ok: [string, string, string, string] } | { error: string })[] = [];
  for (let at = 0; at < jobs.length; at += PARALLEL) {
    const batch = jobs.slice(at, at + PARALLEL);
    results.push(
      ...(await Promise.all(
        batch.map(async ([media, key, local, source]) => {
          if (!enabled && !isFile(local)) {
            return { error: `${key} isn't on this machine and Edit isn't signed in (the cloud needs it)` };
          }
          try {
            if (playbackKey(local) === null) await trace.timed("cloud", "cloud: fetch image", "fetch image", key, () => fetchKey(key, local));
            return { ok: [media, key, playbackKey(local) === null ? canonical(local) : local, source] as [string, string, string, string] };
          } catch (error) {
            return { error: failure(error) };
          }
        }),
      )),
    );
  }
  const errors: string[] = [];
  if (unready.length > 0) errors.push(`still uploading from another machine: ${unready.join(", ")}`);
  const found: [string, string, string, string][] = [];
  for (const result of results) {
    if ("ok" in result) found.push(result.ok);
    else errors.push(result.error);
  }
  // Media replaced while their proxies downloaded: fetched again.
  let replaced = 0;
  if (found.length > 0) {
    const repoint = (project: Project) => {
      replaced = 0;
      for (const [mediaId, key, local, source] of found) {
        const media = project.media.find((item) => item.id === mediaId);
        if (media?.cloud === undefined || media.cloud === null) continue;
        // Still the media it was fetched for, and still not here.
        if (media.cloud.source !== source) {
          replaced += 1;
          continue;
        }
        // The library's own folder said what it was; the cache's won't.
        const library = libraryKindOf(media.path);
        if (library !== null && media.library === undefined) media.library = library;
        carryAnalysis(cache, media.path, local);
        media.path = local;
        media.cloud.proxy = key;
      }
    };
    // Where its files are on this computer is this computer's business, never a change of the shared project: saved
    // here only, as a pull is, and only when it changes something (Dec 2, #43: a finished project opened on kenobi to
    // read it took the lock and pushed "Edit (cloud)" revisions of its footage's places). The next push, if someone
    // works on it here, takes it along; the next pull brings the cloud's, and this runs again.
    const current = app.store.checkout(id);
    if (current === null) throw new Error("no such project");
    const before = JSON.stringify(current.project.media);
    repoint(current.project);
    let saved: Project = app.store.get(id)!.project;
    if (JSON.stringify(current.project.media) !== before) {
      const was = saved;
      saved = app.store.putFromCloud(current.project, "cloud").project;
      // Edit's own change, not a person's: what the agent knows takes it along (store.ts `agentView`).
      agentView.background(id, was, saved);
    }
    // Compact thumbnails and waveforms; streamed inputs never make local previews.
    for (const [mediaId] of found) {
      const media = mediaOf(saved, mediaId);
      if (media !== undefined) app.media.ensure(media.path, probeOf(media));
    }
  }
  if (replaced > 0 && round < 3) {
    await preparePlayback(app, id, round + 1);
  }
  if (errors.length > 0) {
    diag.warn("cloud", `${id}: ${errors.join("; ")}`);
    throw new Error(`some of the project's files couldn't be fetched: ${errors.join("; ")}`);
  }
}

// ---------------------------------------------------------------------------
// Exports read the originals.

/** What an export made on the side (waveform levels for its originals); removed by `release`. */
class ExportOriginals implements Originals {
  readonly dirs: string[] = [];
  readonly sounds: Record<string, string> = {};
  excerpts: ExportExcerpt[] = [];
  /** Lets the cleaner have the excerpts again. */
  unpin: () => void = () => {};
  /** Lets the cleaner have again the other copies here it reads (renders, stills, sound copies): `hold`'s. */
  private held: (() => void)[] = [];

  /** Holds `paths` (copies in the cache the export reads) against the cleaner until it's released. */
  hold(paths: string[]): void {
    if (paths.length > 0) this.held.push(exportExcerpts.pin(paths));
  }

  release(): void {
    for (const dir of this.dirs) fs.rmSync(dir, { recursive: true, force: true });
    this.dirs.length = 0;
    this.unpin();
    for (const unpin of this.held.splice(0)) unpin();
  }
}

/** The media frames `start..end` of `project` use (pictures, sounds and the waveforms drawn from them). */
export function usedMedia(project: Project, start: number, end: number): string[] {
  const used = new Set<string>();
  for (const clip of project.clips) {
    if (clip.start >= end || clip.start + clip.duration <= start) continue;
    const media = clipSource(clip);
    if (media !== null) used.add(media);
  }
  return [...used];
}

function clipSource(clip: Clip): string | null {
  if (clip.type === "video" || clip.type === "audio") return clip.media;
  if (clip.type === "waveform") return clip.media ?? null;
  return null;
}

/**
 * `project` as an export of frames `start..end` reads it: every cloud media
 * it uses points at its full-quality original on R2 instead of the proxy, as
 * a presigned URL. Nothing big is downloaded: FFmpeg reads just the byte
 * ranges it needs (decoding on the Mac's media engine) and hands the frames
 * to the native renderer and encoder. Sounds and pictures whose own file is
 * here are used as they are.
 */
export async function forExport(
  project: Project,
  start: number,
  end: number,
  cache: string,
  cancelled: () => boolean = () => false,
  /** How far the excerpts and sound copies are (0–1), so the card moves before a frame is encoded. */
  onPrep?: (phase: string, ratio: number) => void,
  /** Aborts any in-flight prep subprocesses or fetches immediately on cancel/preempt. */
  signal?: AbortSignal,
  /** `picture: false`: the picture is all in the chunk cache (export_farm.ts `assemble`): no stills fetched or excerpts cut, only the sound copied. */
  options: { picture?: boolean; audio?: boolean } = {},
): Promise<[Project, Originals]> {
  const stop = new AbortController();
  const isCancelled = () => stop.signal.aborted || cancelled();
  const onAbort = () => stop.abort();
  if (signal?.aborted || cancelled()) stop.abort();
  else signal?.addEventListener("abort", onAbort, { once: true });
  const watch = setInterval(() => {
    if (cancelled()) stop.abort();
  }, 250);
  watch.unref?.();
  const originals = new ExportOriginals();
  try {
    if (isCancelled()) throw new Error("cancelled");
    return await prepareForExport(project, start, end, cache, originals, isCancelled, onPrep, stop.signal, options.picture !== false, options.audio !== false);
  } catch (error) {
    // What it held for the export it didn't hand over goes back to the cleaner.
    originals.release();
    throw error;
  } finally {
    clearInterval(watch);
    signal?.removeEventListener("abort", onAbort);
  }
}

async function prepareForExport(
  project: Project,
  start: number,
  end: number,
  cache: string,
  originals: ExportOriginals,
  cancelled: () => boolean,
  onPrep: ((phase: string, ratio: number) => void) | undefined,
  signal: AbortSignal,
  picture = true,
  audio = true,
): Promise<[Project, Originals]> {
  const out = structuredClone(project) as Project;
  const needed: [string, string][] = [];
  // Originals imported from this machine and still here: read from the disk.
  const onDisk = new Map<string, string>();
  // In an edit with cloud media, one that's neither here nor in the cloud was
  // made on another machine that hasn't uploaded it: say so.
  const cloudEdit = project.media.some((media) => media.cloud !== undefined && media.cloud !== null);
  const strandedNames: string[] = [];
  // Files of this computer's own it reads as they are (an effect's render not up yet, footage added here): held too.
  const ownFiles: string[] = [];
  for (const mediaId of usedMedia(project, start, end)) {
    const media = mediaOf(project, mediaId);
    if (media === undefined) continue;
    const where = media.cloud;
    if (where === undefined || where === null) {
      if (isFile(media.path)) ownFiles.push(media.path);
      else if (cloudEdit) strandedNames.push(media.name);
      continue;
    }
    const own = where.proxy === where.original;
    if (own && hasBytes(media.path)) {
      ownFiles.push(media.path);
      continue;
    }
    // Its own preview, whole on this computer already (an effect's render, a map, one the window fetched): read from there.
    if (own && hasBytes(localPath(cache, where.original))) {
      onDisk.set(mediaId, localPath(cache, where.original));
      continue;
    }
    const here = localOriginal(cache, where.original, true);
    if (here !== null) {
      onDisk.set(mediaId, here);
      continue;
    }
    needed.push([mediaId, where.original]);
  }
  if (strandedNames.length > 0) {
    throw new Error(
      `the edit uses files that aren't on this machine or in the cloud (${strandedNames.join(", ")}): open the project on the machine that made them so they upload, then export again`,
    );
  }
  for (const [mediaId, path] of onDisk) {
    const media = out.media.find((item) => item.id === mediaId);
    if (media !== undefined) media.path = path;
  }
  // The cache's copies it reads (an effect's render, a whole preview, an original fetched before), and its own files: nothing
  // deletes them while it runs (file_pins.ts).
  originals.hold([...onDisk.values(), ...ownFiles]);
  if (onDisk.size > 0) diag.info("export", `${project.id}: reading ${onDisk.size} cloud originals from this machine's copies`);
  if (needed.length === 0) return [out, originals];
  if (!cloud.enabled()) throw new Error("this edit's footage is in the cloud: exporting it needs the cloud: sign in to Edit");
  // Stills and presigns have no count yet. The card names them until the cuts do.
  onPrep?.("preparing the footage", 0);
  // Stills come to this machine (they're small): ImageIO reads files, not
  // URLs, and a still read through its URL failed the whole export (Nov 2:
  // Kroger, its saved paths another machine's cache, 17 min in: "ImageIO
  // couldn't decode the image").
  const stills = picture ? needed.filter(([mediaId]) => mediaOf(project, mediaId)?.kind === "image") : [];
  const fetching = new Semaphore(4);
  const fetchedStills = await Promise.all(
    stills.map(async ([mediaId, key]): Promise<string | null> => {
      const release = await fetching.acquire();
      try {
        if (cancelled() || signal.aborted) return null;
        const local = localPath(cache, key);
        originals.hold([local]);
        await fetchKey(key, local, signal);
        const media = out.media.find((item) => item.id === mediaId);
        if (media !== undefined) media.path = local;
        return mediaId;
      } catch (error) {
        if (!cancelled() && !signal.aborted) diag.warn("export", `${project.id}: fetching the still ${mediaOf(project, mediaId)?.name ?? mediaId}: ${failure(error)}`);
        return null;
      } finally {
        release();
      }
    }),
  );
  if (cancelled() || signal.aborted) throw new Error("cancelled");
  const local = new Set(fetchedStills.filter((one): one is string => one !== null));
  const missingStills = stills.filter(([mediaId]) => !local.has(mediaId)).map(([mediaId]) => mediaOf(project, mediaId)?.name ?? mediaId);
  if (missingStills.length > 0) throw new Error(`the edit's pictures couldn't be fetched from the cloud (${missingStills.join(", ")}): try again`);
  needed.splice(0, needed.length, ...needed.filter(([mediaId]) => !local.has(mediaId)));
  if (needed.length === 0) return [out, originals];
  // A compilation can use the same original under many media IDs. Sign it once
  // per attempt, in bounded groups. Drain the group before releasing any pins.
  const unique = [...new Set(needed.map(([, key]) => key))];
  const signed = new Map<string, string>();
  const group = 4;
  for (let i = 0; i < unique.length; i += group) {
    if (cancelled() || signal.aborted) throw new Error("cancelled");
    const results = await Promise.allSettled(unique.slice(i, i + group).map(async (key) => {
      signed.set(key, await getUrl(key, 6 * HOUR, signal));
    }));
    if (cancelled() || signal.aborted) throw new Error("cancelled");
    for (const result of results) if (result.status === "rejected") throw result.reason;
  }
  const urls = new Map<string, string>();
  const byId = new Map(out.media.map((item) => [item.id, item]));
  for (const [mediaId, key] of needed) {
    const url = signed.get(key)!;
    urls.set(mediaId, url);
    const media = byId.get(mediaId);
    if (media !== undefined) media.path = url;
  }
  if (cancelled() || signal.aborted) throw new Error("cancelled");
  // The picture is read from excerpts cut to this machine (export_excerpts.ts),
  // made while the sound copies come. Both report in, and the card names whichever has more left.
  // Render-only workers never mix sound. Assembly still gets every sound copy it needs.
  const heard = audio ? needed.filter(([mediaId]) => mediaOf(project, mediaId)?.has_audio === true) : [];
  const keys = new Map(needed);
  // A local-first project's footage is read from here (its originals, else their used stretches kept: local_first_room.ts):
  // what neither holds comes from the cloud now, and the card says so in those words.
  const fetches = picture && localFirst.chosen(project) && exportExcerpts.cellsOf(project, start, end, new Set(urls.keys())).some((cell) => {
    const item = mediaOf(project, cell.media);
    const key = item === undefined ? null : exportExcerpts.cellKey(keys.get(cell.media) ?? "", item.fps, cell.index);
    return key !== null && !isFile(localPath(cache, key));
  });
  if (fetches) diag.info("export", `${project.id}: some of its footage is neither here nor kept as used stretches: fetched from the cloud for this export`);
  let cut = { done: 0, total: 0 };
  let soundsDone = 0;
  let lastSaid = "";
  const say = (): void => {
    if (onPrep === undefined) return;
    const line = prepLine(cut.total > 0 ? cut : null, heard.length > 0 ? { done: soundsDone, total: heard.length } : null, fetches ? "fetching footage this computer no longer has from the cloud" : undefined);
    if (line === null) return;
    // The count is in the line. Emit when the percent or the named part changes, so a few hundred cells don't each push an event.
    const kind = line.phase.startsWith("copying the sound") ? "sound" : "footage";
    const key = `${kind}:${Math.round(line.ratio * 100)}`;
    if (key === lastSaid) return;
    lastSaid = key;
    onPrep(line.phase, line.ratio);
  };
  const excerpts = (picture ? exportExcerpts.prepare : async () => [])(project, start, end, cache, urls, keys, cancelled, {
    signal,
    onStep: (done, total) => {
      cut = { done, total };
      say();
    },
  }).catch((error: unknown) => {
    if (cancelled() || signal.aborted) return [];
    diag.warn("export", `${project.id}: excerpts: ${diag.messageOf(error)}; the originals are read from the cloud`);
    return [];
  });
  // The sound is mixed from each original's sound copy, on this machine.
  const copies = new Semaphore(3);
  await Promise.all(
    heard.map(async ([mediaId, key]) => {
      const release = await copies.acquire();
      try {
        if (cancelled() || signal.aborted) return;
        // Held from before it's had: one fetched or made now is never taken while the mix reads it.
        originals.hold([localPath(cache, soundKey(key))]);
        const copy = await soundCopy(cache, key, urls.get(mediaId)!, signal);
        if (copy !== null) originals.sounds[mediaId] = copy;
      } finally {
        if (!cancelled() && !signal.aborted) {
          soundsDone += 1;
          say();
        }
        release();
      }
    }),
  );
  // Wait for any in-flight excerpt subprocesses to exit before throwing cancelled or returning.
  const readyExcerpts = await excerpts;
  if (cancelled() || signal.aborted) throw new Error("cancelled");
  // Waveforms read their levels from the proxy's cache: the originals share them.
  out.media.forEach((media, index) => {
    const before = project.media[index];
    if (before === undefined || media.path === before.path || onDisk.has(media.id)) return;
    const from = join(cache, mediaKey(before.path), "peaks.bin");
    if (!isFile(from)) return;
    const to = join(cache, mediaKey(media.path));
    try {
      fs.mkdirSync(to, { recursive: true });
      copyFile(from, join(to, "peaks.bin"));
      originals.dirs.push(to);
    } catch {
      // Drawn without levels.
    }
  });
  originals.excerpts = readyExcerpts;
  originals.unpin = exportExcerpts.pin(originals.excerpts.map((one) => one.path));
  diag.info("export", `${project.id}: reading ${needed.length} cloud originals from ${originals.excerpts.length} excerpts here, the rest from the cloud`);
  return [out, originals];
}

// ---------------------------------------------------------------------------
// Sound copies: an export of footage that's only in the
// cloud decoded its sound over the network, clip by clip (11 minutes of a
// 32-minute export, before its picture started). Each original's sound is
// copied out without re-encoding (seconds, ~1% of the file) and kept beside
// it in the cloud, so an export fetches that small file once and mixes it
// locally with AVFoundation.

/** The cloud key of `original`'s sound copy. */
export function soundKey(original: string): string {
  return `edit/sound/${original.startsWith("edit/") ? original.slice("edit/".length) : original}.mov`;
}

/** Bounds for copying an original's sound out of the cloud (tests shorten them). */
export const soundCopyTiming = {
  /** Maximum total wall time for one `copySound` FFmpeg pass (ms): bounds slow trickles / reconnect loops. */
  timeoutMs: 15 * 60_000,
  /** How long the partial file may stand still (no new bytes) over HTTP(S) before stopping (ms). */
  stillMs: 3 * 60_000,
};

/**
 * Copies the first sound of `input` (a file or URL) into `out` as it is (MOV:
 * AVFoundation reads it). A sound MOV can't carry as it is becomes PCM: a 911
 * call's GSM 6.10 WAV copied into a MOV nothing could decode, and every export
 * of the edit it was in failed on it (Nov 12, the bodycam HQ test); ADPCM won't
 * go into a MOV at all.
 */
export async function copySound(input: string, out: string, signal?: AbortSignal): Promise<void> {
  if (signal?.aborted) throw new Error("cancelled");
  fs.mkdirSync(parent(out) ?? ".", { recursive: true });
  const partial = `${out}.partial-${process.pid}-${nextFileId()}.mov`;
  const write = (codec: string) => {
    fs.rmSync(partial, { force: true });
    const command = [
      tools.ffmpeg(),
      "-hide_banner",
      "-nostdin",
      "-loglevel",
      "error",
      "-y",
      "-protocol_whitelist",
      tools.protocols(input),
      ...tools.urlArgs(input),
      "-i",
      input,
      "-vn",
      "-map",
      "0:a:0",
      "-c:a",
      codec,
      "-f",
      "mov",
      partial,
    ];
    if (tools.isUrl(input)) {
      return steps.whileMoving(
        "Copying the sound",
        () => steps.sizeOf(partial),
        (runSignal) => tools.run(command, { timeoutMs: soundCopyTiming.timeoutMs, signal: runSignal }),
        soundCopyTiming.stillMs,
        signal,
      );
    }
    return tools.run(command, { timeoutMs: soundCopyTiming.timeoutMs, ...(signal ? { signal } : {}) });
  };
  try {
    let copied = true;
    try {
      await write("copy");
    } catch (error) {
      if (signal?.aborted) throw new Error("cancelled");
      // A stalled or timed-out network read won't succeed by transcoding to PCM over the same hung connection.
      if (error instanceof steps.StoodStill || (error as { _tag?: unknown } | null)?._tag === "ProcessTimedOut") throw error;
      copied = false;
    }
    if (signal?.aborted) throw new Error("cancelled");
    if (!copied || (await soundReadable(partial, signal)) !== "yes") {
      if (signal?.aborted) throw new Error("cancelled");
      await write("pcm_s16le");
    }
    if (signal?.aborted) throw new Error("cancelled");
    fs.renameSync(partial, out);
  } catch (error) {
    fs.rmSync(partial, { force: true });
    if (signal?.aborted) throw new Error("cancelled");
    throw new Error(scrub(diag.messageOf(error)));
  }
}

/** Sound copies found readable, by path, as `<size>-<mtime>`: each is probed once a run, not on every export. */
const readable = new Map<string, string>();

/**
 * Whether a sound copy's codec is one FFmpeg knows (a codec copied where MOV
 * has no name for it reads as "unknown"): "no" only when FFprobe said so, or
 * said it can't read the file; "unsure" when it didn't run to an answer.
 */
async function soundReadable(path: string, signal?: AbortSignal): Promise<"yes" | "no" | "unsure"> {
  if (signal?.aborted) return "unsure";
  let stamp: string;
  try {
    const stat = fs.statSync(path);
    stamp = `${stat.size}-${stat.mtimeMs}`;
  } catch {
    return "no";
  }
  if (readable.get(path) === stamp) return "yes";
  try {
    const codec = new TextDecoder().decode(await tools.run([tools.ffprobe(), "-v", "error", "-select_streams", "a:0", "-show_entries", "stream=codec_name", "-of", "csv=p=0", path], { timeoutMs: 30_000, ...(signal ? { signal } : {}) })).trim();
    if (codec === "" || codec === "unknown") return "no";
    readable.set(path, stamp);
    return "yes";
  } catch (error) {
    // FFprobe's own "can't read this" is exit 1; not started, timed out or killed says nothing of the file.
    const failed = error as { _tag?: unknown; exitCode?: unknown } | null;
    return failed?._tag === "ProcessFailed" && failed.exitCode === 1 ? "no" : "unsure";
  }
}

/** Makes `path`'s sound copy and puts it in the cloud for `original`, in the background. */
function shareSound(cache: string, path: string, original: string): void {
  const key = soundKey(original);
  const local = localPath(cache, key);
  void (async () => {
    try {
      if ((await cloud.head(key)) !== null) return;
      if (!isFile(local)) await copySound(path, local);
      await cloud.uploadFile(local, key);
    } catch (error) {
      diag.warn("cloud", `the sound copy of ${fileStem(path) ?? path}: ${diag.messageOf(error)}`);
    }
  })();
}

/**
 * A copy of cloud original `key`'s sound on this machine, for an export: one
 * kept from before, the cloud's, or made now from the original at `url` (and
 * then shared). Null when none can be had (the mix reads the original).
 */
export async function soundCopy(cache: string, key: string, url: string, signal?: AbortSignal): Promise<string | null> {
  if (signal?.aborted) return null;
  const copy = soundKey(key);
  const local = localPath(cache, copy);
  // One kept or shared before copySound made PCM of what MOV can't carry is made again (and shared over it).
  if (isFile(local) && (await soundReadable(local, signal)) !== "no") return signal?.aborted ? null : local;
  if (signal?.aborted) return null;
  try {
    if ((await cloud.head(copy, signal)) !== null) {
      await fetchKey(copy, local, signal);
      if (signal?.aborted) return null;
      if ((await soundReadable(local, signal)) !== "no") return signal?.aborted ? null : local;
    }
  } catch (error) {
    if (signal?.aborted) return null;
    diag.warn("export", `fetching a sound copy: ${diag.messageOf(error)}`);
  }
  if (signal?.aborted) return null;
  try {
    await diag.timeOnAsync("export", "export: sound copy", copy, () => copySound(url, local, signal));
  } catch (error) {
    if (signal?.aborted) return null;
    diag.warn("export", `copying the sound out of a cloud original: ${diag.messageOf(error)}`);
    return null;
  }
  if (signal?.aborted) return null;
  void cloud.uploadFile(local, copy).catch((error: unknown) => {
    diag.warn("cloud", `sharing a sound copy: ${diag.messageOf(error)}`);
  });
  return local;
}

/**
 * Smooth playback's render's sound, from copies on this Mac as an export's is:
 * each heard cloud clip's original's sound copy where one is here or in the
 * cloud (an export made it), else its proxy's (made once from the proxy and
 * shared). Without them the render decoded every clip's sound over the
 * network through the preview: JJ's Mac, Nov 5, a 92-minute edit's sound took
 * 26 to 38 minutes "decoding", where an export's from its copies took 2 s.
 * A media whose copy can't be had is left out (the render reads it as before).
 */
export async function playbackSounds(project: Project, start: number, end: number, cache: string, cancelled: () => boolean = () => false, signal?: AbortSignal, onCopied?: (done: number, total: number) => void): Promise<Record<string, string>> {
  const sounds: Record<string, string> = {};
  if (!cloud.enabled() || signal?.aborted || cancelled()) return sounds;
  const stop = new AbortController();
  const onAbort = () => stop.abort();
  signal?.addEventListener("abort", onAbort, { once: true });
  const watch = setInterval(() => {
    if (cancelled()) stop.abort();
  }, 250);
  watch.unref?.();
  const heard = usedMedia(project, start, end).flatMap((mediaId) => {
    const media = mediaOf(project, mediaId);
    const where = media?.cloud;
    return media !== undefined && media.has_audio && where !== undefined && where !== null ? [[mediaId, where] as const] : [];
  });
  const began = Date.now();
  let made = 0;
  let done = 0;
  onCopied?.(0, heard.length);
  const copies = new Semaphore(3);
  try {
    await Promise.all(
      heard.map(async ([mediaId, where]) => {
        const release = await copies.acquire();
        try {
          if (cancelled() || stop.signal.aborted) return;
          const original = localPath(cache, soundKey(where.original));
          // A copy made before copySound made PCM of what MOV can't carry isn't mixed (the proxy's is, below).
          if (isFile(original) && (await soundReadable(original, stop.signal)) !== "no") {
            if (!stop.signal.aborted) sounds[mediaId] = original;
            return;
          }
          if (cancelled() || stop.signal.aborted) return;
          const up = await cloud.head(soundKey(where.original), stop.signal).catch((error: unknown) => {
            if (!cancelled() && !stop.signal.aborted) diag.warn("export", `${mediaId}: R2 didn't say whether its original's sound is there, so its proxy's is used: ${diag.messageOf(error)}`);
            return null;
          });
          if (cancelled() || stop.signal.aborted) return;
          if (up !== null) {
            await fetchKey(soundKey(where.original), original, stop.signal);
            if (cancelled() || stop.signal.aborted) return;
            if ((await soundReadable(original, stop.signal)) !== "no") {
              if (!stop.signal.aborted) sounds[mediaId] = original;
              return;
            }
          }
          if (where.proxy === undefined || cancelled() || stop.signal.aborted) return;
          // The proxy's whole copy here (the players' own, local_previews.ts) is read where it is: read from R2 instead,
          // a 45-minute edit's 34 sounds took 17 minutes before its render began, its progress at 0 all the while
          // (mandalorian, Dec 9; the phone sat on "Rendering 0%").
          const here = localPath(cache, where.proxy);
          const proxy = await soundCopy(cache, where.proxy, isFile(here) ? here : await getUrl(where.proxy, HOUR, stop.signal), stop.signal);
          if (proxy !== null && !stop.signal.aborted) {
            sounds[mediaId] = proxy;
            made += 1;
          }
        } catch (error) {
          if (!cancelled() && !stop.signal.aborted) diag.warn("playback", `${project.id}: a sound copy for ${mediaOf(project, mediaId)?.name ?? mediaId}: ${failure(error)}; its sound is read from the cloud`);
        } finally {
          done += 1;
          if (!stop.signal.aborted) onCopied?.(done, heard.length);
          release();
        }
      }),
    );
  } finally {
    clearInterval(watch);
    signal?.removeEventListener("abort", onAbort);
  }
  if (heard.length > 0 && !cancelled() && !stop.signal.aborted) diag.info("playback", `${project.id}: ${Object.keys(sounds).length} of ${heard.length} sounds from copies on ${THIS_MACHINE} (${made} made from proxies) in ${Math.round((Date.now() - began) / 1000)} s`);
  return sounds;
}

// ---------------------------------------------------------------------------
// Everything else a cloud project uses: the backfill.

/** A video Edit made up to this size goes up as it is and is its own proxy (a smoothed shot, a map render); bigger is footage and gets a proxy. */
const OWN_FILE_MAX = 256 << 20;

/** A file that failed to go up isn't tried again for this long (unless asked), and a media's shared analysis isn't looked for again sooner. */
const RETRY_AFTER = 600_000;

/**
 * Puts a file Edit made itself (or one that never went up) in the cloud, as
 * `importLocal` does an added file: deduplicated by content; a sound,
 * picture or short render as the file itself, footage-sized video with a
 * proxy (then `Made.path` is the proxy).
 */
export function uploadMade(cache: string, path: string, probe: Probe, name: string): Promise<Made> {
  const own = probe.kind !== "video" || (isFile(path) && sizeOf(path) <= OWN_FILE_MAX);
  return putLocal(cache, path, probe, name, own);
}

/**
 * Puts project `project`'s effect render at `path` in the cloud as the
 * project's own file (effect_cloud.ts: never footage, deleted when it's
 * replaced twice over): its own preview whatever its size, and this
 * computer's copy of it is the render itself, linked into the cache.
 */
export async function uploadRender(cache: string, project: string, path: string, probe: Probe, name: string, again = false): Promise<Made> {
  const key = effectCloud.keyOf(project, path.slice(path.lastIndexOf("/") + 1));
  const size = sizeOf(path);
  const hex = await sha256File(path);
  // Drawn again under the same key (#87: the copy there was empty, and every computer kept bringing it down): it
  // replaces the one there, and this computer's copy of that.
  if (again) fs.rmSync(effectCloud.cachePath(cache, key), { force: true });
  if (again || !(await cloud.has(key))) await cloud.uploadFile(path, key);
  effectCloud.linkInto(path, cache, key);
  const made = previewPath(cache, key);
  // Its thumbnails and levels, made from the file, read under its new address.
  carryAnalysis(cache, path, made);
  return { path: made, name, probe, cloud: { source: `sha256:${hex}`, original: key, proxy: key, size } };
}

/**
 * An effect's render about to be placed in project `id` (effects.ts `place`): up in the cloud first when `id` is a
 * cloud project, so it's saved with its cloud key and the project never names a file on this computer alone (Dec 1,
 * #35: kenobi placed SMART Cops' zoom join as its own file, dropping its cloud copy, and mandalorian's export of it
 * had to be repaired by hand). Null for a project only here (or with cloud off): its own file is saved.
 */
export async function renderUp(app: App, id: string, path: string, probe: Probe, name: string, again = false): Promise<Made | null> {
  if (!cloudProject(app, id)) return null;
  return trace.timed("cloud", "cloud: render up", "render up", path, () => uploadRender(app.store.cacheDir(), id, path, probe, name, again));
}

/**
 * Render `made` of effect `render` (from `path`) is now in project `id`: the render's own file goes once the cache has
 * it (linked: one copy, the cache's to keep within its budget), never while an export holds it (file_pins.ts), and its
 * older renders but the one before it go from the cloud (effect_cloud.ts `inUse`).
 */
export async function renderPlaced(app: App, id: string, render: string, path: string, made: Made): Promise<void> {
  if (made.cloud === null) return;
  if (isFile(effectCloud.cachePath(app.store.cacheDir(), made.cloud.original)) && made.path !== path && !filePins.pinned(path)) fs.rmSync(path, { force: true });
  await effectCloud.inUse(app, id, render, made.cloud.original).catch((error: unknown) => diag.warn("cloud", `${id}: ${render}'s old renders: ${diag.messageOf(error)}`));
}

function probeOf(media: Media): Probe {
  return {
    kind: media.kind,
    duration: media.duration,
    width: media.width,
    height: media.height,
    fps: media.fps,
    has_audio: media.has_audio,
  };
}

/**
 * What this module asks of the store's cloud projects (cloud_projects.ts's
 * `Cloud`, seen through the store's hook so the import goes one way).
 */
interface CloudProjectsView {
  isCloud(id: string): boolean;
  setMissing(id: string, missing: string | null): void;
}

function cloudProjectsOf(app: App): CloudProjectsView | null {
  const hook = app.store.cloud() as Partial<CloudProjectsView> | null;
  return hook !== null && typeof hook.isCloud === "function" && typeof hook.setMissing === "function" ? (hook as CloudProjectsView) : null;
}

/** Whether `id` is a cloud project on this machine (and cloud is on). */
function cloudProject(app: App, id: string): boolean {
  return cloud.enabled() && cloudProjectsOf(app)?.isCloud(id) === true;
}

const backfills = {
  /** Projects waiting for a backfill (one runs at a time, for every project). */
  queued: new Set<string>(),
  /** Files that failed to go up, and when (performance.now()). */
  failed: new Map<string, number>(),
};

/** One backfill at a time: uploads are big and the network is shared. */
const backfillSlot = new Semaphore(1);

/**
 * Starts a backfill of cloud project `id` in the background (one waiting per
 * project is enough: it reads the project when it starts). Called after
 * every push, on opening, and wherever Edit makes media itself (smoothed
 * shots, map renders), so whatever a cloud project uses ends up in the
 * cloud. Nothing happens for a project only on this machine.
 */
/**
 * Cloud projects whose footage isn't to go up (`<home>/cloud/no-footage.json`):
 * old projects moved to the cloud only so they can be listed and archived
 * (uploading their footage to delete it was the waste), and archived ones.
 */
export function noFootage(home: string): Set<string> {
  try {
    return new Set(JSON.parse(fs.readFileSync(join(home, "cloud", "no-footage.json"), "utf8")) as string[]);
  } catch {
    return new Set();
  }
}

export function setNoFootage(home: string, id: string, on: boolean): void {
  const ids = noFootage(home);
  if (on) ids.add(id);
  else ids.delete(id);
  fs.mkdirSync(join(home, "cloud"), { recursive: true });
  writeAtomic(join(home, "cloud", "no-footage.json"), JSON.stringify([...ids].sort()));
}

export function backfillSoon(app: App, id: string): void {
  if (!cloudProject(app, id) || backfills.queued.has(id) || noFootage(app.store.home).has(id)) return;
  backfills.queued.add(id);
  void (async () => {
    const release = await backfillSlot.acquire();
    try {
      backfills.queued.delete(id);
      await backfillNow(app, id, false);
    } catch (error) {
      // Not this machine's to change now: it goes up when this machine edits it again (an open, an agent turn).
      if (error instanceof NotHeldHere) diag.info("cloud", `backfill ${id} waits: ${error.message}`);
      else diag.warn("cloud", `backfill ${id}: ${diag.messageOf(error)}`);
    } finally {
      release();
    }
  })();
}

/**
 * `POST /api/projects/{id}/cloud/backfill` (`edit cloud backfill <id>`): a
 * backfill now, failed files tried again; answers what it did.
 */
export async function backfill(app: App, id: string): Promise<Record<string, unknown>> {
  if (app.store.get(id) === null) throw new Error("no such project");
  if (!cloud.enabled()) throw new Error("cloud is off here (this build has no cloud token)");
  if (!cloudProject(app, id)) throw new Error("this project is only on this machine, not in the cloud: POST /api/projects/{id}/cloud/upload puts it there first");
  return backfillSlot.with(() => backfillNow(app, id, true));
}

/** Whether `path` is a map shot's first frame standing in for footage still rendering (broll's). */
function isMapStandIn(path: string): boolean {
  try {
    return seams.broll.isMapStandIn(path);
  } catch (error) {
    if (error instanceof Error && error.message.endsWith(" is not available")) return false;
    throw error;
  }
}

/**
 * Uploads every media of cloud project `id` that has no cloud copy but whose
 * file is here (made by Edit, added while cloud was off, an upload that
 * failed), and shares the media's analysis (`shareAnalysis`). A map shot's
 * first frame standing in for it waits for the footage. Saved one media at a
 * time, so a long backfill keeps what it has done.
 */
async function backfillNow(app: App, id: string, retryFailed: boolean): Promise<Record<string, unknown>> {
  // A job of its own in the timings (`edit timings --category backfill`): each media put up a stage, its upload under
  // it. Said in the log only when one failed (one after every push put an effect's render up: 1,700 lines a week).
  const job = trace.job("backfill", "backfill", { subject: id, silent: true, parent: null });
  try {
    const done = await trace.within(job, () => backfillTimed(app, id, retryFailed, job));
    job.end();
    return done;
  } catch (error) {
    job.fail(error);
    throw error;
  }
}

async function backfillTimed(app: App, id: string, retryFailed: boolean, job: trace.Span): Promise<Record<string, unknown>> {
  const live = app.store.get(id);
  if (live === null) throw new Error("no such project");
  const at = performance.now();
  const skipped: string[] = [];
  for (const [path, when] of backfills.failed) {
    if (Math.max(at - when, 0) >= RETRY_AFTER) backfills.failed.delete(path);
  }
  const todo: [string, string, Probe, string, string | null][] = [];
  for (const media of live.project.media) {
    if ((media.cloud !== undefined && media.cloud !== null) || !isFile(media.path)) continue;
    if (isMapStandIn(media.path)) {
      skipped.push(`${media.name} (a map still rendering)`);
      continue;
    }
    if (!retryFailed && backfills.failed.has(media.path)) continue;
    // An effect's render (effects.ts), not its clear stand-in: the project's own file, not footage.
    const render = typeof media.effect === "string" && media.kind === "video" ? media.effect : null;
    todo.push([media.id, media.path, probeOf(media), media.name, render]);
  }
  const missing = stranded(live.project);
  // Someone else editing it: refused (their machine has their files). By itself (after a push, an open, a render), only
  // while this machine holds it: never taking its lock from whoever is editing it (Dec 1, #35); a person's backfill asks.
  // Held here only to look is enough (`"rescue"`): what goes up is only ever this machine's, which no other computer can
  // play until it does (Dec 9, a smoothed shot JJ's Mac made sat there 18 days while the project was only opened).
  const background: Background = retryFailed ? false : "rescue";
  if (todo.length > 0) await app.store.mayWrite(id, background);
  const cache = app.store.cacheDir();
  const uploaded: Record<string, unknown>[] = [];
  const failed: Record<string, unknown>[] = [];
  for (const [mediaId, path, probe, name, render] of todo) {
    // An upload nobody waits on: after a play, and after footage someone waits on to open a project (playing.ts).
    await trace.wait("a play to stop", () => playing.whenIdle());
    let made: Made;
    try {
      made = await trace.timed("cloud", "cloud: backfill", render !== null ? "put a render up" : "put media up", path, () => (render !== null ? uploadRender(cache, id, path, probe, name) : uploadMade(cache, path, probe, name)));
    } catch (error) {
      backfills.failed.set(path, at);
      failed.push({ error: scrub(failure(error)), media: mediaId, name });
      continue;
    }
    let saved: boolean | null = null;
    let problem: string | null = null;
    for (let tries = 1; saved === null && problem === null; tries++) {
      try {
        const [, changed] = await app.store.update(
          id,
          "cloud",
          (project) => {
            // Only while it's still that file with no cloud copy.
            const media = project.media.find(
              (item) => item.id === mediaId && item.path === path && (item.cloud === undefined || item.cloud === null),
            );
            if (media === undefined) return false;
            media.path = made.path;
            if (made.cloud !== null) media.cloud = made.cloud;
            else delete media.cloud;
            return true;
          },
          undefined,
          { background },
        );
        saved = changed;
      } catch (error) {
        const message = failure(error);
        if (tries < 3 && message.includes("retry")) continue;
        problem = message;
      }
    }
    if (problem !== null) {
      failed.push({ error: problem, media: mediaId, name });
      break;
    }
    if (saved === true) {
      if (made.path !== path) app.media.ensure(made.path, probe, render !== null);
      // The render's own file goes once the cache has it (linked): one copy, the cache's to keep within its budget.
      // Never while an export holds it (file_pins.ts): one planned from the edit before this save reads that path
      // (Sphe's M4, Nov 17: cutfx-10's went 5 s into an export, which failed on it 9 minutes later); the renders'
      // sweep takes it once nothing does.
      if (render !== null) await renderPlaced(app, id, render, path, made);
      uploaded.push({ media: mediaId, name });
    } else {
      skipped.push(`${name} (changed meanwhile)`);
    }
  }
  job.set({ uploaded: uploaded.length, failed: failed.length });
  if (failed.length > 0) diag.info("cloud", `${id}: backfill put ${uploaded.length} media in the cloud, ${failed.length} failed (${job.id})`);
  const shared = await shareAnalysis(app, id);
  // A person's backfill asks R2 about the originals here too (#71); the one after every push doesn't (a HEAD each).
  const originals = retryFailed && !noFootage(app.store.home).has(id) ? await trace.step("originals asked of R2", () => checkOriginals(app, id)) : undefined;
  return { analysis_shared: shared, failed, missing, skipped, uploaded, ...(originals === undefined ? {} : { originals }) };
}

/**
 * Each original of project `id` with a copy here, asked of R2 (`edit cloud backfill`, #71): a backfill looked only at
 * media with no cloud key, so a project whose originals had keys but whose uploads never landed (a job lost, an older
 * build's) answered "nothing missing" while the cleaner kept those copies for good, and nothing said why. Now each is
 * `held` (R2 has it at its size: told to the cleaner, which asks it first at its next pass and lets it go then),
 * `going_up` (R2 hasn't it: put up from here, as an import's upload, behind the backfill's answer), `differs` (R2 holds
 * another size at its key: another Mac's download of the same video; kept here, never sent over it) or `unknown` (R2
 * didn't answer). Its names, each list.
 */
async function checkOriginals(app: App, id: string): Promise<{ held: string[]; going_up: string[]; differs: string[]; unknown: string[] }> {
  const out = { held: [] as string[], going_up: [] as string[], differs: [] as string[], unknown: [] as string[] };
  const live = app.store.get(id);
  if (live === null) return out;
  const cache = app.store.cacheDir();
  const goingUpNow = new Set(uploadsNow().filter((one) => one.uploadOriginal).map((one) => one.originalKey));
  const seen = new Set<string>();
  const asks: { media: Media; key: string; source: string; path: string; size: number }[] = [];
  for (const media of live.project.media) {
    const key = media.cloud?.original;
    const source = media.cloud?.source;
    if (typeof key !== "string" || typeof source !== "string" || !cloud.validKey(key) || seen.has(key) || goingUpNow.has(key)) continue;
    seen.add(key);
    const atKey = localPath(cache, key);
    const path = isFile(atKey) ? atKey : localOriginal(cache, key);
    if (path === null || uploadingNow(path)) continue;
    let size = 0;
    try {
      size = (await fs.promises.stat(path)).size;
    } catch {
      continue;
    }
    if (size > 0) asks.push({ media, key, source, path, size });
  }
  const cleanup = await import("./cache_cleanup.ts");
  const slots = new Semaphore(3);
  await Promise.all(asks.map((one) => slots.with(async () => {
    let there: { size: number } | null;
    try {
      there = await cloud.head(one.key);
    } catch (error) {
      out.unknown.push(one.media.name);
      diag.warn("cloud", `${id}: couldn't ask R2 about ${one.key}: ${diag.messageOf(error)}`);
      return;
    }
    const at = Date.now();
    if (there !== null && there.size === one.size) {
      out.held.push(one.media.name);
      cleanup.noteR2Answer(one.path, { said: "held", key: one.key, bytes: one.size, at });
    } else if (there !== null) {
      out.differs.push(one.media.name);
      cleanup.noteR2Answer(one.path, { said: "differs", key: one.key, bytes: one.size, r2: there.size, at });
    } else {
      // Not in R2 at all: sent from this copy, as its import would have (its upload asks R2 again first).
      out.going_up.push(one.media.name);
      cleanup.noteR2Answer(one.path, { said: "missing", key: one.key, bytes: one.size, at });
      uploadLater(app.store.home, { file: one.path, source: one.source, size: one.size, duration: one.media.duration, originalKey: one.key, uploadOriginal: true, proxy: null, local: null, name: one.media.name });
    }
  })));
  if (out.going_up.length + out.differs.length + out.unknown.length > 0) {
    diag.info("cloud", `${id}: backfill asked R2 about ${asks.length} originals here: ${out.held.length} held, ${out.going_up.length} put up again, ${out.differs.length} another size at their key, ${out.unknown.length} unanswered`);
  }
  return out;
}

/** Media of `project` that aren't on this machine and have no cloud copy: only the machine that made them has them. */
export function stranded(project: Project): string[] {
  return project.media.filter((media) => (media.cloud === undefined || media.cloud === null) && !isFile(media.path)).map((media) => media.name);
}

// ---------------------------------------------------------------------------
// Analysis that costs money to redo, shared beside the media.

/**
 * Files of a media's cache dir another machine reuses rather than paying for
 * again: its transcript, the faces and seats found in it, the watcher's
 * answers (`watch/<hash>.json`). Under `edit/analysis/<source path>/<file>`.
 */
// faces-yunet-v1.json: Linux's faces (crates/edit-engine/src/face_model.rs), shared between Linux machines; a Mac reads its own Vision file.
const ANALYSIS = ["transcript.json", "transcript-kept.json", "faces-v1.json", "faces-yunet-v1.json", "seats-v2.json", "clean-v2.json"];
/** The name a cache dir's transcript is shared under: `transcript-kept.json` while Scribe heard only its kept stretches. */
function keptOrWhole(path: string): string {
  try {
    return sharedWords.nameOf(JSON.parse(fs.readFileSync(path, "utf8")) as Transcript);
  } catch {
    return sharedWords.WHOLE;
  }
}

/** What went up from (or came down to) a cache dir: file → size and mtime, so each version goes once. */
const SHARED = "cloud-shared.json";
/**
 * The media keys the watcher's answers in a cache dir were asked under
 * (`watch/keys.json`, read by `watch.ts`): its answers are named by the media
 * key, which differs once they're carried to a proxy or fetched by another
 * machine. A watch file like the others, so it's shared like them.
 */
export const WATCH_KEYS = "watch/keys.json";

/** `edit/analysis/drive/<id>[/<s>-<e>]/` or `edit/analysis/sha256/<hex>/`. */
export function analysisPrefix(source: string): string | null {
  const proxy = proxyKey(source);
  if (proxy === null || !proxy.startsWith("edit/proxies/") || !proxy.endsWith(".mp4")) return null;
  return `edit/analysis/${proxy.slice("edit/proxies/".length, -".mp4".length)}/`;
}

/** Whether `name` (relative to a media's cache dir) is shared analysis. */
export function isAnalysis(name: string): boolean {
  if (ANALYSIS.includes(name)) return true;
  if (!name.startsWith("watch/")) return false;
  const file = name.slice("watch/".length);
  return file.endsWith(".json") && !file.startsWith(".") && /^[A-Za-z0-9._-]+$/.test(file);
}

/** The shared analysis in a media's cache dir: (name, file). */
function analysisFiles(dir: string): [string, string][] {
  const files: [string, string][] = ANALYSIS.map((name): [string, string] => [name, join(dir, name)])
    .filter(([, path]) => isFile(path))
    // Heard only in its kept stretches: shared under its own name, which builds from before Nov 11 don't read (shared_words.ts).
    .map(([name, path]): [string, string] => [name === sharedWords.WHOLE ? keptOrWhole(path) : name, path]);
  let names: string[] = [];
  try {
    names = fs.readdirSync(join(dir, "watch"));
  } catch {
    names = [];
  }
  for (const entry of names) {
    const name = `watch/${entry}`;
    if (isAnalysis(name) && isFile(join(dir, name))) files.push([name, join(dir, name)]);
  }
  return files;
}

function stamp(path: string): string {
  try {
    const stat = fs.statSync(path);
    return `${stat.size}-${Math.floor(stat.mtimeMs)}`;
  } catch {
    return "0-0";
  }
}

/**
 * The paid analysis in a media's cache dir and whether R2 holds each as it is here (`cloud-shared.json` names it at its
 * size and time, written once its upload landed or once it came down): what lets the cleaner take a folder no project
 * uses whole (cache_cleanup.ts). None: nothing paid in it.
 */
export function analysisHeld(dir: string): { files: number; held: boolean } {
  const files = analysisFiles(dir);
  const shared = readShared(dir);
  return { files: files.length, held: files.every(([name, path]) => shared[name] === stamp(path)) };
}

function readShared(dir: string): Record<string, unknown> {
  try {
    const value = JSON.parse(fs.readFileSync(join(dir, SHARED), "utf8")) as unknown;
    return typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, unknown>) : {};
  } catch {
    return {};
  }
}

function writeShared(dir: string, shared: Record<string, unknown>): void {
  try {
    fs.writeFileSync(join(dir, SHARED), stableStringify(shared));
  } catch {
    // Sent again next time.
  }
}

/** The media keys named in a cache dir's `watch/keys.json`. */
export function watchKeys(dir: string): string[] {
  return keysIn(join(dir, WATCH_KEYS));
}

/** The media keys a keys file names (`{"keys": [...]}`). */
function keysIn(path: string): string[] {
  try {
    const value = JSON.parse(fs.readFileSync(path, "utf8")) as { keys?: unknown };
    return Array.isArray(value.keys) ? value.keys.filter((key): key is string => typeof key === "string") : [];
  } catch {
    return [];
  }
}

/** Adds `keys` to a cache dir's `watch/keys.json` (only written when it changes). */
function addWatchKeys(dir: string, keys: string[]): void {
  const had = watchKeys(dir);
  const all = [...had];
  for (const key of keys) if (!all.includes(key)) all.push(key);
  if (all.length === had.length) return;
  try {
    fs.mkdirSync(join(dir, "watch"), { recursive: true });
    fs.writeFileSync(join(dir, WATCH_KEYS), stableStringify({ keys: all }));
  } catch (error) {
    diag.warn("cloud", `noting the watcher's keys in ${dir}: ${ioMessage(error)}`);
  }
}

/**
 * Carries the analysis made for the file at `from` (its transcript, faces,
 * seats and the watcher's answers) to the cache folder of `to`, the proxy
 * that file is now edited from, unless `to` has its own already. The
 * watcher's answers keep their names, and `from`'s media key is noted beside
 * them so the watcher still finds them. Nothing is removed: the original may
 * still be in another project.
 */
export function carryAnalysis(cache: string, from: string, to: string): number {
  if (from === to) return 0;
  const fromKey = mediaKey(from);
  const fromDir = join(cache, fromKey);
  const toDir = join(cache, mediaKey(to));
  if (fromDir === toDir) return 0;
  let carried = 0;
  let watched = false;
  for (const [name, path] of analysisFiles(fromDir)) {
    if (name === WATCH_KEYS) continue;
    const dest = join(toDir, name);
    if (name.startsWith("watch/")) watched = true;
    if (fs.existsSync(dest)) continue;
    try {
      fs.mkdirSync(parent(dest)!, { recursive: true });
      fs.copyFileSync(path, dest);
      carried += 1;
    } catch (error) {
      diag.warn("cloud", `carrying ${name} to ${to}'s cache: ${ioMessage(error)}`);
    }
  }
  if (watched) addWatchKeys(toDir, [fromKey, ...watchKeys(fromDir)]);
  if (carried > 0) diag.info("cloud", `${to}: carried ${carried} analysis files over from ${from}`);
  return carried;
}

/** `id`'s cloud footage and sounds whose file is here: (source, cache dir, media key). */
function analysisDirs(app: App, id: string): [string, string, string][] {
  const live = app.store.get(id);
  if (live === null) return [];
  const cache = app.store.cacheDir();
  const out: [string, string, string][] = [];
  for (const media of live.project.media) {
    if (media.kind !== "video" && media.kind !== "audio") continue;
    if (media.cloud === undefined || media.cloud === null) continue;
    const key = mediaKey(media.path);
    out.push([media.cloud.source, join(cache, key), key]);
  }
  return out;
}

/** Uploads the analysis of `id`'s cloud media made here since it last went up. Returns how many files went. */
export async function shareAnalysis(app: App, id: string): Promise<number> {
  let sent = 0;
  for (const [source, dir, key] of analysisDirs(app, id)) {
    const prefix = analysisPrefix(source);
    if (prefix === null) continue;
    const shared = readShared(dir);
    let changed = false;
    const files = analysisFiles(dir);
    // Answers asked here are named by this machine's key: say so to whoever fetches them.
    if (files.some(([name]) => name.startsWith("watch/") && name !== WATCH_KEYS) && !watchKeys(dir).includes(key)) {
      addWatchKeys(dir, [key]);
      if (!files.some(([name]) => name === WATCH_KEYS)) files.push([WATCH_KEYS, join(dir, WATCH_KEYS)]);
    }
    for (const [name, path] of files) {
      const now = stamp(path);
      if (shared[name] === now) continue;
      try {
        await cloud.uploadFile(path, `${prefix}${name}`);
        shared[name] = now;
        changed = true;
        sent += 1;
      } catch (error) {
        diag.warn("cloud", `sharing ${name} of ${source}: ${scrub(failure(error))}`);
      }
    }
    if (changed) writeShared(dir, shared);
  }
  return sent;
}

/**
 * An excerpt's words from its whole recording's shared transcript, so it
 * isn't heard again: Writer hears each recording it imports, whole, Edit's
 * way, and puts the words at the recording's own analysis
 * (`edit/analysis/<drive|youtube>/<id>/transcript.json`); an Edit excerpt
 * (`<kind>:<id>#<start ms>-<end ms>`) takes the words inside it, its own
 * clock starting at its start. Writes `target` and says whether it did.
 */
export async function wholeTranscript(source: string, target: string, scratch: string): Promise<boolean> {
  if (!cloud.enabled() || fs.existsSync(target)) return false;
  // An excerpt, or the whole recording (its words as they are; a file from disk is only ever whole).
  const found = /^(drive|youtube):([^#]+)(?:#(\d+)-(\d+))?$|^(sha256):([a-f0-9]{64})$/u.exec(source);
  if (found === null) return false;
  const kind = found[1] ?? found[5]!;
  const id = found[2] ?? found[6]!;
  const [from = "0", to] = [found[3], found[4]];
  const prefix = analysisPrefix(`${kind}:${id}`);
  if (prefix === null) return false;
  // Footage nobody has heard yet has none (shared_words.ts looks first, so that's no failure in the log).
  const whole = await sharedWords.read(prefix, scratch);
  if (whole === null) return false;
  const [start, end] = [Number(from) / 1000, to === undefined ? Number.POSITIVE_INFINITY : Number(to) / 1000];
  // Rough words with a script's stretches heard (writer/handoff.ts): the excerpt takes its words and the stretches
  // inside it, `heard` on its own clock; Scribe hears what its edit keeps beyond them (media.ts `refine`).
  const stretches = Array.isArray(whole.heard)
    ? whole.heard.flatMap(([a, b]): [number, number][] => (b <= start || a >= end ? [] : [[Math.max(a, start) - start, Math.min(b, end) - start]]))
    : null;
  // A shared transcript that stops before the excerpt does isn't its words: the excerpt is heard itself (Killer
  // Pastor in dev, Nov 8: its recording's shared transcript stopped at 3 minutes, and three excerpts later in it
  // were given none).
  const last = whole.words.at(-1)?.end ?? 0;
  if (stretches === null && (Number.isFinite(end) ? last < Math.min(end, start + 30) : last < start)) {
    diag.warn("cloud", `${source}: its recording's shared transcript stops at ${Math.round(last)} s, before this excerpt: heard on its own`);
    return false;
  }
  const words = whole.words
    .filter((word) => word.end > start && word.start < end)
    .map((word) => ({ ...word, start: Math.max(word.start - start, 0), end: Math.max(word.end - start, 0) }));
  fs.mkdirSync(parent(target) ?? ".", { recursive: true });
  const { heard: _whole, ...rest } = whole;
  writeAtomic(target, serialize({ ...rest, words, ...(stretches !== null ? { heard: stretches, rough: whole.rough ?? "youtube-captions" } : {}) }));
  const heardS = (stretches ?? []).reduce((sum, [from, to]) => sum + to - from, 0);
  log.line(
    stretches === null
      ? `${source}: ${words.length.toLocaleString("en-US")} words from the shared transcript, ${log.said(whole.model)} for all of it; nothing heard again`
      : `${source}: ${words.length.toLocaleString("en-US")} words from Script mode's shared transcript, ${log.said(whole.model)} over ${stretches.length} stretches (${log.clock(heardS)}), ${log.said(whole.rough ?? "youtube-captions")} the rest; nothing heard again`,
  );
  return true;
}

mediaHooks.wholeTranscript = (source, target) => wholeTranscript(source, target, parent(target) ?? ".");
// A streamed proxy is ready only while its key is there (media.ts `keyVerdict`): a cloud without it (offline, signed out) can't say.
mediaHooks.goingUp = (key) => {
  for (const { upload } of uploading.values()) if (upload.proxy === key) return true;
  return false;
};
mediaHooks.keyAnswers = async (key) => {
  if (!cloud.enabled()) throw new Error("the cloud is off");
  return (await cloud.head(key)) !== null;
};

/** When each source's shared analysis was last looked for. *//** When each source's shared analysis was last looked for. */
const checked = new Map<string, number>();

/**
 * Fetches the analysis other machines shared for `id`'s cloud media into
 * this machine's cache (what's here already is kept). Each source is looked
 * up at most every ten minutes.
 */
async function fetchAnalysis(app: App, id: string): Promise<void> {
  if (!cloud.enabled()) return;
  const at = performance.now();
  const dirs = analysisDirs(app, id).filter(([source]) => {
    const last = checked.get(source);
    const due = last === undefined || Math.max(at - last, 0) >= RETRY_AFTER;
    if (due) checked.set(source, at);
    return due;
  });
  if (dirs.length === 0) return;
  // Small files, but dozens at open on the same link: behind the viewer like
  // the rest of the background reads — for a minute at most, since a person
  // may be waiting on a transcript and these cost the link almost nothing.
  await cloudBlocks.waitForViewerRest(() => false, ANALYSIS_REST_MAX_MS);
  let fetched = 0;
  for (let index = 0; index < dirs.length; index += PARALLEL) {
    const counts = await Promise.all(dirs.slice(index, index + PARALLEL).map(([source, dir]) => fetchAnalysisOf(source, dir).catch(() => 0)));
    fetched += counts.reduce((sum, count) => sum + count, 0);
  }
  if (fetched > 0) diag.info("cloud", `${id}: ${fetched} analysis files from the cloud`);
}

async function fetchAnalysisOf(source: string, dir: string): Promise<number> {
  const prefix = analysisPrefix(source);
  if (prefix === null) return 0;
  let objects: cloud.CloudObject[];
  try {
    objects = await cloud.list(prefix);
  } catch (error) {
    diag.warn("cloud", `listing ${source}'s analysis: ${failure(error)}`);
    return 0;
  }
  const shared = readShared(dir);
  let fetched = 0;
  // Small files: several at once (each its own request).
  const one = async (object: cloud.CloudObject): Promise<void> => {
    if (!object.key.startsWith(prefix)) return;
    const name = object.key.slice(prefix.length);
    const local = join(dir, name);
    // The words, whole or kept, are taken below: the best of the two.
    if (name === sharedWords.WHOLE || name === sharedWords.KEPT) return;
    if (!isAnalysis(name)) return;
    // Another machine's keys add to this one's.
    const merge = name === WATCH_KEYS && fs.existsSync(local);
    if (fs.existsSync(local) && !merge) return;
    try {
      fs.mkdirSync(parent(local)!, { recursive: true });
    } catch {
      // The download says why.
    }
    const target = merge ? join(dir, `watch/.keys-${process.pid}-${nextFileId()}.json`) : local;
    try {
      await cloud.download(object.key, target);
      if (merge) {
        addWatchKeys(dir, keysIn(target));
        // Merged: sent back next time, with this machine's keys in it.
      } else {
        // Came from the cloud: nothing to send back.
        shared[name] = stamp(local);
      }
      fetched += 1;
    } catch (error) {
      diag.warn("cloud", `fetching ${object.key}: ${scrub(failure(error))}`);
    } finally {
      if (merge) fs.rmSync(target, { force: true });
    }
  };
  for (let index = 0; index < objects.length; index += ANALYSIS_AT_ONCE) {
    await Promise.all(objects.slice(index, index + ANALYSIS_AT_ONCE).map(one));
  }
  const words = join(dir, sharedWords.WHOLE);
  if (!fs.existsSync(words) && objects.some((object) => object.key === `${prefix}${sharedWords.WHOLE}` || object.key === `${prefix}${sharedWords.KEPT}`)) {
    const best = await sharedWords.read(prefix, dir);
    if (best !== null) {
      fs.mkdirSync(dir, { recursive: true });
      writeAtomic(words, serialize(best));
      // Came from the cloud under that name: nothing to send back.
      shared[sharedWords.nameOf(best)] = stamp(words);
      fetched += 1;
    }
  }
  if (fetched > 0) writeShared(dir, shared);
  return fetched;
}
