// The native addon (crates/edit-native, one napi-rs `.node`): the hot paths
// that stay in Rust. This file is the addon's contract as TS types, the
// loader, and a thin wrapper that keeps these conventions on this side:
// - a native failure is a thrown Error (or rejected promise) with the Rust
//   message text, which agents read, so it's passed on untouched except that
//   presigned URLs are scrubbed out (native errors can carry them);
// - native log lines go to `diag` (native never writes edit.log itself).
//
// Until the addon is built (`just native`), and in tests, `stub.ts` stands in.

import * as fs from "node:fs";
import * as nodePath from "node:path";

import { nativeLog, scrub, warn } from "../diag.ts";
import * as gpuCard from "../gpu.ts";

import type {
  Encoders,
  ExportOptions,
  Format,
  Media,
  Plan,
  Probe,
  Rippled,
  Sections,
} from "../model.ts";

// ---------------------------------------------------------------------------
// Boundary types

export type NativeLog =
  | { level: "info" | "warn" | "error"; area: string; message: string }
  | { timing: true; area: string; name: string; ms: number; failure?: string };

/** The words a desktop window's frame is drawn with (desktop.rs `Words`). */
export type WindowWords = { title: string; menus: string[] };

export interface InitConfig {
  home: string;
  cacheDir: string;
  ffmpeg: string;
  /** The stub's (tests'): it reads media with ffprobe; the addon reads them itself (`probeInfo`). */
  ffprobe?: string;
  log: (line: NativeLog) => void;
}

/**
 * A stream as `ffprobe -show_streams -of json` gave it (the engine's probe/mod.rs `Stream::to_json`): what isn't
 * known is left out, as ffprobe left it out.
 */
export interface ProbeStream {
  index: number;
  codec_name?: string;
  profile?: string;
  codec_type: "video" | "audio" | "data" | "subtitle" | "attachment";
  width?: number;
  height?: number;
  sample_aspect_ratio?: string;
  display_aspect_ratio?: string;
  pix_fmt?: string;
  /** -99 when unknown. */
  level?: number;
  color_range?: string;
  color_space?: string;
  color_transfer?: string;
  color_primaries?: string;
  sample_rate?: string;
  channels?: number;
  channel_layout?: string;
  r_frame_rate: string;
  avg_frame_rate: string;
  time_base: string;
  start_pts?: number;
  start_time?: string;
  duration_ts?: number;
  duration?: string;
  bit_rate?: string;
  nb_frames?: string;
  disposition: { default: number; attached_pic: number };
  tags?: Record<string, string>;
  side_data_list?: { side_data_type: string; rotation?: number }[];
}

/** A file as `ffprobe -show_format -show_streams -of json` gave it. */
export interface ProbeInfo {
  streams: ProbeStream[];
  format: {
    filename: string;
    nb_streams: number;
    format_name: string;
    start_time?: string;
    duration?: string;
    size?: string;
    bit_rate?: string;
    tags?: Record<string, string>;
  };
}

/** A packet as `-show_packets` gave it: its times in seconds. */
export interface ProbePacket {
  stream: number;
  pts?: number | null;
  dts?: number | null;
  duration?: number | null;
  key: boolean;
  discard: boolean;
}

/** What a fast effect's render took (`renderFastEffect`). */
export interface FastEffectRendered {
  frames: number;
  /** Start to finish, encoding included. */
  seconds: number;
  /** See-through, so stacked (`Media::stacked_alpha`). */
  stacked: boolean;
}

/** Keyframes within `first` seconds of the first picture, or from the last at or before `from` through `until`. */
export type KeyframeSpan = { first: number } | { from: number; until: number };

/**
 * A project for native work: by reference to a revision `projectKeep` has
 * seen (renders, censor checks, plans), or as JSON (exports, whose paths
 * `cloud_media.forExport` rewrites). A reference native no longer holds throws
 * `"stale project"`; send it again as JSON (`withProject` does).
 */
export type ProjectInput = { ref: { id: string; rev: number } } | { json: string };

/** A project validated and serialized for saving (`projectPrepare`); `projectKeep` keeps it once saved. */
export interface Prepared {
  json: string;
  token: number;
}

