// Unified overlay, subtitle, and watermark detection & chunked removal powered
// by the Rust `edit-clean` crate (`native().cleanDetect` / `cleanVideo`).
//
// Works identically for:
// - Standalone CLI (`edit clean detect|remove <video>`),
// - Project CLI (`edit clean detect|remove <project>`),
// - In-app agent MCP tools (`clean_detect`, `clean_footage`), and
// - Windowed projects (normal `Media` synced to R2; zero hidden overlay lanes).
//
// Each footage source keeps its cached detections and active removal options in
// `<mediaCache>/clean-v2.json` (shared in `edit/analysis/` on R2) and its
// per-chunk MP4 cache in `<cache>/clean-chunks/<source>/`, named by what the
// footage is (`chunkDirOf`, #72: by its media folder, the file's path and
// modification time, a copy fetched again after the cache let it go found none
// of them; footage only here keeps them in `<mediaCache>/clean-chunks/`).
// Re-cleaning with a
// targeted range tweak (e.g. `subs1@0:48-0:55=smooth`, `=keep`, or a custom
// box) always reads from the untouched original source (`media.cleaned_from`),
// re-renders ONLY the single affected ~15 s chunk (~1–2 s), and stream-copy
// joins the rest.
//
// A project's footage is cleaned only where its clips play it (`usedRanges`,
// #61), the first played first; the rest of the file is copied as it is so the
// cleaned media keeps the source's clock, and says where it's clean
// (`Media::cleaned_ranges`, read by `cleanThrough`: captions keep off the
// subtitles left elsewhere, the agent is told). Only clips it's clean through
// move onto it: one cut in past it while the clean ran stays where it was and
// the footage goes again for it. The job shows chunks done of those to clean
// and time left (jobs.ts `chunkProgress`), in `edit jobs` and `--wait`. Asked `--on <machine>` or `--anywhere`,
// it's cleaned on the farm instead (clean_farm.ts) and ends here as a clean here does (`adoptCleaned`).
//
// Only what the edit shows is cleaned (#66, clean_view.ts): a stretch a clip above wholly covers isn't played, and a
// detection or added box no clip ever shows (cropped off by a zoom, or never on screen) is left out of that run, said
// in its notes ("subs1: not visible in the edit (cropped by zoom), skipped"); the saved options are as asked.
//
// What was made from the footage counts too (#63, `derivedOf`): the stretches given to an effect (effect_footage,
// effect_picture: the folder's `.sources.json`) and the frames grabbed as stills (named with their source: stills.ts)
// are cleaned with what the clips play. As the clean ends, each such still is grabbed again from the cleaned copy and
// its clips moved onto it, and each effect's footage or frame is given to it again from the copy under its own name
// (Dec 5: it was only listed, for the agent to give again by hand), which renders it again; one the copy isn't clean
// through, or a still with no record of its source, is listed in the notes, and in the agent's media list while it
// stays so (`staleNote`). As the copy lands, the removed detections are sampled against the original at their times
// (`reappearedNotes`): one still essentially unchanged inside its box is said in the notes as still visible.
//
// A clean cut off by a restart or an update carries on by itself (#72, `resumeHere`): its job row keeps what it was
// asked, each footage's options as first worked out and the footage finished, so it goes on under the same ticket
// (`edit clean --wait` waits through the restart) and the engine reuses every chunk it finished. Its chunks are kept
// through cache passes (cache_cleanup.ts), and it's refused as it starts when it won't fit (`roomForClean`), not at
// its import an hour on.
//
// The agent's clean runs as a job too (#90, `startClean`): clean_footage answers at once when it runs long, `wait`
// follows it (progress.ts "clean") to its results (`cleanOutcome`), and a restart carries it on. Dec 4-5, czs45: the
// tool call held the whole clean, was cut off at 15 minutes, and the agent's next call cancelled the one before it, four
// times running; the reset it asked for was never saved (options were saved only as a run ended), so a later call merged
// with the pass it meant to undo and reused all 202 of that pass's chunks. What's asked is saved as a run starts now, a
// run writes only its own job row (`args.run`: a replaced run had settled its successor's "failed: cancelled"), and a
// cancel says its cause.
//
// A cleaned copy that takes the place of an earlier one dropped as it lands keeps the earlier one's id (`Media::replaced`,
// #110: a clean by itself mid-round swapped m24258 for m24336 and the agent's next effect_picture failed "no media
// m24258"): a tool given that id goes on with the copy and says so (mcp/index.ts), and the swap is said in `edit events`
// and `edit status` (old → new), as is a clean starting by itself.
//
// A clip a clean moved onto a cleaned copy and put back on the original since stays there (#91, `putBack`): no later
// clean moves it, the follow-up doesn't clean for it, and the clean's notes say what it moved and what it left. The
// script's checks count a cleaned copy as its original (project.ts `footageIds`).
//
// A cancel is kept here, not only told to the engine once: a run the engine hadn't registered yet (queued for a
// worker, or starting between files) missed it and ran on with no job listed (#66's stray workers), so it's said again
// every second until the run ends. The source and the chunk folder are pinned while it runs (file_pins.ts), and the
// room the cleaned copy's import asks for is asked off the server's thread, waited for only when the copy wouldn't fit
// without it (storage.ts `roomFirst`: Dec 4, a clean sat at 100% for 20 minutes behind a cache pass it didn't need).

import * as fs from "node:fs";
import * as nodePath from "node:path";

import type { App } from "./app.ts";
import * as cloudMedia from "./cloud_media.ts";
import * as cloudProjects from "./cloud_projects.ts";
import { coversOf, piecesOf, shareOf, unseen, viewsOf, WHOLE, type Rect, type View } from "./clean_view.ts";
import { TRACKED } from "./clean_strips.ts";
import * as diag from "./diag.ts";
import * as effectKept from "./effect_kept.ts";
import * as effects from "./effects.ts";
import * as events from "./events.ts";
import { pin } from "./file_pins.ts";
import { ApiError, bad, json, notFound } from "./http/errors.ts";
import { readJson, type RouteContext, type Router } from "./http/router.ts";
import { importMade, importPaths, proxiesBytes } from "./import.ts";
import * as gpu from "./gpu.ts";
import { boundedCleanWorkers } from "./gpu_budget.ts";
import * as jobs from "./jobs.ts";
import { cleanChunksFolder } from "./ledger.ts";
import type { Media, Project } from "./model.ts";
import type { Made } from "./seams.ts";
import {
  isReal,
  native,
  type CleanCustomRegion,
  type CleanDetection,
  type CleanDetectOutput,
  type CleanDevice,
  type CleanEncoder,
  type CleanMethod,
  type CleanOutput,
  type CleanRangeOverride,
  type CleanRemoveOptions,
  type CleanSmoothOptions,
} from "./native/index.ts";
import { join } from "./paths.ts";
import * as playing from "./playing.ts";
import { Semaphore } from "./semaphore.ts";
import * as progress from "./progress.ts";
import { clipEnd, fps, mediaOf, reusedMedia } from "./project.ts";
import { stableStringify } from "./stable.ts";
import * as stills from "./stills.ts";
import * as scheduler from "./scheduler.ts";
import * as storage from "./storage.ts";
import * as tools from "./tools.ts";
import * as trace from "./trace.ts";
import { turnsRunning } from "./agent_slots.ts";

const STATE_FILE = "clean-v2.json";
const CHUNKS_DIR = "clean-chunks";

/** In-flight project clean runs keyed by chunk workDir so two runs never collide in the same chunk cache (#58). */
const activeCleansByWorkDir = new Map<string, { jobKey: string; done: Promise<void> }>();
/** Each run's cancel by its job's key: a cancel stops every run of the key (`edit clean remove` beside a follow-up), not only the first asked. */
const runsByKey = new Map<string, Set<() => void>>();
/** Each run's end by its job's key, for a newer ask to wait on before it starts (`startClean`). */
const endsByKey = new Map<string, Set<Promise<unknown>>>();
/** Why a run was cancelled, by its run id, when it wasn't a person's Stop (said in its job row, #90). */
const causes = new Map<string, string>();

/** Whether `selector` is `only`'s manual-regions selector: hand boxes are always added beside selected detections. */
export const BOXES_SELECTOR = "boxes";

/** Whether `selector` names `detection` (its id, hash, or kind), as the engine's `matches_selector`. */
export function selectorMatches(detection: CleanDetection, selector: string): boolean {
  const s = selector.trim();
  return detection.id.toLowerCase() === s.toLowerCase() || detection.hash.toLowerCase() === s.toLowerCase() || detection.kind.toLowerCase() === s.toLowerCase();
}

/** The selectors `detections` offer, with `boxes` for hand regions (`--only boxes`). */
export function selectorChoices(detections: readonly CleanDetection[]): string[] {
  const out: string[] = [];
  const add = (one: string) => {
    if (one !== "" && !out.some((already) => already.toLowerCase() === one.toLowerCase())) out.push(one);
  };
  for (const one of detections) {
    add(one.id);
    add(one.hash);
    add(one.kind);
  }
  add(BOXES_SELECTOR);
  return out;
}

/**
 * Why `options`' selectors don't hold against `detections` (`null`: they do), before a clean starts. `boxes` is valid
 * only in `only` and names every manual region; detection selectors are matched exactly as the engine matches them.
 */
export function selectorRefusal(options: CleanRemoveOptions, detections: readonly CleanDetection[]): string | null {
  const choices = selectorChoices(detections);
  const valid = ` (valid selectors: ${choices.join(", ")})`;
  const matches = (selector: string) => detections.some((one) => selectorMatches(one, selector));
  for (const selector of options.only ?? []) {
    if (selector.trim().toLowerCase() === BOXES_SELECTOR) {
      if ((options.custom_regions?.length ?? 0) === 0) return `'boxes' names manual regions, and none were given: add one with --add or --add-file`;
      continue;
    }
    if (!matches(selector)) return `nothing matches '${selector}'${valid}`;
  }
  for (const selector of options.keep ?? []) {
    if (selector.trim().toLowerCase() === BOXES_SELECTOR) return `'boxes' is only for --only; manual regions are already the ones you asked for`;
    if (!matches(selector)) return `nothing matches '${selector}'${valid}`;
  }
  // Overrides and range overrides apply after only/keep has selected the detections, as the engine's build_plan.
  const selected = detections.filter((one) => {
    const only = options.only ?? [];
    const wanted = only.length === 0 || only.some((selector) => selector.trim().toLowerCase() !== BOXES_SELECTOR && selectorMatches(one, selector));
    return wanted && !(options.keep ?? []).some((selector) => selectorMatches(one, selector));
  });
  const selectedMatches = (selector: string) => selected.some((one) => selectorMatches(one, selector));
  for (const [selector] of options.overrides ?? []) if (!selectedMatches(selector)) return `override '${selector}': nothing matches it among the detections being cleaned${valid}`;
  for (const range of options.range_overrides ?? []) {
    if (range.selector != null && !selectedMatches(range.selector)) return `range override '${range.selector}': nothing matches it among the detections being cleaned${valid}`;
  }
  return null;
}

/**
 * A selector that can't name anything whatever is found ("none", a typo), or null: a kind (subs, text, logo,
 * moving_logo), an id (subs2, custom1, or a hand box's own id), a hash (4 hex, or s/c and 3 hex for a hand box) or
 * `boxes`. Checked before any work, so `--only none` no longer runs to 25% before it's refused (#168).
 */
export function selectorShapeRefusal(options: CleanRemoveOptions): string | null {
  const own = new Set((options.custom_regions ?? []).map((region) => region.id?.trim().toLowerCase()).filter((id): id is string => typeof id === "string" && id !== ""));
  const named = [...(options.only ?? []), ...(options.keep ?? []), ...(options.overrides ?? []).map(([selector]) => selector), ...(options.range_overrides ?? []).flatMap((range) => (range.selector == null ? [] : [range.selector]))];
  for (const selector of named) {
    const s = selector.trim().toLowerCase();
    if (s === BOXES_SELECTOR || own.has(s) || /^(?:logo|moving_logo|subs|text|custom)\d*$/u.test(s) || /^(?:[0-9a-f]{3,8}|[sc][0-9a-f]{3})$/u.test(s)) continue;
    return `'${selector}' isn't a selector: use a kind (subs, text, logo, moving_logo), an id from edit clean detect (subs2, logo1), a hash, or boxes`;
  }
  return null;
}

/** The detections `options` selects, exactly as the engine's only/keep filtering (`boxes` selects no detection by itself). */
export function selectedDetections(options: CleanRemoveOptions, detections: readonly CleanDetection[]): CleanDetection[] {
  return detections.filter((one) => {
    const only = options.only ?? [];
    const wanted = only.length === 0 || only.some((selector) => selector.trim().toLowerCase() !== BOXES_SELECTOR && selectorMatches(one, selector));
    return wanted && !(options.keep ?? []).some((selector) => selectorMatches(one, selector));
  });
}

export interface CleanState {
  version: 2;
  width: number;
  height: number;
  fps: number;
  duration: number;
  detections: CleanDetection[];
  options?: CleanRemoveOptions;
  lastStats?: CleanOutput["stats"];
}

// ---------------------------------------------------------------------------
// Option parsers (1-to-1 parity with `edit-clean` Rust CLI / SDK)

export function parseCleanMethod(raw: string): CleanMethod {
  const s = raw.trim().toLowerCase();
  if (s === "auto") return "auto";
  if (s === "math") return "math";
  if (s === "texture" || s === "tex" || s === "textured") return "texture";
  if (s === "smooth" || s === "soft-fill" || s === "blur" || s === "fill") return "smooth";
  if (s === "inpaint" || s === "neural") return "inpaint";
  if (s === "keep" || s === "off" || s === "none" || s === "skip") return "keep";
  throw new Error(`unknown method '${raw}' (expected auto, math, texture, smooth, inpaint, or keep)`);
}

export function parseCleanDevice(raw: string): CleanDevice {
  const s = raw.trim().toLowerCase();
  if (s === "auto" || s === "gpu" || s === "cpu") return s;
  throw new Error(`unknown device '${raw}' (expected auto, gpu, or cpu)`);
}

