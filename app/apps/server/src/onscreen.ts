// What the audit reads off the footage's picture, from caches filled in the
// background: another channel's calls to action burned into a re-upload
// (`source_cta`: the engine's screen_text.rs, Vision's text recognition),
// another channel's subtitles burned into it (`burned_subtitles`: the 18-Year-
// Old comp's Ava and Lola tapes showed theirs under ours, two subtitles at
// once), B-roll shots that run across a cut in their footage (`broll_crosses_cut`:
// seats.ts's cuts) and, in a courtroom video, one camera picture cut up into
// short shots (`broll_recut`). The face cache also feeds the cover audit:
// a very small face left visible is `child_uncovered`, a prominent one hidden
// by a logo/label or room-sized cover is `adult_covered` (the detector gives
// boxes only, so the age split is the conservative size heuristic below). A
// one-frame-a-second scan finds the source's own flat neutral censor boxes
// (`source_censor`) so they can be replaced with a tracked blur, and lost
// stretches `track_region` saves on a clip are flagged as `track_lost`.
// Files not read yet start reading and are listed as pending, as the censor
// check's are.

import * as addons from "./addons.ts";
import * as diag from "./diag.ts";
import { blurBoxAt, blurPurpose, coveredShare, type FrameBox } from "./blur_size.ts";
import * as faces from "./faces.ts";
import * as fs from "node:fs";
import { Semaphore } from "./semaphore.ts";
import type { Clip, Media, Project } from "./model.ts";
import { native, isReal, type Box, type ScreenText } from "./native/index.ts";
import { join } from "./paths.ts";
import { clipEnd, fps as fpsOf, mediaOf, reusedMedia, sample, trackOf } from "./project.ts";
import { compareStrings, round } from "./rust.ts";
import * as seats from "./seats.ts";
import { breather, note } from "./thread.ts";
import * as tools from "./tools.ts";

/** A channel's call to action: "SUBSCRIBE", "SUBSCRIBED", the bell, "like and subscribe". */
export const CTA = /subscrib|notification|hit the bell|turn on the bell|like (and|&) share/iu;

/** A burned-in subtitle line: low in the picture (its top below this share of the height)… */
const SUBTITLE_TOP = 0.72;
/** …centred (its middle within this share of the centre)… */
const SUBTITLE_CENTRE = 0.2;
/** …and words, not a camera's timestamp: mostly letters, two words or more. */
function subtitleLike(text: string): boolean {
  const letters = (text.match(/\p{L}/gu) ?? []).length;
  return letters >= 6 && letters >= text.replace(/\s/gu, "").length * 0.6 && text.trim().split(/\s+/u).length >= 2;
}
/** Seconds with a subtitle line before a clip counts as subtitled, and the share of them whose words differ (a credit doesn't change). */
const SUBTITLE_SECONDS = 3;
const SUBTITLE_CHANGING = 0.3;

/** Seconds of a shot at either end where a cut doesn't count (a frame or two of the next picture is the cut itself). */
const EDGE = 0.3;

/**
 * Seconds a courtroom B-roll shot runs before a cut to the same camera
 * picture stops reading as re-cutting it (`broll_recut`). A hearing's cameras
 * are fixed, so a bridge cut every second or two between punch-ins of one
 * picture is the same footage zoomed in and out (JJ, Nov 7: "it all feel
 * cheap… it's significantly better to just stay on the same piece of B-roll
 * footage and then zoom in on it").
 */
const RECUT = 5;

type VideoClip = Extract<Clip, { type: "video" }>;

/** A stretch of source seconds where the uploader's own large text is on screen. */
export interface CreatorTextRange {
  from: number;
  to: number;
  text: string;
}

/** The first seconds of a file where a large centred title is taken for the uploader's own intro card. */
export const CREATOR_INTRO_SECONDS = 12;
/** A text box this large reads as a creator-added caption or typed line, not a camera clock or a small watermark. */
const CREATOR_LINE_WIDTH = 0.24;
const CREATOR_LINE_HEIGHT = 0.03;
const CREATOR_LINE_AREA = 0.012;
const CREATOR_FRAME_AREA = 0.035;

/**
 * The source stretches with heavy creator-added text in `samples` (screen_text.rs's reads, one a second):
 * large lines and stacked captions anywhere, and large centred title text in the file's opening. Small corner HUD
 * text (a bodycam clock) is left out: it is the footage's own record, not the uploader's edit. Ranges touching at
 * one second join, so a caption's changing lines are one stretch.
 */
export function creatorTextRanges(samples: Record<number, ScreenText[]>): CreatorTextRange[] {
  const marked: { at: number; text: string }[] = [];
  for (const [key, lines] of Object.entries(samples)) {
    const at = Number(key);
    if (!Number.isFinite(at)) continue;
    let area = 0;
    let heavy = false;
    const words: string[] = [];
    for (const line of lines) {
      const [x0, y0, x1, y1] = line.b;
      const [w, h] = [Math.max(0, x1 - x0), Math.max(0, y1 - y0)];
      const own = w * h;
      area += own;
      const centred = Math.abs((x0 + x1) / 2 - 0.5) < 0.22;
      const intro = at < CREATOR_INTRO_SECONDS && centred && own >= 0.008 && w >= 0.16;
      if ((w >= CREATOR_LINE_WIDTH && h >= CREATOR_LINE_HEIGHT && own >= CREATOR_LINE_AREA * 0.5) || (own >= CREATOR_LINE_AREA && (w >= 0.16 || h >= 0.05)) || intro) heavy = true;
      if (line.t.trim() !== "") words.push(line.t.trim());
    }
    if (heavy || area >= CREATOR_FRAME_AREA) marked.push({ at, text: words.slice(0, 3).join(" / ").slice(0, 80) });
  }
  marked.sort((a, b) => a.at - b.at);
  const out: CreatorTextRange[] = [];
  for (const one of marked) {
    const last = out.at(-1);
    if (last !== undefined && one.at <= last.to + 0.51) {
      last.to = Math.max(last.to, one.at + 1);
      if (one.text !== "" && !last.text.includes(one.text)) last.text = `${last.text}${last.text === "" ? "" : " / "}${one.text}`.slice(0, 100);
    } else {
      out.push({ from: one.at, to: one.at + 1, text: one.text });
    }
  }
  return out;
}

