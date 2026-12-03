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
// per-chunk MP4 cache in `<mediaCache>/clean-chunks/`. Re-cleaning with a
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

import * as fs from "node:fs";
import * as nodePath from "node:path";

import type { App } from "./app.ts";
import * as cloudMedia from "./cloud_media.ts";
import * as cloudProjects from "./cloud_projects.ts";
import * as diag from "./diag.ts";
import { ApiError, bad, json, notFound } from "./http/errors.ts";
import { readJson, type RouteContext, type Router } from "./http/router.ts";
import { importMade, importPaths } from "./import.ts";
import * as jobs from "./jobs.ts";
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
import { fps, mediaOf, reusedMedia, sourceStretch } from "./project.ts";
import * as tools from "./tools.ts";
import * as trace from "./trace.ts";

const STATE_FILE = "clean-v2.json";
const CHUNKS_DIR = "clean-chunks";

/** In-flight project clean runs keyed by chunk workDir so two runs never collide in the same chunk cache (#58). */
const activeCleansByWorkDir = new Map<string, { jobKey: string; done: Promise<void> }>();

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
  const eq = lhs.lastIndexOf("=");
  if (eq >= 0) {
    method = parseCleanMethod(lhs.slice(eq + 1));
    lhs = lhs.slice(0, eq).trim();
  }
  let start: number | null = null;
  let end: number | null = null;
  const at = lhs.indexOf("@");
  if (at >= 0) {
    const span = lhs.slice(at + 1).trim();
    lhs = lhs.slice(0, at).trim();
    const dash = span.indexOf("-");
    if (dash < 0) throw new Error(`invalid time span '${span}' in custom region '${raw}'`);
    start = parseTimeSpec(span.slice(0, dash));
    end = parseTimeSpec(span.slice(dash + 1));
    if (end <= start) throw new Error(`custom region end must be after start in '${raw}'`);
  }
  const nums = lhs.split(",").map((p) => Number(p.trim()));
  if (nums.length !== 4 || nums.some((n) => !Number.isFinite(n)) || nums[2]! <= nums[0]! || nums[3]! <= nums[1]!) {
    throw new Error(`invalid box '${raw}' (expected x0,y0,x1,y1[@start-end][=method])`);
  }
  return {
    bbox: [nums[0]!, nums[1]!, nums[2]!, nums[3]!],
    ...(start !== null ? { start } : {}),
    ...(end !== null ? { end } : {}),
    ...(method !== null ? { method } : {}),
  };
}

// ---------------------------------------------------------------------------
// Cache persistence (`<mediaCache>/clean-v2.json`)

