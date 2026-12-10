// The end-of-turn picture check (#136): a bounded look at the rendered frames themselves, beside the audit's
// timeline-data checks. Up to eight three-frame windows are drawn small (six spread through the edit plus the
// middles of coded graphics), read to grey pixels by FFmpeg in one subprocess, and checked for fully black frames,
// large black rectangles, thin black edge bars and a middle frame that pops away from two near-identical neighbours.
// The scan runs in the background and is keyed by everything picture-bearing in the project; while it runs the audit
// says the picture check is pending, exactly as it does for footage reads. Windows in a transition, fade, cut or
// deliberate black-with-type design are not scanned at all, nor are the edit's first and last seconds. A dark finding
// is reported only after the source frame under it has been decoded small and compared through the clip's transform:
// night footage, dark rooms and source vignettes explain themselves; black the source doesn't cover stays a finding.
// It samples rather than scrubbing every frame, so a defect between windows can still be missed; full-frame source
// advertisement cards and empty tiles inside arbitrary HTML graphics have no cheap deterministic signal here and are
// not claimed.

import { createHash } from "node:crypto";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

import * as addons from "./addons.ts";
import type { App } from "./app.ts";
import * as diag from "./diag.ts";
import * as effectFrames from "./effect_frames.ts";
import type { Clip, Media, Project } from "./model.ts";
import { isReal, native } from "./native/index.ts";
import { clipEnd, duration as durationOf, mediaOf, trackOf } from "./project.ts";
import { jsonForSerde, round } from "./rust.ts";
import { stableStringify } from "./stable.ts";
import * as tools from "./tools.ts";
import * as transitions from "./transitions.ts";

type VideoClip = Extract<Clip, { type: "video" }>;

/** Rendered-frame windows sampled per scan; three frames each, so a one-frame pop can be seen against its neighbours. */
const WINDOWS = 8;
const GRAPHIC_WINDOWS = 4;
/** Grey analysis size. Small enough for a fast scan, big enough for bars and rectangles. */
const READ_WIDE = 160;
/** A pixel under this (of 255) is black. */
const BLACK = 14;
/** A frame this dark nearly everywhere is a black frame. */
const BLACK_FRAME_MEAN = 7;
const BLACK_FRAME_SHARE = 0.985;
/** A black rectangle covering at least this share of the frame is a defect. */
const BLACK_AREA_SHARE = 0.16;
/** An edge run of black rows or columns up to this share of the frame is a bar; thicker is a dark picture or crop. */
const BAR_MOST = 0.14;
/** Scanning never takes longer than this; the wait names what ends it (the FFmpeg read of the sampled frames). */
const SCAN_TIMEOUT_MS = 60_000;

interface ScanWindow {
  frames: [number, number, number];
  graphic: boolean;
}

interface GrayFrame {
  frame: number;
  pixels: Uint8Array;
  mean: number;
  darkShare: number;
}

interface ScanEntry {
  signature: string;
  promise: Promise<Record<string, unknown>[]>;
  issues: Record<string, unknown>[] | null;
  failedAt?: number;
}

const scans = new Map<string, ScanEntry>();

/** A key of everything that changes what the timeline draws (sound-only edits don't start another scan). */
export function signature(project: Project): string {
  const media = new Map(project.media.map((one) => [one.id, one]));
  const picture = project.clips.filter((clip) => clip.type !== "audio");
  const used = new Set(picture.flatMap((clip) => ("media" in clip && typeof clip.media === "string" ? [clip.media] : [])));
  const key = stableStringify({
    settings: project.settings,
    tracks: project.tracks.map((track) => ({ id: track.id, hidden: track.hidden === true, kind: track.kind })),
    clips: picture,
    media: [...used].sort().map((id) => {
      const one = media.get(id);
      return one === undefined
        ? { id }
        : { id, path: one.path, kind: one.kind, duration: one.duration, width: one.width, height: one.height, effect: one.effect ?? null, effect_key: one.effect_key ?? null, stacked_alpha: one.stacked_alpha ?? null, masks: one.masks ?? null };
    }),
  });
  return createHash("sha256").update(key).digest("hex").slice(0, 24);
}

/** A keyframed number at a clip-local frame, linearly between keys (close enough for opacity gates). */
function keyAt(keys: { frame: number; value: number; ease?: string }[] | undefined, frame: number, still: number): number {
  if (keys === undefined || keys.length === 0) return still;
  if (frame <= keys[0]!.frame) return keys[0]!.value;
  for (let index = 1; index < keys.length; index++) {
    const [a, b] = [keys[index - 1]!, keys[index]!];
    if (frame <= b.frame) {
      if (a.ease === "hold") return a.value;
      return a.value + ((b.value - a.value) * (frame - a.frame)) / Math.max(b.frame - a.frame, 1);
    }
  }
  return keys[keys.length - 1]!.value;
}

