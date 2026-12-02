// Their text blurred, in every section of the edit (Sphe, Nov 18 and 19: a
// channel taught to take their subtitles or text out, or where asked): a
// Gaussian blur tracked over the words themselves, never a big still box over
// their band.
//
// Only the stretches the agent marked go (removal_asks.ts `marked`). Each is
// read for its words on screen (screen_text's `Stretch`, the region where
// their text is: their subtitles' band, their labels' boxes) three times a
// second, and twice more between two reads where the words change, appear or
// go, so each change is found within a twelfth of a second: decoded once in
// time order, a frame that shows what the one before it did taken as read
// there, the rest read side by side. What's theirs is
// kept (their band, their labels; never the camera's stamp or what the lesson
// keeps) and its box is the track: between two reads of the same words it
// moves from one to the other (text that slides), across a change it's both
// boxes for the few frames it can't tell, and with no words the blur is off.
//
// The track is kept by file and seconds (`<cache>/cleaned/tracks/`), so a
// re-cut, a second project of the same case, or a restart lays it again with
// nothing read twice. It's laid as one adjustment per clip and stretch, named
// `TRACKED · <clip>`: its box keyframed frame by frame (in project pixels,
// through the clip's own framing as it pushes in, inside a card's picture),
// feathered, padded only a little past the letters, its strength following
// the clip through a dissolve. Laid again only when what it would be changes
// (ids kept otherwise, as clean_strips' are), and taken off when its marks
// change. Where it lies the blur over their band (burned_subtitles `cover`)
// gives way, and their subtitles count as gone (clean_strips.ts
// `strippedFrames`).

import { createHash } from "node:crypto";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

import type { App } from "./app.ts";
import { isOverlay, textStripCovers, TRACKED } from "./clean_strips.ts";
import * as cloud from "./cloud.ts";
import * as cloudMedia from "./cloud_media.ts";
import * as diag from "./diag.ts";
import * as failure from "./failure.ts";
import * as found from "./found.ts";
import { framingAt } from "./frames_fill.ts";
import * as markBlurs from "./mark_blurs.ts";
import type { AdjustmentClip, Keyframe, Media, Project, VideoClip } from "./model.ts";
import { native, type Box, type ScreenText } from "./native/index.ts";
import { join } from "./paths.ts";
import * as playing from "./playing.ts";
import { addTrack, clipEnd, fps as fpsOf, freshId, sample } from "./project.ts";
import * as priority from "./removal_priority.ts";
import { round } from "./rust.ts";
import { stableStringify } from "./stable.ts";
import { NotHeldHere } from "./store.ts";
import * as trace from "./trace.ts";
import { grow, same, slotsOf, track as trackRead, union, type Sample, type TrackPlan } from "./text_track.ts";

export { TRACKED };
export { RATE, partsOf, same, slotsOf, theirLines, theirs, type Part, type Sample, type TrackPlan } from "./text_track.ts";
export type Spans = [number, number][];

/** The house text blur: strong enough that no letter can be read, its edge feathered (at 1080 lines; scaled). */
const RADIUS_AT_1080 = 28;
const FEATHER_AT_1080 = 8;
/** Past the letters each side, as a share of the box's height (at least PAD_LEAST px at 1080). */
const PAD = 0.12;
const PAD_LEAST = 6;
/** More each side across, as a share of the box's height. */
const PAD_ACROSS = 0.3;
/**
 * A new way of tracking is a new file. 2: a box for each line of theirs (or adjacent lines), never one over words far
 * apart; scene text (a sticker, a sign) never a label of theirs (Nov 19: a cage's "Pro-gard" sticker joined the subtitle
 * line into one box over half a woman's body). 3: mid-screen burned-in captions (~35–58% down) and upper stacked lines
 * above the sampled subtitle band are included in the OCR region and track (SMART Cops).
 */
const VERSION = 3;

/** What one file's marked seconds need (text_removal.ts `plan`). */
export interface BlurPlan {
  media: Media;
  /** The file's identity (text_removal `sourceOf`): its tracks are kept by it. */
  source: string;
  /** Source seconds to blur (marked, and in a part the blur takes). */
  spans: Spans;
  /** Their subtitles' band, when found (burned_subtitles); their labels' boxes (text_removal `labelBoxes`). */
  band: Box | null;
  labels: Box[];
  /** The camera's text and what the lesson keeps: never theirs. */
  avoid: Box[];
  /** The parts taken out here: their subtitles, their other text. */
  subtitles: boolean;
  text: boolean;
  /** Their watermark's boxes the agent marked (start_removal `marks` with `box`): source seconds and a box, taken out with their words. */
  marks?: Mark[];
}

/** Their watermark marked where it sits: source seconds [from, to) of the file and its box (shares of its picture). */
export interface Mark {
  from: number;
  to: number;
  box: Box;
}

/** A marked box as a track of its own place ("w<n>": never taken for a still subtitle), there over [from, to). */
export function markTrack(mark: Mark, at: number): Laid {
  const part = { slot: `w${at}`, box: mark.box, words: "their watermark" };
  const shown = (t: number): Sample => ({ t, box: mark.box, words: part.words, parts: [part] });
  return { from: mark.from, to: mark.to, samples: [shown(mark.from), shown(Math.max(mark.from, mark.to - 1e-3)), { t: mark.to, box: null, words: "", parts: [] }] };
}

/** One stretch being tracked or tracked, as check_removal and the waiting row list it. */
export interface BlurPiece {
  key: string;
  media: string;
  name: string;
  from: number;
  to: number;
  /** waiting: for a sign-in, or for this computer to be the one editing the project (`waits`); done again then. */
  state: "queued" | "running" | "done" | "failed" | "waiting";
  why?: string;
}

// ---------------------------------------------------------------------------
// Waiting, never failing, for what passes (Dec 1, #23 and #35)

/** What a piece of either worker says while it waits for a sign-in. */
export const WAITING_FOR_SIGN_IN = "waiting for a sign-in";
/** What a piece says while the project isn't this computer's to change (another computer, or nobody here, edits it). */
export const WAITING_FOR_PROJECT = "laid once this computer is editing the project";