/** The first creator-added text range overlapping `[from, to)`, or null. */
export function creatorTextOverlap(samples: Record<number, ScreenText[]>, from: number, to: number): CreatorTextRange | null {
  return creatorTextRanges(samples).find((range) => range.from < to && from < range.to) ?? null;
}

/**
 * The uploader's own text in `media` over `[from, from+seconds)`, reading those seconds when they haven't been
 * read yet. OCR failure never bars a shot: it answers null, as a file whose text can't be read. Detection is
 * per second and bounded to the stretch asked for.
 */
/** B-roll candidate OCR runs at most two at a time: a cut-in's shots are prepared together, and each second read is a frame through Vision/PaddleOCR. */
const CREATOR_READS = new Semaphore(2);

export async function creatorTextIn(media: Media, from: number, seconds: number): Promise<CreatorTextRange | null> {
  if (!isReal() || seconds <= 0 || media.kind !== "video") return null;
  const first = Math.max(0, Math.floor(from));
  const last = Math.max(first, Math.ceil(from + seconds) - 1);
  const indexes = Array.from({ length: last - first + 1 }, (_, index) => first + index);
  const release = await CREATOR_READS.acquire();
  try {
    const cached = native().screenTextCached(media.path) ?? {};
    const missing = indexes.filter((index) => !Object.hasOwn(cached, index));
    const fresh = missing.length > 0 ? await native().screenTextDetect(media.path, [media.width ?? 1920, media.height ?? 1080], missing) : {};
    return creatorTextOverlap({ ...cached, ...fresh }, from, from + seconds);
  } catch (error) {
    diag.warn("b-roll", `reading ${media.name}'s added text: ${diag.messageOf(error)}`);
    return null;
  } finally {
    release();
  }
}

/** The source seconds a video clip plays, [from, to). */
function played(project: Project, clip: VideoClip): [number, number] {
  const fps = fpsOf(project);
  return [clip.source_in, clip.source_in + (clip.duration / fps) * clip.speed];
}

/** The video clips seen (visible tracks) of footage files (not pictures, not Edit's own graphics). */
function footageClips(project: Project): [VideoClip, Media][] {
  const out: [VideoClip, Media][] = [];
  for (const clip of project.clips) {
    if (clip.type !== "video" || trackOf(project, clip.track)?.hidden === true) continue;
    const media = mediaOf(project, clip.media);
    if (media === undefined || media.kind !== "video" || (media.duration ?? 0) < 2) continue;
    out.push([clip, media]);
  }
  return out;
}

/** Small RGB frames the source-censor scan reads: big enough for a redaction box's edges, small enough to scan in the background. */
const CENSOR_WIDE = 96;
const CENSOR_HIGH = 54;
const CENSOR_FILE = "source-censor-v1.json";

type CensorBoxes = Record<number, Box[]>;

/** Whether two normalized boxes are the same rectangle a second apart. */
function sameBox(a: Box, b: Box): boolean {
  const acx = (a[0] + a[2]) / 2;
  const acy = (a[1] + a[3]) / 2;
  const bcx = (b[0] + b[2]) / 2;
  const bcy = (b[1] + b[3]) / 2;
  const scale = Math.max(a[2] - a[0], a[3] - a[1], b[2] - b[0], b[3] - b[1], 0.01);
  return Math.hypot(acx - bcx, acy - bcy) < scale * 0.35 && Math.abs(a[2] - a[0] - (b[2] - b[0])) < scale * 0.35 && Math.abs(a[3] - a[1] - (b[3] - b[1])) < scale * 0.35;
}

/**
 * Flat neutral rectangles in one small RGB frame, as normalized boxes. The
 * scan is deliberately plain arithmetic: a redaction patch is a low-detail,
 * low-chroma, well-filled rectangle with a visible edge against the picture;
 * sky, walls and dark clothes either run to the frame edge or don't fill
 * their bounding box so cleanly.
 */