export function parseCleanEncoder(raw: string): CleanEncoder {
  const s = raw.trim().toLowerCase();
  if (s === "hw-videotoolbox" || s === "hw-nvenc" || s === "sw-x264") return s;
  if (s === "x264" || s === "cpu" || s === "sw") return "sw-x264";
  if (s === "nvenc") return "hw-nvenc";
  if (s === "vt" || s === "videotoolbox") return "hw-videotoolbox";
  throw new Error(`unknown encoder '${raw}' (expected hw-videotoolbox, hw-nvenc, or sw-x264)`);
}

export function parseTimeSpec(raw: string): number {
  const s = raw.trim().toLowerCase();
  if (s === "end" || s === "inf") return Number.POSITIVE_INFINITY;
  const parts = s.split(":");
  const nums = parts.map((p) => Number(p));
  if (nums.some((n) => !Number.isFinite(n) || n < 0)) {
    throw new Error(`invalid timestamp '${raw}' (use seconds, mm:ss, hh:mm:ss, or end)`);
  }
  if (nums.length === 1) return nums[0]!;
  if (nums.length === 2) return nums[0]! * 60 + nums[1]!;
  if (nums.length === 3) return nums[0]! * 3600 + nums[1]! * 60 + nums[2]!;
  throw new Error(`invalid timestamp '${raw}'`);
}

export function parseOverrideSpec(raw: string): [string, CleanMethod] {
  const sep = raw.includes(":") ? ":" : raw.includes("=") ? "=" : null;
  if (sep === null) {
    throw new Error(`invalid override '${raw}' (expected <selector>:<method>, e.g. subs:smooth)`);
  }
  const idx = raw.indexOf(sep);
  const sel = raw.slice(0, idx).trim();
  const meth = raw.slice(idx + 1).trim();
  if (!sel) throw new Error(`missing selector in override '${raw}'`);
  return [sel, parseCleanMethod(meth)];
}

export function parseRangeSpec(raw: string): CleanRangeOverride {
  const eq = raw.lastIndexOf("=");
  if (eq < 0) throw new Error(`invalid range '${raw}' (expected [selector@]<start>-<end>=<method>)`);
  const lhs = raw.slice(0, eq).trim();
  const method = parseCleanMethod(raw.slice(eq + 1));
  let selector: string | null = null;
  let span = lhs;
  const at = lhs.indexOf("@");
  if (at >= 0) {
    selector = lhs.slice(0, at).trim();
    if (!selector) throw new Error(`empty selector before '@' in '${raw}'`);
    span = lhs.slice(at + 1).trim();
  }
  const dash = span.indexOf("-");
  if (dash < 0) throw new Error(`invalid range span '${span}' in '${raw}' (expected <start>-<end>)`);
  const start = parseTimeSpec(span.slice(0, dash));
  const end = parseTimeSpec(span.slice(dash + 1));
  if (end <= start) throw new Error(`range end must be after start in '${raw}'`);
  return { start, end, ...(selector !== null ? { selector } : {}), method };
}

export function parseCustomRegionSpec(raw: string): CleanCustomRegion {
  let lhs = raw.trim();
  let method: CleanMethod | null = null;
  // `=subs`: subtitles in the box, their letters filled one by one (#70); `=track`: the box as
  // the moving logo is at its time, followed through the video into timed boxes (#65).
  let subs = false;
  let track = false;
  const eq = lhs.lastIndexOf("=");
  if (eq >= 0) {
    const suffix = lhs.slice(eq + 1).trim().toLowerCase();
    if (suffix === "subs") subs = true;
    else if (suffix === "track") track = true;
    else method = parseCleanMethod(lhs.slice(eq + 1));
    lhs = lhs.slice(0, eq).trim();
  }
  let start: number | null = null;
  let end: number | null = null;
  const at = lhs.indexOf("@");
  if (at >= 0) {
    const span = lhs.slice(at + 1).trim();
    lhs = lhs.slice(0, at).trim();
    const dash = span.indexOf("-");
    if (dash < 0) {
      if (!track) throw new Error(`invalid time span '${span}' in custom region '${raw}'`);
      start = parseTimeSpec(span);
    } else {
      start = parseTimeSpec(span.slice(0, dash));
      end = parseTimeSpec(span.slice(dash + 1));
      if (end <= start) throw new Error(`custom region end must be after start in '${raw}'`);
    }
  }
  const nums = lhs.split(",").map((p) => Number(p.trim()));
  if (nums.length !== 4 || nums.some((n) => !Number.isFinite(n)) || nums[2]! <= nums[0]! || nums[3]! <= nums[1]!) {
    throw new Error(`invalid box '${raw}' (expected x0,y0,x1,y1[@start-end][=method|=subs|=track])`);
  }
  return {
    bbox: [nums[0]!, nums[1]!, nums[2]!, nums[3]!],
    ...(start !== null ? { start } : {}),
    ...(end !== null ? { end } : {}),
    ...(method !== null ? { method } : {}),
    ...(subs ? { subs } : {}),
    ...(track ? { track } : {}),
  };
}

// ---------------------------------------------------------------------------
// Cache persistence (`<mediaCache>/clean-v2.json`)

function statePath(sourcePath: string): string | null {
  if (!isReal()) return null;
  const dir = tools.mediaCache(sourcePath);
  return dir === null ? null : join(dir, STATE_FILE);
}

/**
 * Where a project footage's chunks are kept, and what names them (#72): a cloud source by what it is
 * (`cloud.source`, `sha256:<hex>` or `drive:<id>`), in `<cache>/clean-chunks/<its hash>/`, so a copy of the original
 * fetched again (the cache let it go, a new modification time and so a new media key) finds the chunks a clean cut off
 * before it made. Footage only here keeps them in its media folder, named by its file (`workDirFor`).
 */
export function chunkDirOf(app: App, media: Pick<Media, "cloud">, sourcePath: string): { workDir: string; sourceId?: string } {
  const source = media.cloud?.source;
  if (typeof source === "string" && source !== "") return { workDir: join(app.store.cacheDir(), CHUNKS_DIR, sourceFolder(source)), sourceId: source };
  return { workDir: workDirFor(sourcePath) };
}

/** A source's chunk folder name: 16 hex of its id's SHA-256. */
export function sourceFolder(source: string): string {
  return cleanChunksFolder(source);
}

export function workDirFor(sourcePath: string, fallbackBeside?: string): string {
  const dir = isReal() ? tools.mediaCache(sourcePath) : null;
  if (dir !== null) return join(dir, CHUNKS_DIR);
  const base = fallbackBeside ?? sourcePath;
  const parsed = nodePath.parse(base);
  return nodePath.join(parsed.dir || ".", `.${parsed.base}.edit-clean-work`);
}

export function readState(sourcePath: string): CleanState | null {
  const file = statePath(sourcePath);
  if (file === null) return null;
  try {
    const parsed = JSON.parse(fs.readFileSync(file, "utf8")) as CleanState;
    if (parsed.version === 2 && Array.isArray(parsed.detections)) return parsed;
  } catch {
    // Missing or unreadable cache.
  }
  return null;
}

export function writeState(sourcePath: string, state: CleanState): void {
  const file = statePath(sourcePath);
  if (file === null) return;
  try {
    fs.mkdirSync(nodePath.dirname(file), { recursive: true });
    fs.writeFileSync(file, JSON.stringify(state, null, 2));
  } catch (error) {
    diag.warn("clean", `saving clean state for ${diag.scrub(sourcePath)}: ${diag.messageOf(error)}`);
  }
}

// ---------------------------------------------------------------------------
// Standalone file operations (shared by `edit clean` CLI and project cleaning)

// Only scheduled edits get a head start. Scan one local original at a time,
// never apply a mask, and share the actual scan with a foreground request.
const ahead = new Semaphore(1);
const scans = new Map<string, Promise<CleanDetectOutput>>();

export async function prepareOriginals(paths: string[], stop: () => boolean): Promise<void> {
  for (const path of new Set(paths)) {
    if (stop()) return;
    try {
      await ahead.with(async () => {
        if (stop() || !await Bun.file(path).exists() || !await playing.whenIdle(stop)) return;
        const key = statePath(path) ?? path;
        if (readState(path) || scans.has(key)) return;
        const scan = detectFile(path);
        scans.set(key, scan);
        try {
          await scan;
        } finally {
          scans.delete(key);
        }
      });
    } catch (error) {
      diag.warn("clean", `Preparing an original for the edit: ${diag.messageOf(error)}`);
    }
  }
}

export async function prepareVoicing(app: App, project: Project): Promise<void> {
  const footage = targetProjectMedia(project);
  app.media.warmForAgent(footage);
  await prepareOriginals(footage.map((m) => statePathOf(app, m)), () => app.scripts.get(project.id)?.state !== "voicing");
}

export async function detectFile(
  path: string,
  opts: { force?: boolean; jobKey?: string; onProgress?: (p: number) => void } = {},
): Promise<CleanDetectOutput> {
  if (!opts.force) {
    const pending = scans.get(statePath(path) ?? path);
    if (pending) return pending;
    const cached = readState(path);
    if (cached !== null) {
      return {
        width: cached.width,
        height: cached.height,
        fps: cached.fps,
        duration: cached.duration,
        detections: cached.detections,
      };
    }
  }
  const out = await native().cleanDetect(path, opts.jobKey ?? null, opts.onProgress ?? null);
  const existing = readState(path);
  writeState(path, {
    version: 2,
    width: out.width,
    height: out.height,
    fps: out.fps,
    duration: out.duration,
    detections: out.detections,
    ...(existing?.options ? { options: existing.options } : {}),
    ...(existing?.lastStats ? { lastStats: existing.lastStats } : {}),
  });
  return out;
}

export async function cleanFile(
  input: string,
  output: string,
  options: CleanRemoveOptions,
  extra: {
    detections?: CleanDetection[] | null;
    workDir?: string;
    /** What the source is, whichever copy is read (`chunkDirOf`): its chunks are named by it. */
    sourceId?: string;
    chunkSeconds?: number;
    encoder?: CleanEncoder | null;
    jobKey?: string;
    used?: [number, number][];
    onProgress?: (fraction: number, chunks: { done: number; total: number } | null) => void;
    /** The options saved for next time when the run's own differ (what the edit doesn't show left out of it). */
    saved?: CleanRemoveOptions;
    /** false for a preview: its one-stretch ask is never saved as the footage's settings. */
    remember?: boolean;
  } = {},
): Promise<CleanOutput> {
  let cached = extra.detections ?? readState(input)?.detections ?? null;
  const selectorsAsked = (options.only?.length ?? 0) + (options.keep?.length ?? 0) + (options.overrides?.length ?? 0) + (options.range_overrides?.filter((range) => range.selector != null).length ?? 0) > 0;
  if (cached === null && selectorsAsked) cached = (await detectFile(input, { jobKey: extra.jobKey ?? undefined })).detections;
  if (cached !== null) {
    const refused = selectorRefusal(options, cached);
    if (refused !== null) throw new Error(refused);
  }
  const workDir = extra.workDir ?? workDirFor(input, output);
  // Clean encoder workers share the machine-wide hardware-encoder budget with effects and exports
  // (#75): what is free now bounds the workers the engine starts (it claims one slot per worker).
  const workers = extra.encoder === "sw-x264" ? undefined : boundedCleanWorkers(options.threads ?? 0, gpu.encoderRoom());
  const bounded = workers === undefined ? options : { ...options, threads: workers };
  const out = await native().cleanVideo(
    {
      input,
      output,
      work_dir: workDir,
      detections: cached,
      options: bounded,
      chunk_seconds: extra.chunkSeconds ?? null,
      ...(extra.encoder ? { encoder: extra.encoder } : {}),
      ...(extra.used ? { used: extra.used } : {}),
      ...(extra.sourceId ? { source_id: extra.sourceId } : {}),
    },
    extra.jobKey ?? null,
    extra.onProgress
      ? (p) => (typeof p === "number" ? extra.onProgress!(p, null) : extra.onProgress!(p[0], { done: p[1], total: p[2] }))
      : null,
  );
  const before = readState(input);
  const remembered = extra.remember === false ? before?.options : (extra.saved ?? options);
  writeState(input, {
    version: 2,
    width: out.width,
    height: out.height,
    fps: out.fps,
    duration: out.duration,
    detections: out.detections,
    ...(remembered !== undefined ? { options: remembered } : {}),
    lastStats: out.stats,
  });
  return out;
}

// ---------------------------------------------------------------------------
// Before/after verification sheets (`edit clean verify`, `remove --preview`)

export interface CleanVerification {
  sheet: string;
  windows: { id: string; kind: string; from: number; to: number; text: string }[];
}

/** The times a before/after sheet looks at: where detections were, else four even samples, at most four. */
/** Up to four times to show before and after: inside `within` when only that stretch was cleaned (a `--preview`). */
export function verificationTimes(detections: readonly CleanDetection[], duration: number, within?: readonly [number, number]): number[] {
  // A range running past the end is read to the end.
  const to = Math.min(within?.[1] ?? duration, duration);
  const from = Math.max(0, Math.min(within?.[0] ?? 0, to));
  const times: number[] = [];
  const add = (time: number) => {
    const at = Math.max(0, Math.min(Math.max(time, from), to - 0.05));
    if (!times.some((one) => Math.abs(one - at) < 0.2)) times.push(at);
  };
  for (const detection of detections) {
    if (detection.spans.length === 0) add((from + to) / 2);
    for (const span of detection.spans) {
      const start = Math.max(span.start, from);
      const end = Math.min(span.end, to);
      if (end > start) add((start + end) / 2);
    }
  }
  if (times.length === 0) for (const share of [0.2, 0.4, 0.6, 0.8]) add(from + (to - from) * share);
  return times.slice(0, 4);
}

const SHEET_SIDE = 320;

function scaled(width: number, height: number): [number, number] {
  const even = (value: number) => Math.max(2, Math.floor(value / 2) * 2);
  return width >= height ? [SHEET_SIDE, even((SHEET_SIDE * height) / Math.max(1, width))] : [even((SHEET_SIDE * width) / Math.max(1, height)), SHEET_SIDE];
}

async function rawFrame(path: string, time: number, width: number, height: number): Promise<{ width: number; height: number; pixels: Buffer }> {
  const [w, h] = scaled(width, height);
  const raw = await tools.run([tools.ffmpeg(), "-v", "error", "-ss", time.toFixed(3), "-i", path, "-frames:v", "1", "-vf", `scale=${w}:${h},format=rgba`, "-f", "rawvideo", "-"]);
  if (raw.length !== w * h * 4) throw new Error(`couldn't read a frame at ${clock(time)}`);
  return { width: w, height: h, pixels: Buffer.from(raw) };
}