/**
 * Whether reading `media`'s full picture here needs Edit's cloud while there is none (signed out): footage whose
 * original is in the cloud and not on this computer, read through a link the relay signs only for a signed-in person.
 * Until Dec 1 a restart signed out ran every resumed piece into the relay's 401 and kept it failed ("its watermark
 * stays", "couldn't be tracked for the blur"), for good (#23).
 */
export function needsSignIn(cache: string, media: Pick<Media, "cloud">): boolean {
  if (cloud.enabled()) return false;
  const key = media.cloud?.original;
  return typeof key === "string" && key !== "" && cloudMedia.localOriginal(cache, key) === null;
}

/** Whether `error` is the relay refusing the sign-in (signed out, or a sign-in it won't take): passing, never a piece's failure. */
export function signInRefused(error: unknown): boolean {
  if (error instanceof failure.SignedOut) return true;
  const said = diag.messageOf(error);
  return /\(401\)\s*$/u.test(said) || said.includes("Sign in to Edit");
}

/**
 * Told when a project's pieces wait (removal_schedule.ts sets it, and brings the project up to date again once
 * signed in, or once this computer edits it): `signin`, or `project` for one this computer doesn't hold.
 */
export const waits = { onWait: (_id: string, _why: "signin" | "project"): void => {} };

/** One stretch of a file being read in time order (`reader.open`). */
export interface Reading {
  /** The lines at each of `times`, the frames at `keep` held for a read after (a read between two that differ). */
  read(times: number[], keep: number[]): Promise<ScreenText[][]>;
  close(): void;
}

/** What reads the words on screen: the engine's (tests put a stand-in here). */
export const reader = {
  open: (input: string, size: [number, number], fps: number, region: Box): Reading => {
    const engine = native();
    // One decode carried through the stretch (Nov 19: a read at a time, each a seek into a cloud original, took 2 s a read).
    if (engine.screenTextStretch !== undefined && engine.screenTextStretchRead !== undefined) {
      const id = engine.screenTextStretch(input, size, fps, region);
      return { read: (times, keep) => engine.screenTextStretchRead!(id, times, keep), close: () => engine.screenTextStretchClose?.(id) };
    }
    const at = engine.screenTextAt;
    if (at === undefined) throw new Error("this build of Edit can't read words in a region yet");
    return { read: (times) => at(input, size, fps, region, times), close: () => {} };
  },
};

// ---------------------------------------------------------------------------
// Which words are theirs

/** Where their text may be: their band (with extra upper headroom for mid-screen/multi-line captions) and labels, grown; else mid-to-lower frame for subtitles not found yet, or all of it. */
export function regionOf(plan: Pick<BlurPlan, "band" | "labels" | "subtitles" | "text">): Box {
  const boxes: Box[] = [];
  if (plan.subtitles) {
    if (plan.band !== null) {
      const [x0, y0, x1, y1] = grow(plan.band, 0.06);
      // When captions already sit above the bottom quarter, allow extra headroom above the sampled band for taller upper lines.
      const top = plan.band[1] < 0.75 ? Math.max(0, Math.min(y0, plan.band[1] - 0.1)) : y0;
      boxes.push([x0, top, x1, y1]);
    } else {
      boxes.push([0.04, 0.35, 0.96, 1]);
    }
  }
  if (plan.text) boxes.push(...plan.labels.map((box) => grow(box, 0.05)));
  return boxes.length === 0 ? [0, 0, 1, 1] : boxes.reduce(union);
}

/** Their text's reads over source seconds [from, to) (text_track.ts `track`), giving way to a play between chunks. */
export const track = (plan: TrackPlan, from: number, to: number, read: (times: number[], keep: number[]) => Promise<ScreenText[][]>): Promise<Sample[]> => trackRead(plan, from, to, read, async () => {
  const wait = () => playing.whenIdle(() => false, playing.YIELD_MOST_MS);
  // A wait of its read only when there's a play to give way to (not a stage between every chunk).
  await (playing.isIdle() ? wait() : trace.wait("a play here", wait, priority.SILENT));
});

/** Their text's box at source second `t` of a track (see the top), null where there's none. */
export function boxAt(samples: Sample[], t: number): Box | null {
  if (samples.length === 0) return null;
  // The last read at or before t (the first when t is before them all).
  let [lo, hi] = [0, samples.length - 1];
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (samples[mid]!.t <= t) lo = mid;
    else hi = mid - 1;
  }
  const i = lo;
  const a = samples[i]!;
  const b = samples[i + 1];
  if (b === undefined || t <= a.t) return a.box;
  if (a.box !== null && b.box !== null) {
    if (!same(a, b)) return union(a.box, b.box);
    const k = (t - a.t) / (b.t - a.t);
    return a.box.map((value, at) => value + (b.box![at]! - value) * k) as Box;
  }
  // Came or went between two reads: blurred across all of it (never a frame of it sharp).
  return a.box ?? b.box;
}

// ---------------------------------------------------------------------------
// Laid on the timeline

/** How near a slope is to the edge of what fits before rounding could decide it. */
const SLOPE_EDGE = 1e-9;