export function censorBoxesInFrame(pixels: Buffer, wide = CENSOR_WIDE, high = CENSOR_HIGH): Box[] {
  if (pixels.length < wide * high * 3) return [];
  const lum = new Float32Array(wide * high);
  const chroma = new Float32Array(wide * high);
  const flat = new Uint8Array(wide * high);
  for (let y = 0; y < high; y++) {
    for (let x = 0; x < wide; x++) {
      const at = y * wide + x;
      const r = pixels[at * 3]!;
      const g = pixels[at * 3 + 1]!;
      const b = pixels[at * 3 + 2]!;
      lum[at] = 0.2126 * r + 0.7152 * g + 0.0722 * b;
      chroma[at] = Math.max(r, g, b) - Math.min(r, g, b);
    }
  }
  for (let y = 1; y + 1 < high; y++) {
    for (let x = 1; x + 1 < wide; x++) {
      const at = y * wide + x;
      let lo = 255;
      let hi = 0;
      for (let dy = -1; dy <= 1; dy++) {
        for (let dx = -1; dx <= 1; dx++) {
          const value = lum[(y + dy) * wide + x + dx]!;
          lo = Math.min(lo, value);
          hi = Math.max(hi, value);
        }
      }
      if (hi - lo <= 6 && chroma[at]! <= 24 && lum[at]! >= 8 && lum[at]! <= 245) flat[at] = 1;
    }
  }
  const seen = new Uint8Array(wide * high);
  const out: Box[] = [];
  for (let start = 0; start < flat.length; start++) {
    if (flat[start] === 0 || seen[start] === 1) continue;
    const stack = [start];
    seen[start] = 1;
    let count = 0;
    let minX = wide;
    let maxX = 0;
    let minY = high;
    let maxY = 0;
    let lumSum = 0;
    let lumSq = 0;
    let chromaSum = 0;
    while (stack.length > 0) {
      const at = stack.pop()!;
      const x = at % wide;
      const y = Math.floor(at / wide);
      count++;
      minX = Math.min(minX, x);
      maxX = Math.max(maxX, x);
      minY = Math.min(minY, y);
      maxY = Math.max(maxY, y);
      lumSum += lum[at]!;
      lumSq += lum[at]! * lum[at]!;
      chromaSum += chroma[at]!;
      for (const next of [at - 1, at + 1, at - wide, at + wide]) {
        if (next < 0 || next >= flat.length || flat[next] === 0 || seen[next] === 1) continue;
        // No wraparound on horizontal neighbours.
        if ((next === at - 1 || next === at + 1) && Math.floor(next / wide) !== y) continue;
        seen[next] = 1;
        stack.push(next);
      }
    }
    const bw = maxX - minX + 1;
    const bh = maxY - minY + 1;
    if (count < 18 || bw < 5 || bh < 4 || bw > wide * 0.65 || bh > high * 0.65) continue;
    if (minX === 0 || minY === 0 || maxX === wide - 1 || maxY === high - 1) continue;
    if (count / (bw * bh) < 0.48) continue;
    const mean = lumSum / count;
    const variance = lumSq / count - mean * mean;
    if (variance > 36 || chromaSum / count > 22) continue;
    // It has to read as a rectangle laid on the picture: some contrast in the ring just outside it.
    let ring = 0;
    let contrast = 0;
    for (let y = Math.max(0, minY - 2); y <= Math.min(high - 1, maxY + 2); y++) {
      for (let x = Math.max(0, minX - 2); x <= Math.min(wide - 1, maxX + 2); x++) {
        const inside = x >= minX && x <= maxX && y >= minY && y <= maxY;
        if (inside) continue;
        ring++;
        contrast += Math.abs(lum[y * wide + x]! - mean);
      }
    }
    if (ring === 0 || contrast / ring < 9) continue;
    const roundShare = (value: number) => Math.round(value * 1000) / 1000;
    // The flat interior ends inside the box's edge; give the edge back so a
    // replacement cover doesn't leave a dark rim visible.
    const x0 = Math.max(0, minX - 2);
    const y0 = Math.max(0, minY - 2);
    const x1 = Math.min(wide, maxX + 3);
    const y1 = Math.min(high, maxY + 3);
    out.push([roundShare(x0 / wide), roundShare(y0 / high), roundShare(x1 / wide), roundShare(y1 / high)]);
  }
  return out;
}

/**
 * The flat boxes that persist across neighbouring one-second frames. One
 * frame's flat wall or sleeve is noise; the source's redaction stays put (or
 * nearly) long enough to be seen twice.
 */
export function censorBoxesInFrames(frames: Buffer, wide = CENSOR_WIDE, high = CENSOR_HIGH): CensorBoxes {
  const size = wide * high * 3;
  const count = Math.floor(frames.length / size);
  const byFrame: Box[][] = [];
  for (let frame = 0; frame < count; frame++) byFrame.push(censorBoxesInFrame(frames.subarray(frame * size, (frame + 1) * size), wide, high));
  const out: CensorBoxes = {};
  for (let frame = 0; frame < count; frame++) {
    const keep = byFrame[frame]!.filter((box) =>
      (frame > 0 && byFrame[frame - 1]!.some((other) => sameBox(box, other))) || (frame + 1 < count && byFrame[frame + 1]!.some((other) => sameBox(box, other))),
    );
    if (keep.length > 0) out[frame] = keep;
  }
  return out;
}

/** RGB frames at one a second of the media (the light preview when there is one), for the censor scan. */
async function readCensorFrames(media: Media): Promise<Buffer> {
  const cache = native().mediaCache(media.path);
  const light = cache === null ? null : join(cache, "preview-light.mp4");
  const input = light !== null && fs.existsSync(light) ? light : media.path;
  const command = [tools.ffmpeg(), "-hide_banner", "-loglevel", "error", "-i", input, "-map", "0:v:0", "-vf", `fps=1,scale=${CENSOR_WIDE}:${CENSOR_HIGH},format=rgb24`, "-f", "rawvideo", "pipe:1"];
  let output: [ArrayBuffer, string, number];
  try {
    const child = Bun.spawn(command, { stdin: "ignore", stdout: "pipe", stderr: "pipe" });
    output = await Promise.all([new Response(child.stdout).arrayBuffer(), new Response(child.stderr).text(), child.exited]);
  } catch (error) {
    throw new Error(`ffmpeg: ${diag.messageOf(error)}`);
  }
  const [stdout, stderr, code] = output;
  if (code !== 0) throw new Error(`couldn't read the footage's frames for censor boxes: ${stderr.trim()}`);
  return Buffer.from(stdout);
}