/** A picture clip's opacity at a timeline frame: its keyframes and the renderer's whole-frame fade in/out. */
function opacityAt(clip: Clip, frame: number): number {
  if (!("opacity" in clip)) return 1;
  const local = frame - clip.start;
  let opacity = keyAt(clip.keyframes?.opacity, local, clip.opacity ?? 1);
  if (clip.fade_in > 0) opacity = Math.min(opacity, Math.max(0, Math.min(1, (local + 1) / (clip.fade_in + 1))));
  if (clip.fade_out > 0) opacity = Math.min(opacity, Math.max(0, Math.min(1, (clip.duration - local) / (clip.fade_out + 1))));
  return opacity;
}

/** Whether a video clip fills essentially the whole frame at rest. */
function fillsFrame(project: Project, clip: VideoClip, media: Media): boolean {
  if (clip.opacity < 0.9 || media.width <= 0 || media.height <= 0) return false;
  const { width: W, height: H } = project.settings;
  const fit = Math.min(W / Math.max(media.width, 1), H / Math.max(media.height, 1));
  const [w, h] = [media.width * fit * clip.transform.scale, media.height * fit * clip.transform.scale];
  const [cx, cy] = [W / 2 + clip.transform.x, H / 2 + clip.transform.y];
  return cx - w / 2 <= W * 0.02 && cx + w / 2 >= W * 0.98 && cy - h / 2 <= H * 0.02 && cy + h / 2 >= H * 0.98;
}

/** The longest stretch of at least three frames inside `[from,to)` where `clip` is opaque normal-blended picture. */
function opaqueOverlap(clip: VideoClip, from: number, to: number): [number, number] | null {
  if (clip.blend !== undefined && clip.blend !== "normal") return null;
  let best: [number, number] | null = null;
  let start: number | null = null;
  for (let frame = from; frame <= to; frame++) {
    const opaque = frame < to && opacityAt(clip, frame) >= 0.9;
    if (opaque && start === null) start = frame;
    if (!opaque && start !== null) {
      if (frame - start >= 3 && (best === null || frame - start > best[1] - best[0])) best = [start, frame];
      start = null;
    }
  }
  return best;
}

/**
 * Timeline-data checks that cost no render: a graphic or text clip invisible because full-frame footage overlaps it
 * on a track above (`graphic_under_footage`), and non-subtitle text below the hard floor for readable type
 * (`small_text`; the courtroom add-on's higher minimum stays its own check). Track order is the renderer's: later
 * tracks draw over earlier ones.
 */
export function timelineIssues(project: Project): Record<string, unknown>[] {
  const out: Record<string, unknown>[] = [];
  const order = new Map(project.tracks.map((track, index) => [track.id, index]));
  const visible = (id: string) => trackOf(project, id)?.hidden !== true;
  const footage = project.clips.filter((clip): clip is VideoClip => {
    if (clip.type !== "video" || !visible(clip.track)) return false;
    const media = mediaOf(project, clip.media);
    return media !== undefined && media.kind === "video" && typeof media.effect !== "string" && fillsFrame(project, clip, media);
  });
  for (const clip of project.clips) {
    if (!visible(clip.track)) continue;
    const graphic = clip.type === "text" || (clip.type === "video" && typeof mediaOf(project, clip.media)?.effect === "string");
    if (!graphic) continue;
    const level = order.get(clip.track) ?? 0;
    // Only the stretch where the covering picture is really opaque counts. A dissolve or fade over a graphic is
    // meant to show it through; opacity keys below 0.9 and the renderer's fade-in/out frames are not a cover.
    let covered: { clip: VideoClip; overlap: [number, number] } | null = null;
    for (const under of footage) {
      if ((order.get(under.track) ?? 0) <= level || under.start >= clipEnd(clip) || clip.start >= clipEnd(under)) continue;
      const overlap = opaqueOverlap(under, Math.max(clip.start, under.start), Math.min(clipEnd(clip), clipEnd(under)));
      if (overlap !== null) {
        covered = { clip: under, overlap };
        break;
      }
    }
    if (covered !== null) {
      const [start, end] = covered.overlap;
      out.push({
        kind: "graphic_under_footage",
        clip: clip.id,
        over: covered.clip.id,
        start,
        end,
        fix: "move the graphic or text onto a track above the footage (or the footage below it): it is behind an opaque full-frame picture here, so nobody can see it",
      });
    }
  }
  // A hard floor for every edit, not a house-style minimum: type under 20 px at 1080p is unreadably small wherever
  // it appears. Subtitles, captions and desktop window text have their own sizes and checks.
  const scale1080 = project.settings.height / 1080;
  for (const clip of addons.has(project, "courtroom-text") ? [] : project.clips) {
    if (clip.type !== "text" || !visible(clip.track)) continue;
    if (trackOf(project, clip.track)?.subtitles === true || /^(Subtitle|Caption|Desktop profile)/u.test(clip.name ?? "")) continue;
    const zoom = Math.min(clip.transform.scale ?? 1, ...(clip.keyframes?.scale ?? []).map((key) => key.value));
    const size = (clip.style.size * zoom) / scale1080;
    if (size < 20) {
      out.push({ kind: "small_text", clip: clip.id, start: clip.start, size: round(size), at_least: 20, text: clip.text.slice(0, 40), fix: "make the text larger (at least 20 px at 1080p after its scale), or remove it if it isn't meant to be read" });
    }
  }
  return out;
}