/** A media file's cache files (the engine's media.rs CachePaths), all under `<cache>/<media key>/`. */
export interface CachePaths {
  /** Preview picture (video sources only, no sound). */
  proxy: string;
  /** Preview sound (sources with audio). */
  audio: string;
  /** Written once both preview files are complete. */
  proxyDone: string;
  thumbs: string;
  thumbsMeta: string;
  peaks: string;
  transcript: string;
  /** The light preview picture, made from the preview once it's done. */
  light: string;
}

export interface EncodedImage {
  data: Buffer;
  mime: "image/png" | "image/jpeg";
  width: number;
  height: number;
}

/** RGBA pixels, row by row. */
export interface RawImage {
  width: number;
  height: number;
  pixels: Buffer;
}

/** Removal method for `cleanVideo` (`edit-clean`). */
export type CleanMethod = "auto" | "math" | "texture" | "smooth" | "inpaint" | "keep";
/** Compute backend for `cleanVideo` (`auto` = GPU by default with CPU fallback). */
export type CleanDevice = "auto" | "gpu" | "cpu";
/** Chunk encoder profile for `cleanVideo` (`sw-x264` for cross-machine farm chunks). */
export type CleanEncoder = "hw-videotoolbox" | "hw-nvenc" | "sw-x264";

export interface CleanSpan {
  start: number;
  end: number;
  bbox: [number, number, number, number];
}

export interface CleanDetection {
  kind: "logo" | "moving_logo" | "subs" | "text";
  id: string;
  hash: string;
  text: string;
  bbox: [number, number, number, number];
  frame: [number, number];
  pixels: number[];
  spans: CleanSpan[];
}

export interface CleanDetectOutput {
  width: number;
  height: number;
  fps: number;
  duration: number;
  detections: CleanDetection[];
}

export interface CleanSmoothOptions {
  expand?: number;
  feather?: number;
  border_blur?: number;
  temporal_radius?: number;
  texture_radius?: number;
  texture_strength?: number;
}

export interface CleanRangeOverride {
  start: number;
  end: number;
  selector?: string | null;
  method: CleanMethod;
}

export interface CleanCustomRegion {
  bbox: [number, number, number, number];
  start?: number | null;
  end?: number | null;
  method?: CleanMethod | null;
  id?: string | null;
  /** Subtitles inside the box: its letters filled one by one, as a detected subtitle span's (#70). */
  subs?: boolean;
  /** A moving-logo seed: the box as it is at start, followed through the video into timed boxes (#65). */
  track?: boolean;
}

export interface CleanRemoveOptions {
  only?: string[];
  keep?: string[];
  method?: CleanMethod;
  overrides?: [string, CleanMethod][];
  range_overrides?: CleanRangeOverride[];
  custom_regions?: CleanCustomRegion[];
  smooth?: CleanSmoothOptions;
  subs_expand?: number;
  model?: string | null;
  threads?: number;
  device?: CleanDevice;
}

export interface CleanRequest {
  input: string;
  output: string;
  work_dir: string;
  detections?: CleanDetection[] | null;
  options: CleanRemoveOptions;
  chunk_seconds?: number | null;
  encoder?: CleanEncoder | null;
  /** Source seconds [from, to] the output is played at, in the order they play: only those chunks are cleaned (#61). */
  used?: [number, number][] | null;
  /** What the source is, whichever copy is read (clean.ts `chunkDirOf`): chunks are named by it, not the file's media key (#72). */
  source_id?: string | null;
}

export interface CleanStats {
  math: number;
  texture: number;
  smooth: number;
  inpaint: number;
  kept: number;
  /** The same per overlay id, so a bad pick on one box shows (#68). */
  regions?: Record<string, { math: number; texture: number; smooth: number; inpaint: number }>;
}

export interface CleanOutput {
  output: string;
  width: number;
  height: number;
  fps: number;
  duration: number;
  detections: CleanDetection[];
  stats: CleanStats;
  chunks_total: number;
  chunks_reused: number;
  chunks_cleaned: number;
  chunks_copied: number;
  /** Chunks with something to remove left as they are because no clip plays them (`CleanRequest::used`). */
  chunks_unused?: number;
  backend?: string;
  encoder?: string;
}