/** Tests put synthetic frames in; production reads them with FFmpeg. */
export const hooks = {
  readCensorFrames,
};

function censorCacheFile(media: Media): string | null {
  const cache = native().mediaCache(media.path);
  return cache === null ? null : join(cache, CENSOR_FILE);
}

/** The source-censor scan's cache, null when it hasn't run (or can't be read). */
function cachedCensors(media: Media): CensorBoxes | null {
  const file = censorCacheFile(media);
  if (file === null) return null;
  try {
    if (!fs.existsSync(file)) return null;
    const parsed = JSON.parse(fs.readFileSync(file, "utf8")) as { seconds?: Record<string, Box[]> };
    const out: CensorBoxes = {};
    for (const [second, boxes] of Object.entries(parsed.seconds ?? {})) out[Number(second)] = boxes;
    return out;
  } catch {
    return null;
  }
}

/** Scan the file's small frames in this background read and cache the boxes that persist. */
async function analyseCensors(media: Media): Promise<void> {
  const file = censorCacheFile(media);
  if (file === null) return;
  note(`source censor scan: ${media.name}`);
  const frames = await hooks.readCensorFrames(media);
  const size = CENSOR_WIDE * CENSOR_HIGH * 3;
  const count = Math.floor(frames.length / size);
  const byFrame: Box[][] = [];
  const breathe = breather();
  for (let frame = 0; frame < count; frame++) {
    byFrame.push(censorBoxesInFrame(frames.subarray(frame * size, (frame + 1) * size)));
    await breathe();
  }
  const found: CensorBoxes = {};
  for (let frame = 0; frame < count; frame++) {
    const keep = byFrame[frame]!.filter((box) =>
      (frame > 0 && byFrame[frame - 1]!.some((other) => sameBox(box, other))) || (frame + 1 < count && byFrame[frame + 1]!.some((other) => sameBox(box, other))),
    );
    if (keep.length > 0) found[frame] = keep;
  }
  await fs.promises.mkdir(file.slice(0, file.lastIndexOf("/")), { recursive: true }).catch(() => undefined);
  await fs.promises.writeFile(file, JSON.stringify({ seconds: found }));
}

/** Files being read now, so each is read once at a time. */
const reading = new Set<string>();
/**
 * Files read at once: each is an FFmpeg over the whole file. Unbounded, two
 * edits' audits (a hundred excerpts each) ran 139 at once, the load passed
 * 300 and the server stopped answering (the run-through, Oct 28).
 */
const READS_AT_ONCE = new Semaphore(2);

/**
 * Files whose read failed, and when: not read again (nor waited on as being
 * read) for a while, as watermarks.ts's. Until Nov 22 one that could never be
 * read was "still being read" for good, and the end-of-turn check
 * (end_check.ts) waited its whole minute on it.
 */
const failed = new Map<string, number>();
const RETRY_MS = 10 * 60_000;

/** Whether reading a file's picture failed in the last ten minutes. */
export function couldNotRead(media: Media): boolean {
  const at = failed.get(media.path);
  return at !== undefined && Date.now() - at < RETRY_MS;
}

/** Reads in the background what isn't cached yet: the seconds of each file the timeline plays, its faces, censor boxes, then its cuts. */
function warm(media: Media, seconds: number[], faceIndexes: number[], censors: boolean, cuts: boolean): void {
  if (!isReal() || reading.has(media.path) || couldNotRead(media)) return;
  reading.add(media.path);
  void (async () => {
    const release = await READS_AT_ONCE.acquire();
    try {
      const size: [number, number] = [media.width ?? 1920, media.height ?? 1080];
      if (seconds.length > 0) await native().screenTextDetect(media.path, size, seconds);
      if (faceIndexes.length > 0) await native().facesDetect(media.path, size, faceIndexes);
      if (censors) await analyseCensors(media);
      if (cuts) await seats.cutsOf(media.path);
    } catch (error) {
      failed.set(media.path, Date.now());
      diag.warn("audit", `reading ${media.name}'s picture: ${diag.messageOf(error)}`);
    } finally {
      release();
      reading.delete(media.path);
    }
  })();
}

/** A call to action's box (shares of the media's picture) in project pixels from the frame centre: x, y, width, height. */
function onFrame(project: Project, clip: VideoClip, media: Media, [x0, y0, x1, y1]: [number, number, number, number]): [number, number, number, number] {
  const { width, height } = project.settings;
  const mw = media.width ?? width;
  const mh = media.height ?? height;
  const fit = Math.min(width / mw, height / mh) * (clip.transform.scale ?? 1);
  const cx = ((x0 + x1) / 2 - 0.5) * mw * fit + clip.transform.x;
  const cy = ((y0 + y1) / 2 - 0.5) * mh * fit + clip.transform.y;
  return [round(cx), round(cy), round((x1 - x0) * mw * fit), round((y1 - y0) * mh * fit)];
}