/** The three-frame windows sampled across the timeline and at graphic middles. */
export function sampleWindows(project: Project): ScanWindow[] {
  const total = durationOf(project);
  if (total < 3) return [];
  const baseCount = WINDOWS - Math.min(GRAPHIC_WINDOWS, project.media.filter((media) => typeof media.effect === "string").length);
  const centres: { frame: number; graphic: boolean }[] = [];
  for (let index = 0; index < baseCount; index++) {
    centres.push({ frame: Math.max(1, Math.min(total - 2, Math.floor(((index + 0.5) * total) / baseCount))), graphic: false });
  }
  const graphics = project.clips.filter((clip) => clip.type === "video" && typeof mediaOf(project, clip.media)?.effect === "string").sort((a, b) => a.start - b.start);
  const step = Math.max(1, Math.ceil(graphics.length / GRAPHIC_WINDOWS));
  for (let index = 0; index < graphics.length && centres.filter((one) => one.graphic).length < GRAPHIC_WINDOWS; index += step) {
    const clip = graphics[index]!;
    const middle = Math.max(1, Math.min(total - 2, clip.start + Math.floor(clip.duration / 2)));
    if (centres.some((one) => Math.abs(one.frame - middle) < 3)) continue;
    centres.push({ frame: middle, graphic: true });
  }
  return centres.slice(0, WINDOWS).map((one) => ({ frames: [Math.max(0, one.frame - 1), one.frame, Math.min(total - 1, one.frame + 1)], graphic: one.graphic }));
}

/** Transition and deliberately flashed/darkened kinds whose frames are never picture defects. */
const INTENTIONAL_TRANSITIONS = new Set(["drop", "flash", "red_flash", "dip", "light_leak", "burn", "shutter", "dissolve", "glitch", "whip"]);
const HOUSE_TRANSITION = /^(opening dip|dip|flash|red flash|light leak|bridge flash|drop|vertical drop|dissolve(?:\s·|\b))/iu;

function transitionClip(project: Project, clip: Clip): boolean {
  if (HOUSE_TRANSITION.test((clip.name ?? "").trim())) return true;
  return transitions.kindsOf(project, clip, () => null).some((kind) => INTENTIONAL_TRANSITIONS.has(kind));
}

function overlaps(a0: number, a1: number, b0: number, b1: number): boolean {
  return a0 < b1 && b0 < a1;
}

/** Whether fading or opacity animation in `clip` touches the frame range. */
function fadingInRange(clip: Clip, from: number, to: number): boolean {
  if (clip.fade_in > 0 && overlaps(from, to, clip.start, clip.start + clip.fade_in + 1)) return true;
  if (clip.fade_out > 0 && overlaps(from, to, clipEnd(clip) - clip.fade_out - 1, clipEnd(clip))) return true;
  const keys = clip.keyframes?.opacity;
  if (keys === undefined || keys.length < 2 || !overlaps(from, to, clip.start + keys[0]!.frame, clip.start + keys[keys.length - 1]!.frame + 1)) return false;
  const local0 = Math.max(0, from - clip.start);
  const local1 = Math.min(clip.duration - 1, Math.max(local0, to - 1 - clip.start));
  const a = keyAt(keys, local0, "opacity" in clip ? clip.opacity : 1);
  const b = keyAt(keys, (local0 + local1) / 2, "opacity" in clip ? clip.opacity : 1);
  const c = keyAt(keys, local1, "opacity" in clip ? clip.opacity : 1);
  return Math.max(a, b, c) - Math.min(a, b, c) > 0.02;
}

/** A dark design at this frame: opaque black or a darkening adjustment with words intentionally over it. */
function blackDesignAt(project: Project, frame: number): boolean {
  const shown = (clip: Clip) => trackOf(project, clip.track)?.hidden !== true && frame >= clip.start && frame < clipEnd(clip);
  const words = project.clips.some((clip) => clip.type === "text" && shown(clip) && opacityAt(clip, frame) > 0.2);
  if (!words) return false;
  return project.clips.some((clip) => {
    if (!shown(clip) || opacityAt(clip, frame) < 0.5) return false;
    if (clip.type === "solid") return Math.max(clip.fill[0], clip.fill[1], clip.fill[2]) <= 0.06 && clip.fill[3] >= 0.9;
    if (clip.type === "adjustment") {
      const exposure = Math.min(clip.grade.exposure ?? 0, ...(clip.keyframes?.exposure ?? []).map((key) => key.value));
      const vignette = Math.max(clip.grade.vignette ?? 0, ...(clip.keyframes?.vignette ?? []).map((key) => key.value));
      return exposure <= -0.45 || vignette >= 0.35;
    }
    return false;
  });
}

