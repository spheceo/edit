// Exports read cloud footage from excerpts on this Mac, never over HTTPS
// (off Modal; Sphe, Nov 2: Edit moves off Modal onto the team's Macs).
//
// An export of a cloud edit read every original through a presigned URL, one
// FFmpeg process per clip, each restart paying R2's ~0.25–0.5 s from South
// Africa: Kroger (148k frames, 414 video clips, 63 originals) took 65 minutes
// on this M1. So before it renders, every stretch of an original the timeline
// shows is cut into a local file, picture copied (never re-encoded), and the
// engine reads those with AVFoundation (crates/edit-engine/src/excerpts.rs).
//
// Stretches are cells of 30 s of the original (`CELL`), the same cells
// whatever the edit, so a re-export and another project using the same
// footage find the same ones, kept in the cache beside the other copies of R2
// objects (`cloud/excerpts/<original without edit/>/cells-30-<fps>/<n>.<ext>`,
// evicted by project like them, never while an export reads them: `pinned`).
// A cell begins on the original's frame grid (frame ⌊30·n·fps⌋), and FFmpeg's
// stream copy writes an edit list so the excerpt's time 0 is that moment
// exactly; AVFoundation and FFmpeg both honour it (render.rs's tests: B-frames,
// a cut off a keyframe, a GOP longer than a cell at 29.97 fps). A cell that
// can't be cut or reads back wrong is left out, and the engine reads that
// stretch from the URL as before; the last cell of an original reaches on
// past its end (`TO_THE_END`).
//
// Not in R2 yet (Nov 2): cutting Kroger's 239 cells took 69 s, and uploading
// them from South Africa would take longer than that and use the uplink that
// footage uploads and exports need, every project. The key is R2-shaped
// (`cellKey`) so they can be shared once uplink isn't the bottleneck.

import * as fs from "node:fs";

import * as cloudBlocks from "./cloud_blocks.ts";
import { localPath, scratchDir } from "./cloud_media.ts";
import * as diag from "./diag.ts";
import * as steps from "./import_steps.ts";
import { Semaphore } from "./semaphore.ts";
import type { Media, Project } from "./model.ts";
import { PLAYBACK_ROUTE } from "./cloud_playback.ts";
import type { ExportExcerpt } from "./native/index.ts";
import { extension, isFile, join } from "./paths.ts";
import * as tools from "./tools.ts";
import * as trace from "./trace.ts";

/**
 * The object a URL reads, as the engine names it (crates/edit-engine/src/util.rs
 * `url_object`): a presigned original without its signature, a proxy read
 * through this server's preview path (`…/api/cloud/preview?key=`) by its key.
 */
export function objectOf(url: string): string {
  const [base = url, query = ""] = url.split("?", 2);
  for (const pair of query.split("&")) {
    if (pair.startsWith("key=")) return `cloud:${decodeURIComponent(pair.slice("key=".length).replace(/\+/g, " "))}`;
  }
  return base;
}

/** Seconds of the original in one excerpt. */
export const CELL = 30;
/**
 * Where an excerpt that reaches its original's end reaches (seconds): every
 * later time, the reader holding the last picture there, as a reader of the
 * original does. Asked a hair past the last cut's end, the cloud URL was read
 * by a reader with nothing decoded yet, which failed the export (Nov 2,
 * Kroger, frame ~72,000, twice: "could not decode <url>: failed to fill
 * whole buffer").
 */
export const TO_THE_END = 1e9;
/** Seconds kept either side of what a clip shows (a frame rounded the other way). */
const PAD = 0.5;
/** Excerpts fetched or cut at once. */
const AT_ONCE = 6;
/** How often a cut in progress looks whether its export was cancelled (ms). */
const CANCEL_LOOK_MS = 250;

/** One cell of one original an export needs. */
export interface Cell {
  media: string;
  /** Its index: seconds `CELL·index` on. */
  index: number;
  /** Seconds of the original where the excerpt's time 0 is (on its frame grid). */
  from: number;
  /** Seconds of the original it reaches. */
  to: number;
  /** The first timeline frame showing it: cells are made in the order they're shown. */
  first: number;
}

/** A container that holds the original's picture as it is, or null (that footage is read from its URL). */
function containerOf(original: string): string | null {
  const ext = (extension(original) ?? "").toLowerCase();
  if (ext === "mov") return "mov";
  if (ext === "mp4" || ext === "m4v") return "mp4";
  return null;
}

/** The R2 key of `cell` of `original` (a key under `edit/`). */
export function cellKey(original: string, fps: number, index: number): string | null {
  const container = containerOf(original);
  if (container === null) return null;
  const rest = original.startsWith("edit/") ? original.slice("edit/".length) : original;
  return `edit/excerpts/${rest}/cells-${CELL}-${fps.toFixed(3)}/${index}.${container}`;
}