/** The blurs over the frame (adjustments on tracks shown), found once an audit. */
function blursOf(project: Project): VideoBlur[] {
  const out: VideoBlur[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "adjustment" || trackOf(project, clip.track)?.hidden === true) continue;
    const blur = clip.blur;
    if (blur === undefined || blur === null) continue;
    if ((blur.radius ?? 0) < 15 && (blur.mosaic ?? 0) <= 0 && blur.style !== "smooth" && !(clip.keyframes?.blur?.some((key) => key.value >= 15) ?? false)) continue;
    out.push({ clip, start: clip.start, end: clipEnd(clip) });
  }
  return out;
}
type VideoBlur = { clip: Extract<Clip, { type: "adjustment" }>; start: number; end: number };

/** Whether a blur over the frame covers `box` (centre x, y, size) at `frame`, with an 8 px margin. */
function blurred(project: Project, blurs: readonly VideoBlur[], box: [number, number, number, number], frame: number): boolean {
  const [x, y, w, h] = box;
  return blurs.some(({ clip, start, end }) => {
    if (start > frame || end <= frame) return false;
    const cover = blurBoxAt(project, clip, frame);
    if (cover === null) return false;
    return cover[0] <= x - w / 2 + 8 && cover[1] <= y - h / 2 + 8 && cover[2] >= x + w / 2 - 8 && cover[3] >= y + h / 2 - 8;
  });
}

/** The clip's scale and position at its first frame (a push starts there). */
function placed(clip: VideoClip): { scale: number; y: number } {
  return {
    scale: clip.keyframes?.scale?.[0]?.value ?? clip.transform.scale ?? 1,
    y: clip.keyframes?.y?.[0]?.value ?? clip.transform.y ?? 0,
  };
}

/**
 * Another channel's subtitles burned into the footage the clip plays, still
 * on the frame: lines low and centred whose words change. The fix cleans
 * them off the ranges the edit plays (clean_footage), never a scale-up or crop
 * past them, which costs the picture its resolution (#67: a re-upload's
 * footage sat at 1.4× to crop out its overlays). A clip already placed or
 * cropped past them is left alone.
 */
function burnedSubtitles(
  project: Project,
  blurs: readonly VideoBlur[],
  clip: VideoClip,
  media: Media,
  text: Record<number, { t: string; b: [number, number, number, number] }[]>,
  from: number,
  to: number,
): { start: number; end: number; seconds: number; band_top: number; fix: string } | null {
  let seconds = 0;
  let top = 1;
  const words = new Set<string>();
  for (let second = Math.floor(from); second < to; second++) {
    const lines = (text[second] ?? []).filter(
      ({ t, b }) => b[1] >= SUBTITLE_TOP && Math.abs((b[0] + b[2]) / 2 - 0.5) <= SUBTITLE_CENTRE && subtitleLike(t),
    );
    if (lines.length === 0) continue;
    seconds += 1;
    for (const line of lines) {
      top = Math.min(top, line.b[1]);
      words.add(line.t.toLowerCase().replace(/[^\p{L}]/gu, ""));
    }
  }
  if (seconds < SUBTITLE_SECONDS || words.size < Math.max(2, seconds * SUBTITLE_CHANGING)) return null;
  const { width, height } = project.settings;
  const mw = media.width ?? width;
  const mh = media.height ?? height;
  const fit = Math.min(width / mw, height / mh);
  const { scale, y } = placed(clip);
  // Cropped off, or below the frame where the clip sits, or blurred over (add_subtitles burned_in "cover").
  if ((clip.crop?.bottom ?? 0) >= 1 - top) return null;
  const band = onFrame(project, clip, media, [0.2, top, 0.8, Math.min(1, top + 0.08)]);
  if (blurred(project, blurs, band, clip.start + Math.floor(clip.duration / 2))) return null;
  if (y + (top - 0.5) * mh * fit * scale >= height / 2 - 2) return null;
  return {
    start: clip.start,
    end: clipEnd(clip),
    seconds,
    band_top: round(top * 1000) / 1000,
    fix: `the footage has burned-in subtitles: call clean_footage (method "auto" adapts by scene exposure and detail; override any spot with ranges like "0:48-0:55=smooth" or "=keep") on the ranges this edit plays; never scale up or crop past them, which costs the picture its resolution`,
  };
}

function frameArea(box: FrameBox): number {
  return Math.max(box[2] - box[0], 0) * Math.max(box[3] - box[1], 0);
}

/**
 * How the blurs at `frame` treat a face: a tight explicit face/child cover
 * (or an unlabelled face-sized one) counts as intentional; a logo/label
 * cover never does, and a cover more than about three times the face's area
 * is the overwide kind the audit means.
 */
function faceCover(project: Project, blurs: readonly VideoBlur[], face: FrameBox, frame: number): { covered: boolean; suspicious: boolean } {
  let covered = false;
  let suspicious = false;
  for (const { clip, start, end } of blurs) {
    if (start > frame || end <= frame) continue;
    const cover = blurBoxAt(project, clip, frame);
    if (cover === null || coveredShare(face, cover) < 0.55) continue;
    const purpose = blurPurpose(clip);
    const ratio = frameArea(cover) / Math.max(frameArea(face), 1);
    if (purpose === "logo" || purpose === "label") {
      suspicious = true;
    } else if (ratio > 3.2) {
      suspicious = true;
    } else if (purpose === "child" || purpose === "face" || purpose === undefined) {
      covered = true;
    }
  }
  return { covered, suspicious: suspicious && !covered };
}