/**
 * Whether a sampled window is an intentional black/flash/cut rather than evidence of a defect. These windows are
 * not scanned: a correct transition, opening/closing fade, deliberate black card with type, or a cut/graphic edge
 * would otherwise pay an agent turn to “fix” intentional picture.
 */
export function windowSkipped(project: Project, window: ScanWindow): boolean {
  const [from, middle, to] = window.frames;
  const total = durationOf(project);
  const fps = Math.max(project.settings.fps || 30, 1);
  if (from <= fps || to >= total - fps) return true;
  // A cut or a graphic appearing/going at the middle frame is not a one-frame pop.
  for (const clip of project.clips) {
    if (clip.type === "audio" || trackOf(project, clip.track)?.hidden === true) continue;
    if (Math.abs(clip.start - middle) <= 1 || Math.abs(clipEnd(clip) - middle) <= 1) return true;
  }
  for (const clip of project.clips) {
    if (clip.type === "audio" || trackOf(project, clip.track)?.hidden === true || !overlaps(from, to + 1, clip.start, clipEnd(clip))) continue;
    if (transitionClip(project, clip) || fadingInRange(clip, from, to + 1)) return true;
  }
  return blackDesignAt(project, middle);
}

/** The sampled windows worth scanning after intentional black, flash and cut moments are removed. */
export function windowsToScan(project: Project, windows: ScanWindow[] = sampleWindows(project)): ScanWindow[] {
  return windows.filter((window) => !windowSkipped(project, window));
}

/** Media names under the sampled frames: what the end-of-turn check waits on. */
function sampledMedia(project: Project, windows: ScanWindow[]): string[] {
  const frames = new Set(windows.flatMap((window) => window.frames));
  const names = new Set<string>();
  for (const clip of project.clips) {
    if (clip.type !== "video" || ![...frames].some((frame) => frame >= clip.start && frame < clipEnd(clip))) continue;
    const media = mediaOf(project, clip.media);
    if (media !== undefined) names.add(media.name);
  }
  return [...names].sort().slice(0, 8);
}

/** Statistics of one grey frame. */
function measure(frame: number, pixels: Uint8Array): GrayFrame {
  let sum = 0;
  let dark = 0;
  for (const pixel of pixels) {
    sum += pixel;
    if (pixel < BLACK) dark++;
  }
  return { frame, pixels, mean: sum / Math.max(pixels.length, 1), darkShare: dark / Math.max(pixels.length, 1) };
}

/** The share of pixels differing by more than 35/255 between two same-sized grey frames. */
export function frameDifference(a: Uint8Array, b: Uint8Array): number {
  const count = Math.min(a.length, b.length);
  if (count === 0) return 0;
  let changed = 0;
  for (let index = 0; index < count; index++) if (Math.abs(a[index]! - b[index]!) > 35) changed++;
  return changed / count;
}

/** The longest run of dark edge rows/columns as a share of width/height, and which side. */
export function edgeBar(pixels: Uint8Array, width: number, height: number): { side: "left" | "right" | "top" | "bottom"; share: number } | null {
  // Black or a flat dark grey, either one a bar's hard edge. A little variance allows encoder noise, not picture.
  const flat = (values: number[]): boolean => {
    const mean = values.reduce((sum, value) => sum + value, 0) / Math.max(values.length, 1);
    if (mean >= 95) return false;
    const variance = values.reduce((sum, value) => sum + (value - mean) * (value - mean), 0) / Math.max(values.length, 1);
    return variance < 120;
  };
  const darkRow = (y: number) => flat(Array.from({ length: width }, (_, x) => pixels[y * width + x]!));
  const darkColumn = (x: number) => flat(Array.from({ length: height }, (_, y) => pixels[y * width + x]!));
  const run = (count: number, edge: (index: number) => boolean) => {
    let n = 0;
    while (n < count && edge(n)) n++;
    return n;
  };
  const found = [
    { side: "left" as const, share: run(width, darkColumn) / width },
    { side: "right" as const, share: run(width, (n) => darkColumn(width - 1 - n)) / width },
    { side: "top" as const, share: run(height, darkRow) / height },
    { side: "bottom" as const, share: run(height, (n) => darkRow(height - 1 - n)) / height },
  ].filter((one) => one.share > 0.002 && one.share <= BAR_MOST + 1e-9);
  found.sort((a, b) => b.share - a.share);
  return found[0] ?? null;
}