/** A face as shares of the picture: [x0, y0, x1, y1], its corners from the picture's top left (the engine's faces.rs). */
export type Box = [number, number, number, number];

/** A piece of text on screen: its box (as a face's) and what it says (the engine's screen_text.rs). */
export interface ScreenText {
  b: Box;
  t: string;
}

export interface RenderRequest {
  project: ProjectInput;
  frames: number[];
  maxSide: number;
  /** Agent renders go ahead of the UI's. */
  priority: "ui" | "agent";
  /** PNG, or the agent's JPEG. */
  encode: "png" | "agent";
  /** Tile the frames into one contact sheet, sized for the model's eyes (the engine's sheet.rs). */
  sheet?: SheetSpec;
}

/** A contact sheet: each cell's label, its time (seconds) when the sheet is in time (a ruler runs above each row), a budget in model tokens (sheetBudget's by default) or a fixed number across. */
export interface SheetSpec {
  labels: string[];
  times?: number[];
  budget?: number;
  columns?: number;
}

export interface MediaFramesRequest {
  media: Media;
  /** Seconds of the file. */
  start: number;
  end: number;
  count: number;
  /** These times (seconds of the file) instead of `count` evenly spaced ones (frame_picks.ts). */
  times?: number[];
  /** Model tokens for the sheet (sheetBudget's by default). */
  budget?: number;
  /** A fixed number across (else the grid drawing frames largest). */
  columns?: number;
  encode: "agent";
}

export interface ExportStart {
  project: { json: string };
  options: ExportOptions;
  plan: Plan;
  output: string;
  cacheDir: string;
  /** Media id → a local copy of its sound to mix instead of its file (a cloud original's). */
  sounds?: Record<string, string>;
  /** Stretches of cloud originals cut to this Mac, read instead of their URLs (export_excerpts.ts). */
  excerpts?: ExportExcerpt[];
  /** Media id → what it is, where the server knows it (exports.ts `contentsOf`): a chunk is reused by its picture. */
  contents?: Record<string, string>;
  /** Smooth playback's render: it doesn't take the foreground, so imports and background work run on beside it. */
  background?: boolean;
  /** Only these chunks (keys from `exportChunks`), rendered into the chunk cache; nothing joined, `output` left alone (export_farm.ts). */
  renderOnly?: string[];
}

/** An export's chunks as the engine splits it (render.rs `export_chunks`): frames `[start, end)` each, keyed by content. */
export interface ChunkPlan {
  chunks: { key: string; start: number; end: number }[];
  /** The encoder profile they're made with. */
  encoder: "hw-videotoolbox" | "hw-nvenc" | "sw-x264";
  /** Their files' extension in the chunk cache (`<cache>/render-chunks/<key>.<extension>`). */
  extension: string;
}

/** Seconds `from..to` of the cloud object `object` (its URL without the query), in `path`, whose time 0 is `from`. */
export interface ExportExcerpt {
  object: string;
  from: number;
  to: number;
  path: string;
}

export interface TrackRequest {
  path: string;
  size: [number, number];
  fps: number;
  /** Source seconds. */
  from: number;
  to: number;
  anchors: { at: number; region: [number, number, number, number] }[];
  /** Use the face detector to automatically seed and re-lock face anchors. */
  faceGuided?: boolean;
}

export interface TrackResult {
  samples: { time: number; x: number; y: number; width?: number; height?: number }[];
  lost: [number, number][];
  cuts: number[];
}

export interface LoudnessSpan {
  integrated: number;
  loudest: number;
  peak: number;
}

/** A running export (the engine's render.rs): cancel it, or wait for its file. */
export interface ExportJob {
  cancel(): void;
  /** Rejects "cancelled" after cancel(). */
  wait(): Promise<{ seconds: number; bytes: number }>;
}

export interface ExportJobClass {
  start(job: ExportStart, onProgress: (progress: number) => void): ExportJob;
}