/** Keys over frames [0, values.length) that follow `values` within `tolerance`, linear between (a jump is two keys a frame apart). */
export function keysFor(values: number[], tolerance: number): Keyframe[] {
  const keys: number[] = [0];
  let last = 0;
  // The slopes from the last key that pass within tolerance of every frame since: one look a frame, not a walk back
  // over all of them (a long still caption's walk was most of a plan's time). Only a slope on the very edge is walked,
  // so the keys come out exactly as that walk made them and a saved blur still matches its saved self.
  let low = -Infinity;
  let high = Infinity;
  for (let end = 2; end <= values.length; end++) {
    // Can the line from the last key to frame end-1 carry every frame between within tolerance?
    const to = end - 1;
    if (to - 1 > last) {
      const run = to - 1 - last;
      low = Math.max(low, (values[to - 1]! - tolerance - values[last]!) / run);
      high = Math.min(high, (values[to - 1]! + tolerance - values[last]!) / run);
    }
    const slope = (values[to]! - values[last]!) / (to - last);
    let fits = slope > low + SLOPE_EDGE && slope < high - SLOPE_EDGE;
    if (!fits && slope >= low - SLOPE_EDGE && slope <= high + SLOPE_EDGE) {
      fits = true;
      for (let f = last + 1; f < to; f++) {
        const expected = values[last]! + ((values[to]! - values[last]!) * (f - last)) / (to - last);
        if (Math.abs(expected - values[f]!) > tolerance) {
          fits = false;
          break;
        }
      }
    }
    if (!fits) {
      keys.push(to - 1);
      last = to - 1;
      low = -Infinity;
      high = Infinity;
    }
  }
  if (values.length > 1 && keys.at(-1) !== values.length - 1) keys.push(values.length - 1);
  return keys.map((frame) => ({ frame, value: round(values[frame]! * 1000) / 1000, ease: "linear" as const }));
}

/** One tracked stretch for a clip: the file's source seconds [from, to) and their track. */
export interface Laid {
  from: number;
  to: number;
  samples: Sample[];
}

/**
 * The tracked blurs over `clip` (footage `media`) for each of `tracks`: one
 * adjustment a stretch it shows of them, its box and strength keyed frame
 * by frame. Ids and lanes are left to `lay`.
 */
export function blursFor(project: Project, clip: VideoClip, media: Media, tracks: Laid[]): AdjustmentClip[] {
  const fps = fpsOf(project);
  const { width, height } = project.settings;
  const [mw, mh] = [media.width || width, media.height || height];
  const scaleOf = height / 1080;
  const feather = Math.max(2, Math.round(FEATHER_AT_1080 * scaleOf));
  // Where the clip shows at all, and its strength through a dissolve: mark_blurs' runs, for a box the size of the picture.
  const runs = markBlurs.blursFor(project, clip, media, { text: "their text", box: [0, 0, 1, 1] });
  const out: AdjustmentClip[] = [];
  const sourceAt = (frame: number) => clip.source_in + ((frame - clip.start) / fps) * clip.speed;
  for (const run of runs) {
    for (const one of tracks.flatMap((laid) => [...slotsOf(laid.samples).values()].map((samples) => ({ ...laid, samples })))) {
      // The run's frames whose source seconds are in [from, to).
      let start = Math.max(run.start, clip.start + Math.ceil(((one.from - clip.source_in) / clip.speed) * fps - 1e-6));
      let end = Math.min(clipEnd(run), clip.start + Math.ceil(((one.to - clip.source_in) / clip.speed) * fps - 1e-6));
      while (start < end && boxAt(one.samples, sourceAt(start)) === null) start++;
      while (end > start && boxAt(one.samples, sourceAt(end - 1)) === null) end--;
      if (end - start < 2) continue;
      const fade = run.keyframes?.opacity;
      const values: { x: number[]; y: number[]; w: number[]; h: number[]; opacity: number[] } = { x: [], y: [], w: [], h: [], opacity: [] };
      let held: Box | null = null;
      // A frame with no words keeps the box of the nearest with them (the blur is off there; its box mustn't sweep).
      const boxes = Array.from({ length: end - start }, (_, at) => boxAt(one.samples, sourceAt(start + at)));
      const nextShown: (Box | null)[] = new Array(boxes.length).fill(null);
      for (let at = boxes.length - 1; at >= 0; at--) nextShown[at] = boxes[at] ?? nextShown[at + 1] ?? null;
      boxes.forEach((box, at) => {
        const frame = start + at;
        const shown = box ?? held ?? nextShown[at]!;
        if (box !== null) held = box;
        const into = frame - clip.start;
        const { x, y, scale } = framingAt(clip, into);
        const fit = Math.min(width / mw, height / mh) * scale;
        const [x0, y0, x1, y1] = shown;
        const h = (y1 - y0) * mh * fit;
        const pad = Math.max(PAD_LEAST * scaleOf, PAD * h) + feather;
        // OCR's box stops short of a line's first and last letters (a letter showed at each end, Nov 18): a letter's width more across.
        const across = pad + PAD_ACROSS * h;
        let rect: [number, number, number, number] = [((x0 + x1) / 2 - 0.5) * mw * fit + x, ((y0 + y1) / 2 - 0.5) * mh * fit + y, (x1 - x0) * mw * fit + 2 * across, h + 2 * pad];
        if (scale < 0.99) rect = markBlurs.insidePicture(project, clip, media, rect, into);
        values.x.push(rect[0]);
        values.y.push(rect[1]);
        values.w.push(rect[2]);
        values.h.push(rect[3]);
        const strength = fade !== undefined && fade.length > 0 ? (sample(fade, frame - run.start) ?? 1) : 1;
        values.opacity.push(box === null ? 0 : strength);
      });
      const keyframes: Record<string, Keyframe[]> = {};
      const params = { "blur.x": values.x, "blur.y": values.y, "blur.width": values.w, "blur.height": values.h } as const;
      for (const [param, list] of Object.entries(params)) {
        const keys = keysFor(list, 0.75);
        if (keys.length > 1 && keys.some((key) => Math.abs(key.value - keys[0]!.value) > 0.5)) keyframes[param] = keys;
      }
      if (values.opacity.some((value) => value < 0.999)) keyframes.opacity = keysFor(values.opacity, 0.01);
      out.push({
        id: "",
        track: "",
        start,
        duration: end - start,
        color: "blue",
        name: `${TRACKED} · ${clip.id}`,
        fade_in: 0,
        fade_out: 0,
        ...(Object.keys(keyframes).length > 0 ? { keyframes } : {}),
        type: "adjustment",
        grade: { exposure: 0, contrast: 0, saturation: 0, temperature: 0, vignette: 0 },
        blur: { radius: Math.round(RADIUS_AT_1080 * scaleOf), x: round(values.x[0]!), y: round(values.y[0]!), width: round(values.w[0]!), height: round(values.h[0]!), feather, shape: "rect" },
        opacity: 1,
      } as AdjustmentClip);
    }
  }
  return out;
}