/** The largest rectangular-ish contiguous black area, as its share and bounding box shares. */
export function blackArea(pixels: Uint8Array, width: number, height: number): { share: number; width: number; height: number; fill: number; x: number; y: number } | null {
  const seen = new Uint8Array(pixels.length);
  let best: { share: number; width: number; height: number; fill: number; x: number; y: number } | null = null;
  for (let at = 0; at < pixels.length; at++) {
    if (seen[at] === 1 || pixels[at]! >= BLACK) continue;
    let count = 0;
    let [x0, y0, x1, y1] = [width, height, 0, 0];
    const stack = [at];
    seen[at] = 1;
    while (stack.length > 0) {
      const own = stack.pop()!;
      const x = own % width;
      const y = Math.floor(own / width);
      count++;
      x0 = Math.min(x0, x); x1 = Math.max(x1, x);
      y0 = Math.min(y0, y); y1 = Math.max(y1, y);
      for (const next of [own - 1, own + 1, own - width, own + width]) {
        if (next < 0 || next >= pixels.length || seen[next] === 1 || pixels[next]! >= BLACK) continue;
        // No wrapping around a row for left/right neighbours.
        if ((next === own - 1 || next === own + 1) && Math.floor(next / width) !== y) continue;
        seen[next] = 1;
        stack.push(next);
      }
    }
    const [w, h] = [x1 - x0 + 1, y1 - y0 + 1];
    const box = w * h;
    const share = count / pixels.length;
    const fill = count / Math.max(box, 1);
    if (share >= BLACK_AREA_SHARE && fill >= 0.72 && w / width >= 0.18 && h / height >= 0.18 && (best === null || share > best.share)) {
      best = { share, width: w / width, height: h / height, fill, x: x0 / width, y: y0 / height };
    }
  }
  return best;
}

/** A normalized output region (`x0`..`x1`, `y0`..`y1`, 0..1) a pixel finding covers. */
export interface Region {
  x0: number;
  y0: number;
  x1: number;
  y1: number;
}

/** One rendered-pixel candidate before dark source frames are compared away. */
export interface PixelFinding {
  kind: "rendered_black_frame" | "rendered_black_area" | "rendered_edge_bar";
  frame: number;
  region: Region;
  mean: number;
  darkShare: number;
  share?: number;
  side?: "left" | "right" | "top" | "bottom";
}

function regionStats(pixels: Uint8Array, width: number, height: number, region: Region): { mean: number; darkShare: number } {
  const x0 = Math.max(0, Math.floor(region.x0 * width));
  const x1 = Math.min(width, Math.ceil(region.x1 * width));
  const y0 = Math.max(0, Math.floor(region.y0 * height));
  const y1 = Math.min(height, Math.ceil(region.y1 * height));
  let sum = 0;
  let dark = 0;
  let count = 0;
  for (let y = y0; y < y1; y++) for (let x = x0; x < x1; x++) {
    const pixel = pixels[y * width + x]!;
    sum += pixel;
    if (pixel < BLACK) dark++;
    count++;
  }
  return { mean: sum / Math.max(count, 1), darkShare: dark / Math.max(count, 1) };
}

/** Every black-frame/black-area/edge-bar candidate in the sampled frames, before source comparison. */
export function pixelFindings(frames: GrayFrame[], width: number, height: number): PixelFinding[] {
  const out: PixelFinding[] = [];
  const full = { x0: 0, y0: 0, x1: 1, y1: 1 };
  for (const one of frames) {
    if (one.mean < BLACK_FRAME_MEAN && one.darkShare >= BLACK_FRAME_SHARE) {
      out.push({ kind: "rendered_black_frame", frame: one.frame, region: full, mean: one.mean, darkShare: one.darkShare });
      continue;
    }
    const area = blackArea(one.pixels, width, height);
    if (area !== null) {
      const region = { x0: area.x, y0: area.y, x1: area.x + area.width, y1: area.y + area.height };
      const stats = regionStats(one.pixels, width, height, region);
      out.push({ kind: "rendered_black_area", frame: one.frame, region, mean: stats.mean, darkShare: stats.darkShare, share: area.share });
    }
    const bar = edgeBar(one.pixels, width, height);
    if (bar !== null) {
      const region: Region =
        bar.side === "left" ? { x0: 0, y0: 0, x1: bar.share, y1: 1 }
        : bar.side === "right" ? { x0: 1 - bar.share, y0: 0, x1: 1, y1: 1 }
        : bar.side === "top" ? { x0: 0, y0: 0, x1: 1, y1: bar.share }
        : { x0: 0, y0: 1 - bar.share, x1: 1, y1: 1 };
      out.push({ kind: "rendered_edge_bar", frame: one.frame, region, mean: regionStats(one.pixels, width, height, region).mean, darkShare: regionStats(one.pixels, width, height, region).darkShare, side: bar.side });
    }
  }
  return out;
}