/**
 * Verifies `cleaned` against `input`: a PNG sheet at `sheet` with before/after pairs at the detections' times, and
 * the windows the detector still finds in the cleaned copy. Nothing about either video is changed.
 */
export async function verifyFiles(input: string, cleaned: string, sheet: string, detections: readonly CleanDetection[] = [], scan = true, info?: { width: number; height: number; duration: number }, within?: readonly [number, number]): Promise<CleanVerification> {
  if (!scan && info === undefined) throw new Error("verifyFiles without a detector scan needs the cleaned copy's size and duration");
  const after = scan ? await detectFile(cleaned, { force: true }) : { ...(info as { width: number; height: number; duration: number }), fps: 0, detections: [] };


  const times = verificationTimes(detections, after.duration, within);
  const images = [];
  const labels: string[] = [];
  for (const time of times) {
    images.push(await rawFrame(input, time, after.width, after.height));
    images.push(await rawFrame(cleaned, time, after.width, after.height));
    labels.push(`${clock(time)} before`, `${clock(time)} after`);
  }
  const composed = await native().composeSheet(images, { labels, columns: 2, budget: native().sheetBudget(images.length, true) }, "png");
  await fs.promises.mkdir(nodePath.dirname(sheet), { recursive: true });
  await fs.promises.writeFile(sheet, composed.data);
  const windows = after.detections.flatMap((one) => {
    const spans = one.spans.length > 0 ? one.spans.map((span) => [span.start, span.end] as const) : [[0, after.duration] as const];
    return spans.map(([from, to]) => ({ id: one.id, kind: one.kind, from, to, text: one.text }));
  });
  return { sheet, windows };
}

export interface ProjectCleanVerification extends CleanVerification {
  mediaId: string;
  cleanedMediaId: string;
  name: string;
}

/** `edit clean verify <project>`: each footage's newest cleaned copy against its original, as `verifyFiles`. */
export async function verifyProjectMedia(app: App, projectId: string, selector?: string): Promise<ProjectCleanVerification[]> {
  const live = app.store.get(projectId);
  if (live === null) throw new Error("no such project");
  const targets = targetProjectMedia(live.project, selector);
  const out: ProjectCleanVerification[] = [];
  for (const original of targets) {
    const copy = live.project.media.filter((one) => one.cleaned_from === original.id).at(-1);
    if (copy === undefined) throw new Error(`${original.name} has no cleaned copy yet`);
    const before = await localOriginalPath(app, original);
    const after = await localOriginalPath(app, copy);
    const sheet = join(app.store.cacheDir(), "clean-verify", projectId, `${original.id}.png`);
    const verified = await verifyFiles(before, after, sheet, readState(before)?.detections ?? []);
    out.push({ ...verified, mediaId: original.id, cleanedMediaId: copy.id, name: original.name });
  }
  return out;
}

/** The simple `--range a-b` span a preview cleans (seconds), distinct from `--range` method overrides. */
export function parsePreviewSpan(raw: string): [number, number] {
  const dash = raw.indexOf("-");
  if (dash < 0) throw new Error(`invalid preview range '${raw}' (expected <start>-<end>)`);
  const start = parseTimeSpec(raw.slice(0, dash));
  const end = parseTimeSpec(raw.slice(dash + 1));
  if (end <= start) throw new Error(`preview range end must be after start in '${raw}'`);
  return [start, end];
}

/**
 * `edit clean remove <project> --preview --range a-b`: a copy cleaned only in that stretch, plus its before/after
 * sheet. The project's media is never replaced or even changed.
 */
export async function previewProjectClean(app: App, projectId: string, args: CleanProjectArgs, span: [number, number]): Promise<{ mediaId: string; name: string; file: string; sheet: string }> {
  const live = app.store.get(projectId);
  if (live === null) throw new Error("no such project");
  const targets = targetProjectMedia(live.project, args.media);
  if (targets.length !== 1) throw new Error("--preview cleans one footage item: name it with --media");
  const original = targets[0]!;
  if (original.duration > 0 && span[0] >= original.duration) throw new Error(`the preview range starts at ${clock(span[0])}, past the footage's end (${clock(original.duration)})`);
  const input = await localOriginalPath(app, original);
  const options = mergeOptions(readState(input)?.options, args);
  const dir = join(app.store.cacheDir(), "clean-preview", projectId);
  await fs.promises.mkdir(dir, { recursive: true });
  // Only the newest preview of a footage is kept: nothing else reads them, and cache cleanup doesn't know this folder.
  for (const name of await fs.promises.readdir(dir)) if (name.startsWith(`${original.id}-`)) await fs.promises.rm(join(dir, name), { force: true });
  const stamp = Date.now().toString(36);
  const file = join(dir, `${original.id}-${stamp}.mp4`);
  const cleaned = await cleanFile(input, file, options, {
    used: [span],
    chunkSeconds: args.chunkSeconds,
    encoder: args.encoder ?? null,
    remember: false,
  });
  const sheet = join(dir, `${original.id}-${stamp}.png`);
  await verifyFiles(input, file, sheet, readState(input)?.detections ?? [], false, cleaned, span);
  return { mediaId: original.id, name: original.name, file, sheet };
}

// ---------------------------------------------------------------------------
// Project operations (in-app agent MCP + `edit clean <project>` + HTTP routes)

function isFootageVideo(project: Project, media: Media): boolean {
  if (media.kind !== "video" || (media.duration ?? 0) < 0.5) return false;
  if (media.cleans != null || media.effect != null) return false;
  if (/^(desktop|map|frame|board|paper)-/u.test(media.name)) return false;
  if (reusedMedia(project).has(media.id)) return false;
  return true;
}

/** Resolve the untouched original `Media` for `selector` (id, name, or already-cleaned copy). */
function resolveOriginalMedia(project: Project, selector: string): Media {
  const byId = mediaOf(project, selector);
  const found =
    byId ??
    project.media.find((m) => m.name === selector) ??
    project.media.find((m) => m.name.toLowerCase().includes(selector.toLowerCase()));
  if (found === undefined) throw new Error(`no media matching '${selector}' in project`);
  if (found.cleaned_from) {
    const orig = mediaOf(project, found.cleaned_from);
    if (orig !== undefined) return orig;
  }
  return found;
}

/** Resolve all candidate footage media on the project timeline (or one specific media). */
function targetProjectMedia(project: Project, selector?: string): Media[] {
  if (selector !== undefined && selector.trim() !== "") {
    return [resolveOriginalMedia(project, selector.trim())];
  }
  const usedIds = new Set(
    project.clips.filter((c) => c.type === "video").map((c) => c.media),
  );
  const originals = new Map<string, Media>();
  for (const id of usedIds) {
    const m = mediaOf(project, id);
    if (m === undefined) continue;
    const orig = m.cleaned_from ? (mediaOf(project, m.cleaned_from) ?? m) : m;
    if (isFootageVideo(project, orig)) originals.set(orig.id, orig);
  }
  return [...originals.values()];
}

/** Where `media`'s saved clean state is read here: its file, or its cloud original's copy here (`localOriginalPath` without fetching). */
export function statePathOf(app: App, media: Media): string {
  return media.cloud?.original && !fs.existsSync(media.path) ? cloudMedia.localPath(app.store.cacheDir(), media.cloud.original) : media.path;
}

export async function localOriginalPath(app: App, media: Media): Promise<string> {
  if (fs.existsSync(media.path)) return media.path;
  if (typeof media.cloud?.original === "string") {
    const local = cloudMedia.localPath(app.store.cacheDir(), media.cloud.original);
    if (!fs.existsSync(local)) await cloudMedia.fetchKey(media.cloud.original, local);
    return local;
  }
  return app.media.analysisInput(media.path);
}

export interface ProjectDetectSummary {
  mediaId: string;
  name: string;
  width: number;
  height: number;
  duration: number;
  detections: CleanDetection[];
  savedOptions?: CleanRemoveOptions;
  lastStats?: CleanOutput["stats"];
}

export async function detectProjectMedia(
  app: App,
  projectId: string,
  opts: { media?: string; force?: boolean } = {},
): Promise<ProjectDetectSummary[]> {
  const live = app.store.get(projectId);
  if (live === null) throw new Error("no such project");
  const targets = targetProjectMedia(live.project, opts.media);
  const out: ProjectDetectSummary[] = [];
  // A job row of its own (`clean:<project>:detect`, #98): detection scans every frame and can run for hours, so
  // `edit jobs`, `edit wait` and the agent's wait follow it as they follow a removal.
  const key = jobs.begin(app.store.home, "clean", projectId, { files: targets.length, detect: true }, "detect", `detecting in ${targets.length} file${targets.length === 1 ? "" : "s"}`);
  try {
    for (const [at, media] of targets.entries()) {
      jobs.step(app.store.home, key, `detecting file ${at + 1} of ${targets.length}: ${media.name}`, { file_index: at + 1, file_count: targets.length, fraction: 0, percent: Math.floor((at / Math.max(1, targets.length)) * 100) });
      const srcPath = await localOriginalPath(app, media);
      const det = await detectFile(srcPath, {
        force: opts.force,
        jobKey: key,
        onProgress: (fraction) => {
          jobs.patch(app.store.home, key, { fraction, percent: Math.floor(((at + fraction) / Math.max(1, targets.length)) * 100) });
          jobs.progressed(app.store.home, key);
        },
      });
      const state = readState(srcPath);
      out.push({
        mediaId: media.id,
        name: media.name,
        width: det.width,
        height: det.height,
        duration: det.duration,
        detections: det.detections,
        ...(state?.options ? { savedOptions: state.options } : {}),
        ...(state?.lastStats ? { lastStats: state.lastStats } : {}),
      });
    }
    jobs.settle(app.store.home, key, "done", { step: `detected in ${targets.length} file${targets.length === 1 ? "" : "s"}`, args: { percent: 100, files: targets.length } });
    return out;
  } catch (error) {
    jobs.settle(app.store.home, key, "failed", { error: diag.messageOf(error) });
    throw error;
  }
}

export interface CleanProjectArgs {
  media?: string;
  only?: string[];
  keep?: string[];
  method?: CleanMethod;
  overrides?: [string, CleanMethod][];
  ranges?: CleanRangeOverride[];
  add?: CleanCustomRegion[];
  smooth?: CleanSmoothOptions;
  subsExpand?: number;
  model?: string | null;
  threads?: number;
  device?: CleanDevice;
  encoder?: CleanEncoder;
  /** If true, replace any previously saved overrides/ranges/add regions instead of merging. */
  reset?: boolean;
  chunkSeconds?: number;
}

export interface CleanProjectItemResult {
  originalMediaId: string;
  cleanedMediaId: string;
  name: string;
  clipsUpdated: number;
  detections: CleanDetection[];
  stats: CleanOutput["stats"];
  chunksTotal: number;
  chunksReused: number;
  chunksCleaned: number;
  chunksCopied: number;
  /** Chunks with something to remove that no clip plays, left as they are (#61). */
  chunksUnused: number;
  backend?: string;
  encoder?: string;
  /** What the clean left out as the edit doesn't show it, stills grabbed again, and what made from the footage before it is stale (#63, #66). */
  notes?: string[];
}

function mergeOptions(prev: CleanRemoveOptions | undefined, next: CleanProjectArgs): CleanRemoveOptions {
  if (next.reset === true || prev === undefined) {
    return {
      only: next.only ?? [],
      keep: next.keep ?? [],
      method: next.method ?? "auto",
      overrides: next.overrides ?? [],
      range_overrides: next.ranges ?? [],
      custom_regions: next.add ?? [],
      ...(next.smooth ? { smooth: next.smooth } : {}),
      ...(next.subsExpand !== undefined ? { subs_expand: next.subsExpand } : {}),
      ...(next.model !== undefined ? { model: next.model } : {}),
      ...(next.threads !== undefined ? { threads: next.threads } : {}),
      ...(next.device !== undefined ? { device: next.device } : {}),
    };
  }
  return {
    only: next.only ?? prev.only ?? [],
    keep: next.keep ?? prev.keep ?? [],
    method: next.method ?? prev.method ?? "auto",
    overrides: [...(prev.overrides ?? []), ...(next.overrides ?? [])],
    range_overrides: [...(prev.range_overrides ?? []), ...(next.ranges ?? [])],
    custom_regions: [...(prev.custom_regions ?? []), ...(next.add ?? [])],
    smooth: { ...(prev.smooth ?? {}), ...(next.smooth ?? {}) },
    ...(next.subsExpand !== undefined ? { subs_expand: next.subsExpand } : prev.subs_expand !== undefined ? { subs_expand: prev.subs_expand } : {}),
    model: next.model !== undefined ? next.model : prev.model ?? null,
    threads: next.threads !== undefined ? next.threads : prev.threads ?? 0,
    ...(next.device !== undefined ? { device: next.device } : prev.device !== undefined ? { device: prev.device } : {}),
  };
}

/** Saves `asked` as the footage's options in its clean state (when it has one: detected), unless they're saved already. */
function saveAsked(srcPath: string, asked: CleanRemoveOptions): void {
  const state = readState(srcPath);
  if (state === null || stableStringify(state.options ?? null) === stableStringify(asked)) return;
  writeState(srcPath, { ...state, options: asked });
}

/** The agent's clean runs started here, by job key: what each was asked (as JSON) and what it comes to. */
const agentRuns = new Map<string, { request: string; run: Promise<CleanProjectItemResult[]> }>();

/**
 * The agent's clean of a project (clean_footage, #90), started in the background under a ticket, so it isn't tied to
 * the tool call (one that outlived the call's 15 minutes was cut off, and the next call cancelled the one before it,
 * four times running on czs45), `wait {for: ["clean"]}` follows it, and a restart carries it on (`resumeHere`). The
 * same ask while it runs joins it; another replaces it (its row says so, its chunks kept for this one to reuse), once
 * its engine has stopped. A clean the farm runs for the project isn't replaced from here: it's said instead.
 */