/** A footage clip's transform at a timeline frame, its x/y/scale keys included. */
function footageTransformAt(clip: VideoClip, frame: number): { x: number; y: number; scale: number; rotation: number } {
  const base = clip.transform ?? { x: 0, y: 0, scale: 1, rotation: 0 };
  const local = frame - clip.start;
  const keyed = (name: string, fallback: number) => {
    const keys = clip.keyframes?.[name];
    return keys !== undefined && keys.length > 0 ? (sample(keys, local) ?? fallback) : fallback;
  };
  return { x: keyed("x", base.x ?? 0), y: keyed("y", base.y ?? 0), scale: keyed("scale", base.scale ?? 1), rotation: keyed("rotation", base.rotation ?? 0) };
}

/**
 * The detector doesn't tell age. The audit stays conservative with what a
 * picture can say: a very small face, or one clearly small beside a full-size
 * face in the same shot, is treated as a possible child; a prominent face is
 * treated as an adult. Ambiguous middle sizes are left alone.
 */
function faceAge(face: FrameBox, everyone: FrameBox[], frameHeight: number): "child" | "adult" | null {
  const height = face[3] - face[1];
  const tallest = Math.max(...everyone.map((one) => one[3] - one[1]));
  if (height <= frameHeight * 0.075 || (tallest >= frameHeight * 0.12 && height <= tallest * 0.65)) return "child";
  if (height >= frameHeight * 0.12) return "adult";
  return null;
}

/**
 * Calls to action on screen and B-roll across a cut: the issues, and the
 * files still being read (`pending`). Reads what isn't cached in the background.
 */