/** Audit issues grouped from per-frame pixel candidates. */
export function groupPixelFindings(found: PixelFinding[]): Record<string, unknown>[] {
  const out: Record<string, unknown>[] = [];
  const black = found.filter((one) => one.kind === "rendered_black_frame");
  if (black.length > 0) {
    out.push({
      kind: "rendered_black_frame",
      start: black[0]!.frame,
      frames: black.map((one) => one.frame).slice(0, 12),
      count: black.length,
      fix: "look at the frame and the timeline there: fill the gap with the neighbouring shot or remove it; if it is a transition, keep it above black rather than fully black",
    });
  }
  const areas = found.filter((one) => one.kind === "rendered_black_area");
  if (areas.length > 0) {
    const largest = areas.reduce((a, b) => ((a.share ?? 0) > (b.share ?? 0) ? a : b));
    out.push({
      kind: "rendered_black_area",
      start: largest.frame,
      frames: areas.map((one) => one.frame).slice(0, 12),
      count: areas.length,
      share: round((largest.share ?? 0) * 100) / 100,
      fix: "a large hard black rectangle covers the rendered picture: look at the frame, find the tile, blur, placeholder or uncovered gap causing it, and replace or remove it",
    });
  }
  const bars = found.filter((one) => one.kind === "rendered_edge_bar");
  if (bars.length > 0) {
    const first = bars[0]!;
    out.push({
      kind: "rendered_edge_bar",
      start: first.frame,
      side: first.side,
      frames: bars.map((one) => one.frame).slice(0, 12),
      count: bars.length,
      fix: "the rendered frame has a thin black edge bar: fill the frame (fill_frame) or crop/scale the picture causing it rather than leaving the bar",
    });
  }
  return out;
}

/** Pop candidates in the already filtered windows. */
function popIssues(frames: GrayFrame[], windows: ScanWindow[]): Record<string, unknown>[] {
  const out: Record<string, unknown>[] = [];
  const byFrame = new Map(frames.map((one) => [one.frame, one]));
  for (const window of windows) {
    const [a, b, c] = window.frames.map((frame) => byFrame.get(frame));
    if (a === undefined || b === undefined || c === undefined || a.frame === b.frame || b.frame === c.frame || a.frame === c.frame) continue;
    const before = frameDifference(a.pixels, b.pixels);
    const after = frameDifference(b.pixels, c.pixels);
    const across = frameDifference(a.pixels, c.pixels);
    // One frame unlike both neighbours, while the neighbours resemble each other: a pop/flicker, not a cut or camera move.
    if (Math.min(before, after) > 0.08 && Math.min(before, after) > Math.max(0.03, across * 2.5)) {
      out.push({
        kind: "rendered_frame_pop",
        start: b.frame,
        before: round(before * 100) / 100,
        after: round(after * 100) / 100,
        neighbours: round(across * 100) / 100,
        fix: "one rendered frame flickers away from the frames on both sides: look there and fix the graphic or effect frame (often a missing tile, font or first/last-frame state), never export the single-frame pop",
      });
    }
  }
  return out;
}

/** Raw scan candidates, separated so source darkness can remove pixel findings before they are grouped. */
export function scanCandidates(frames: GrayFrame[], width: number, height: number, windows: ScanWindow[]): { pixel: PixelFinding[]; pops: Record<string, unknown>[] } {
  return { pixel: pixelFindings(frames, width, height), pops: popIssues(frames, windows) };
}

/** Turns the sampled grey frames into audit issues, without source comparison (exported for the pixel tests). */
export function scanIssues(frames: GrayFrame[], width: number, height: number, windows: ScanWindow[]): Record<string, unknown>[] {
  const found = scanCandidates(frames, width, height, windows);
  return [...groupPixelFindings(found.pixel), ...found.pops];
}

/** A source frame decoded to grey pixels for comparison. */
export interface SourceFrame {
  pixels: Uint8Array;
  width: number;
  height: number;
}

type SourceReader = (media: Media, time: number) => Promise<SourceFrame | null>;

/** Decode one source frame to small grey pixels, off the server thread. Used only for frames already flagged. */
async function readSourceFrame(media: Media, time: number): Promise<SourceFrame | null> {
  const width = READ_WIDE;
  const height = Math.max(2, Math.round((READ_WIDE * Math.max(media.height, 1)) / Math.max(media.width, 1)));
  const at = media.kind === "image" ? 0 : Math.max(0, time);
  try {
    const raw = await tools.run(
      [tools.ffmpeg(), "-hide_banner", "-nostdin", "-v", "error", "-ss", at.toFixed(3), "-i", media.path, "-frames:v", "1", "-vf", `scale=${width}:${height},format=gray`, "-f", "rawvideo", "-"],
      { timeoutMs: 10_000, background: true },
    );
    if (raw.byteLength < width * height) return null;
    return { pixels: new Uint8Array(raw.buffer, raw.byteOffset, width * height), width, height };
  } catch {
    return null;
  }
}

/** The topmost ordinary footage/picture clip visible at `frame` (coded graphics themselves have no source to compare). */
function sourceClipAt(project: Project, frame: number): VideoClip | null {
  const order = new Map(project.tracks.map((track, index) => [track.id, index]));
  let best: { clip: VideoClip; level: number; index: number } | null = null;
  for (const [index, clip] of project.clips.entries()) {
    if (clip.type !== "video" || frame < clip.start || frame >= clipEnd(clip) || trackOf(project, clip.track)?.hidden === true || opacityAt(clip, frame) <= 0.05) continue;
    const media = mediaOf(project, clip.media);
    if (media === undefined || (media.kind !== "video" && media.kind !== "image") || typeof media.effect === "string" || media.width <= 0 || media.height <= 0) continue;
    const level = order.get(clip.track) ?? 0;
    if (best === null || level > best.level || (level === best.level && index > best.index)) best = { clip, level, index };
  }
  return best?.clip ?? null;
}