export async function startClean(app: App, projectId: string, args: CleanProjectArgs): Promise<{ key: string; run: Promise<CleanProjectItemResult[]>; joined: boolean; replaced: boolean }> {
  const key = jobs.keyOf("clean", projectId);
  const request = stableStringify(args);
  const going = agentRuns.get(key);
  if (going !== undefined && going.request === request) return { key, run: going.run, joined: true, replaced: false };
  let replaced = false;
  const home = app.store.home;
  if (jobs.owned(home, key) || (runsByKey.get(key)?.size ?? 0) > 0) {
    if ((runsByKey.get(key)?.size ?? 0) === 0) throw new Error("a clean of this project is running on another machine: wait {for: [\"clean\"]} for it, or stop it in Edit first");
    const row = jobs.get(home, key);
    if (typeof row?.args.run === "string") causes.set(row.args.run, "replaced by a newer clean_footage call (its finished chunks kept)");
    for (const abort of runsByKey.get(key) ?? []) abort();
    // Ends as each of those runs ends: its engine stops at the next frame and its workers exit.
    await Promise.allSettled([...(endsByKey.get(key) ?? [])]);
    replaced = true;
  }
  const run = cleanProjectMedia(app, projectId, args, undefined, crypto.randomUUID());
  const entry = { request, run };
  agentRuns.set(key, entry);
  void run.then(
    () => agentRuns.get(key) === entry && agentRuns.delete(key),
    () => agentRuns.get(key) === entry && agentRuns.delete(key),
  );
  return { key, run, joined: false, replaced };
}

/** What `wait` says of a project's clean as it ends (edit_tools.ts `waitTool`): its results, or why it failed. */
export function cleanOutcome(home: string, projectId: string): string | null {
  const job = jobs.get(home, jobs.keyOf("clean", projectId));
  if (job === undefined || jobs.live(job)) return null;
  if (job.state === "failed") return `the clean failed: ${job.error ?? "no reason given"}`;
  const items = Array.isArray(job.args.items) ? (job.args.items as CleanProjectItemResult[]) : [];
  return `the clean: ${JSON.stringify(items.map(({ originalMediaId, cleanedMediaId, name, clipsUpdated, chunksReused, chunksCleaned, notes }) => ({ originalMediaId, cleanedMediaId, name, clipsUpdated, chunksReused, chunksCleaned, ...(notes ? { notes } : {}) })))}`;
}

/** Seconds either side of a played range the engine cleans too (clean.rs `USED_MARGIN_SECONDS`). */
const USED_MARGIN = 2;
/** Times a footage is cleaned again in one job because clips were cut in past what it cleaned while it ran. */
const MOST_PASSES = 3;

/** `media` and its cleaned copies. */
function idsOf(project: Project, media: string): Set<string> {
  return new Set([media, ...project.media.filter((one) => one.cleaned_from === media).map((one) => one.id)]);
}

/**
 * The source seconds of `media` (or a cleaned copy of it) the timeline's picture shows, merged and in the order they
 * first play (#61): each clip's stretch but what a clip above wholly covers (clean_view.ts), then `extra` (what was
 * made from it: `derivedOf`). Empty when no clip plays it: then the whole file is cleaned, as for footage not yet cut in.
 */
export function usedRanges(project: Project, media: string, extra: readonly [number, number][] = []): [number, number][] {
  // Each piece on screen with where it plays; what was made from it after every clip.
  const played: [number, number, number][] = [
    ...viewsOf(project, idsOf(project, media)).pieces.map((piece): [number, number, number] => [piece.from, piece.to, piece.at]),
    ...extra.map(([from, to]): [number, number, number] => [from, to, Number.POSITIVE_INFINITY]),
  ];
  // Overlapping stretches become one, kept at the earliest place either plays.
  const merged: [number, number, number][] = [];
  for (const one of played.sort((x, y) => x[0] - y[0])) {
    const last = merged.at(-1);
    if (last !== undefined && one[0] <= last[1]) {
      last[1] = Math.max(last[1], one[1]);
      last[2] = Math.min(last[2], one[2]);
    } else merged.push(one);
  }
  return merged.sort((x, y) => x[2] - y[2]).map(([from, to]) => [from, to]);
}

/** Whether a cleaned copy (`Media::cleaned_from`) is clean through source seconds [from, to]: all of it unless `cleaned_ranges` says where (#61). */
export function cleanThrough(media: Pick<Media, "cleaned_from" | "cleaned_ranges">, from: number, to: number): boolean {
  if (!media.cleaned_from) return false;
  return media.cleaned_ranges == null || media.cleaned_ranges.some(([a, b]) => a <= from + 0.05 && to <= b + 0.05);
}

/** How long a project's saves settle before footage cut in past a clean is cleaned (a trim is several saves). */
const FOLLOW_SETTLE_MS = 60_000;

/**
 * The clips of `original` a clean once moved onto a cleaned copy of it (`Media::moved_clips`), on the original again:
 * put back there on purpose (#91: czs45's 1:41-1:57, back on the original as its cleaned copy had stale patches, was
 * moved onto a copy again by the next clean that landed, the patches back under the agent's tight blurs).
 */
export function putBack(project: Project, original: string): Set<string> {
  const moved = new Set(project.media.flatMap((one) => (one.cleaned_from === original ? (one.moved_clips ?? []) : [])));
  return new Set(project.clips.filter((clip) => clip.type === "video" && clip.media === original && moved.has(clip.id)).map((clip) => clip.id));
}

/** The originals whose cleaned copy a clip of `project` plays outside where it's clean (`cleanThrough`). */
export function playedUncleaned(project: Project): string[] {
  const partly = project.media.filter((one) => one.cleaned_from);
  if (partly.length === 0) return [];
  const rate = fps(project);
  const covers = coversOf(project);
  const out = new Set<string>();
  // Only what shows counts: a stretch covered by a clip above is no matter until it's uncovered.
  for (const media of partly) {
    if (project.clips.some((clip) => clip.type === "video" && clip.media === media.id && piecesOf(project, clip, covers, rate).some((piece) => !cleanThrough(media, piece.from, piece.to)))) out.add(media.cleaned_from!);
    // A clip cut in from the original itself since (its clips were all moved onto the cleaned copy); one a clean moved
    // onto a copy before and put back on the original since stays there on purpose (#91).
    const back = putBack(project, media.cleaned_from!);
    if (project.clips.some((clip) => clip.type === "video" && clip.media === media.cleaned_from && !back.has(clip.id) && piecesOf(project, clip, covers, rate).length > 0)) out.add(media.cleaned_from!);
  }
  return [...out];
}

/**
 * Footage cut in past what its clean covered, cleaned by itself (#61's follow-up): once a project's saves settle, each
 * original whose cleaned copy a clip plays outside where it's clean is cleaned again in the background (its saved
 * options, every chunk made reused), on the computer editing it only (cloud_projects.ts `holdsHere`), never beside a
 * clean already running there (that one goes again for clips cut in meanwhile itself).
 */
export function follow(app: App, settleMs = FOLLOW_SETTLE_MS): void {
  const waiting = new Map<string, ReturnType<typeof setTimeout>>();
  const deferred = new Set<string>();
  const working = (id: string): boolean => {
    const agents = app.agents as { runningProjects?: () => string[] } | undefined;
    try {
      return agents?.runningProjects?.().includes(id) === true;
    } catch {
      return false;
    }
  };
  const start = (id: string) => {
    waiting.delete(id);
    // A re-clean is heavy and long: while the agent is still editing it waits, checked again after the same settle.
    // This wait ends when the turn does (then the clean starts), or when another save moves the footage again (#148).
    if (working(id)) {
      if (!deferred.has(id)) {
        deferred.add(id);
        diag.info("clean", `${id}: footage is played past where it was cleaned; cleaning it again once the agent's turn ends`);
      }
      const again = setTimeout(() => start(id), settleMs);
      again.unref?.();
      waiting.set(id, again);
      return;
    }
    deferred.delete(id);
    void cleanPlayed(app, id).catch((error: unknown) => diag.warn("clean", `${id}: cleaning footage cut in since its clean: ${diag.messageOf(error)}`));
  };
  app.store.subscribe((event) => {
    if (event.type !== "project" || typeof event.id !== "string" || event.origin === "clean" || event.origin === "cloud") return;
    const project = event.project as Project | undefined;
    if (project === undefined || playedUncleaned(project).length === 0) return;
    const id = event.id;
    clearTimeout(waiting.get(id));
    const timer = setTimeout(() => start(id), settleMs);
    timer.unref?.();
    waiting.set(id, timer);
  });
}

/** Each original played past where its cleaned copy is clean, cleaned again here (`follow`, and after a farm clean: clean_farm.ts). */
export async function cleanPlayed(app: App, id: string): Promise<void> {
  const live = app.store.get(id);
  if (live === null || jobs.owned(app.store.home, jobs.keyOf("clean", id))) return;
  if (!(cloudProjects.cloudOf(app)?.holdsHere(id) ?? true)) return;
  for (const media of playedUncleaned(live.project)) {
    diag.info("clean", `${id}: ${media}'s footage is played past where it was cleaned: cleaning it again`);
    events.publish("clean", `${media} is played past where it was cleaned: cleaning it again by itself`, { project: id });
    await cleanProjectMedia(app, id, { media }, undefined, crypto.randomUUID());
  }
}

/**
 * What a clean of one footage writes that's counted before it starts (#72): its cleaned copy (the source's size: every
 * chunk not cleaned is copied into it as it is), the proxy made as it's imported, and the chunks still to clean: the
 * played share of the source (`used`, with the engine's margin either side; all of it when the whole is cleaned) less
 * what this build's chunks already hold. The chunks of the stretches copied as they are aren't counted: re-encoded,
 * their size isn't known before they're made, and the cleaner's pass asked for the rest makes room as they come.
 */
export function cleanNeed(sizeBytes: number, durationS: number, used: readonly (readonly [number, number])[], heldBytes: number, proxyBytes: number): number {
  let share = 1;
  if (used.length > 0 && durationS > 0) {
    const spans = used.map(([from, to]): [number, number] => [Math.max(0, from - USED_MARGIN), Math.min(durationS, to + USED_MARGIN)]).sort((a, b) => a[0] - b[0]);
    let played = 0;
    let reach = 0;
    for (const [from, to] of spans) {
      const start = Math.max(from, reach);
      if (to > start) played += to - start;
      reach = Math.max(reach, to);
    }
    share = Math.min(1, played / durationS);
  }
  return sizeBytes + Math.max(0, proxyBytes) + Math.max(0, sizeBytes * share - heldBytes);
}

/** Null when `need` bytes fit on the disk holding `dir` above the floor writes keep, else the line refusing the clean. */
export function cleanRefusal(dir: string, need: number): string | null {
  if (storage.spare(dir, need, storage.WORK_FLOOR_BYTES) >= 0) return null;
  return storage.roomLine("This clean", need + storage.WORK_FLOOR_BYTES, storage.freeBytes(dir) - storage.claimedBytes(), "clean again");
}

/**
 * The bytes of this build's finished chunks in `workDir`: the files named with the newest chunk version there
 * (`chunk-v<N>-…`; the engine removes the others as it starts), off the server's thread.
 */
async function heldChunks(workDir: string): Promise<number> {
  let names: string[];
  try {
    names = await fs.promises.readdir(workDir);
  } catch {
    return 0;
  }
  const versionOf = (name: string) => Number(/^chunk-v(\d+)-.*\.mp4$/u.exec(name)?.[1] ?? Number.NaN);
  const newest = Math.max(-1, ...names.map(versionOf).filter(Number.isFinite));
  let held = 0;
  for (const name of names) {
    if (versionOf(name) !== newest || name.endsWith(".tmp.mp4")) continue;
    held += await fs.promises.stat(join(workDir, name)).then((stat) => stat.size, () => 0);
  }
  return held;
}

/**
 * The room every footage of one clean writes (`cleanNeed` summed), asked before any of its work starts (#169): the
 * copies, their proxies and chunks still to make, with the original's download counted when it isn't here yet. A
 * per-file check alone found the disk short only when that file came up, dozens of files in.
 */
async function roomForCleanJob(app: App, projectId: string, project: Project, targets: readonly Media[], skip: readonly string[]): Promise<void> {
  let need = 0;
  const skipped = new Set(skip);
  const held: string[] = [];
  for (const original of targets) {
    if (!skipped.has(original.id)) {
      const srcPath = statePathOf(app, original);
      held.push(srcPath, chunkDirOf(app, original, srcPath).workDir);
    }
  }
  const unpin = pin(held);
  try {
    for (const original of targets) {
      if (skipped.has(original.id)) continue;
      const srcPath = statePathOf(app, original);
      const stat = await fs.promises.stat(srcPath).then((one) => one, () => null);
      const size = stat?.size ?? original.cloud?.size ?? null;
      if (size === null) continue;
      const ids = idsOf(project, original.id);
      const derived = await derivedOf(app, projectId, project, ids);
      const seen = viewsOf(project, ids);
      const used = seen.clips > 0 || derived.made.length > 0 ? usedRanges(project, original.id, derived.made.map((one): [number, number] => [one.start, one.end])) : [];
      const { workDir } = chunkDirOf(app, original, srcPath);
      need += cleanNeed(size, original.duration ?? 0, used, await heldChunks(workDir), proxiesBytes([{ ...original, kind: "video" } as unknown as Parameters<typeof proxiesBytes>[0][number]]));
      // Fetching a cloud original is itself one of the job's writes; a local source is already on the disk.
      if (stat === null) need += size;
    }
    if (need <= 0) return;
    const dir = app.store.cacheDir();
    await storage.roomFirst(dir, need);
    const refused = cleanRefusal(dir, need);
    if (refused !== null) throw new Error(refused);
  } finally {
    unpin();
  }
}

/**
 * The room a clean of `srcPath` writes (`cleanNeed`), asked before it starts (storage.ts `roomFirst`: waited for only
 * when short); short even then, under the floor writes keep, it's refused in one line with the numbers.
 */
async function roomForClean(app: App, original: Media, srcPath: string, workDir: string, used: readonly (readonly [number, number])[]): Promise<void> {
  const size = await fs.promises.stat(srcPath).then((stat) => stat.size, () => null);
  if (size === null) return;
  const need = cleanNeed(size, original.duration ?? 0, used, await heldChunks(workDir), proxiesBytes([{ ...original, kind: "video" } as unknown as Parameters<typeof proxiesBytes>[0][number]]));
  const dir = app.store.cacheDir();
  await storage.roomFirst(dir, need);
  const refused = cleanRefusal(dir, need);
  if (refused !== null) throw new Error(refused);
}