/** The addon's API. S: sync, microseconds to a few ms; A: async; T: with progress; BG: fire and forget. */
export interface Native {
  // Lifecycle and process
  init(config: InitConfig): void; // S
  shutdown(): void; // S
  exportsEnded(withinMs: number): boolean; // S: holds the thread up to withinMs, so only on the way out
  holdLock(path: string): boolean; // S: flock, held for the life of the process
  reexec(exe: string, args: string[], env?: Record<string, string>): never; // S

  // Cache keys
  mediaKey(path: string): string; // S
  keyOf(name: string, file: string): string; // S
  mediaCache(path: string): string | null; // S
  lightPreview(source: string): string | null; // S

  // edit-core
  projectLoad(json: string): { json: string; problem?: string }; // S
  projectValidate(json: string): string | null; // S
  projectPrepare(id: string, json: string): Prepared; // S
  projectKeep(token: number, rev: number): boolean; // S
  removeTime(project: ProjectInput, start: number, end: number): { json: string; rippled: Rippled }; // S
  speedSpanHolding(
    project: ProjectInput,
    start: number,
    end: number,
    speed: number,
    hold: string[],
  ): { json: string; rippled: Rippled }; // S
  sections(project: ProjectInput): Sections; // S
  animatableParams(): Record<string, string[]>; // S
  /** The lines `text` takes in a text style (project pixels), as the renderer wraps it. */
  textLines(text: string, font: string, weight: number, size: number, tracking: number, maxWidth?: number | null): string[]; // S

  // Probing and preview making
  probe(path: string): Promise<Probe>; // A
  /** What media holds (ffprobe's answers, without ffprobe: probe.ts says which to use). */
  probeInfo(path: string, limitMs?: number | null): Promise<ProbeInfo>; // A
  probeFirstPacket(path: string, select: string): Promise<ProbePacket | null>; // A
  probePackets(path: string, select: string, limitMs?: number | null): Promise<ProbePacket[]>; // A
  probePacketsEnd(path: string, select: string, from?: number | null, limitMs?: number | null): Promise<number | null>; // A
  probeCountPackets(path: string, select: string, limitMs?: number | null): Promise<number>; // A
  probeKeyframes(path: string, span: KeyframeSpan, bestEffort: boolean, limitMs?: number | null): Promise<number[]>; // A
  probeSetup(path: string): Promise<Buffer | null>; // A
  /** A text or card effect drawn by the compositor, no browser (edit_engine::fast_effect): `spec` is its JSON. */
  renderFastEffect(spec: string, out: string, hardware: string[] | null, onProgress?: ((share: number) => void) | null): Promise<FastEffectRendered>; // A
  makePreview(
    job: { source: string; probe: Probe; paths: CachePaths; fromCloudProxy: boolean },
    onProgress: (progress: number) => void,
  ): Promise<void>; // T
  makeLightPreview(source: string, paths: CachePaths, probe: Probe): Promise<void>; // A
  makeImageThumbs(source: string, paths: CachePaths): Promise<number>; // A
  makePeaks(source: string, out: string): Promise<void>; // A
  makeCloudProxy(source: string, probe: Probe, out: string): Promise<void>; // A
  /** The Keychain (mac_media.m): a generic password read without a prompt (status -25308: an item this program isn't trusted for); kept, a new one trusting only this program; removed. */
  keychainGet(service: string, account: string): { status: number; value?: string | null }; // S
  keychainSet(service: string, account: string, value: string): number; // S
  keychainDelete(service: string, account: string): number; // S
  /** Whether this Mac smooths slow motion with VideoToolbox (macOS 15.4+). */
  smoothSupported(): boolean; // S
  /** Smooth slow motion with VideoToolbox's frame rate conversion (mac_media `smooth`); waits while an export runs. */
  smoothSlowMotion(source: string, start: number, length: number, speed: number, fps: number, maxWidth: number, maxHeight: number, bitrate: number, out: string): Promise<void>; // A
  cloudProxyBitrate(width: number, height: number): number; // S