/** Where cell `index` of footage at `fps`, `duration` seconds long, begins and ends. */
export function cellSpan(index: number, fps: number, duration: number): { from: number; to: number } {
  const rate = fps > 0 ? fps : 30;
  const from = Math.floor(index * CELL * rate + 1e-6) / rate;
  const to = Math.min((index + 1) * CELL, duration > 0 ? duration : Number.POSITIVE_INFINITY);
  return { from, to };
}

/**
 * The cells of each of `media` (ids) that frames `start..end` of `project`
 * show, in the order they're first shown.
 */
export function cellsOf(project: Project, start: number, end: number, media: Set<string>): Cell[] {
  const fps = project.settings.fps > 0 ? project.settings.fps : 30;
  const found = new Map<string, Cell>();
  const byId = new Map(project.media.map((item) => [item.id, item]));
  for (const clip of project.clips) {
    if (clip.type !== "video" || !media.has(clip.media)) continue;
    const from = Math.max(clip.start, start);
    const to = Math.min(clip.start + clip.duration, end);
    if (to <= from) continue;
    const item = byId.get(clip.media);
    if (item === undefined || item.kind !== "video") continue;
    const speed = clip.speed ?? 1;
    const at = (frame: number) => (clip.source_in ?? 0) + ((frame - clip.start) / fps) * speed;
    const [a, b] = [at(from), at(to)];
    const lo = Math.max(Math.min(a, b) - PAD, 0);
    const hi = Math.min(Math.max(a, b) + PAD, item.duration > 0 ? item.duration : Number.POSITIVE_INFINITY);
    for (let index = Math.floor(lo / CELL); index <= Math.floor(hi / CELL); index++) {
      const id = `${clip.media}#${index}`;
      const known = found.get(id);
      if (known !== undefined) {
        known.first = Math.min(known.first, from);
        continue;
      }
      const span = cellSpan(index, item.fps, item.duration);
      if (span.to <= span.from) continue;
      found.set(id, { media: clip.media, index, ...span, first: from });
    }
  }
  return [...found.values()].sort((a, b) => a.first - b.first || a.media.localeCompare(b.media) || a.index - b.index);
}

/**
 * How many seconds of picture `path` holds, or why it can't be used: it must
 * read back, and not run past the cell (its copy runs on to the end of its
 * last frame, and the edit list may add one). Shorter is fine (footage that
 * ends sooner than its project says): the engine reads past its end from the
 * cloud.
 */
async function lengthOf(path: string, seconds: number, signal?: AbortSignal): Promise<number | string> {
  let text = "";
  try {
    text = new TextDecoder().decode(await tools.run([tools.ffprobe(), "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", path], { timeoutMs: 60_000, ...(signal ? { signal } : {}) }));
  } catch (error) {
    return `it can't be read back (${diag.messageOf(error)})`;
  }
  const got = Number(text.trim());
  if (!Number.isFinite(got) || got <= 0) return "it can't be read back";
  if (got > seconds + 1.5) return `it runs ${got.toFixed(1)} s, not ${seconds.toFixed(1)} s`;
  return got;
}

/** Bounds for cutting one 30 s excerpt cell over the network (tests shorten them). */
export const cutTiming = {
  /** Maximum total wall time for one 30 s cell cut (ms): bounds slow trickles / reconnect loops. */
  timeoutMs: 10 * 60_000,
  /** How long the cell file may stand still (no new bytes) over HTTP(S) before stopping (ms). */
  stillMs: 3 * 60_000,
};

/** Cuts seconds `from..to` of `url`'s picture into `out`, copied; `signal` ends FFmpeg. */
export async function cut(url: string, from: number, to: number, out: string, signal: AbortSignal): Promise<void> {
  const command = [
    tools.ffmpeg(),
    "-v",
    "error",
    "-nostdin",
    "-y",
    "-ss",
    from.toFixed(6),
    "-protocol_whitelist",
    tools.protocols(url),
    ...tools.urlArgs(url),
    "-i",
    url,
    "-t",
    (to - from).toFixed(6),
    "-map",
    "0:v:0",
    "-c:v",
    "copy",
    "-an",
    "-sn",
    "-dn",
    out,
  ];
  if (tools.isUrl(url)) {
    await steps.whileMoving(
      "Cutting an export excerpt",
      () => steps.sizeOf(out),
      (runSignal) => tools.run(command, { timeoutMs: cutTiming.timeoutMs, signal: runSignal }),
      cutTiming.stillMs,
      signal,
    );
    return;
  }
  await tools.run(command, { timeoutMs: cutTiming.timeoutMs, signal });
}

/** Excerpts an export is reading: the cache's cleaner leaves them (cache_cleanup.ts); one registry for every file an export holds (file_pins.ts). */
export { pin, pinned } from "./file_pins.ts";