/**
 * Drop pixel findings whose dark pixels are simply the dark source picture at that place. Output pixels are mapped
 * back through the topmost ordinary clip's fit, scale, x/y, rotation and crop; where that inverse mapping leaves
 * the source, the black really is uncovered and stays a finding. Shake is ignored: it is deliberately noisy, and
 * this is a false-positive gate, not a renderer.
 */
export async function filterSourceDark(project: Project, found: PixelFinding[], reader: SourceReader = readSourceFrame): Promise<PixelFinding[]> {
  if (found.length === 0) return found;
  const { width: W, height: H, fps } = project.settings;
  const cache = new Map<string, Promise<SourceFrame | null>>();
  const read = (media: Media, time: number) => {
    const key = `${media.id}/${Math.round(time * 25)}`;
    if (!cache.has(key)) cache.set(key, reader(media, time));
    return cache.get(key)!;
  };
  /** Whether the source picture at this finding is dark enough to explain it (so it is not a defect). */
  const sourceExplains = async (one: PixelFinding): Promise<boolean> => {
    const clip = sourceClipAt(project, one.frame);
    if (clip === null) return false;
    const media = mediaOf(project, clip.media)!;
    const local = one.frame - clip.start;
    const sourceTime = clip.source_in + (local / Math.max(fps, 1)) * Math.max(clip.speed, 0.05);
    const source = await read(media, sourceTime);
    if (source === null) return false;
    const fit = Math.min(W / Math.max(media.width, 1), H / Math.max(media.height, 1));
    const scale = Math.max(keyAt(clip.keyframes?.scale, local, clip.transform.scale ?? 1), 0.01);
    const tx = keyAt(clip.keyframes?.x, local, clip.transform.x ?? 0);
    const ty = keyAt(clip.keyframes?.y, local, clip.transform.y ?? 0);
    const rotation = (keyAt(clip.keyframes?.rotation, local, clip.transform.rotation ?? 0) * Math.PI) / 180;
    const crop = {
      left: keyAt(clip.keyframes?.["crop.left"], local, clip.crop?.left ?? 0),
      right: keyAt(clip.keyframes?.["crop.right"], local, clip.crop?.right ?? 0),
      top: keyAt(clip.keyframes?.["crop.top"], local, clip.crop?.top ?? 0),
      bottom: keyAt(clip.keyframes?.["crop.bottom"], local, clip.crop?.bottom ?? 0),
    };
    // Exactly the renderer's affine transform: crop first shrinks the quad and shifts it towards what is kept,
    // then the quad is scaled, rotated and translated. Shake is the one transform left out: it is deliberately
    // noisy, and this is only a false-positive gate.
    const keptX = Math.max(1 - crop.left - crop.right, 0.01);
    const keptY = Math.max(1 - crop.top - crop.bottom, 0.01);
    const baseW = media.width * fit * scale;
    const baseH = media.height * fit * scale;
    const shiftX = ((crop.left - crop.right) / 2) * baseW;
    const shiftY = ((crop.top - crop.bottom) / 2) * baseH;
    const cos = Math.cos(rotation);
    const sin = Math.sin(rotation);
    const centerX = tx + shiftX * cos - shiftY * sin;
    const centerY = ty + shiftX * sin + shiftY * cos;
    const shownW = Math.max(baseW * keptX, 1);
    const shownH = Math.max(baseH * keptY, 1);
    let covered = 0;
    let sum = 0;
    let count = 0;
    const steps = 9;
    for (let iy = 0; iy < steps; iy++) for (let ix = 0; ix < steps; ix++) {
      const nx = one.region.x0 + ((ix + 0.5) / steps) * Math.max(one.region.x1 - one.region.x0, 1e-6);
      const ny = one.region.y0 + ((iy + 0.5) / steps) * Math.max(one.region.y1 - one.region.y0, 1e-6);
      const x = nx * W;
      const y = ny * H;
      const dx = x - W / 2 - centerX;
      const dy = y - H / 2 - centerY;
      const localX = dx * cos + dy * sin;
      const localY = -dx * sin + dy * cos;
      const u = crop.left + (localX / shownW + 0.5) * (1 - crop.left - crop.right);
      const v = crop.top + (localY / shownH + 0.5) * (1 - crop.top - crop.bottom);
      if (u < crop.left || u > 1 - crop.right || v < crop.top || v > 1 - crop.bottom || u < 0 || u >= 1 || v < 0 || v >= 1) continue;
      covered++;
      const sx = Math.max(0, Math.min(source.width - 1, Math.floor(u * source.width)));
      const sy = Math.max(0, Math.min(source.height - 1, Math.floor(v * source.height)));
      sum += source.pixels[sy * source.width + sx]!;
      count++;
    }
    // Mostly outside the clip means the black is uncovered, not source picture. When it is covered, allow the
    // render to be darker than the file (a grade/vignette) without allowing a true black box over bright footage.
    const coveredShare = covered / (steps * steps);
    const sourceMean = sum / Math.max(count, 1);
    return coveredShare >= 0.55 && count > 0 && sourceMean <= one.mean * 1.8 + 10;
  };
  // At most a few files are decoded at once. The sampled frames are few, but they can be cloud files, so serial
  // reads would make a flagged scan minutes long while unbounded reads would hit the machine like the old audits did.
  const explained = new Array<boolean>(found.length).fill(false);
  let next = 0;
  await Promise.all(Array.from({ length: Math.min(4, found.length) }, async () => {
    while (next < found.length) {
      const index = next++;
      explained[index] = await sourceExplains(found[index]!);
    }
  }));
  return found.filter((_, index) => !explained[index]);
}