  // Rendering and images
  renderFrames(request: RenderRequest): Promise<EncodedImage[]>; // A
  mediaFrames(request: MediaFramesRequest): Promise<{ image: EncodedImage; times: number[] }>; // A
  saveStill(media: Media, time: number, out: string): Promise<void>; // A
  composeSheet(images: RawImage[], spec: SheetSpec, encode: "png" | "agent"): Promise<EncodedImage>; // A
  bundledFont(file: string): Buffer | null; // S
  readonly SHEET_CELL: number;
  readonly SHEET_BUDGET: number;
  /** A sheet of `count` pictures' model tokens (the engine's sheet.rs `budget_for`); `fine` for small text, plates and faces. */
  sheetBudget(count: number, fine: boolean): number; // S

  // Export
  exportDefaults(): ExportOptions; // S
  exportPlan(project: ProjectInput, options: ExportOptions): { plan: Plan; fps: number; chunks?: string | null }; // S
  /** `exportPlan` on the addon's worker pool (`planOffThread` below). Missing from an addon built before Nov 21. */
  exportPlanAsync?(project: ProjectInput, options: ExportOptions): Promise<{ plan: Plan; fps: number; chunks?: string | null }>; // A
  withExtension(path: string, format: Format): string; // S
  encoders(): Promise<Encoders>; // A
  /** Whether the engine may put work on the NVIDIA card (gpu.ts: off in tests). Missing from an addon built before Dec 6. */
  gpuAllowed?(allowed: boolean): void; // S
  /** The chunks an export is made of and their encoder profile; null when it isn't made in chunks. Missing from an addon built before Nov 30. */
  exportChunks?(input: { project: { json: string }; options: ExportOptions; plan: Plan; contents?: Record<string, string> }): Promise<ChunkPlan | null>; // A
  /** The encoder profiles this machine makes chunks with, best first. Missing from an addon built before Nov 30. */
  encoderProfiles?(): Promise<string[]>; // A
  readonly ExportJob: ExportJobClass; // T

  // Sound measurement
  loudnessSpans(path: string, spans: { from: number; seconds: number }[]): Promise<LoudnessSpan[]>; // A
  loudestMoment(path: string): Promise<number>; // A
  loudnessPrepare(paths: string[]): Promise<void>; // A
  loudnessWarm(path: string): void; // BG

  // Analysis
  trackAnchors(request: TrackRequest): Promise<TrackResult>; // A
  facesDetect(source: string, size: [number, number], indexes: number[]): Promise<Record<number, Box[]>>; // A
  facesCached(source: string): Record<number, Box[]> | null; // S
  /** A picture's subject lifted out as a transparent PNG at `output` (Vision, macOS): only the one under `point` (0..1 from the top left), else every one. Its box, x0, y0, x1, y1 (0..1 from the top left). */
  subjectCutout(input: string, output: string, point?: [number, number] | null): Promise<[number, number, number, number]>; // A
  readonly FACES_RATE: number;
  screenTextDetect(source: string, size: [number, number], indexes: number[]): Promise<Record<number, ScreenText[]>>; // A
  screenTextCached(source: string): Record<number, ScreenText[]> | null; // S
  /** The words in `region` of the frames at `times` (seconds; the file's own frames at `fps`), at the file's own size: a bodycam's clock (camera_clock.ts). Missing from an addon built before it (a dev server's). */
  screenTextAt?(source: string, size: [number, number], fps: number, region: Box, times: number[]): Promise<ScreenText[][]>; // A
  readonly SCREEN_TEXT_RATE: number;
  censorIssues(project: ProjectInput, start: boolean): { issues: unknown[]; pending: string[] }; // S (+BG)
  censorWarm(path: string, read?: string | null): void; // BG
  /** Whether a person is watching a play here (playing.ts): background analysis's FFmpeg stops while one is. Missing from an addon built before it (a dev server's). */
  setPlaying?(playing: boolean): void; // S
  /** Every engine analysis of the media at `path` (its loudness) decodes `read` in its place: a pieced proxy's original. */
  analyseFrom(path: string, read?: string | null): void; // S
  /** Camera angles from 64×36 grey frames; TS does the FFmpeg read that makes them (the engine's seats.rs `scenes`). */
  seatsScenes(gray64x36: Buffer): Promise<{ scenes: [number, number, number | null][]; angles: number }>; // A (the addon answers asynchronously)
  /**
   * The laid-out size [width, height] of `text` in the bundled Geist (or `family`, a text clip's font) at `px`
   * (left-aligned, still, 2 px pad), as the renderer lays it out (edit_render::text::rasterize).
   */
  textBlock(text: string, px: number, weight: number, lineHeight: number, tracking?: number, maxWidth?: number, family?: string): [number, number]; // S