// Media IDs and signed URLs can differ across jobs reading the same frames.
// Share the probe and cut by destination and exact span. A cancelled waiter
// leaves immediately. If the writer cancels, a remaining reader takes over.
type CellFile = { path: string; seconds: number; how: "here" | "cut" | "shared"; bytes: number };
const preparing = new Map<string, { work: Promise<CellFile | null>; signal: AbortSignal }>();

async function sharedCell(cache: string, key: string, source: string | (() => Promise<string>), cell: Cell, signal: AbortSignal): Promise<CellFile | null> {
  const id = JSON.stringify([localPath(cache, key), cell.from, cell.to]);
  while (!signal.aborted) {
    const owner = preparing.get(id);
    if (!owner) {
      const work = cellFile(cache, key, source, cell, signal).finally(() => preparing.delete(id));
      preparing.set(id, { work, signal });
      return work;
    }
    const stopped = Promise.withResolvers<null>();
    const cancel = () => stopped.resolve(null);
    signal.addEventListener("abort", cancel, { once: true });
    try {
      const file = await Promise.race([owner.work, stopped.promise]);
      if (file) return { ...file, how: "shared" };
      if (!owner.signal.aborted) return null;
    } finally {
      signal.removeEventListener("abort", cancel);
    }
  }
  return null;
}

/** One cell as a local file and the seconds it holds: this Mac's copy, or cut now from `source`. Null when it can't be had. */
async function cellFile(cache: string, key: string, source: string | (() => Promise<string>), cell: Cell, signal: AbortSignal): Promise<CellFile | null> {
  if (signal.aborted) return null;
  const local = localPath(cache, key);
  const wanted = cell.to - cell.from;
  if (isFile(local)) {
    // Touched: the cleaner keeps what's used longest.
    const now = new Date();
    try {
      fs.utimesSync(local, now, now);
    } catch {
      // Read-only: kept as it is.
    }
    const seconds = await lengthOf(local, wanted, signal);
    if (signal.aborted) return null;
    if (typeof seconds === "number") return { path: local, seconds, how: "here", bytes: 0 };
    diag.warn("export", `the excerpt ${key} here won't do (${seconds}); cut again`);
    fs.rmSync(local, { force: true });
  }
  const scratch = join(scratchDir(cache), `cell-${process.pid}-${crypto.randomUUID().slice(0, 8)}.${extension(key) ?? "mp4"}`);
  try {
    // Where it's cut from, had only now (a URL signed only for a cell not here yet).
    const url = typeof source === "string" ? source : await source();
    if (signal.aborted) return null;
    const bytes = await trace.step("cut export cell", async () => {
      await cut(url, cell.from, cell.to, scratch, signal);
      const size = (await fs.promises.stat(scratch)).size;
      trace.attrs({ bytes: size });
      return size;
    }, { attrs: { cell: Bun.hash(key).toString(16), remote: tools.isUrl(url) }, quiet: true });
    if (signal.aborted) return null;
    const seconds = await lengthOf(scratch, wanted, signal);
    if (signal.aborted) return null;
    if (typeof seconds === "string") {
      diag.warn("export", `an excerpt of ${key} came out wrong (${seconds}); that stretch is read from the cloud`);
      return null;
    }
    fs.mkdirSync(local.slice(0, local.lastIndexOf("/")), { recursive: true });
    fs.renameSync(scratch, local);
    return { path: local, seconds, how: "cut", bytes };
  } catch (error) {
    if (signal.aborted) return null;
    diag.warn("export", `cutting an excerpt of ${key}: ${diag.scrub(diag.messageOf(error))}; that stretch is read from the cloud`);
    return null;
  } finally {
    fs.rmSync(scratch, { force: true });
  }
}

/** `url` read behind the viewer: said to this server's preview path, so a pieced proxy's pieces for it give way to the viewer's. */
export function behind(url: string): string {
  return url.includes(`${PLAYBACK_ROUTE}?`) ? `${url}&behind=1` : url;
}

/**
 * Local excerpts of the cloud originals frames `start..end` of `project`
 * show: `urls` are the media read from the cloud (media id → presigned URL
 * of its original, `originals` → its key). Cells in timeline order,
 * `AT_ONCE` at a time; `cancelled` stops it between cells. `reads`: where a
 * media's cells are cut from when that isn't its URL, asked only for a cell
 * not here yet (null: its URL). A render's proxy is cut straight from R2 so,
 * its excerpts still named by the preview path the engine reads
 * (cloud_media.ts `renderExcerpts`).
 */