export function issues(project: Project): { issues: unknown[]; pending: string[] } {
  const fps = fpsOf(project);
  // Each file's caches read once (Dec 5, #78): they were read again for every clip playing it, a file read and its
  // JSON parsed on the server's thread each time ("screenTextCached ← issues ← auditedGently": 85 to 94% of holds of
  // 7 to 8 s on edits of thousands of clips), and every blur on the timeline walked for each second checked.
  const texts = new Map<string, Record<number, ScreenText[]>>();
  const textOf = (media: Media) => {
    let text = texts.get(media.path);
    if (text === undefined) texts.set(media.path, (text = native().screenTextCached(media.path) ?? {}));
    return text;
  };
  const cutsKnown = new Map<string, number[] | null>();
  const cutsOf = (media: Media) => {
    if (!cutsKnown.has(media.path)) cutsKnown.set(media.path, seats.cachedCuts(media.path));
    return cutsKnown.get(media.path)!;
  };
  const facesKnown = new Map<string, faces.Faces | null>();
  const facesOf = (media: Media) => {
    if (!facesKnown.has(media.path)) facesKnown.set(media.path, faces.cached(media.path));
    return facesKnown.get(media.path)!;
  };
  const censorsKnown = new Map<string, CensorBoxes | null>();
  const censorsOf = (media: Media) => {
    if (!censorsKnown.has(media.path)) censorsKnown.set(media.path, cachedCensors(media));
    return censorsKnown.get(media.path)!;
  };
  const blurs = blursOf(project);
  const out: unknown[] = [];
  const pending = new Set<string>();
  const clips = footageClips(project);
  // Per file: the seconds the timeline plays, and whether any B-roll uses it.
  const wanted = new Map<string, { media: Media; seconds: Set<number>; broll: boolean }>();
  for (const [clip, media] of clips) {
    const entry = wanted.get(media.id) ?? { media, seconds: new Set<number>(), broll: false };
    const [from, to] = played(project, clip);
    for (let second = Math.floor(from); second < to; second++) entry.seconds.add(second);
    if (/B-roll/u.test(clip.name ?? "")) entry.broll = true;
    wanted.set(media.id, entry);
  }
  for (const { media, seconds, broll } of wanted.values()) {
    const text = textOf(media);
    const missing = [...seconds].filter((second) => !Object.hasOwn(text, second)).sort((a, b) => a - b);
    const wantedIndexes = [...new Set([...seconds].flatMap((second) => [Math.floor(second * faces.RATE), Math.floor(second * faces.RATE) + 1]))];
    const faceCache = facesOf(media);
    const missingFaces = faceCache === null ? wantedIndexes : wantedIndexes.filter((index) => !faceCache.has(index));
    const censors = censorsOf(media);
    const cuts = broll ? cutsOf(media) : [];
    if ((missing.length > 0 || missingFaces.length > 0 || censors === null || cuts === null) && !couldNotRead(media)) {
      pending.add(media.name);
      warm(media, missing, missingFaces, censors === null, cuts === null);
    }
  }
  // Burned-in subtitles: one issue per file (a tape plays in many clips), its clips listed.
  const subtitled = new Map<string, Record<string, unknown> & { clips: string[]; seconds: number; end: number }>();
  // A finished video of ours plays with our own subtitles burned in (Helpful Wife's husband's interview).
  const ours = reusedMedia(project);
  // Our subtitles on the timeline.
  const subtitles = project.clips.filter((one) => one.type === "text" && (trackOf(project, one.track)?.subtitles === true || (one.name ?? "").startsWith("Subtitle")));
  for (const [clip, media] of clips) {
    const [from, to] = played(project, clip);
    // Calls to action, as stretches of timeline frames with the box to blur.
    const text = textOf(media);
    type Run = { start: number; end: number; box: [number, number, number, number]; text: string };
    let open: Run | null = null as Run | null;
    const close = () => {
      if (open !== null) out.push({ kind: "source_cta", clip: clip.id, start: open.start, end: open.end, text: open.text, blur_box: open.box });
      open = null;
    };
    for (let second = Math.floor(from); second < to; second++) {
      const seen = (text[second] ?? []).find((one) => CTA.test(one.t));
      const frame = clip.start + Math.max(0, Math.round(((second - from) / clip.speed) * fps));
      if (seen === undefined || frame >= clipEnd(clip)) {
        close();
        continue;
      }
      const box = onFrame(project, clip, media, seen.b);
      if (blurred(project, blurs, box, frame)) {
        close();
        continue;
      }
      const end = Math.min(clipEnd(clip), frame + Math.round(fps / clip.speed));
      if (open === null) open = { start: frame, end, box, text: seen.t };
      else {
        const was: Run = open;
        const [ox, oy, ow, oh] = was.box;
        const [nx, ny, nw, nh] = box;
        const left = Math.min(ox - ow / 2, nx - nw / 2);
        const right = Math.max(ox + ow / 2, nx + nw / 2);
        const top = Math.min(oy - oh / 2, ny - nh / 2);
        const bottom = Math.max(oy + oh / 2, ny + nh / 2);
        open = { ...was, end, box: [round((left + right) / 2), round((top + bottom) / 2), round(right - left), round(bottom - top)] };
      }
    }
    close();
    // A page scrolling in a horror browser window (horror_look.scrollingPages) is a web page's own words, never
    // subtitles (Nov 9: three flagged).
    const page = media.name.startsWith("Scroll · ");
    // Two sets at once only while ours are up over it (left off there, theirs are the subtitles), and not where
    // theirs are blurred (burned_subtitles.ts `cover`).
    const oursUp = subtitles.some((one) => one.start < clipEnd(clip) && clip.start < clipEnd(one));
    const burned = ours.has(media.id) || page || !oursUp ? null : burnedSubtitles(project, blurs, clip, media, text, from, to);
    if (burned !== null) {
      const seen = subtitled.get(media.id);
      if (seen === undefined) subtitled.set(media.id, { kind: "burned_subtitles", media: media.name, ...burned, clips: [clip.id] });
      else {
        seen.clips.push(clip.id);
        seen.seconds += burned.seconds;
        seen.end = Math.max(seen.end, burned.end);
      }
    }
    // The uploader's own intro card, captions or typed lines are never B-roll (#160): the same screen-text reads,
    // large boxes only so a bodycam clock or small watermark doesn't clear a whole tape.
    if (/B-roll/u.test(clip.name ?? "")) {
      const overlap = creatorTextOverlap(text, from, to);
      if (overlap !== null) {
        out.push({
          kind: "broll_creator_text",
          clip: clip.id,
          start: clip.start,
          source_in: Math.max(from, overlap.from),
          source_out: Math.min(to, overlap.to),
          text: overlap.text,
          fix: "choose another stretch of this source (or another shot): this one is inside the uploader's own intro, captions or typed lines, which read as the source video rather than evidence",
        });
      }
    }
    // Faces: a possible child left visible is a publish-stopper; an adult
    // hidden by a logo/label or room-sized cover is usually a misplaced blur.
    // The age split is only the conservative size heuristic in faceAge.
    const faceCache = facesOf(media);
    const censors = censorsOf(media) ?? {};
    let childAt: number | null = null;
    let childSamples = 0;
    let adultAt: number | null = null;
    let adultSamples = 0;
    type CensorRun = { start: number; end: number; box: [number, number, number, number] };
    let censorOpen: CensorRun | null = null;
    const closeCensor = () => {
      if (censorOpen !== null) {
        out.push({
          kind: "source_censor",
          clip: clip.id,
          start: censorOpen.start,
          end: censorOpen.end,
          cover_box: censorOpen.box,
          fix: "the footage already has a flat censor box here: replace it with a tracked blur (track_region, purpose child/face) sized to what it hides",
        });
      }
      censorOpen = null;
    };
    for (let second = Math.floor(from); second < to; second++) {
      const frame = clip.start + Math.max(0, Math.round(((second - from) / clip.speed) * fps));
      if (frame >= clipEnd(clip)) {
        closeCensor();
        continue;
      }
      const transform = footageTransformAt(clip, frame);
      const size: [number, number] = [media.width ?? project.settings.width, media.height ?? project.settings.height];
      const frameSize: [number, number] = [project.settings.width, project.settings.height];
      const sourceCensors = censors[second] ?? [];
      let censorBox: FrameBox | null = null;
      if (sourceCensors.length > 0) {
        // Several boxes in one frame are surfaced as their union: a replacement cover has to hide them all.
        const sourceCensor: Box = [
          Math.min(...sourceCensors.map((box) => box[0])),
          Math.min(...sourceCensors.map((box) => box[1])),
          Math.max(...sourceCensors.map((box) => box[2])),
          Math.max(...sourceCensors.map((box) => box[3])),
        ];
        const [cx, cy, cw, ch] = onFrame(project, clip, media, sourceCensor);
        censorBox = [cx - cw / 2, cy - ch / 2, cx + cw / 2, cy + ch / 2];
        const replaced = blurs.some(({ clip: coverClip, start, end }) => {
          if (start > frame || end <= frame || ["logo", "label"].includes(blurPurpose(coverClip) ?? "")) return false;
          const cover = blurBoxAt(project, coverClip, frame);
          return cover !== null && coveredShare(censorBox!, cover) >= 0.6;
        });
        if (replaced) closeCensor();
        else {
          const end = Math.min(clipEnd(clip), frame + Math.round(fps / clip.speed));
          const box: [number, number, number, number] = [cx, cy, cw, ch];
          if (censorOpen === null) censorOpen = { start: frame, end, box };
          else {
            const was: CensorRun = censorOpen;
            const [ox, oy, ow, oh] = was.box;
            const left = Math.min(ox - ow / 2, cx - cw / 2);
            const right = Math.max(ox + ow / 2, cx + cw / 2);
            const top = Math.min(oy - oh / 2, cy - ch / 2);
            const bottom = Math.max(oy + oh / 2, cy + ch / 2);
            censorOpen = { start: was.start, end, box: [round((left + right) / 2), round((top + bottom) / 2), round(right - left), round(bottom - top)] };
          }
        }
      } else closeCensor();

      if (faceCache !== null) {
        for (const index of [Math.floor(second * faces.RATE), Math.floor(second * faces.RATE) + 1]) {
          const seen = faceCache.get(index) ?? [];
          if (seen.length === 0) continue;
          const inFrame = seen.map((face) => faces.inFrame(size, transform, frameSize, face));
          for (const face of inFrame) {
            const age = faceAge(face, inFrame, project.settings.height);
            if (age === null) continue;
            const sourceCovered = censorBox !== null && coveredShare(face, censorBox) >= 0.55;
            const cover = faceCover(project, blurs, face, frame);
            if (age === "child" && !sourceCovered && !cover.covered) {
              childAt ??= frame;
              childSamples++;
            } else if (age === "adult" && cover.suspicious) {
              adultAt ??= frame;
              adultSamples++;
            }
          }
        }
      }
    }
    closeCensor();
    if (childAt !== null) {
      out.push({
        kind: "child_uncovered",
        clip: clip.id,
        start: childAt,
        samples: childSamples,
        fix: "a small/child-sized face is visible: cover it with a tracked blur whose purpose is child or face (a logo or label cover never counts), then check every frame it moves through",
      });
    }
    if (adultAt !== null) {
      out.push({
        kind: "adult_covered",
        clip: clip.id,
        start: adultAt,
        samples: adultSamples,
        fix: "an adult-sized face is hidden by a logo/label or overwide cover: shrink or retarget that blur; use purpose child/face only where a face really needs covering",
      });
    }
    // A B-roll shot is one picture: none of its footage's cuts inside it.
    if (!/B-roll/u.test(clip.name ?? "")) continue;
    for (const cut of seats.lone(cutsOf(media) ?? [])) {
      if (cut <= from + EDGE || cut >= to - EDGE) continue;
      out.push({ kind: "broll_crosses_cut", clip: clip.id, at: clip.start + Math.round(((cut - from) / clip.speed) * fps), cut_seconds: cut });
      break;
    }
  }
  // A tracker that lost its box says so on the clip until it is tracked
  // again; those frames ride with the camera and are never shipped silently.
  for (const clip of project.clips) {
    for (const [from, to] of clip.track_lost ?? []) {
      const start = clip.start + Math.floor(from);
      const end = clip.start + Math.ceil(to);
      if (end <= clip.start || start >= clipEnd(clip) || end <= start) continue;
      out.push({
        kind: "track_lost",
        clip: clip.id,
        start,
        end,
        seconds: round(((end - start) / fps) * 10) / 10,
        fix: "the tracker lost its target here and the clip rode with the camera: look at these frames and track that stretch again (track_region with a box there), or cut the cover shorter",
      });
    }
  }
  out.push(...subtitled.values());
  // A fixed camera held, not cut up: a courtroom's hearing, an interrogation's room (Nov 8).
  if (addons.has(project, "held-broll")) out.push(...recuts(project, clips, cutsOf));
  return { issues: out, pending: [...pending].sort() };
}