const isTracked = (clip: Project["clips"][number]) => clip.type === "adjustment" && (clip.name ?? "").startsWith(`${TRACKED} · `);
/** `value` without the fields a saved project leaves out: 0, false, "", null and empty lists or objects (at every depth). */
function written(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(written);
  if (value === null || typeof value !== "object") return value;
  const out: Record<string, unknown> = {};
  for (const [key, one] of Object.entries(value)) {
    const kept = written(one);
    const empty = kept === 0 || kept === false || kept === "" || kept === null || kept === undefined
      || (Array.isArray(kept) && kept.length === 0) || (typeof kept === "object" && kept !== null && !Array.isArray(kept) && Object.keys(kept).length === 0);
    if (!empty) out[key] = kept;
  }
  return out;
}

/**
 * What a tracked blur is, apart from its id and lane, as its saved self reads back: keys sorted (a saved project's
 * keyframes come back in the file's order, blur.height, blur.width, blur.x, blur.y, a fresh one's in blursFor's) and
 * its empty fields left out (the file drops a centred blur's x of 0). Nov 20, prod Edit: no moving or centred blur ever
 * matched its saved self, so each track done took out and laid again all of Boyfriends' ~690, a 3.7 MB revision
 * every 20-50 s, and the server's one thread stayed busy with them and the page with it.
 */
const shapeOf = (clip: Project["clips"][number]) => stableStringify(written({ ...clip, id: "", track: "" }));
/** The footage clip a tracked blur is over (its name ends with the clip's id). */
const ownerOf = (clip: Project["clips"][number]) => (clip.name ?? "").slice(`${TRACKED} · `.length);

/**
 * The lanes from just above `owner`'s track up through the lanes laid over it (clean_strips' strips, the tracked
 * blurs' own): where a tracked blur over that clip goes, so it blurs that picture alone and never our captions or
 * graphics over it (Nov 19, the Boyfriends intro: a lane "above every picture" sat over caption tracks that also
 * hold B-roll and the title card, and Kelly's and the officer's captions were blurred). [first index, last index].
 */
function aboveOwner(project: Project, lanes: Lanes, owner: string): [number, number] | null {
  const track = lanes.clips.get(owner)?.track;
  const at = track === undefined ? -1 : (lanes.at.get(track) ?? -1);
  if (at < 0) return null;
  let last = at;
  for (let index = at + 1; index < project.tracks.length; index++) {
    if (!laidOver(lanes, project.tracks[index]!.id)) break;
    last = index;
  }
  return [at + 1, last];
}

/**
 * The project's clips and lanes looked up by id for one `lay`. Each of a long edit's blurs asked for its lane by walking
 * every clip once per lane: 4.5 s of the server's one thread per plan on the Boyfriends edit (683 blurs, 3,672 clips),
 * every time the finder finished a file.
 */
type Lanes = {
  clips: Map<string, Project["clips"][number]>;
  onTrack: Map<string, Project["clips"][number][]>;
  at: Map<string, number>;
  /** Whether a lane holds only what's laid over a picture (asked once, until a clip lands on it). */
  over: Map<string, boolean>;
};

function indexOfTracks(project: Project): Map<string, number> {
  const at = new Map<string, number>();
  project.tracks.forEach((track, index) => {
    if (!at.has(track.id)) at.set(track.id, index);
  });
  return at;
}

function lanesOf(project: Project): Lanes {
  const lanes: Lanes = { clips: new Map(), onTrack: new Map(), at: indexOfTracks(project), over: new Map() };
  for (const clip of project.clips) landed(lanes, clip);
  return lanes;
}

/** Notes `clip` on its lane. */
function landed(lanes: Lanes, clip: Project["clips"][number]): void {
  if (!lanes.clips.has(clip.id)) lanes.clips.set(clip.id, clip);
  const mine = lanes.onTrack.get(clip.track);
  if (mine === undefined) lanes.onTrack.set(clip.track, [clip]);
  else mine.push(clip);
  lanes.over.delete(clip.track);
}

function laidOver(lanes: Lanes, track: string): boolean {
  let over = lanes.over.get(track);
  if (over === undefined) {
    const mine = lanes.onTrack.get(track) ?? [];
    over = mine.length > 0 && mine.every((clip) => isOverlay(clip) || isTracked(clip));
    lanes.over.set(track, over);
  }
  return over;
}

/** A lane for a tracked blur over `owner`'s frames [start, end): one of the tracked blurs' own among `aboveOwner`, free then, else a new one at its top. */
function laneOver(project: Project, lanes: Lanes, owner: string, start: number, end: number): string {
  const span = aboveOwner(project, lanes, owner);
  if (span === null) return markBlurs.laneFor(project, start, end, TRACKED);
  for (let index = span[0]; index <= span[1]; index++) {
    const lane = project.tracks[index]!;
    const mine = lanes.onTrack.get(lane.id) ?? [];
    if (mine.length > 0 && mine.every(isTracked) && !mine.some((clip) => clip.start < end && start < clipEnd(clip))) return lane.id;
  }
  const id = addTrack(project, "video");
  const track = project.tracks.find((one) => one.id === id)!;
  project.tracks.splice(project.tracks.indexOf(track), 1);
  project.tracks.splice(span[1] + 1, 0, track);
  return id;
}

/** Whether a tracked blur sits where `laneOver` would put it (a blur laid before Nov 19's fix may sit over our captions). */
function wellPlaced(project: Project, lanes: Lanes, clip: Project["clips"][number]): boolean {
  const span = aboveOwner(project, lanes, ownerOf(clip));
  const at = lanes.at.get(clip.track) ?? -1;
  return span === null || (at >= span[0] && at <= span[1]);
}