/**
 * Holds a clean's chunk folder while it runs (#72): pinned against every cache pass (the one its own room may ask
 * for, too), and marked used now, so a run that only reuses chunks made a week ago counts as a clean writing there
 * (cache_cleanup.ts keeps a folder a week after that). What it returns lets it go.
 */
export async function holdChunks(paths: string[], workDir: string): Promise<() => void> {
  const unpin = pin([...paths, workDir]);
  await fs.promises.mkdir(workDir, { recursive: true });
  const now = new Date();
  await fs.promises.utimes(workDir, now, now).catch(() => {});
  return unpin;
}

/** What a clean cut off by a restart carries on with (`resumeHere`): each footage's options as it first worked them out, and the footage it finished. */
export interface Carried {
  plan: Record<string, CleanRemoveOptions>;
  items: CleanProjectItemResult[];
  /** The footage done with, every pass of it (one cut in past its clean meanwhile goes again: `passes`). */
  done: string[];
  /** How many more passes each footage has had (`MOST_PASSES`), and those still to go. */
  passes: Record<string, number>;
  again: string[];
}

/** A clean ask waiting behind the project's clean under way (`queued` in its job row): the next one's ticket and request. */
export interface QueuedClean {
  ticket: string;
  request: CleanProjectArgs;
  at: number;
  on?: string;
  anywhere?: boolean;
}

function queuedCleans(job: jobs.Job | undefined): QueuedClean[] {
  return Array.isArray(job?.args.queue) ? (job!.args.queue as QueuedClean[]) : [];
}

/** Adds `args` behind the project's clean under way (`true`), in first-asked-first-cleaned order (#168). */
function queueClean(app: App, projectId: string, args: CleanProjectArgs, ticket: string, where: { on?: string; anywhere?: boolean } = {}): boolean {
  const key = jobs.keyOf("clean", projectId);
  const job = jobs.get(app.store.home, key);
  if (job === undefined || !jobs.live(job) || !jobs.owned(app.store.home, key)) return false;
  const queue = [...queuedCleans(job), { ticket, request: args, at: Date.now(), ...(where.on !== undefined ? { on: where.on } : {}), ...(where.anywhere === true ? { anywhere: true } : {}) }];
  // `edit jobs` reads the row's step: what it's doing, and how many cleans wait behind it.
  const doing = (job.step ?? `cleaning`).replace(/ · \d+ queued cleans?$/u, "");
  const count = queue.length;
  if (job.state === "running") jobs.step(app.store.home, key, `${doing} · ${count} queued clean${count === 1 ? "" : "s"}`, { queue });
  else jobs.patch(app.store.home, key, { queue });
  return true;
}

/** How the cleans that ended under `job`'s row went, oldest first (a row from an Edit before Dec 10 has its one `previous`). */
function endedOf(job: jobs.Job | undefined): Record<string, unknown>[] {
  if (Array.isArray(job?.args.ended)) return job!.args.ended as Record<string, unknown>[];
  const previous = job?.args.previous;
  return previous !== null && typeof previous === "object" && typeof (previous as Record<string, unknown>).ticket === "string" ? [previous as Record<string, unknown>] : [];
}

/**
 * Starts the next clean waiting behind the project's one just ended, in order. The queue rides in the job row's args,
 * so a restart keeps it; the run taking it carries the rest into its own row as it begins.
 */
export function drainCleanQueue(app: App, projectId: string): void {
  const key = jobs.keyOf("clean", projectId);
  const job = jobs.get(app.store.home, key);
  if (job !== undefined && jobs.live(job)) return;
  const [next, ...rest] = job === undefined ? [] : queuedCleans(job);
  if (next === undefined) return;
  // How each run that ended here went, newest last, so every `--wait` still reading finds its own (`followClean`):
  // the one just ended, and any queued one crossed off before taking the row. How it ended rides along, so a failed
  // one says why, never "done" with nothing cleaned.
  const own = typeof job?.args.ticket === "string" ? [{
    ticket: job.args.ticket,
    ...(Array.isArray(job.args.items) ? { items: job.args.items } : {}),
    ...(job.state === "failed" ? { state: "failed", error: job.error ?? "the clean failed" } : {}),
  }] : [];
  const ended = (records: readonly Record<string, unknown>[]) => records.filter((one, index, all) => all.findIndex((other) => other.ticket === one.ticket) === index).slice(-8);
  // An older Edit's crossed-off one (`skipped`) is newer than the row's own run.
  const previous = ended(job?.args.ended === undefined && job?.args.skipped === true ? [...own, ...endedOf(job)] : [...endedOf(job), ...own]);
  // One that ends without taking the row (nothing left to clean, or refused before it began) is crossed off with why,
  // and the one behind it starts: never a queue left standing behind a row no run will end again.
  const skip = (why: string | null) => {
    const row = jobs.get(app.store.home, key);
    if (row === undefined || jobs.live(row) || row.args.run === next.ticket) return;
    const crossed = why === null ? { ticket: next.ticket, items: [] } : { ticket: next.ticket, items: [], state: "failed", error: why };
    // The row's own run stays in `ended` once: a ticket is kept where it first appears.
    // `previous` too: an `edit clean --wait` started before Dec 10 reads only that.
    jobs.patch(app.store.home, key, { queue: rest, ended: ended([...previous, crossed]), previous: crossed });
    drainCleanQueue(app, projectId);
  };
  void (async () => {
    const live = app.store.get(projectId);
    if (live === null) throw new Error("no such project");
    const farm = await import("./clean_farm.ts");
    if (farm.farmed(app, next)) {
      const targets = targetProjectMedia(live.project, next.request.media);
      const options = targets.map((media) => ({ media: media.id, options: mergeOptions(readState(statePathOf(app, media))?.options, next.request) }));
      try {
        await farm.sendClean(app, projectId, next.ticket, options, next.request.chunkSeconds, { on: next.on, anywhere: next.anywhere });
      } finally {
        // Its row (begun by the send, even one that then failed) carries the rest of the queue on.
        if (jobs.get(app.store.home, key)?.args.ticket === next.ticket) jobs.patch(app.store.home, key, { queue: rest, ended: previous, ...(previous.length > 0 ? { previous: previous.at(-1) } : {}) });
      }
      return;
    }
    await cleanProjectMedia(app, projectId, next.request, undefined, next.ticket, undefined, rest, previous);
    skip(null);
  })().catch((error: unknown) => {
    diag.warn("clean", `${projectId}: starting its next queued clean: ${diag.messageOf(error)}`);
    skip(diag.messageOf(error));
  });
}

/**
 * A clean here cut off by a restart (an update, a crash), carried on by the one job resumer (serve.ts, through
 * clean_farm.ts `resume`): one decision, made here (#72). One started with a ticket (`/clean/start`: `edit clean`, and
 * footage cut in since its clean) goes on in the background as it was asked, under the same job and ticket, so
 * `edit clean --wait` follows it on: each footage with the options it first worked out (`plan`: `--reset` or merged
 * with what was saved, never merged twice), the footage it finished kept, and every chunk the engine finished reused
 * (they stay in the source's chunk folder, `chunkDirOf`); the agent's (`startClean`) has one too. One without a ticket
 * (a `/clean/remove` request, whose call ended with the restart) is crossed off, its chunks reused when asked again.
 */
export function resumeHere(app: App, job: jobs.Job): void {
  const live = app.store.get(job.project);
  if (live === null) throw new jobs.Gone("the project is gone");
  const { ticket, request, plan, items, done, passes, again, queue } = job.args;
  if (typeof ticket !== "string" || request === null || typeof request !== "object") {
    throw new jobs.Gone("its caller (`/clean/remove`'s request, or an Edit before Dec 5) ended with the restart; asked again, it reuses every chunk it made");
  }
  const asked = request as CleanProjectArgs;
  // What it cleans, decided here: footage since removed, or no clip playing any, leaves nothing to carry on.
  let targets: Media[];
  try {
    targets = targetProjectMedia(live.project, asked.media);
  } catch (error) {
    throw new jobs.Gone(`its footage is gone (${diag.messageOf(error)})`);
  }
  if (targets.length === 0) throw new jobs.Gone("no clip plays footage it would clean any more");
  const strings = (value: unknown) => (Array.isArray(value) ? value.filter((one): one is string => typeof one === "string") : []);
  const carried: Carried = {
    plan: plan !== null && typeof plan === "object" ? (plan as Carried["plan"]) : {},
    items: Array.isArray(items) ? (items as CleanProjectItemResult[]) : [],
    done: strings(done),
    passes: passes !== null && typeof passes === "object" ? (passes as Carried["passes"]) : {},
    again: strings(again),
  };
  const key = job.key;
  const queued = Array.isArray(queue) ? (queue as QueuedClean[]) : [];
  // Carried on with how the cleans before it went, so each `--wait` still reading finds its own across the restart.
  void cleanProjectMedia(app, job.project, asked, undefined, ticket, carried, queued, endedOf(job)).catch((error: unknown) => {
    diag.warn("clean", `${job.project}: carrying on its clean: ${diag.messageOf(error)}`);
    // Ended before its run took the row over: never left running under its ticket, `--wait` polling it for good.
    const row = jobs.get(app.store.home, key);
    // Only then does the queue behind it start here: a run that took the row drains it itself as it ends.
    if (row !== undefined && jobs.live(row) && row.args.ticket === ticket) {
      jobs.settle(app.store.home, key, "failed", { error: diag.messageOf(error) });
      drainCleanQueue(app, job.project);
    }
  });
}