function statePath(sourcePath: string): string | null {
  if (!isReal()) return null;
  const dir = tools.mediaCache(sourcePath);
  return dir === null ? null : join(dir, STATE_FILE);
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

export async function detectFile(
  path: string,
  opts: { force?: boolean; jobKey?: string; onProgress?: (p: number) => void } = {},
): Promise<CleanDetectOutput> {
  if (!opts.force) {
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
    chunkSeconds?: number;
    encoder?: CleanEncoder | null;
    jobKey?: string;
    used?: [number, number][];
    onProgress?: (fraction: number, chunks: { done: number; total: number } | null) => void;
  } = {},
): Promise<CleanOutput> {
  const cached = extra.detections ?? readState(input)?.detections ?? null;
  const workDir = extra.workDir ?? workDirFor(input, output);
  const out = await native().cleanVideo(
    {
      input,
      output,
      work_dir: workDir,
      detections: cached,
      options,
      chunk_seconds: extra.chunkSeconds ?? null,
      ...(extra.encoder ? { encoder: extra.encoder } : {}),
      ...(extra.used ? { used: extra.used } : {}),
    },
    extra.jobKey ?? null,
    extra.onProgress
      ? (p) => (typeof p === "number" ? extra.onProgress!(p, null) : extra.onProgress!(p[0], { done: p[1], total: p[2] }))
      : null,
  );
  writeState(input, {
    version: 2,
    width: out.width,
    height: out.height,
    fps: out.fps,
    duration: out.duration,
    detections: out.detections,
    options,
    lastStats: out.stats,
  });
  return out;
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
  for (const media of targets) {
    const srcPath = await localOriginalPath(app, media);
    const det = await detectFile(srcPath, { force: opts.force });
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
  return out;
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

/** Seconds either side of a played range the engine cleans too (clean.rs `USED_MARGIN_SECONDS`). */
const USED_MARGIN = 2;
/** Times a footage is cleaned again in one job because clips were cut in past what it cleaned while it ran. */
const MOST_PASSES = 3;

/**
 * The source seconds of `media` (or a cleaned copy of it) the timeline's picture plays, merged and in the order they
 * first play (#61). Empty when no clip plays it: then the whole file is cleaned, as for footage not yet cut in.
 */
export function usedRanges(project: Project, media: string): [number, number][] {
  const ids = new Set([media, ...project.media.filter((one) => one.cleaned_from === media).map((one) => one.id)]);
  const rate = fps(project);
  // Each clip's stretch (project.ts `sourceStretch`, as `playedStretches` maps them) with where it plays.
  const played = project.clips.flatMap((clip): [number, number, number][] => (clip.type === "video" && ids.has(clip.media) ? [[...sourceStretch(clip, rate), clip.start]] : []));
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

/** The originals whose cleaned copy a clip of `project` plays outside where it's clean (`cleanThrough`). */
export function playedUncleaned(project: Project): string[] {
  const partly = project.media.filter((one) => one.cleaned_from);
  if (partly.length === 0) return [];
  const rate = fps(project);
  const out = new Set<string>();
  for (const media of partly) {
    if (project.clips.some((clip) => clip.type === "video" && clip.media === media.id && !cleanThrough(media, ...sourceStretch(clip, rate)))) out.add(media.cleaned_from!);
    // A clip cut in from the original itself since (its clips were all moved onto the cleaned copy).
    if (project.clips.some((clip) => clip.type === "video" && clip.media === media.cleaned_from)) out.add(media.cleaned_from!);
  }
  return [...out];
}

/**
 * Footage cut in past what its clean covered, cleaned by itself (#61's follow-up): once a project's saves settle, each
 * original whose cleaned copy a clip plays outside where it's clean is cleaned again in the background (its saved
 * options, every chunk made reused), on the computer editing it only (cloud_projects.ts `holdsHere`), never beside a
 * clean already running there (that one goes again for clips cut in meanwhile itself).
 */
export function follow(app: App): void {
  const waiting = new Map<string, ReturnType<typeof setTimeout>>();
  app.store.subscribe((event) => {
    if (event.type !== "project" || typeof event.id !== "string" || event.origin === "clean" || event.origin === "cloud") return;
    const project = event.project as Project | undefined;
    if (project === undefined || playedUncleaned(project).length === 0) return;
    const id = event.id;
    clearTimeout(waiting.get(id));
    const timer = setTimeout(() => {
      waiting.delete(id);
      void cleanPlayed(app, id).catch((error: unknown) => diag.warn("clean", `${id}: cleaning footage cut in since its clean: ${diag.messageOf(error)}`));
    }, FOLLOW_SETTLE_MS);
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
    await cleanProjectMedia(app, id, { media }, undefined, crypto.randomUUID());
  }
}

export async function cleanProjectMedia(
  app: App,
  projectId: string,
  args: CleanProjectArgs,
  signal?: AbortSignal,
  ticket?: string,
): Promise<CleanProjectItemResult[]> {
  const live = app.store.get(projectId);
  if (live === null) throw new Error("no such project");
  const targets = targetProjectMedia(live.project, args.media);
  if (targets.length === 0) return [];

  const jobKey = jobs.begin(
    app.store.home,
    "clean",
    projectId,
    { files: targets.length, ticket },
    "",
    `cleaning ${targets.length} file${targets.length === 1 ? "" : "s"}`,
  );
  const stopCancel = jobs.cancels((key) => {
    if (key !== jobKey) return null;
    native().cleanCancel(jobKey);
    return {};
  });
  const onAbort = () => {
    native().cleanCancel(jobKey);
  };
  if (signal !== undefined) {
    if (signal.aborted) onAbort();
    else signal.addEventListener("abort", onAbort, { once: true });
  }
  const job = trace.job("clean", "clean footage", {
    subject: projectId,
    title: live.project.name,
    attrs: { files: targets.length },
  });

  const isAborted = () => signal?.aborted === true;
  const results: CleanProjectItemResult[] = [];
  try {
    // A footage whose clips were cut in past what its clean covered while it ran goes again (`passes`), its options as saved.
    const queue = targets.map((media) => ({ media, args }));
    const passes = new Map<string, number>();
    for (let i = 0; i < queue.length; i++) {
      if (isAborted()) throw new Error("cancelled");
      const { media: original, args: given } = queue[i]!;
      const srcPath = await localOriginalPath(app, original);
      const prevState = readState(srcPath);
      const merged = mergeOptions(prevState?.options, given);
      if (ticket) jobs.patch(app.store.home, jobKey, { media: original.id, options: merged });

      // Ensure detections exist before deciding if there's anything to clean.
      const det = prevState?.detections
        ? { detections: prevState.detections }
        : await detectFile(srcPath, { jobKey });

      if (det.detections.length === 0 && (merged.custom_regions?.length ?? 0) === 0) {
        continue;
      }

      const workDir = workDirFor(srcPath);
      // If a previous run (active or just cancelled) still holds this chunk cache, cancel it and
      // wait for its FFmpeg workers to finish exiting before touching the directory (#58).
      const prev = activeCleansByWorkDir.get(workDir);
      if (prev !== undefined) {
        native().cleanCancel(prev.jobKey);
        await prev.done.catch(() => {});
        if (isAborted()) throw new Error("cancelled");
      }

      fs.mkdirSync(workDir, { recursive: true });
      const outDir = join(app.store.uploadsDir(projectId), "cleaned");
      fs.mkdirSync(outDir, { recursive: true });
      const stem = nodePath.parse(original.name).name.replaceAll("/", "-");
      const outPath = join(outDir, `${stem} (cleaned ${Date.now().toString(36)}).mp4`);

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
      const used = usedRanges(app.store.get(projectId)?.project ?? live.project, original.id);
      // This file's progress starts afresh (jobs.ts `chunkProgress`): none of the last file's counts carried over.
      jobs.patch(app.store.home, jobKey, { fraction: undefined, chunks_done: undefined, chunks_total: undefined, chunks_since_ms: undefined, chunks_from: undefined });
      try {
        cleaned = await trace.within(job, () =>
          cleanFile(srcPath, outPath, merged, {
            detections: det.detections,
            workDir,
            chunkSeconds: given.chunkSeconds,
            encoder: given.encoder,
            jobKey,
            ...(used.length > 0 ? { used } : {}),
            onProgress: (fraction, chunks) => {
              const percent = Math.floor(100 * (i + fraction) / queue.length);
              // The engine's first word comes as its chunks start (the model and GPU ready): time left is measured from there.
              const start = started ? {} : { chunks_since_ms: Date.now(), chunks_from: fraction };
              started = true;
              if (percent !== lastPercent || (chunks !== null && chunks.done !== lastDone) || "chunks_from" in start) {
                lastPercent = percent;
                lastDone = chunks?.done ?? lastDone;
                jobs.patch(app.store.home, jobKey, { percent, fraction, ...start, ...(chunks !== null ? { chunks_done: chunks.done, chunks_total: chunks.total } : {}) });
              }
              jobs.progressed(app.store.home, jobKey);
            },
          }),
        );
      } finally {
        if (activeCleansByWorkDir.get(workDir) === entry) {
          activeCleansByWorkDir.delete(workDir);
        }
        releaseWorkDir();
      }

      const { importedId, clipsUpdated, notCovered } = await adoptCleaned(app, projectId, original, { path: cleaned.output }, used, srcPath);

      if (notCovered > 0 && (passes.get(original.id) ?? 0) < MOST_PASSES) {
        passes.set(original.id, (passes.get(original.id) ?? 0) + 1);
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
      });
    }
    if (ticket) jobs.settle(app.store.home, jobKey, "done", { args: { items: results, percent: 100 } });
    else jobs.end(app.store.home, jobKey);
    job.end();
    return results;
  } catch (error) {
    jobs.settle(app.store.home, jobKey, "failed", { error: diag.messageOf(error) });
    job.fail(error);
    throw error;
  } finally {
    if (signal !== undefined) signal.removeEventListener("abort", onAbort);
    stopCancel();
  }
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
): Promise<{ importedId: string; clipsUpdated: number; notCovered: number }> {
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
  const obsoleteFiles: string[] = [];
  await app.store.update(projectId, "clean", (project) => {
    const cleanMedia = project.media.find((m) => m.id === importedId);
    if (cleanMedia !== undefined) {
      cleanMedia.cleaned_from = original.id;
      if (cleanedIn !== null) cleanMedia.cleaned_ranges = cleanedIn;
      else delete cleanMedia.cleaned_ranges;
    }
    const rate = fps(project);
    const priorCleaned = project.media.filter(
      (m) => m.cleaned_from === original.id && m.id !== importedId,
    );
    const replaceable = new Set<string>([
      original.id,
      ...priorCleaned.map((m) => m.id),
    ]);
    // Only a clip the new copy is clean through moves onto it: one cut in or trimmed out while this ran (it can take
    // hours) stays on what it played, clean or not, and this footage goes again for it.
    for (const clip of project.clips) {
      if (clip.type !== "video" || !replaceable.has(clip.media)) continue;
      const [from, to] = sourceStretch(clip, rate);
      if (cleanedIn === null || cleanedIn.some(([a, b]) => a <= from + 0.05 && to <= b + 0.05)) {
        clip.media = importedId;
        clipsUpdated += 1;
      } else notCovered += 1;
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
    }
  });
  for (const file of obsoleteFiles) {
    try {
      fs.unlinkSync(file);
    } catch {
      // Best-effort cleanup of superseded cleaned file.
    }
  }
  return { importedId, clipsUpdated, notCovered };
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
    if (jobs.owned(context.app.store.home, key)) throw bad("a clean is already running for this project");
    const targets = targetProjectMedia(live.project, args.media);
    if (!targets.length) return json({ key, items: [] });
    const options = targets.map((m) => ({ media: m.id, options: mergeOptions(readState(statePathOf(context.app, m))?.options, args) }));
    const ticket = crypto.randomUUID();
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
  router.get("/api/projects/{id}/clean/status", (context) => {
    const job = jobs.get(context.app.store.home, jobs.keyOf("clean", context.params.id ?? ""));
    if (!job) throw notFound("clean job no longer available");
    const now = jobs.chunkProgress(job);
    return json({ ...job, ...(now?.chunks ? { chunks: now.chunks } : {}), ...(now?.eta_s !== undefined ? { eta_s: now.eta_s } : {}) });
  });
  router.post("/api/projects/{id}/clean/detect", detectRoute);
  router.post("/api/projects/{id}/clean/remove", removeRoute);
}