/**
 * Lays `want` (from `blursFor`) in `project`: those already there as they'd be
 * are kept (their ids and lanes), any existing tracked blur for which `keep`
 * returns true stays untouched (e.g. files without a complete record on this
 * computer, or pre-Stop blurs outside a partial post-Stop ask), the rest of the
 * tracked blurs go, and the missing are added. Returns whether anything changed.
 */
export function lay(project: Project, want: AdjustmentClip[], keep: (clip: AdjustmentClip) => boolean = () => false): boolean {
  const standing = new Map<string, string[]>();
  const before = lanesOf(project);
  // One on a lane over our captions (laid before the lane rule) is laid again where it belongs.
  for (const clip of project.clips) {
    if (!isTracked(clip) || !wellPlaced(project, before, clip)) continue;
    const shape = shapeOf(clip);
    const alike = standing.get(shape);
    if (alike === undefined) standing.set(shape, [clip.id]);
    else alike.push(clip.id);
  }
  const kept = new Set<string>();
  const missing: AdjustmentClip[] = [];
  for (const one of want) {
    const match = standing.get(shapeOf(one))?.shift();
    if (match !== undefined) kept.add(match);
    else missing.push(one);
  }
  const gone = project.clips.filter((clip): clip is AdjustmentClip => clip.type === "adjustment" && isTracked(clip) && !kept.has(clip.id) && !keep(clip));
  if (gone.length === 0 && missing.length === 0) return false;
  const emptied = new Set(gone.map((clip) => clip.track));
  const leaving = new Set<Project["clips"][number]>(gone);
  project.clips = project.clips.filter((clip) => !leaving.has(clip));
  const used = new Set(project.clips.map((clip) => clip.track));
  project.tracks = project.tracks.filter((track) => !emptied.has(track.id) || used.has(track.id));
  const lanes = lanesOf(project);
  for (const one of missing) {
    const clip = { ...one, id: freshId(project, "c") } as AdjustmentClip;
    const count = project.tracks.length;
    clip.track = laneOver(project, lanes, ownerOf(clip), clip.start, clipEnd(clip));
    if (project.tracks.length !== count) lanes.at = indexOfTracks(project);
    project.clips.push(clip);
    landed(lanes, clip);
  }
  return true;
}

// ---------------------------------------------------------------------------
// The work, in the background

export interface EnsureOptions {
  /** When true (stopped or part-stopped), existing tracked blurs outside newly-asked known spans are preserved. */
  preserveExisting?: boolean;
  /** Media ids this computer has a complete record for; blurs on any other media id are never removed. */
  knownMedia?: Set<string>;
}

const pieces = new Map<string, Map<string, BlurPiece>>();
/** Each project's last plans (a track that's done lays them again). */
const plans = new Map<string, BlurPlan[]>();
/** Each project's preservation options for `layNow`. */
const optionsByProject = new Map<string, EnsureOptions>();
/** Per-project stop generation: in-flight tracks from before a Stop are dropped instead of laid. */
const stopGen = new Map<string, number>();
/** Tracks read, by file and seconds. */
const tracks = new Map<string, Sample[]>();
/** An OCR read in flight can serve more than one project. */
const readingTracks = new Map<string, { result: Promise<Sample[] | null>; wanted: (() => boolean)[] }>();
/** Tracks already uploaded to R2 in this process (avoids repeat PUTs on lazy disk backfill). */
const sharedTracks = new Set<string>();
/** Tracks to read, each with its project (a media id like "m6" is only unique within one). */
const queue: { key: string; project: string; run: () => Promise<void> }[] = [];
/** Each stretch's stage of its project's run ("blur track"): how it ended, from its piece. */
function endTrack(span: trace.Span | null, piece: BlurPiece, wanted: boolean): void {
  if (span === null) return;
  if (!wanted) span.end("cancelled", "stopped by the person");
  else if (piece.state === "done") span.end();
  else if (piece.state === "failed") span.end("failed", piece.why);
  else if (piece.state === "waiting") span.end("cancelled", piece.why);
  else span.end("cancelled", "not wanted any more");
}
let busy: Promise<void> | null = null;

const trackKey = (source: string, from: number, to: number) => `${source}|${Math.round(from * 1000)}|${Math.round(to * 1000)}`;
const fileOf = (app: App, source: string, from: number, to: number) =>
  join(app.store.cacheDir(), "cleaned", "tracks", source.replace(/[^a-z0-9]+/giu, "-").slice(0, 80), `${Math.round(from * 1000)}-${Math.round(to * 1000)}.v${VERSION}.json`);
const cloudTrackKey = (source: string, from: number, to: number) =>
  `edit/cleaned/tracks/${createHash("sha256").update(source).digest("hex").slice(0, 32)}/${Math.round(from * 1000)}-${Math.round(to * 1000)}.v${VERSION}.json`;

function writeLocalTrack(app: App, source: string, from: number, to: number, samples: Sample[]): void {
  const file = fileOf(app, source, from, to);
  // Its folder (paths.join keeps ".." as a name: Nov 19, every track's file was made a folder and its write failed, EISDIR).
  fs.mkdirSync(path.dirname(file), { recursive: true });
  // A folder left in its place by a build before: empty, made by that mistake.
  if (fs.statSync(file, { throwIfNoEntry: false })?.isDirectory() === true) fs.rmSync(file, { recursive: true, force: true });
  fs.writeFileSync(`${file}.tmp`, JSON.stringify(samples));
  fs.renameSync(`${file}.tmp`, file);
  tracks.set(trackKey(source, from, to), samples);
}

async function saveCloudTrack(source: string, from: number, to: number, samples: Sample[]): Promise<void> {
  if (!cloud.enabled()) return;
  const key = trackKey(source, from, to);
  try {
    const put = await fetch(await cloud.presign(cloudTrackKey(source, from, to), "PUT"), {
      method: "PUT",
      body: JSON.stringify(samples),
      headers: { "content-type": "application/json" },
      signal: AbortSignal.timeout(30_000),
    });
    if (put.ok) sharedTracks.add(key);
  } catch (error) {
    diag.warn("removal", `track cache couldn't go up: ${diag.messageOf(error)}`);
  }
}

