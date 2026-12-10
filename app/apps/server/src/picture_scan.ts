// The end-of-turn picture check (#136): a bounded look at the rendered frames themselves, beside the audit's
// timeline-data checks. Up to eight three-frame windows are drawn small (six spread through the edit plus the
// middles of coded graphics), read to grey pixels by FFmpeg in one subprocess, and checked for fully black frames,
// large black rectangles, thin black edge bars and a middle frame that pops away from two near-identical neighbours.
// The scan runs in the background and is keyed by everything picture-bearing in the project; while it runs the audit
// says the picture check is pending, exactly as it does for footage reads. It samples rather than scrubbing every
// frame, so a defect between windows can still be missed; full-frame source advertisement cards and empty tiles
// inside arbitrary HTML graphics have no cheap deterministic signal here and are not claimed.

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
function signature(project: Project): string {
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
        : { id, path: one.path, kind: one.kind, duration: one.duration, width: one.width, height: one.height, effect: one.effect ?? null, effect_key: one.effect_key ?? null, stacked_alpha: one.stacked_alpha ?? null };
    }),
  });
  return createHash("sha256").update(key).digest("hex").slice(0, 24);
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
    const cover = footage.find((under) => (order.get(under.track) ?? 0) > level && under.start < clipEnd(clip) && clip.start < clipEnd(under));
    if (cover !== undefined) {
      const start = Math.max(clip.start, cover.start);
      const end = Math.min(clipEnd(clip), clipEnd(cover));
      if (end - start >= 3) {
        out.push({
          kind: "graphic_under_footage",
          clip: clip.id,
          over: cover.id,
          start,
          end,
          fix: "move the graphic or text onto a track above the footage (or the footage below it): it is behind a full-frame picture here, so nobody can see it",
        });
      }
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
export function blackArea(pixels: Uint8Array, width: number, height: number): { share: number; width: number; height: number; fill: number } | null {
  const seen = new Uint8Array(pixels.length);
  let best: { share: number; width: number; height: number; fill: number } | null = null;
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
      best = { share, width: w / width, height: h / height, fill };
    }
  }
  return best;
}

/** Turns the sampled grey frames into audit issues. Exported for tests. */
export function scanIssues(frames: GrayFrame[], width: number, height: number, windows: ScanWindow[]): Record<string, unknown>[] {
  const out: Record<string, unknown>[] = [];
  const black = frames.filter((one) => one.mean < BLACK_FRAME_MEAN && one.darkShare >= BLACK_FRAME_SHARE);
  if (black.length > 0) {
    out.push({
      kind: "rendered_black_frame",
      start: black[0]!.frame,
      frames: black.map((one) => one.frame).slice(0, 12),
      count: black.length,
      fix: "look at the frame and the timeline there: fill the gap with the neighbouring shot or remove it; if it is a transition, keep it above black rather than fully black",
    });
  }
  const areas = frames.flatMap((one) => {
    if (black.includes(one)) return [];
    const area = blackArea(one.pixels, width, height);
    return area === null ? [] : [{ frame: one.frame, area }];
  });
  if (areas.length > 0) {
    const largest = areas.reduce((a, b) => (a.area.share > b.area.share ? a : b));
    out.push({
      kind: "rendered_black_area",
      start: largest.frame,
      frames: areas.map((one) => one.frame).slice(0, 12),
      count: areas.length,
      share: round(largest.area.share * 100) / 100,
      fix: "a large hard black rectangle covers the rendered picture: look at the frame, find the tile, blur, placeholder or uncovered gap causing it, and replace or remove it",
    });
  }
  const bars = frames.flatMap((one) => {
    if (black.includes(one)) return [];
    const bar = edgeBar(one.pixels, width, height);
    return bar === null ? [] : [{ frame: one.frame, ...bar }];
  });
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
    return scanIssues(measured.filter((one) => one.pixels.length === size), width, height, windows);
  } finally {
    await fs.promises.rm(dir, { recursive: true, force: true });
  }
}

/** Cached scan issues for this exact picture-bearing project state, plus the cheap timeline-data checks. */
export function issues(project: Project): Record<string, unknown>[] {
  const entry = scans.get(project.id);
  return [...timelineIssues(project), ...(entry !== undefined && entry.signature === signature(project) && entry.issues !== null ? entry.issues : [])];
}

/**
 * Starts the rendered-frame scan when this live revision's picture hasn't been scanned. Answers the media names the
 * end-of-turn check should treat as still being read while it runs (none once done, off the real native engine, or for
 * an unsaved plan copy).
 */
export function pending(app: App, project: Project, rev: number | null): string[] {
  if (!isReal() || rev === null) return [];
  const windows = sampleWindows(project);
  if (windows.length === 0) return [];
  const key = signature(project);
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