export async function prepare(
  project: Project,
  start: number,
  end: number,
  cache: string,
  urls: Map<string, string>,
  originals: Map<string, string>,
  cancelled: () => boolean = () => false,
  options: { atOnce?: number; behindViewer?: boolean; restMaxMs?: number; onStep?: (done: number, total: number) => void; signal?: AbortSignal; reads?: (media: string) => Promise<string | null> } = {},
): Promise<ExportExcerpt[]> {
  if (options.signal?.aborted || cancelled()) throw new Error("cancelled");
  const cells = cellsOf(project, start, end, new Set(urls.keys()));
  if (cells.length === 0) return [];
  const began = performance.now();
  // Said before the first cut, so the card names the work while the first cells are still opening.
  options.onStep?.(0, cells.length);
  let finished = 0;
  const slots = new Semaphore(Math.max(1, Math.min(options.atOnce ?? AT_ONCE, AT_ONCE)));
  const counts = { here: 0, cut: 0, shared: 0, failed: 0, bytes: 0 };
  // A cancel ends the cuts under way, not just the ones not started.
  const stop = new AbortController();
  const onAbort = () => stop.abort();
  if (options.signal?.aborted || cancelled()) stop.abort();
  else options.signal?.addEventListener("abort", onAbort, { once: true });
  const watch = setInterval(() => {
    if (cancelled()) stop.abort();
  }, CANCEL_LOOK_MS);
  watch.unref?.();
  const media = new Map<string, Media>(project.media.map((item) => [item.id, item]));
  // A background render's cuts pull the same link the page does: they wait
  // for the viewer once, briefly, before the first uncached cell — never
  // per cell (a render that waited per cell sat at 0% for as long as the
  // viewer kept watching, the very lag it exists to cure). Two at a time
  // (the caller's `atOnce`) bounds what they take after that.
  let made: (ExportExcerpt | null)[];
  try {
    if (options.behindViewer === true) {
      const needsCut = cells.some((cell) => {
        const original = originals.get(cell.media);
        const item = media.get(cell.media);
        if (original === undefined || item === undefined) return false;
        const key = cellKey(original, item.fps, cell.index);
        return key !== null && !isFile(localPath(cache, key));
      });
      if (needsCut) await cloudBlocks.waitForViewerRest(() => cancelled() || stop.signal.aborted, options.restMaxMs ?? 60_000);
    }
    const count = (): void => {
      finished += 1;
      options.onStep?.(finished, cells.length);
    };
    made = await Promise.all(
      cells.map(async (cell): Promise<ExportExcerpt | null> => {
        const url = urls.get(cell.media);
        const original = originals.get(cell.media);
        const item = media.get(cell.media);
        if (url === undefined || original === undefined || item === undefined) {
          count();
          return null;
        }
        const key = cellKey(original, item.fps, cell.index);
        if (key === null) {
          count();
          return null;
        }
        const release = await slots.acquire();
        try {
          if (cancelled() || stop.signal.aborted) return null;
          const reads = options.reads;
          const viewed = (read: string): string => (options.behindViewer === true ? behind(read) : read);
          const source = reads === undefined ? viewed(url) : async () => viewed((await reads(cell.media)) ?? url);
          const file = await sharedCell(cache, key, source, cell, stop.signal);
          if (file === null) {
            counts.failed += 1;
            return null;
          }
          // Up to the next cell's start (a stream copy runs to its last frame's end), and on for good from the original's last.
          const last = item.duration <= 0 || cell.to >= item.duration - 0.5;
          // Short anywhere but at the end: a cut that stopped part-way (it would show its last picture for the rest).
          if (!last && file.seconds < cell.to - cell.from - 0.5) {
            diag.warn("export", `the excerpt ${key} holds ${file.seconds.toFixed(1)} s of ${(cell.to - cell.from).toFixed(1)}; that stretch is read from the cloud`);
            fs.rmSync(file.path, { force: true });
            counts.failed += 1;
            return null;
          }
          counts[file.how] += 1;
          if (file.how === "cut") counts.bytes += file.bytes;
          return { object: objectOf(url), from: cell.from, to: last ? TO_THE_END : cell.to, path: file.path };
        } finally {
          if (!stop.signal.aborted && !cancelled()) count();
          release();
        }
      }),
    );
  } finally {
    trace.current()?.add("excerptHits", counts.here).add("excerptCuts", counts.cut).add("excerptShared", counts.shared).add("excerptBytes", counts.bytes).add("excerptFailed", counts.failed);
    clearInterval(watch);
    options.signal?.removeEventListener("abort", onAbort);
  }
  if (stop.signal.aborted || cancelled()) throw new Error("cancelled");
  const excerpts = made.filter((one): one is ExportExcerpt => one !== null);
  diag.info(
    "export",
    `${project.id}: ${excerpts.length} of ${cells.length} excerpts of ${urls.size} cloud originals ready in ${diag.human(performance.now() - began)} (${counts.here} here, ${counts.shared} shared, ${counts.cut} cut now, ${counts.bytes} bytes written${counts.failed > 0 ? `, ${counts.failed} read from the cloud instead` : ""})`,
  );
  return excerpts;
}