async function fetchCloudTrack(app: App, source: string, from: number, to: number): Promise<Sample[] | null> {
  if (!cloud.enabled()) return null;
  try {
    const answer = await fetch(await cloud.presign(cloudTrackKey(source, from, to), "GET"), { signal: AbortSignal.timeout(15_000) });
    if (!answer.ok) return null;
    const raw = (await answer.json().catch(() => null)) as Sample[] | null;
    if (!Array.isArray(raw)) return null;
    writeLocalTrack(app, source, from, to, raw);
    sharedTracks.add(trackKey(source, from, to));
    return raw;
  } catch {
    return null;
  }
}

function shareKept(source: string, from: number, to: number, samples: Sample[]): void {
  if (!cloud.enabled()) return;
  const key = trackKey(source, from, to);
  if (sharedTracks.has(key)) return;
  sharedTracks.add(key);
  void saveCloudTrack(source, from, to, samples);
}

function known(app: App, source: string, from: number, to: number): Sample[] | null {
  const key = trackKey(source, from, to);
  const hit = tracks.get(key);
  if (hit !== undefined) return hit;
  // The finder's boxes for the file, where it has read it (found.ts): nothing is tracked then.
  const made = found.samplesFor(app, source, from, to);
  if (made !== null) {
    tracks.set(key, made);
    return made;
  }
  try {
    const kept = JSON.parse(fs.readFileSync(fileOf(app, source, from, to), "utf8")) as Sample[];
    tracks.set(key, kept);
    shareKept(source, from, to, kept);
    return kept;
  } catch {
    return null;
  }
}

/** Whether this computer already has a track (in memory, via finder, or on disk) for `(source, from, to)`. */
export function hasKnownTrack(app: App, source: string, from: number, to: number): boolean {
  return known(app, source, from, to) !== null;
}

/** Recheck the cache when the job actually runs. Another project may have read it while it queued. */
function acquireTrack(app: App, id: string, plan: BlurPlan, from: number, to: number, wanted: () => boolean): Promise<Sample[] | null> {
  const { media, source } = plan;
  const kept = known(app, source, from, to);
  if (kept !== null) return Promise.resolve(kept);
  const key = `${app.store.home}|${trackKey(source, from, to)}`;
  const pending = readingTracks.get(key);
  if (pending !== undefined) {
    pending.wanted.push(wanted);
    return trace.wait("the same stretch read for another project", () => pending.result, priority.SILENT);
  }
  const requests = [wanted];
  const run = (async () => {
    const cloudTrack = await trace.step("its track from the cloud", () => fetchCloudTrack(app, source, from, to), priority.SILENT);
    if (cloudTrack !== null) {
      trace.attrs({ kept: true });
      return cloudTrack;
    }
    const started = Date.now();
    const size: [number, number] = [media.width || 1920, media.height || 1080];
    if (!requests.some((current) => current())) return null;
    const input = await trace.step("the footage", () => cloudMedia.originalInput(app.store.cacheDir(), media), priority.SILENT);
    if (!requests.some((current) => current())) return null;
    const samples = await trace.step("read their words", async () => {
      const reading = reader.open(input, size, media.fps || 30, regionOf(plan));
      const read = await track(plan, from, to, (times, keep) => reading.read(times, keep)).finally(() => reading.close());
      trace.attrs({ reads: read.length, words: read.filter((one) => one.box !== null).length });
      return read;
    }, priority.SILENT);
    writeLocalTrack(app, source, from, to, samples);
    void trace.step("upload its track", () => saveCloudTrack(source, from, to, samples), priority.SILENT);
    diag.info("removal", `${id}: ${media.name} ${Math.round(from)}–${Math.round(to)} s tracked for the blur in ${Math.round((Date.now() - started) / 1000)} s (${samples.length} reads, words in ${samples.filter((one) => one.box !== null).length})`);
    return samples;
  })().finally(() => readingTracks.delete(key));
  readingTracks.set(key, { result: run, wanted: requests });
  return run;
}

/** Pulls missing tracks for `plans` from R2 into local cache so a moved project re-lays blurs without re-tracking. */
export async function hydrate(app: App, given: BlurPlan[]): Promise<void> {
  if (!cloud.enabled() || given.length === 0) return;
  const missing: { source: string; from: number; to: number }[] = [];
  const seen = new Set<string>();
  for (const plan of given) {
    for (const [from, to] of plan.spans) {
      if (known(app, plan.source, from, to) !== null) continue;
      const key = trackKey(plan.source, from, to);
      if (seen.has(key)) continue;
      seen.add(key);
      missing.push({ source: plan.source, from, to });
    }
  }
  if (missing.length === 0) return;
  await Promise.all(missing.map(({ source, from, to }) => fetchCloudTrack(app, source, from, to)));
}

/** Pulls referenced tracks (from a project's cloud removal state) from R2 into local cache. */
export async function pullTracks(app: App, refs: { source: string; from: number; to: number }[]): Promise<void> {
  if (!cloud.enabled() || refs.length === 0) return;
  const missing = refs.filter(({ source, from, to }) => known(app, source, from, to) === null);
  if (missing.length === 0) return;
  await Promise.all(missing.map(({ source, from, to }) => fetchCloudTrack(app, source, from, to)));
}

// A file read again by the finder: the tracks made from its old boxes go.
found.whenRead.push((source) => {
  for (const key of [...tracks.keys()]) if (key.startsWith(`${source}|`) && found.isFound(tracks.get(key)!)) tracks.delete(key);
});

/** Called when a project saves or reuses a track (removal_asks.ts records its ref in the project's cloud state). */
export const onTrackSaved: ((app: App, id: string, ref: { source: string; from: number; to: number }) => void)[] = [];

/** The project's stretches being tracked or tracked. */
export function piecesOf(id: string): BlurPiece[] {
  return [...(pieces.get(id)?.values() ?? [])].sort((a, b) => a.media.localeCompare(b.media) || a.from - b.from);
}