  // Overlay, subtitle, and watermark detection & chunked removal (`edit-clean`)
  cleanDetect(path: string, jobKey?: string | null, onProgress?: ((progress: number) => void) | null): Promise<CleanDetectOutput>; // A
  /** `onProgress` gets [fraction 0–1, chunks cleaned, chunks to clean]; a bare fraction from an addon built before #61. */
  cleanVideo(request: CleanRequest, jobKey?: string | null, onProgress?: ((progress: [number, number, number] | number) => void) | null): Promise<CleanOutput>; // A
  cleanCancel(jobKey: string): boolean; // S
}

// ---------------------------------------------------------------------------
// Loading

/** What `projectKeep` caches miss with: the caller sends the project again as JSON. */
export const STALE = "stale project";

let current: Native | null = null;

/**
 * The way out (serve.ts, as the process exits): running exports cancelled, `between` run (ending the FFmpeg they read
 * from), then up to `withinMs` for their threads to end, so none renders or encodes under the process's teardown.
 * Nothing when the addon was never loaded.
 */
export function quitNative(between: () => void, withinMs: number): void {
  const addon = current;
  try {
    addon?.shutdown();
  } catch (error) {
    warn("native", `on the way out: ${error instanceof Error ? error.message : String(error)}`);
  }
  between();
  try {
    if (addon !== null && !addon.exportsEnded(withinMs)) warn("export", `quitting with an export still ending after ${withinMs} ms`);
  } catch (error) {
    warn("native", `on the way out: ${error instanceof Error ? error.message : String(error)}`);
  }
}

/** The addon in use: the real one when it's found, else the stub. */
export function native(): Native {
  if (current === null) {
    const found = findAddon();
    if (found !== null) {
      current = wrap(load(found));
    } else {
      // Required lazily: the stub only exists for development and tests.
      const { createStub } = require("./stub.ts") as typeof import("./stub.ts");
      current = wrap(createStub());
      warn(
        "native",
        "the native addon wasn't found (beside the binary, or crates/edit-native built with napi): running on the stub, which renders, exports and measures nothing",
      );
    }
    current.gpuAllowed?.(gpuCard.hooks.allowed);
  }
  return current;
}

// The engine hears whether it may use the card as tests turn it on and off, and is asked again whether NVENC answers
// once the card is back (gpu.ts).
gpuCard.hooks.tellEngine = (allowed) => current?.gpuAllowed?.(allowed);
gpuCard.hooks.learn = () => void encodersListed();

/** Puts `impl` in place of the addon (tests, the stub). Returns what was there. */
export function useNative(impl: Native | null): Native | null {
  const before = current;
  current = impl;
  return before;
}

/** Whether the real addon is loaded (not the stub). */
export function isReal(): boolean {
  return current !== null && (current as { stub?: boolean }).stub !== true;
}

/**
 * Starts the addon: its log lines go to diag (scrubbed there) and its caches
 * live under `cacheDir`.
 */
export function initNative(config: Omit<InitConfig, "log">): Native {
  const addon = native();
  addon.init({ ...config, log: nativeLog });
  return addon;
}

/** Where the addon is: beside the binary or in the dev tree. */
export function findAddon(): string | null {
  // napi's `--platform` names: darwin-arm64, darwin-x64, linux-x64-gnu (WSL).
  const platform = `${process.platform}-${process.arch}`;
  const names = [`edit-native.${platform}.node`, `edit-native.${platform}-gnu.node`, "edit-native.node"];
  const dirs = [
    nodePath.dirname(process.execPath),
    // apps/server/src/native → crates/edit-native (dev: `napi build --platform`).
    nodePath.join(import.meta.dir, "../../../../crates/edit-native"),
  ];
  for (const dir of dirs) {
    for (const name of names) {
      const candidate = nodePath.join(dir, name);
      if (fs.existsSync(candidate)) return candidate;
    }
  }
  return null;
}