/**
 * A courtroom's B-roll shots back to back in one camera picture of the same
 * file (none of its cuts between them), one of them under RECUT seconds: the
 * cut only changes the framing. A file whose cuts aren't read yet is pending
 * (issues lists it) and skipped here.
 */
function recuts(project: Project, clips: [VideoClip, Media][], cutsOf: (media: Media) => number[] | null): unknown[] {
  const fps = fpsOf(project);
  const shots = clips.filter(([clip]) => /B-roll/u.test(clip.name ?? "")).sort(([a], [b]) => a.start - b.start || compareStrings(a.id, b.id));
  const out: unknown[] = [];
  for (let index = 1; index < shots.length; index++) {
    const [before, media] = shots[index - 1]!;
    const [after] = shots[index]!;
    // Back to back: the next starts where this one ends (or inside its dissolve).
    if (after.media !== before.media || after.start <= before.start || after.start > clipEnd(before) + 1) continue;
    const shortest = Math.min(after.start - before.start, after.duration) / fps;
    if (shortest >= RECUT) continue;
    const cuts = cutsOf(media);
    if (cuts === null) continue;
    const [a0, a1] = played(project, before);
    const [b0, b1] = played(project, after);
    const [from, to] = [Math.min(a0, b0), Math.max(a1, b1)];
    if (seats.lone(cuts).some((cut) => cut > from + EDGE && cut < to - EDGE)) continue;
    out.push({
      kind: "broll_recut",
      clip: after.id,
      start: after.start,
      after: before.id,
      seconds: round(shortest * 10) / 10,
      fix: "one camera picture cut up: hold one shot across both (cover_cut_in with one shot there, its push doing the zoom), cutting only to a picture that's new (another camera, a tease, the Windows screen)",
    });
  }
  return out;
}

/** For tests: every file readable again. */
export function resetFailures(): void {
  failed.clear();
}