/** How many of the project's stretches are still being tracked. */
export const outOf = (id: string): number => piecesOf(id).filter((one) => one.state === "queued" || one.state === "running").length;
/** How many of the project's stretches wait (for a sign-in, or for this computer to edit the project). */
export const waitingOf = (id: string): number => piecesOf(id).filter((one) => one.state === "waiting").length;

/** Each file's tracked stretches the timeline needs now (only those read). */
function laidOf(app: App, id: string): Map<string, Laid[]> {
  const out = new Map<string, Laid[]>();
  for (const plan of plans.get(id) ?? []) {
    for (const [from, to] of plan.spans) {
      const samples = known(app, plan.source, from, to);
      if (samples !== null) out.set(plan.media.id, [...(out.get(plan.media.id) ?? []), { from, to, samples }]);
    }
    // Their watermark's marked boxes: blurred as they are (until the model takes them out, where it does).
    (plan.marks ?? []).forEach((mark, at) => out.set(plan.media.id, [...(out.get(plan.media.id) ?? []), markTrack(mark, at)]));
  }
  return out;
}

/** A finder's track without captions already covered by a saved subtitle strip. */
const beside = new WeakMap<Sample[], Sample[] | null>();
function besideCaptions(samples: Sample[]): Sample[] | null {
  if (beside.has(samples)) return beside.get(samples)!;
  const rest = samples.map((one): Sample => {
    const parts = (one.parts ?? []).filter((part) => !found.isCaption(part.slot));
    const box = parts.length === 0 ? null : parts.reduce<Box>((all, part) => union(all, part.box), parts[0]!.box);
    return { t: one.t, box, words: "", parts };
  });
  const out = rest.some((one) => one.box !== null) ? rest : null;
  beside.set(samples, out);
  return out;
}

/** The tracked blurs `project` should have now, over every clip of their footage (respecting existing subtitle strips). */
function wanted(app: App, project: Project): AdjustmentClip[] {
  const laid = laidOf(app, project.id);
  const out: AdjustmentClip[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "video") continue;
    // Where a strip took their words out, no blur over them; the finder's labels and marks there keep theirs (the strip is the captions' only).
    const mine = laid.get(clip.media)?.flatMap((one): Laid[] => {
      if (!textStripCovers(project, clip.media, one.from, one.to)) return [one];
      if (!found.isFound(one.samples)) return [];
      const rest = besideCaptions(one.samples);
      return rest === null ? [] : [{ ...one, samples: rest }];
    });
    const media = project.media.find((one) => one.id === clip.media);
    if (mine === undefined || media === undefined) continue;
    out.push(...blursFor(project, clip, media, mine));
  }
  return out;
}

/**
 * Decides whether an existing tracked blur not matched by `want` must be kept:
 * - Never remove tracked blurs for a footage file this computer has no complete record for yet (`knownMedia`),
 *   or over source seconds whose track is still untracked;
 * - On a stopped/part-stopped project (`preserveExisting`), preserve every existing blur outside the newly-asked known spans.
 */
function keepFor(app: App, project: Project, id: string): (clip: AdjustmentClip) => boolean {
  const opts = optionsByProject.get(id);
  const projectPlans = plans.get(id) ?? [];
  const fps = fpsOf(project);
  const videos = new Map<string, VideoClip>();
  for (const clip of project.clips) if (clip.type === "video") videos.set(clip.id, clip);
  return (clip) => {
    const owner = videos.get(ownerOf(clip));
    if (owner === undefined) return false;
    if (opts?.knownMedia !== undefined && !opts.knownMedia.has(owner.media)) return true;
    const speed = owner.speed || 1;
    const clipFrom = owner.source_in + ((clip.start - owner.start) / fps) * speed;
    const clipTo = owner.source_in + ((clipEnd(clip) - owner.start) / fps) * speed;
    const mediaPlans = projectPlans.filter((plan) => plan.media.id === owner.media);
    // Still tracking a span overlapping this existing blur: keep the existing blur until the new track arrives.
    if (mediaPlans.some((plan) => plan.spans.some(([from, to]) => from < clipTo && to > clipFrom && known(app, plan.source, from, to) === null))) return true;
    if (opts?.preserveExisting === true) {
      const coveredByAsked = mediaPlans.some((plan) => plan.spans.some(([from, to]) => from < clipTo && to > clipFrom && known(app, plan.source, from, to) !== null));
      if (!coveredByAsked) return true;
    }
    return false;
  };
}

async function layNow(app: App, id: string, gen?: number): Promise<void> {
  if (gen !== undefined && (stopGen.get(id) ?? 0) !== gen) return;
  const live = app.store.get(id);
  if (live === null) return;
  const want = wanted(app, live.project);
  const keep = keepFor(app, live.project, id);
  // Nothing to change: no save (an unchanged save would still wake every watcher).
  if (lay(structuredClone(live.project), want, keep) === false) return;
  // A stage of the project's run (under the stretch read for it, when it's that): its wait for a play of it, and the write.
  await trace.within(priority.spanOf(id), () => trace.step("lay its blurs", () => layWanted(app, id, gen), priority.SILENT));
}

async function layWanted(app: App, id: string, gen?: number): Promise<void> {
  // A quick write to this project: only its own play holds it (playing.ts `whenProjectIdle`).
  await (playing.busyWith(id) ? trace.wait("a play of the project", () => playing.whenProjectIdle(id), priority.SILENT) : playing.whenProjectIdle(id));
  if (gen !== undefined && (stopGen.get(id) ?? 0) !== gen) return;
  try {
    // Edit's own write: never taking the lock of a project this computer doesn't hold (Dec 1, #35). Its tracks stay
    // here and are laid once it does.
    await app.store.update(
      id,
      "text removal",
      (project) => {
        if (gen !== undefined && (stopGen.get(id) ?? 0) !== gen) return;
        lay(project, wanted(app, project), keepFor(app, project, id));
      },
      undefined,
      { background: true },
    );
  } catch (error) {
    if (!(error instanceof NotHeldHere)) throw error;
    diag.info("removal", `${id}: its tracked blurs wait: ${error.message}`);
    waits.onWait(id, "project");
  }
}