export async function cleanProjectMedia(
  app: App,
  projectId: string,
  args: CleanProjectArgs,
  signal?: AbortSignal,
  ticket?: string,
  carried?: Carried,
  queued: readonly QueuedClean[] = [],
  endedBefore: readonly Record<string, unknown>[] = [],
): Promise<CleanProjectItemResult[]> {
  const live = app.store.get(projectId);
  if (live === null) throw new Error("no such project");
  const targets = targetProjectMedia(live.project, args.media);
  if (targets.length === 0) return [];

  // What a restart needs to carry it on (`resumeHere`), kept with a ticket: the request, each footage's options as
  // first worked out, and the footage finished.
  const plan: Carried["plan"] = { ...carried?.plan };
  // The pass's settings are fixed before its first frame of work, saved ones winning over its sparse follow-up asks.
  // A restart whose saved settings are gone stops rather than quietly cleaning everything by default (#170).
  for (const original of targets) {
    if (plan[original.id] !== undefined) continue;
    const followup = carried !== undefined && carried.again.includes(original.id);
    const initial = followup ? { chunkSeconds: args.chunkSeconds, encoder: args.encoder } : args;
    const saved = readState(statePathOf(app, original))?.options;
    if (carried !== undefined && saved === undefined && args.reset !== true) {
      throw new Error(`can't carry on the clean: ${original.name} has no saved settings from before the restart. Ask for the clean again with the settings to use.`);
    }
    plan[original.id] = mergeOptions(saved, initial);
  }
  // Selectors are checked for the whole job before any of it runs (#168): their shape always, and against each
  // footage's saved detections where there are some (what the run will use), so a stale id refuses file 2 here
  // rather than after file 1 is cleaned.
  for (const original of targets) {
    const options = plan[original.id]!;
    const shape = selectorShapeRefusal(options);
    if (shape !== null) throw new Error(shape);
    const detections = readState(statePathOf(app, original))?.detections;
    const refused = detections === undefined ? null : selectorRefusal(options, detections);
    if (refused !== null) throw new Error(`${original.name}: ${refused}`);
  }
  const done: string[] = [...(carried?.done ?? [])];
  const passes = new Map<string, number>(Object.entries(carried?.passes ?? {}));
  const again: string[] = [...(carried?.again ?? [])];
  // This run's own id in its row: only the run whose row it is writes to it (a run replaced by a newer one under the
  // same key ended by settling the newer one's row "failed: cancelled", #90).
  const runId = ticket ?? crypto.randomUUID();
  const jobKey = jobs.begin(
    app.store.home,
    "clean",
    projectId,
    { files: targets.length, ticket, run: runId, ...(ticket ? { request: args, plan, items: carried?.items ?? [], done, passes: Object.fromEntries(passes), again, queue: [...queued], ...(endedBefore.length > 0 ? { ended: [...endedBefore], previous: endedBefore.at(-1) } : {}) } : {}) }, // `previous`: the newest only, all an `edit clean --wait` from before Dec 10 reads
    "",
    `cleaning ${targets.length} file${targets.length === 1 ? "" : "s"}`,
  );
  const mine = () => jobs.get(app.store.home, jobKey)?.args.run === runId;
  const note = (fields: Record<string, unknown>) => {
    if (!mine()) return;
    jobs.patch(app.store.home, jobKey, fields);
    // The scheduler's copy of the machine's clean: a memory-blocked agent turn can say what it waits on and its ETA.
    const row = jobs.get(app.store.home, jobKey);
    if (row !== undefined) {
      const measured = jobs.chunkProgress(row);
      scheduler.updateHeavy(`clean:${projectId}`, {
        ...(typeof row.args.percent === "number" ? { progress: row.args.percent / 100 } : {}),
        ...(measured?.eta_s !== undefined ? { eta_s: measured.eta_s } : {}),
      });
    }
  };
  // Followed by the agent's `wait` (progress.ts), its share done as the engine says it.
  progress.begin("clean", projectId, runId, 1);
  let ending: () => void = () => {};
  const ended = new Promise<void>((resolve) => {
    ending = resolve;
  });
  const ends = endsByKey.get(jobKey) ?? new Set<Promise<unknown>>();
  endsByKey.set(jobKey, ends);
  ends.add(ended);
  // Kept, and told the engine again each second until this run ends (see the top).
  let cancelled = false;
  let nudging: ReturnType<typeof setInterval> | undefined;
  const onAbort = () => {
    cancelled = true;
    scheduler.cancelCleanTurn(runId);
    native().cleanCancel(jobKey);
    nudging ??= setInterval(() => native().cleanCancel(jobKey), 1000);
  };
  const runs = runsByKey.get(jobKey) ?? new Set<() => void>();
  runsByKey.set(jobKey, runs);
  runs.add(onAbort);
  const stopCancel = jobs.cancels((key) => {
    if (key !== jobKey) return null;
    // The project's clean queue is the person's too: stopping the clean stops what waited behind it.
    if (mine()) jobs.patch(app.store.home, jobKey, { queue: [] });
    for (const abort of runsByKey.get(key) ?? []) abort();
    return {};
  });
  if (signal !== undefined) {
    if (signal.aborted) onAbort();
    else signal.addEventListener("abort", onAbort, { once: true });
  }
  const job = trace.job("clean", "clean footage", {
    subject: projectId,
    title: live.project.name,
    attrs: { files: targets.length },
  });

  const isAborted = () => cancelled || signal?.aborted === true;

  const results: CleanProjectItemResult[] = [...(carried?.items ?? [])];
  // Percentages only ever rise: detection's scan is counted before cleaning, but the engine's own fraction starts again
  // at 0 for the cleaning pass, and a follow-up pass can make the queue longer. Neither may read as the clean going back.
  let mostPercent = 0;
  const percentAt = (value: number) => {
    mostPercent = Math.max(mostPercent, Math.floor(value));
    return mostPercent;
  };
  let machineTurn: scheduler.CleanLease | null = null;
  try {
    // The whole job's room is asked for before detection or cleaning starts (#169); targets finished before a restart
    // aren't counted again. Inside this try, so a refusal ends the run as any failure does: its row settled, its
    // cancel and end hooks let go, and the cleans queued behind it started.
    await roomForCleanJob(app, projectId, live.project, targets, carried?.done ?? []);
    // A second run under this key replaces the one before it. Before the machine-wide turn this happened when the
    // newer run reached the same chunk folder; now it would wait for the older run's turn forever, so say so here.
    for (const abort of [...(runsByKey.get(jobKey) ?? [])]) if (abort !== onAbort) abort();
    // One clean at a time on the machine, and inside its heavy-work budget with renders, exports and agent turns
    // (scheduler.ts): two projects' cleans no longer start 70 files' workers beside one another. This wait ends when
    // the clean or heavy job ahead ends, or this run is cancelled.
    const ahead = scheduler.cleanQueue().running;
    if (mine()) jobs.step(app.store.home, jobKey, ahead === null ? "waiting for room in the machine's heavy-work budget" : `waiting for the clean of ${ahead} to end`);
    machineTurn = await scheduler.takeCleanTurn({ id: runId, home: app.store.home, project: projectId, label: `cleaning ${live.project.name}`, agentsRunning: () => turnsRunning(app) });
    if (isAborted()) throw new Error("cancelled");
    if (mine()) jobs.step(app.store.home, jobKey, `cleaning ${targets.length} file${targets.length === 1 ? "" : "s"}`);
    // A footage whose clips were cut in past what its clean covered while it ran goes again (`passes`), its options as saved.
    // Carried on after a restart: the footage done with stays done, a pass still to go goes (its options as saved).
    const queue = [
      ...targets.filter((media) => !done.includes(media.id) && !again.includes(media.id)).map((media) => ({ media, args })),
      ...targets.filter((media) => again.includes(media.id)).map((media) => ({ media, args: { chunkSeconds: args.chunkSeconds, encoder: args.encoder } as CleanProjectArgs })),
    ];
    // Its share done counts every footage it was asked, the ones done before a restart too.
    const before = done.length;
    const finish = (id: string) => {
      if (!done.includes(id)) done.push(id);
      // Files skipped for having nothing to remove never get engine progress: their end is progress too, or a clean of
      // mostly skipped files reads stuck at its first percent for the whole run (#123).
      note({ percent: percentAt((100 * done.length) / Math.max(1, before + queue.length)) });
      if (ticket) note({ done });
    };
    for (let i = 0; i < queue.length; i++) {
      if (isAborted()) throw new Error("cancelled");
      const { media: original, args: given } = queue[i]!;
      const srcPath = await localOriginalPath(app, original);
      const prevState = readState(srcPath);
      const merged = plan[original.id]!;
      if (ticket) note({ media: original.id, plan });
      if (mine()) jobs.step(app.store.home, jobKey, `detecting file ${i + 1} of ${queue.length}: ${original.name}`, { file_index: i + 1, file_count: queue.length, percent: percentAt((100 * (before + i)) / (before + queue.length)) });

      // Ensure detections exist before deciding if there's anything to clean.
      const det = prevState?.detections
        ? { detections: prevState.detections }
        : await detectFile(srcPath, {
            jobKey,
            onProgress: (fraction) => {
              note({ fraction, percent: percentAt((100 * (before + i + fraction / 10)) / (before + queue.length)) });
              if (mine()) jobs.progressed(app.store.home, jobKey);
            },
          });
      if (mine()) jobs.step(app.store.home, jobKey, `cleaning file ${i + 1} of ${queue.length}: ${original.name}`, { media_seconds: original.duration ?? prevState?.duration ?? 0 });
      const refused = selectorRefusal(merged, det.detections);
      if (refused !== null) throw new Error(refused);
      // What's asked is saved as it starts, not only as it ends (#90): a reset cut off by a cancel or a timeout left
      // the options of the pass before it saved, and the next call merged with those, every chunk of that pass reused.
      saveAsked(srcPath, merged);

      if (selectedDetections(merged, det.detections).length === 0 && (merged.custom_regions?.length ?? 0) === 0) {
        finish(original.id);
        continue;
      }

      // What the edit shows of it, and what was made from it (see the top).
      const now = app.store.get(projectId)?.project ?? live.project;
      const ids = idsOf(now, original.id);
      const derived = await derivedOf(app, projectId, now, ids);
      const seen = viewsOf(now, ids);
      const used = seen.clips > 0 || derived.made.length > 0 ? usedRanges(now, original.id, derived.made.map((one): [number, number] => [one.start, one.end])) : [];
      const notes: string[] = [];
      let run = merged;
      if (seen.clips > 0) {
        const views = [...seen.views, ...derived.made.map((one): View => ({ from: one.start, to: one.end, rect: WHOLE }))];
        const size = { width: prevState?.width ?? original.width, height: prevState?.height ?? original.height };
        run = unshown(merged, det.detections, views, size, notes);
        if (nothingLeft(run, det.detections)) {
          notes.push(views.length === 0 ? "nothing of it shows in the edit (every clip is covered by one above): not cleaned" : "nothing to remove shows in the edit: not cleaned");
          for (const note of notes) diag.info("clean", `${projectId} ${original.id}: ${note}`);
          results.push({ originalMediaId: original.id, cleanedMediaId: original.id, name: original.name, clipsUpdated: 0, detections: det.detections, stats: { math: 0, texture: 0, smooth: 0, inpaint: 0, kept: 0 }, chunksTotal: 0, chunksReused: 0, chunksCleaned: 0, chunksCopied: 0, chunksUnused: 0, notes });
          finish(original.id);
          continue;
        }
      }

      const { workDir, sourceId } = chunkDirOf(app, original, srcPath);
      // If a previous run (active or just cancelled) still holds this chunk cache, cancel it and
      // wait for its FFmpeg workers to finish exiting before touching the directory (#58).
      const prev = activeCleansByWorkDir.get(workDir);
      if (prev !== undefined) {
        native().cleanCancel(prev.jobKey);
        await prev.done.catch(() => {});
        if (isAborted()) throw new Error("cancelled");
      }

      // Held from here, before the room it asks for (a cache pass) and through the run (`holdChunks`).
      const unpin = await holdChunks([srcPath], workDir);
      const outDir = join(app.store.uploadsDir(projectId), "cleaned");
      fs.mkdirSync(outDir, { recursive: true });
      const stem = nodePath.parse(original.name).name.replaceAll("/", "-");
      const outPath = join(outDir, `${stem} (cleaned ${Date.now().toString(36)}).mp4`);

      // Refused now when it won't fit, not after its chunks (Dec 4: a clean ran 40 minutes and failed its import for room).
      try {
        await roomForClean(app, original, srcPath, workDir, used);
      } catch (error) {
        unpin();
        throw error;
      }

      let releaseWorkDir: () => void = () => {};
      const donePromise = new Promise<void>((resolve) => {
        releaseWorkDir = resolve;
      });
      const entry = { jobKey, done: donePromise };
      activeCleansByWorkDir.set(workDir, entry);

      let lastPercent = -1;
      let lastDone = -1;
      let started = false;
      let cleaned: CleanOutput;
      // This file's progress starts afresh (jobs.ts `chunkProgress`): none of the last file's counts carried over.
      note({ fraction: undefined, chunks_done: undefined, chunks_total: undefined, chunks_since_ms: undefined, chunks_from: undefined });
      try {
        cleaned = await trace.within(job, () =>
          cleanFile(srcPath, outPath, run, {
            ...(run === merged ? {} : { saved: merged }),
            detections: det.detections,
            workDir,
            ...(sourceId === undefined ? {} : { sourceId }),
            chunkSeconds: given.chunkSeconds,
            encoder: given.encoder,
            jobKey,
            ...(used.length > 0 ? { used } : {}),
            onProgress: (fraction, chunks) => {
              const percent = percentAt((100 * (before + i + fraction)) / (before + queue.length));
              progress.step("clean", projectId, runId, (before + i + fraction) / (before + queue.length), 1);
              // The engine's first word comes as its chunks start (the model and GPU ready): time left is measured from there.
              const start = started ? {} : { chunks_since_ms: Date.now(), chunks_from: fraction };
              started = true;
              if (percent !== lastPercent || (chunks !== null && chunks.done !== lastDone) || "chunks_from" in start) {
                lastPercent = percent;
                lastDone = chunks?.done ?? lastDone;
                note({ percent, fraction, ...start, ...(chunks !== null ? { chunks_done: chunks.done, chunks_total: chunks.total } : {}) });
              }
              if (mine()) jobs.progressed(app.store.home, jobKey);
            },
          }),
        );
      } finally {
        unpin();
        if (activeCleansByWorkDir.get(workDir) === entry) {
          activeCleansByWorkDir.delete(workDir);
        }
        releaseWorkDir();
      }

      // A copy that didn't go in is no one's: gone with the failure, not left in `cleaned/` (Dec 4, nggty: 847 MB).
      const adopted = await adoptCleaned(app, projectId, original, { path: cleaned.output }, used, srcPath).catch(async (error: unknown) => {
        const held = app.store.get(projectId)?.project.media.some((one) => one.path === cleaned.output) ?? false;
        if (!held) await fs.promises.rm(cleaned.output, { force: true });
        throw error;
      });
      const { importedId, clipsUpdated, notCovered, moved, stayed } = adopted;
      notes.push(...movedNotes(original.id, importedId, moved, stayed));
      notes.push(...(await reappearedNotes(srcPath, cleaned.output, det.detections, run, used, cleaned.width, cleaned.height, cleaned.duration)));
      notes.push(...trackedBlurNotes(app.store.get(projectId)?.project, moved));
      notes.push(...(await afterClean(app, projectId, original, importedId, cleaned.output, derived)));
      for (const note of notes) diag.info("clean", `${projectId} ${original.id}: ${note}`);

      const left = again.indexOf(original.id);
      if (left >= 0) again.splice(left, 1);
      if (notCovered > 0 && (passes.get(original.id) ?? 0) < MOST_PASSES) {
        passes.set(original.id, (passes.get(original.id) ?? 0) + 1);
        again.push(original.id);
        queue.push({ media: original, args: { chunkSeconds: given.chunkSeconds, encoder: given.encoder } });
      }
      results.push({
        originalMediaId: original.id,
        cleanedMediaId: importedId,
        name: original.name,
        clipsUpdated,
        detections: cleaned.detections,
        stats: cleaned.stats,
        chunksTotal: cleaned.chunks_total,
        chunksReused: cleaned.chunks_reused,
        chunksCleaned: cleaned.chunks_cleaned,
        chunksCopied: cleaned.chunks_copied,
        chunksUnused: cleaned.chunks_unused ?? 0,
        ...(cleaned.backend ? { backend: cleaned.backend } : {}),
        ...(cleaned.encoder ? { encoder: cleaned.encoder } : {}),
        ...(notes.length > 0 ? { notes } : {}),
      });
      if (ticket) note({ items: results, passes: Object.fromEntries(passes), again });
      if (!again.includes(original.id)) finish(original.id);
    }
    if (mine()) {
      if (ticket) jobs.settle(app.store.home, jobKey, "done", { args: { items: results, percent: 100 } });
      // A ticketless run with cleans queued behind it keeps its row ended, not removed: the queue rides in it.
      else if (queuedCleans(jobs.get(app.store.home, jobKey)).length > 0) jobs.settle(app.store.home, jobKey, "done", { args: { percent: 100 } });
      else jobs.end(app.store.home, jobKey);
    }
    job.end();
    progress.end("clean", projectId, runId);
    return results;
  } catch (error) {
    // A cancel says why (a newer ask, or a person's Stop), never a bare "cancelled" (#90).
    const said = diag.messageOf(error);
    const why = said === "cancelled" || isAborted() ? `cancelled: ${causes.get(runId) ?? "stopped"}` : said;
    if (mine()) jobs.settle(app.store.home, jobKey, "failed", { error: why });
    job.fail(error);
    progress.end("clean", projectId, runId, false);
    throw why === said ? error : new Error(why);
  } finally {
    machineTurn?.release();
    causes.delete(runId);
    ends.delete(ended);
    if (ends.size === 0 && endsByKey.get(jobKey) === ends) endsByKey.delete(jobKey);
    ending();
    clearInterval(nudging);
    if (signal !== undefined) signal.removeEventListener("abort", onAbort);
    runs.delete(onAbort);
    if (runs.size === 0 && runsByKey.get(jobKey) === runs) runsByKey.delete(jobKey);
    stopCancel();
    drainCleanQueue(app, projectId);
  }
}

/**
 * `options` for this run with what the edit doesn't show left out (`views`, clean_view.ts): each detection no view
 * sees in any of its spans kept as it is, each added box no view sees dropped; said in `notes`. `size` is the source's.
 */