/** `work`, given up on after `ms` with `what` naming what would have ended it. */
async function within<T>(ms: number, what: string, work: Promise<T>): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new Error(`${what} took over ${Math.round(ms / 1000)} s`)), ms);
  });
  try {
    return await Promise.race([work, late]);
  } finally {
    clearTimeout(timer);
  }
}

/** Renders and scans the windows. Never throws into the audit: a failed scan is logged and tried again later. */
async function scan(app: App, project: Project, rev: number, windows: ScanWindow[]): Promise<Record<string, unknown>[]> {
  const frames = [...new Set(windows.flatMap((window) => window.frames))].sort((a, b) => a - b);
  if (frames.length === 0) return [];
  const asked = { maxSide: 320, priority: "agent" as const, encode: "png" as const };
  const drawn = await within(SCAN_TIMEOUT_MS, "drawing the sampled frames", effectFrames.render(app, { rev, project }, frames, asked));
  const images = drawn?.images ?? (await within(SCAN_TIMEOUT_MS, "rendering the sampled frames", native().renderFrames({ project: { json: jsonForSerde(project) }, frames, ...asked })));
  if (images.length !== frames.length) throw new Error(`rendered ${images.length} of ${frames.length} sampled frames`);
  const dir = await fs.promises.mkdtemp(path.join(os.tmpdir(), "edit-picture-scan-"));
  try {
    await Promise.all(images.map((image, index) => fs.promises.writeFile(path.join(dir, `frame${String(index).padStart(3, "0")}.png`), image.data)));
    const width = READ_WIDE;
    const height = Math.max(2, Math.round((READ_WIDE * images[0]!.height) / Math.max(images[0]!.width, 1)));
    const raw = await tools.run(
      [tools.ffmpeg(), "-hide_banner", "-nostdin", "-v", "error", "-framerate", "30", "-start_number", "0", "-i", path.join(dir, "frame%03d.png"), "-vf", `scale=${width}:${height},format=gray`, "-f", "rawvideo", "-"],
      { timeoutMs: SCAN_TIMEOUT_MS, background: true },
    );
    const size = width * height;
    const measured = frames.map((frame, index) => measure(frame, new Uint8Array(raw.buffer, raw.byteOffset + index * size, Math.min(size, raw.byteLength - index * size))));
    const found = scanCandidates(measured.filter((one) => one.pixels.length === size), width, height, windows);
    const pixel = await within(30_000, "comparing the flagged frames with their sources", filterSourceDark(project, found.pixel));
    return [...groupPixelFindings(pixel), ...found.pops];
  } finally {
    await fs.promises.rm(dir, { recursive: true, force: true });
  }
}

/** Cached scan issues for this exact picture-bearing project state, plus the cheap timeline-data checks. */
export function issues(project: Project, key: string = signature(project)): Record<string, unknown>[] {
  const entry = scans.get(project.id);
  return [...timelineIssues(project), ...(entry !== undefined && entry.signature === key && entry.issues !== null ? entry.issues : [])];
}

/**
 * Starts the rendered-frame scan when this live revision's picture hasn't been scanned. Answers the media names the
 * end-of-turn check should treat as still being read while it runs (none once done, off the real native engine, or for
 * an unsaved plan copy).
 */
export function pending(app: App, project: Project, rev: number | null, key: string = signature(project)): string[] {
  if (!isReal() || rev === null) return [];
  const windows = windowsToScan(project);
  if (windows.length === 0) return [];
  const existing = scans.get(project.id);
  if (existing !== undefined && existing.signature === key) {
    if (existing.issues !== null) return [];
    if (existing.failedAt !== undefined) {
      if (Date.now() - existing.failedAt < 5 * 60_000) return [];
    } else {
      return sampledMedia(project, windows);
    }
  }
  const entry: ScanEntry = { signature: key, issues: null, promise: Promise.resolve([]) };
  entry.promise = scan(app, project, rev, windows)
    .then((found) => {
      entry.issues = found;
      return found;
    })
    .catch((error: unknown) => {
      entry.failedAt = Date.now();
      diag.warn("picture scan", `${project.id}: ${diag.messageOf(error)}`);
      return [];
    });
  scans.set(project.id, entry);
  return sampledMedia(project, windows);
}

/** For tests. */
export function reset(): void {
  scans.clear();
}