/**
 * Brings project `id`'s tracked blurs up to `given` (text_removal.ts's plan
 * of the blur's files): what's tracked is laid at once, what isn't is read in
 * the background and laid as each is done, what's no longer wanted goes.
 */
export async function ensure(app: App, id: string, given: BlurPlan[], options: EnsureOptions = {}): Promise<void> {
  const gen = stopGen.get(id) ?? 0;
  plans.set(id, given);
  optionsByProject.set(id, options);
  const mine = new Map<string, BlurPiece>();
  const was = pieces.get(id);
  for (const plan of given) {
    for (const [from, to] of plan.spans) {
      const key = `blur:${plan.media.id}@${Math.round(from * 1000)}-${Math.round(to * 1000)}`;
      const had = was?.get(key);
      const hit = known(app, plan.source, from, to);
      if (hit !== null) {
        mine.set(key, { key, media: plan.media.id, name: plan.media.name, from, to, state: "done" });
        if (!found.isFound(hit)) for (const listener of onTrackSaved) listener(app, id, { source: plan.source, from, to });
        continue;
      }
      if (had !== undefined && had.state !== "done") {
        mine.set(key, had);
        if (had.state === "failed") continue;
        if (queue.some((one) => one.key === key && one.project === id) || had.state === "running") continue;
      }
      const piece: BlurPiece = { key, media: plan.media.id, name: plan.media.name, from, to, state: "queued" };
      mine.set(key, piece);
      // Tracked: its words read (or its track brought down), then laid.
      const readOne = async () => {
        // Its footage only the cloud has, signed out: it waits for the sign-in, never read into the relay's refusal.
        if (known(app, plan.source, from, to) === null && needsSignIn(app.store.cacheDir(), plan.media)) {
          piece.state = "waiting";
          piece.why = WAITING_FOR_SIGN_IN;
          waits.onWait(id, "signin");
          return;
        }
        piece.state = "running";
        delete piece.why;
        try {
          const samples = await acquireTrack(app, id, plan, from, to, () => (stopGen.get(id) ?? 0) === gen);
          if (samples === null) return;
          piece.state = "done";
          if ((stopGen.get(id) ?? 0) !== gen) return;
          if (!found.isFound(samples)) for (const listener of onTrackSaved) listener(app, id, { source: plan.source, from, to });
        } catch (error) {
          // The relay refused the sign-in: it waits for one and is tracked then (#23), never kept failed.
          if (signInRefused(error)) {
            piece.state = "waiting";
            piece.why = WAITING_FOR_SIGN_IN;
            diag.info("removal", `${id}: ${plan.media.name} ${Math.round(from)}–${Math.round(to)} s waits for a sign-in to be tracked for the blur`);
            waits.onWait(id, "signin");
            return;
          }
          piece.state = "failed";
          piece.why = diag.messageOf(error);
          if ((stopGen.get(id) ?? 0) !== gen) return;
          diag.warn("removal", `${id}: ${plan.media.name} ${Math.round(from)}–${Math.round(to)} s couldn't be tracked for the blur: ${piece.why}`);
        }
        if ((stopGen.get(id) ?? 0) !== gen) return;
        await layNow(app, id, gen).catch((error: unknown) => diag.warn("removal", `${id}: laying the tracked blur: ${diag.messageOf(error)}`));
      };
      const queuedAt = Date.now();
      queue.push({
        key,
        project: id,
        run: async () => {
          if ((stopGen.get(id) ?? 0) !== gen) return;
          // A stage of its project's run, from when it left the line: the track kept in the cloud, else its words read here; then laid.
          const span = priority.runs.of(id)?.child("blur track", { ...priority.SILENT, attrs: { media: plan.media.id, from, seconds: to - from, queued_ms: Date.now() - queuedAt } }) ?? null;
          try {
            await trace.within(span, () => readOne());
          } finally {
            endTrack(span, piece, (stopGen.get(id) ?? 0) === gen);
          }
        },
      });
    }
  }
  pieces.set(id, mine);
  await layNow(app, id, gen);
  drain();
}

/**
 * Tracks read at once: one on a Mac (its OCR beside the editor's own work), several on a Linux machine with cores to
 * spare (Nov 19, Sphe's Linux prod Edit: one at a time read 3.3 s for each second of footage, ~150 stretches of two
 * compilations' later cases would have taken all day). At most 3: six at once held ~21 FFmpeg decoders, 8 GB, and the
 * server stalled at its memory limit (each is one decoder now, its reads on 3 or 4 threads, screen_text.rs `Stretch`).
 */
export const AT_ONCE = process.platform === "linux" ? Math.min(3, Math.max(1, Math.floor(os.cpus().length / 8))) : 1;
function drain(): void {
  if (busy !== null) return;
  // Each stretch runs under its own stage (`ensure`), never under whatever started the line.
  const worker = async () => {
    for (let next = queue.shift(); next !== undefined; next = queue.shift()) await trace.within(null, next.run);
  };
  busy = Promise.all(Array.from({ length: AT_ONCE }, worker)).then(() => {}).finally(() => {
    busy = null;
    if (queue.length > 0) drain();
  });
}

/**
 * The person's Stop (removal_schedule.ts `stop`): the project's tracks not started yet are let go, and any track
 * already in flight can finish caching its track without laying it onto the timeline.
 */
export function stop(id: string): void {
  stopGen.set(id, (stopGen.get(id) ?? 0) + 1);
  for (let at = queue.length - 1; at >= 0; at--) if (queue[at]!.project === id) queue.splice(at, 1);
  pieces.delete(id);
  plans.delete(id);
  optionsByProject.delete(id);
}

/** Resolves once nothing is being tracked (tests). */
export async function settled(): Promise<void> {
  while (busy !== null) await busy;
}

/** For tests: nothing remembered. */
export function reset(): void {
  pieces.clear();
  plans.clear();
  optionsByProject.clear();
  stopGen.clear();
  tracks.clear();
  sharedTracks.clear();
  queue.length = 0;
}