export function unshown(options: CleanRemoveOptions, detections: readonly CleanDetection[], views: readonly View[], size: { width: number; height: number }, notes: string[]): CleanRemoveOptions {
  const why = (seen: "cropped" | "not shown") => (seen === "cropped" ? "cropped by zoom" : "not on screen where it plays");
  const keep = new Set(options.keep ?? []);
  const left: string[] = [];
  for (const one of detections) {
    if (keep.has(one.id)) continue;
    const [w, h] = one.frame[0] > 0 && one.frame[1] > 0 ? one.frame : [size.width, size.height];
    const share = (box: readonly number[]): Rect | null => (w > 0 && h > 0 ? [box[0]! / w, box[1]! / h, box[2]! / w, box[3]! / h] : null);
    const spans = one.spans.length > 0 ? one.spans.map((span) => ({ box: share(span.bbox), from: span.start, to: span.end })) : [{ box: share(one.bbox), from: 0, to: Number.POSITIVE_INFINITY }];
    // An unknown size is seen; one span seen is the whole detection seen.
    const each = spans.map((span) => (span.box === null ? null : unseen(views, span.box, span.from, span.to)));
    if (each.some((one) => one === null)) continue;
    left.push(one.id);
    notes.push(`${one.id}: not visible in the edit (${why(each.includes("cropped") ? "cropped" : "not shown")}), skipped`);
  }
  const regions = (options.custom_regions ?? []).filter((region, index) => {
    const box = shareOf(region.bbox, size.width, size.height);
    const seen = box === null ? null : unseen(views, box, region.start ?? 0, region.end ?? Number.POSITIVE_INFINITY);
    if (seen !== null) notes.push(`${region.id ?? `custom${index + 1}`} (${region.bbox.join(",")}): not visible in the edit (${why(seen)}), skipped`);
    return seen === null;
  });
  if (left.length === 0 && regions.length === (options.custom_regions ?? []).length) return options;
  return { ...options, keep: [...keep, ...left], custom_regions: regions };
}

/** Whether `options` leave nothing of `detections` to remove and add no box. */
function nothingLeft(options: CleanRemoveOptions, detections: readonly CleanDetection[]): boolean {
  if ((options.custom_regions?.length ?? 0) > 0) return false;
  const only = options.only ?? [];
  const keep = options.keep ?? [];
  const matches = (one: CleanDetection, selector: string) => selector === one.id || selector === one.hash || selector === one.kind;
  return detections.every((one) => keep.some((selector) => matches(one, selector)) || (only.length > 0 && !only.some((selector) => matches(one, selector))));
}

/** Something made from a footage (or a cleaned copy of it): a still grabbed from it, or a file given to an effect. */
export interface Derived {
  /** The project media it is (the still, or the effect's media). */
  media: string;
  kind: "still" | "effect";
  /** The footage it was made from. */
  from: string;
  /** The seconds of it (a frame: the same). */
  start: number;
  end: number;
  /** The effect's folder and the file in it, for an effect's. */
  effect?: string;
  file?: string;
  still?: stills.StillSource;
}

/**
 * What of `project` was made from `ids` (a footage and its cleaned copies): stills by their names, effects by their
 * folders' notes (effect_kept.ts `SOURCES`), read off the server's thread. `unknown`: stills on the timeline grabbed
 * before their names said where from.
 */
export async function derivedOf(app: App, projectId: string, project: Project, ids: ReadonlySet<string>): Promise<{ made: Derived[]; unknown: Media[] }> {
  const made: Derived[] = [];
  const unknown: Media[] = [];
  const played = new Set(project.clips.flatMap((clip) => ("media" in clip && typeof clip.media === "string" ? [clip.media] : [])));
  const folders = new Map<string, string>();
  for (const media of project.media) {
    if (typeof media.effect === "string" && media.effect !== "") {
      if (!folders.has(media.effect)) folders.set(media.effect, media.id);
    } else if (media.kind === "image") {
      const still = stills.stillSource(media.name);
      if (still === null) continue;
      if (still.from === null) {
        if (played.has(media.id)) unknown.push(media);
      } else if (ids.has(still.from)) made.push({ media: media.id, kind: "still", from: still.from, start: Math.max(0, still.time - 0.05), end: still.time + 0.05, still });
    }
  }
  for (const [effect, media] of folders) {
    const sources = await effectKept.sourcesOfAsync(join(effects.root(app.store, projectId), effect));
    for (const [file, source] of Object.entries(sources)) {
      if (ids.has(source.media)) made.push({ media, kind: "effect", from: source.media, start: source.from, end: source.to, effect, file });
    }
  }
  return { made, unknown };
}

/** How like the original a cleaned frame still is inside a removed mark's box (`verifyClean`). */
export interface Reappearance {
  reappears: boolean;
  meanDiff: number;
  changedShare: number;
}

/**
 * Whether `cleaned` is still essentially `original` inside `bbox` (RGB24 frames of the same size).
 * Compression noise is small; a removed overlay makes a measurable share of the box differ. Exact
 * or lightly recompressed uncleaned pixels score under both thresholds. Exported for tests.
 */
export function frameReappears(original: Uint8Array, cleaned: Uint8Array, width: number, height: number, bbox: readonly [number, number, number, number]): Reappearance {
  const x0 = Math.max(0, Math.floor(bbox[0]));
  const y0 = Math.max(0, Math.floor(bbox[1]));
  const x1 = Math.min(width, Math.ceil(bbox[2]));
  const y1 = Math.min(height, Math.ceil(bbox[3]));
  const pixels = Math.max(0, (x1 - x0) * (y1 - y0));
  if (pixels === 0 || original.length < width * height * 3 || cleaned.length < width * height * 3) return { reappears: false, meanDiff: 0, changedShare: 1 };
  // At most about four thousand positions, spread over the box: plenty for a box-sized band or logo,
  // and small enough that checking a handful of samples is never the clean's bottleneck.
  const step = Math.max(1, Math.floor(pixels / 4096));
  let total = 0;
  let changed = 0;
  let count = 0;
  const diffs: number[] = [];
  let at = 0;
  for (let y = y0; y < y1; y++) {
    for (let x = x0; x < x1; x++) {
      if (at++ % step !== 0) continue;
      const i = (y * width + x) * 3;
      const diff = (Math.abs(original[i]! - cleaned[i]!) + Math.abs(original[i + 1]! - cleaned[i + 1]!) + Math.abs(original[i + 2]! - cleaned[i + 2]!)) / 3;
      total += diff;
      diffs.push(diff);
      if (diff >= 24) changed += 1;
      count += 1;
    }
  }
  const meanDiff = total / Math.max(1, count);
  const changedShare = changed / Math.max(1, count);
  diffs.sort((a, b) => b - a);
  const top = diffs.slice(0, Math.max(1, Math.ceil(diffs.length / 100)));
  const topMean = top.reduce((sum, one) => sum + one, 0) / top.length;
  // The top percentile catches thin letters and small marks that never reach 2% of their box.
  return { reappears: meanDiff < 7 && changedShare < 0.02 && topMean < 18, meanDiff, changedShare };
}

const detectionMatches = (one: CleanDetection, selector: string) => selector === one.id || selector === one.hash || selector === one.kind;

/** `options`' method for `one` at `t`, enough for the post-clean check (`keep` samples are not evidence). */
function cleanMethodAt(options: CleanRemoveOptions, one: CleanDetection, t: number): CleanMethod {
  let method = options.method ?? "auto";
  for (const [selector, override] of options.overrides ?? []) if (detectionMatches(one, selector)) method = override;
  for (const range of options.range_overrides ?? []) {
    if ((range.selector == null || detectionMatches(one, range.selector)) && range.start <= t && t < range.end) method = range.method;
  }
  return method;
}

/** The detections `options` still removes somewhere (`only`/`keep`; visibility filtering has already been applied to it). */
function removedDetections(options: CleanRemoveOptions, detections: readonly CleanDetection[]): CleanDetection[] {
  if (options.method === "keep") return [];
  return detections.filter((one) => {
    if ((options.keep ?? []).some((selector) => detectionMatches(one, selector))) return false;
    return (options.only ?? []).length === 0 || (options.only ?? []).some((selector) => detectionMatches(one, selector));
  });
}

/** One RGB24 frame of `path` at `time`, read by FFmpeg off the server thread; null when it can't be read. */
async function rgbFrame(path: string, width: number, height: number, time: number): Promise<Uint8Array | null> {
  try {
    const raw = await tools.run([tools.ffmpeg(), "-hide_banner", "-loglevel", "error", "-ss", time.toFixed(3), "-i", path, "-map", "0:v:0", "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"], { timeoutMs: 10_000, background: true });
    return raw.length >= width * height * 3 ? raw : null;
  } catch {
    return null;
  }
}

/**
 * After a clean, sample the original and its cleaned copy at the removed detections' times and say
 * where the removed pixels are still there (#63). At most eight samples: enough for one static logo
 * and the first/middle/last of a subtitle run, never a second pass over the film.
 */
async function reappearedNotes(input: string, output: string, detections: readonly CleanDetection[], options: CleanRemoveOptions, used: readonly [number, number][], width: number, height: number, duration: number): Promise<string[]> {
  const notes: string[] = [];
  const removed = removedDetections(options, detections);
  type Sample = { id: string; time: number; bbox: readonly [number, number, number, number] };
  const samples: Sample[] = [];
  for (const one of removed) {
    const scale = (box: readonly number[]): [number, number, number, number] => {
      const [fw, fh] = one.frame[0] > 0 && one.frame[1] > 0 ? one.frame : [width, height];
      return [(box[0]! / fw) * width, (box[1]! / fh) * height, (box[2]! / fw) * width, (box[3]! / fh) * height];
    };
    if (one.spans.length === 0) {
      const [from, to] = used[0] ?? [0, duration];
      const time = Math.max(0, (from + to) / 2);
      if (cleanMethodAt(options, one, time) !== "keep") samples.push({ id: one.id, time, bbox: scale(one.bbox) });
      continue;
    }
    const picked = [...new Set([0, Math.floor((one.spans.length - 1) / 2), one.spans.length - 1])];
    for (const index of picked) {
      const span = one.spans[index]!;
      const time = (span.start + span.end) / 2;
      if (cleanMethodAt(options, one, time) !== "keep") samples.push({ id: one.id, time, bbox: scale(span.bbox) });
    }
  }
  for (const sample of samples.slice(0, 8)) {
    const [before, after] = await Promise.all([rgbFrame(input, width, height, sample.time), rgbFrame(output, width, height, sample.time)]);
    if (before === null || after === null) continue;
    const score = frameReappears(before, after, width, height, sample.bbox);
    if (score.reappears) notes.push(`${sample.id}: still visible at ${sample.time.toFixed(1)} s in the cleaned copy (mean pixel difference ${score.meanDiff.toFixed(1)}): check that removal`);
  }
  return notes;
}

/** Seconds as m:ss.s. */
function clock(seconds: number): string {
  const minutes = Math.floor(seconds / 60);
  return `${minutes}:${(seconds - minutes * 60).toFixed(1).padStart(4, "0")}`;
}

/**
 * Why old tracked blurs (`Text blur · <clip>`) are now covering clean picture, for a clean's result (#178): their
 * footage clips moved onto the cleaned copy while the blur still overlaps them. They're flags, not taken away here:
 * a blur may still cover something the clean was never asked to remove.
 */
export function trackedBlurNotes(project: Project | undefined, moved: readonly string[]): string[] {
  if (project === undefined || moved.length === 0) return [];
  const clips = new Map(project.clips.filter((clip) => moved.includes(clip.id)).map((clip) => [clip.id, clip]));
  const notes: string[] = [];
  for (const blur of project.clips) {
    if (blur.type !== "adjustment" || !(blur.name ?? "").startsWith(`${TRACKED} · `)) continue;
    const owner = clips.get((blur.name ?? "").slice(`${TRACKED} · `.length));
    if (owner === undefined) continue;
    if (blur.start < clipEnd(owner) && owner.start < clipEnd(blur)) {
      notes.push(`"${blur.name}" covers frames now clean; remove it or narrow it to what remains`);
    }
  }
  return notes;
}

/**
 * As a clean of `original` ends with its copy `cleanedId` (its file `cleanedPath` here): each still grabbed from the
 * footage before (`derived`) grabbed again from the copy, its clips moved onto it and the old one dropped when nothing
 * plays it; the rest that's stale said. Its notes.
 */
async function afterClean(app: App, projectId: string, original: Media, cleanedId: string, cleanedPath: string, derived: { made: Derived[]; unknown: Media[] }): Promise<string[]> {
  const notes: string[] = [];
  const now = app.store.get(projectId)?.project;
  const copy = now === undefined ? undefined : mediaOf(now, cleanedId);
  if (now === undefined || copy === undefined) return notes;
  for (const one of derived.made) {
    if (one.from === cleanedId) continue;
    if (one.kind === "effect") {
      const picture = one.start === one.end;
      const stem = one.file!.replace(/\.[A-Za-z0-9]+$/u, "");
      const where = picture ? `at ${clock(one.start)}` : `${clock(one.start)}–${clock(one.end)}`;
      // Given again from the cleaned copy, under its own name (#63: a desktop graphic's player kept the logo and the
      // tape's subtitles into the review); its folder changing renders the effect again (effects.ts `watch`).
      if (cleanThrough(copy, one.start, one.end)) {
        try {
          if (picture) await effects.give(app, projectId, one.effect!, cleanedId, one.start, stem);
          else await effects.giveFootage(app, projectId, one.effect!, cleanedId, one.start, one.end, stem);
          notes.push(`effect ${one.effect} (${one.media}): its ${one.file} (${one.from} ${where}) given again from the cleaned ${cleanedId}; it renders again by itself`);
          continue;
        } catch (error) {
          notes.push(`effect ${one.effect} (${one.media}): its ${one.file} couldn't be given again from ${cleanedId} (${diag.messageOf(error)})`);
        }
      }
      notes.push(`effect ${one.effect} (${one.media}): its ${one.file} is ${one.from} ${where} from before the clean, still showing what was removed: give it again from ${cleanedId} (${picture ? `effect_picture, time ${one.start.toFixed(2)}` : `effect_footage, start ${one.start.toFixed(2)}, end ${one.end.toFixed(2)}`}, as ${JSON.stringify(stem)}) and render it`);
      continue;
    }
    const still = one.still!;
    const media = mediaOf(now, one.media);
    if (media === undefined) continue;
    if (!cleanThrough(copy, still.time, still.time)) {
      notes.push(`${one.media} "${media.name}": grabbed from ${one.from} before the clean, and ${cleanedId} isn't clean at ${still.time.toFixed(2)} s: clean it there, then still_frame it again`);
      continue;
    }
    try {
      const fresh = await stills.grabStill(app, projectId, fs.existsSync(cleanedPath) ? { ...copy, path: cleanedPath } : copy, still.time, still.label, still.crop, "clean");
      let moved = 0;
      await app.store.update(projectId, "clean", (project) => {
        for (const clip of project.clips) {
          if ("media" in clip && clip.media === one.media) {
            clip.media = fresh;
            moved += 1;
          }
        }
        if (!project.clips.some((clip) => "media" in clip && clip.media === one.media)) {
          const gone = project.media.find((m) => m.id === one.media);
          project.media = project.media.filter((m) => m.id !== one.media);
          // The still taking its place answers to its id (#110).
          const taking = project.media.find((m) => m.id === fresh);
          if (taking !== undefined) taking.replaced = [...new Set([...(taking.replaced ?? []), ...(gone?.replaced ?? []), one.media])];
        }
      });
      notes.push(`${one.media} "${media.name}": grabbed again from the cleaned footage as ${fresh}${moved > 0 ? `, its ${moved} clip${moved === 1 ? "" : "s"} moved onto it` : ""}`);
    } catch (error) {
      notes.push(`${one.media} "${media.name}": grabbed from ${one.from} before the clean and couldn't be grabbed again (${diag.messageOf(error)}): still_frame it again from ${cleanedId} at ${still.time.toFixed(2)} s`);
    }
  }
  for (const media of derived.unknown) {
    const still = stills.stillSource(media.name);
    if (still === null || still.time > original.duration + 0.5) continue;
    notes.push(`${media.id} "${media.name}": a still on the timeline with no record of the footage it's from; if it's from ${original.id}, still_frame it again from ${cleanedId} at ${still.time.toFixed(2)} s and put it in its place`);
  }
  return notes;
}