function load(path: string): Native {
  return require(path) as Native;
}

/**
 * The addon with the conventions above applied on this side: every function's
 * error has presigned URLs scrubbed out (its text otherwise as native wrote it).
 */
/** A native call that keeps the server's thread this long before it returns is said in the log. */
const NATIVE_KEPT_MS = 250;

export function wrap(raw: Native): Native {
  const scrubbed = (error: unknown): unknown => {
    if (error instanceof Error) {
      const message = scrub(error.message);
      if (message !== error.message) {
        const clean = new Error(message);
        clean.name = error.name;
        return clean;
      }
    }
    return error;
  };
  const out: Record<string, unknown> = {};
  for (const key of Object.keys(raw) as (keyof Native)[]) {
    const value = raw[key];
    if (typeof value !== "function" || key === "ExportJob") {
      out[key] = value;
      continue;
    }
    const fn = value as (...args: unknown[]) => unknown;
    out[key] = (...args: unknown[]) => {
      // What it does before it returns runs on the server's one thread (all of a synchronous call, the start of an
      // asynchronous one): said when it kept it (thread.ts; Nov 20: holds of the thread named nothing).
      const began = performance.now();
      try {
        const result = fn.apply(raw, args);
        const kept = performance.now() - began;
        if (kept >= NATIVE_KEPT_MS) warn("thread", `native ${key} kept the server's thread for ${Math.round(kept)} ms`);
        if (result instanceof Promise) {
          return result.catch((error: unknown) => {
            throw scrubbed(error);
          });
        }
        return result;
      } catch (error) {
        throw scrubbed(error);
      }
    };
  }
  return out as unknown as Native;
}

/**
 * Runs native work on a project by reference, re-sending it as JSON when the
 * addon no longer holds that revision (`"stale project"`).
 */
export function withProject<T>(
  id: string,
  rev: number,
  json: () => string,
  work: (project: ProjectInput) => T,
): T {
  try {
    return work({ ref: { id, rev } });
  } catch (error) {
    if (error instanceof Error && error.message === STALE) return work({ json: json() });
    throw error;
  }
}

/**
 * `exportPlan` off the server's one thread: a plan sent as JSON reads the whole project again, and a process's first
 * plan runs FFmpeg to list its encoders (0.7 s on mandalorian, Nov 21), all on the thread that asks; a long edit's
 * render or beneath held it for that. With an addon built before `exportPlanAsync` (Nov 21; delete this fallback once
 * every build has it): the encoders are listed off the thread first (`encoders`, kept for the process), then the
 * plan is made here as before.
 */
export async function planOffThread(project: ProjectInput, options: ExportOptions): Promise<{ plan: Plan; fps: number; chunks?: string | null }> {
  const addon = native();
  if (typeof addon.exportPlanAsync === "function") return addon.exportPlanAsync(project, options);
  await encodersListed();
  return addon.exportPlan(project, options);
}

/**
 * The encoders listed off the server's thread (`encoders`: FFmpeg run on the addon's pool, kept for the process), so a
 * synchronous `exportPlan` after it never runs FFmpeg on the thread (Nov 21: the first plan of a process did, 0.7 s on
 * mandalorian). Its listing failing is the plan's to say: it lists them itself.
 */
export async function encodersListed(): Promise<void> {
  if (learning !== null) return learning;
  learning = Promise.resolve(native().encoders?.())
    .then((found) => {
      // Whether NVENC answers here, for the card's slots (gpu.ts `video`): the engine's own check, with its hard end.
      if (found !== undefined) gpuCard.hooks.nvenc = found.nvenc;
    })
    .catch(() => {})
    .finally(() => {
      learning = null;
    });
  return learning;
}
let learning: Promise<void> | null = null;

/** `withProject` for async work. */
export async function withProjectAsync<T>(
  id: string,
  rev: number,
  json: () => string,
  work: (project: ProjectInput) => Promise<T>,
): Promise<T> {
  try {
    return await work({ ref: { id, rev } });
  } catch (error) {
    if (error instanceof Error && error.message === STALE) return work({ json: json() });
    throw error;
  }
}