/** The newest cleaned copy of what `from` is (itself or its original), when that's not `from` itself; else null. */
function newerClean(project: Project, from: string): string | null {
  const media = mediaOf(project, from);
  if (media === undefined) return null;
  const original = media.cleaned_from ?? media.id;
  const newest = project.media.filter((one) => one.cleaned_from === original).at(-1);
  return newest === undefined || newest.id === from ? null : newest.id;
}

/**
 * What the agent's media list says of `media` made from footage since cleaned (edit_tools.ts `cleanRow`, #63): a still
 * grabbed from it before, or an effect given its footage before. Empty when it's current, or the project has nothing
 * cleaned. `effectDir`: the project's effects folder (an effect's note is read from it: a small file).
 */
export function staleNote(project: Project, media: Media, effectDir: string): string {
  if (!project.media.some((one) => one.cleaned_from)) return "";
  if (typeof media.effect !== "string" || media.effect === "") {
    const still = media.kind === "image" ? stills.stillSource(media.name) : null;
    const newer = still?.from ? newerClean(project, still.from) : null;
    return newer === null ? "" : ` · grabbed from ${still!.from} before its clean: still_frame it again from ${newer} at ${still!.time.toFixed(2)} s`;
  }
  const stale = Object.entries(effectKept.sourcesOf(join(effectDir, media.effect))).flatMap(([file, source]) => {
    const newer = newerClean(project, source.media);
    return newer === null ? [] : [`${file} is ${source.media} from before its clean (give it again from ${newer})`];
  });
  return stale.length === 0 ? "" : ` · ${stale.join("; ")}`;
}

/**
 * A cleaned copy of `original` into the project, as a clean ends (here, or put up by a farm machine: `cleaned.made`,
 * clean_farm.ts): imported, marked where it's clean (`used` with the engine's margin; none: all of it), and only the
 * video clips it's clean through moved onto it; earlier cleaned copies no clip plays any more are dropped. Its
 * original's transcript (from `transcriptOf`, the original's file here) is kept on it, the clock being the same.
 */
export async function adoptCleaned(
  app: App,
  projectId: string,
  original: Media,
  cleaned: { path: string } | { made: Made },
  used: [number, number][],
  transcriptOf: string,
): Promise<{ importedId: string; clipsUpdated: number; notCovered: number; moved: string[]; stayed: string[] }> {
  const outDir = join(app.store.uploadsDir(projectId), "cleaned");
  const cleanedPath = "path" in cleaned ? cleaned.path : cleaned.made.path;
  // Preserve the original's cached transcript/peaks on the cleaned copy (clock is identical).
  try {
    const origPaths = app.media.paths(transcriptOf);
    const cleanPaths = app.media.paths(cleanedPath);
    if (fs.existsSync(origPaths.transcript) && !fs.existsSync(cleanPaths.transcript)) {
      fs.mkdirSync(nodePath.dirname(cleanPaths.transcript), { recursive: true });
      fs.copyFileSync(origPaths.transcript, cleanPaths.transcript);
    }
  } catch {
    // Non-fatal: transcript can still be read from original.
  }

  // Sync clean-v2.json to R2 alongside the source when cloud is enabled.
  void cloudMedia.shareAnalysis(app, projectId).catch(() => {});

  // Its proxy is made as it's imported: the room for it asked off the server's thread, waited for only when short (storage.ts `roomFirst`).
  await storage.roomFirst(app.store.cacheDir(), proxiesBytes([{ ...original, kind: "video" } as unknown as Parameters<typeof proxiesBytes>[0][number]]));
  // Import cleaned video into the project and swap video clips pointing to original (or prior cleaned copy).
  const [, addedIds, errors] = "path" in cleaned ? await importPaths(app, projectId, [cleaned.path], false, "clean") : await importMade(app, projectId, [cleaned.made], false, "clean");
  const importedId = addedIds[0];
  if (importedId === undefined) {
    throw new Error(errors[0] ?? `failed to import cleaned video ${cleanedPath}`);
  }

  // Where it's clean: what played as it began, with the engine's margin (none given: all of it).
  const cleanedIn = used.length > 0 ? used.map(([from, to]): [number, number] => [Math.max(0, from - USED_MARGIN), to + USED_MARGIN]) : null;
  let clipsUpdated = 0;
  let notCovered = 0;
  const moved: string[] = [];
  let stayed: string[] = [];
  let dropped: string[] = [];
  const obsoleteFiles: string[] = [];
  await app.store.update(projectId, "clean", (project) => {
    const cleanMedia = project.media.find((m) => m.id === importedId);
    if (cleanMedia !== undefined) {
      cleanMedia.cleaned_from = original.id;
      if (cleanedIn !== null) cleanMedia.cleaned_ranges = cleanedIn;
      else delete cleanMedia.cleaned_ranges;
    }
    const rate = fps(project);
    const covers = coversOf(project);
    const priorCleaned = project.media.filter(
      (m) => m.cleaned_from === original.id && m.id !== importedId,
    );
    const replaceable = new Set<string>([
      original.id,
      ...priorCleaned.map((m) => m.id),
    ]);
    // A clip put back on the original after a clean moved it off stays on it (#91), and is said.
    const back = putBack(project, original.id);
    stayed = [...back];
    // Only a clip the new copy is clean through where it shows moves onto it: one cut in or trimmed out while this ran
    // (it can take hours) stays on what it played, clean or not, and this footage goes again for it. A stretch a clip
    // above covers isn't cleaned and doesn't count; uncovered later, it's found and cleaned (`playedUncleaned`).
    for (const clip of project.clips) {
      if (clip.type !== "video" || !replaceable.has(clip.media) || back.has(clip.id)) continue;
      const pieces = piecesOf(project, clip, covers, rate);
      if (cleanedIn === null || pieces.every(({ from, to }) => cleanedIn.some(([a, b]) => a <= from + 0.05 && to <= b + 0.05))) {
        clip.media = importedId;
        clipsUpdated += 1;
        moved.push(clip.id);
      } else notCovered += 1;
    }
    // What it moved, with what earlier copies did: a clip of them on the original again was put back on purpose.
    if (cleanMedia !== undefined) {
      const all = [...new Set([...priorCleaned.flatMap((m) => m.moved_clips ?? []), ...moved])].filter((id) => project.clips.some((clip) => clip.id === id));
      if (all.length > 0) cleanMedia.moved_clips = all;
    }
    // Drop superseded prior cleaned copies that no clip references anymore so disk stays bounded.
    const stillUsed = new Set(project.clips.flatMap((c) => ("media" in c ? [c.media] : [])));
    const obsoleteIds = new Set<string>();
    for (const old of priorCleaned) {
      if (!stillUsed.has(old.id)) {
        obsoleteIds.add(old.id);
        if (old.path.startsWith(outDir)) obsoleteFiles.push(old.path);
      }
    }
    if (obsoleteIds.size > 0) {
      project.media = project.media.filter((m) => !obsoleteIds.has(m.id));
      // Kept on the copy taking their place, with what they had taken the place of, so a tool given an id the agent
      // read before goes on with this one (#110: effect_picture "no media m24258" after a clean by itself).
      dropped = [...obsoleteIds];
      if (cleanMedia !== undefined) cleanMedia.replaced = [...new Set([...(cleanMedia.replaced ?? []), ...priorCleaned.filter((m) => obsoleteIds.has(m.id)).flatMap((m) => [...(m.replaced ?? []), m.id])])];
    }
  });
  // Said where everyone watching hears it (`edit events`, `edit status`): its clips play another media id now.
  events.publish("clean", `${original.id} cleaned${dropped.length > 0 ? ` again: ${dropped.join(", ")} → ${importedId}` : `: ${importedId}`}${moved.length > 0 ? `, ${moved.length} clip${moved.length === 1 ? "" : "s"} moved onto it` : ""}`, {
    project: projectId,
    data: { original: original.id, media: importedId, replaced: dropped, moved: moved.length },
  });
  for (const file of obsoleteFiles) {
    try {
      fs.unlinkSync(file);
    } catch {
      // Best-effort cleanup of superseded cleaned file.
    }
  }
  return { importedId, clipsUpdated, notCovered, moved, stayed };
}

/** What a clean says of the clips it moved and those it left on the original (#91). */
export function movedNotes(original: string, copy: string, moved: readonly string[], stayed: readonly string[]): string[] {
  const list = (ids: readonly string[]) => (ids.length <= 12 ? ids.join(", ") : `${ids.slice(0, 12).join(", ")} and ${ids.length - 12} more`);
  return [
    ...(moved.length > 0 ? [`moved onto ${copy}: ${list(moved)}`] : []),
    ...(stayed.length > 0 ? [`left on ${original} as they were put back on it after an earlier clean: ${list(stayed)} (point them at ${copy} for the cleaned picture)`] : []),
  ];
}

// ---------------------------------------------------------------------------
// HTTP routes (used by `edit clean <project>` CLI)

function failed(error: unknown): never {
  if (error instanceof ApiError) throw error;
  throw bad(diag.messageOf(error));
}

async function detectRoute(context: RouteContext<App>): Promise<Response> {
  const id = context.params.id ?? "";
  if (context.app.store.get(id) === null) throw notFound("no such project");
  const raw = await readJson<Record<string, unknown>>(context).catch(() => null);
  const body: Record<string, unknown> = raw !== null && typeof raw === "object" ? raw : {};
  try {
    const items = await detectProjectMedia(context.app, id, {
      media: typeof body.media === "string" ? body.media : undefined,
      force: body.force === true,
    });
    return json({ items });
  } catch (error) {
    failed(error);
  }
}

async function removeRoute(context: RouteContext<App>): Promise<Response> {
  const id = context.params.id ?? "";
  if (context.app.store.get(id) === null) throw notFound("no such project");
  const body = await readJson<CleanProjectArgs>(context);
  try {
    const items = await cleanProjectMedia(context.app, id, body, context.request.signal);
    return json({ items });
  } catch (error) {
    failed(error);
  }
}

export function routes(router: Router<App>): void {
  router.post("/api/projects/{id}/clean/start", async (context) => {
    const id = context.params.id ?? "";
    const live = context.app.store.get(id);
    if (!live) throw notFound("no such project");
    const { on, anywhere, ...args } = await readJson<CleanProjectArgs & { on?: string; anywhere?: boolean }>(context);
    const key = jobs.keyOf("clean", id);
    const ticket = crypto.randomUUID();
    if (queueClean(context.app, id, args, ticket, { ...(on !== undefined ? { on } : {}), ...(anywhere ? { anywhere: true } : {}) })) return json({ key, ticket, queued: true });
    const targets = targetProjectMedia(live.project, args.media);
    if (!targets.length) return json({ key, items: [] });
    const options = targets.map((m) => ({ media: m.id, options: mergeOptions(readState(statePathOf(context.app, m))?.options, args) }));
    // `--on <machine>` / `--anywhere`: cleaned on the farm, imported here as it ends (clean_farm.ts); the same job and ticket.
    const farm = await import("./clean_farm.ts");
    if (farm.farmed(context.app, { on, anywhere })) {
      try {
        const sent = await farm.sendClean(context.app, id, ticket, options, args.chunkSeconds, { on, anywhere });
        return json({ key, ticket, options, task: sent });
      } catch (error) {
        failed(error);
      }
    }
    // cleanProjectMedia records its terminal outcome in the jobs ledger.
    void cleanProjectMedia(context.app, id, args, undefined, ticket).catch((error) => diag.warn("clean", diag.messageOf(error)));
    return json({ key, ticket, options });
  });
  router.post("/api/projects/{id}/clean/verify", async (context) => {
    const body = await readJson<{ media?: string }>(context);
    try {
      return json({ items: await verifyProjectMedia(context.app, context.params.id ?? "", body.media) });
    } catch (error) {
      failed(error);
    }
  });
  router.post("/api/projects/{id}/clean/preview", async (context) => {
    const body = await readJson<CleanProjectArgs & { span: [number, number] }>(context);
    try {
      const { span, ...args } = body;
      return json(await previewProjectClean(context.app, context.params.id ?? "", args, span));
    } catch (error) {
      failed(error);
    }
  });
  router.get("/api/projects/{id}/clean/status", (context) => {
    const job = jobs.get(context.app.store.home, jobs.keyOf("clean", context.params.id ?? ""));
    if (!job) throw notFound("clean job no longer available");
    const now = jobs.chunkProgress(job);
    return json({ ...job, ...(now?.chunks ? { chunks: now.chunks } : {}), ...(now?.eta_s !== undefined ? { eta_s: now.eta_s } : {}) });
  });
  router.post("/api/projects/{id}/clean/detect", detectRoute);
  router.post("/api/projects/{id}/clean/remove", removeRoute);
}
