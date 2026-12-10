// The small edit-core helpers the server calls per item, in TS rather than
// called across the native boundary (they run in tight loops), plus
// the edit primitives other packages use.
//
// edit-core keeps keyframes in f32; `sample` and its helpers round every step
// to f32 (Math.fround), so they give the same numbers the renderer does.

import type {
  Clip,
  Ease,
  Handle,
  Keyframe,
  Media,
  Mute,
  Project,
  Rippled,
  Settings,
  Style,
  ScriptBlock,
  Track,
  TrackKind,
} from "./model.ts";
import { soundSourceId } from "./music_removed.ts";
import { native } from "./native/index.ts";
import { jsonForSerde } from "./rust.ts";

/** Project file format version (edit_core::PROJECT_VERSION). */
export const PROJECT_VERSION = 1;

/** JavaScript's largest safe integer: ids, frames and next_id stay under it. */
const SAFE = 9_007_199_254_740_991;

/** How every speaker caption's clip name starts ("Caption · <who>"). */
export const CAPTION_PREFIX = "Caption · ";

export const DEFAULT_SETTINGS: Settings = { width: 1920, height: 1080, fps: 30 };
/** A YouTube Short's frame: 9:16. */
export const SHORTS_SETTINGS: Settings = { width: 1080, height: 1920, fps: 30 };

/** A new project (Project::new): three video tracks, two audio tracks. */
export function newProject(id: string, name: string, settings: Settings, style: Style = "bodycam"): Project {
  const project: Project = {
    version: PROJECT_VERSION,
    id,
    name,
    style,
    settings: { ...settings },
    media: [],
    tracks: [],
    clips: [],
    next_id: 1,
  };
  for (const kind of ["video", "video", "video", "audio", "audio"] as const) addTrack(project, kind);
  return project;
}

/** An id no track, media, clip or link has yet, `prefix` first (Project::fresh_id). */
export function freshId(project: Project, prefix: string): string {
  for (;;) {
    const next = Math.min(Math.max(project.next_id, 1), SAFE);
    const id = `${prefix}${next}`;
    project.next_id = next === SAFE ? 1 : next + 1;
    if (
      !project.tracks.some((track) => track.id === id) &&
      !project.media.some((media) => media.id === id) &&
      !project.clips.some((clip) => clip.id === id || clip.link === id)
    ) {
      return id;
    }
  }
}

export function addTrack(project: Project, kind: TrackKind): string {
  const id = freshId(project, kind === "video" ? "v" : "a");
  const track: Track = { id, kind, hidden: false, muted: false, locked: false };
  // Video goes on top of the rest, but under the subtitles.
  const at = project.tracks.findIndex((other) => other.subtitles === true);
  if (at >= 0 && kind === "video") project.tracks.splice(at, 0, track);
  else project.tracks.push(track);
  return id;
}

/**
 * Words are never under a blur (the team: "all blurrings must always be
 * under the subtitles"; Mom & Teen's child-privacy blur sat above the intro's
 * captions): every text on screen while a blur on a higher track is up moves
 * onto a track of text just above the highest such blur (one free for its
 * span, else a new one there); a subtitles track moves up whole. Nor is a
 * graphic of the agent's (a coded effect: a title card, a key line) under a
 * box blur, which covers something burned into the footage (Dec 5, #101:
 * czs45's UNPOPULAR watermark blurs sat over its title card and key-line
 * graphics and smeared them): it goes onto a track of its own just above the
 * highest one, keeping its place against everything over that (a graphic
 * with footage over it is a backdrop, and stays). A face's
 * blur (an ellipse) may sit over a graphic: it hides a face in it. The store
 * lays this on every save (`enforceAboveBlurs`), since a blur comes from
 * many places (a plan, track_region, the cleaner, a person). Returns how many
 * clips moved.
 */
export function liftTextOverBlurs(project: Project): number {
  const blurs = project.clips.filter((clip): clip is Extract<Clip, { type: "adjustment" }> => clip.type === "adjustment" && (clip.blur?.radius ?? 0) > 0 && (clip.opacity ?? 1) > 0);
  if (blurs.length === 0) return 0;
  let order = new Map(project.tracks.map((track, index) => [track.id, index]));
  const at = (id: string) => order.get(id) ?? -1;
  const reindex = () => (order = new Map(project.tracks.map((track, index) => [track.id, index])));
  const shown = (id: string) => project.tracks[at(id)]?.hidden !== true;
  const shownBlurs = blurs.filter((blur) => shown(blur.track));
  if (shownBlurs.length === 0) return 0;
  const overlaps = (a: Clip, b: Clip) => a.start < clipEnd(b) && b.start < clipEnd(a);
  const graphic = (clip: Clip) => clip.type === "video" && typeof mediaOf(project, clip.media)?.effect === "string";
  let moved = 0;
  for (const text of project.clips) {
    const isText = text.type === "text";
    if ((!isText && !graphic(text)) || !shown(text.track)) continue;
    // A graphic with footage over it is a backdrop (a reel's ground, a frame around an inset): it stays under.
    if (!isText && project.clips.some((other) => other.type === "video" && !graphic(other) && at(other.track) > at(text.track) && overlaps(other, text))) continue;
    const over = shownBlurs.filter((blur) => at(blur.track) > at(text.track) && overlaps(blur, text) && (isText || blur.blur?.shape === "rect"));
    if (over.length === 0) continue;
    const top = Math.max(...over.map((blur) => at(blur.track)));
    const own = project.tracks[at(text.track)]!;
    if (own.subtitles === true) {
      // The subtitles stay on their track, which goes above the blur.
      project.tracks.splice(at(own.id), 1);
      project.tracks.splice(top, 0, own);
      reindex();
      moved += 1;
      continue;
    }
    const fits = (track: Track) =>
      track.kind === "video" &&
      track.subtitles !== true &&
      project.clips.every((clip) => clip.track !== track.id || (isText ? clip.type === "text" && !overlaps(clip, text) : !overlaps(clip, text)));
    // Words take the first track of words free above it; a graphic only the one right above, so nothing over it changes.
    const free = isText ? project.tracks.slice(top + 1).find(fits) : project.tracks[top + 1] !== undefined && fits(project.tracks[top + 1]!) ? project.tracks[top + 1] : undefined;
    let target = free?.id;
    if (target === undefined) {
      target = freshId(project, "v");
      project.tracks.splice(top + 1, 0, { id: target, kind: "video", hidden: false, muted: false, locked: false });
      reindex();
    }
    text.track = target;
    moved += 1;
  }
  return moved;
}

/**
 * The store's rule on every save: nothing of ours under a blur
 * (`liftTextOverBlurs`), whoever laid the blur or the words. Only when a blur,
 * a text or a graphic is new or changed since `before` (null: always), so a
 * save that touched none of them costs nothing.
 */
export function enforceAboveBlurs(before: Project | null, after: Project): number {
  if (!after.clips.some((clip) => clip.type === "adjustment" && (clip.blur?.radius ?? 0) > 0)) return 0;
  if (before !== null) {
    const was = new Map(before.clips.map((clip) => [clip.id, clip]));
    const tracks = (project: Project) => project.tracks.map((track) => `${track.id}/${track.hidden === true}`).join(",");
    const relevant = (clip: Clip) => clip.type === "text" || clip.type === "adjustment" || clip.type === "video";
    const changed =
      tracks(before) !== tracks(after) ||
      after.clips.some((clip) => relevant(clip) && was.get(clip.id) !== clip && !sameSpan(was.get(clip.id), clip)) ||
      before.clips.length !== after.clips.length;
    if (!changed) return 0;
  }
  return liftTextOverBlurs(after);
}

/** Whether a clip sits where it did (track, time, blur), for `enforceAboveBlurs`' cheap look. */
function sameSpan(was: Clip | undefined, now: Clip): boolean {
  if (was === undefined) return false;
  const blur = (clip: Clip) => (clip.type === "adjustment" ? JSON.stringify(clip.blur ?? null) : "");
  return was.track === now.track && was.start === now.start && was.duration === now.duration && blur(was) === blur(now) && (was as { opacity?: number }).opacity === (now as { opacity?: number }).opacity;
}

const MOVES = ["x", "y", "scale", "rotation", "shake"];

/**
 * A blur over part of a picture that moves (a card sliding up and drifting,
 * a push-in) moves with it: each box blur in `ids` with no parent and no
 * tracked path of its own takes the topmost picture under its centre as it
 * starts, when that picture moves, as its parent (N3on v3: the stream chat's
 * blur sat still while its card slid up), and is cut to that picture's edges
 * so it never blurs what's around it. Returns the blurs bound.
 */
export function bindBlurs(project: Project, ids: Iterable<string>): string[] {
  const order = new Map(project.tracks.map((track, index) => [track.id, index]));
  const hidden = new Set(project.tracks.filter((track) => track.hidden).map((track) => track.id));
  const { width, height } = project.settings;
  const bound: string[] = [];
  for (const id of ids) {
    const blur = clipOf(project, id);
    if (blur === undefined || blur.type !== "adjustment") continue;
    const region = blur.blur;
    if (region === undefined || (region.radius ?? 0) <= 0 || !((region.width ?? 0) > 0 && (region.height ?? 0) > 0)) continue;
    if (blur.keyframes?.["blur.x"] !== undefined || blur.keyframes?.["blur.y"] !== undefined) continue;
    const [cx, cy] = [region.x ?? 0, region.y ?? 0];
    // A parent given (the agent's own, N3on: set by hand, the box still spilled off the card): only cut to it.
    const given = blur.parent === undefined ? undefined : clipOf(project, blur.parent);
    const level = order.get(blur.track) ?? -1;
    // The topmost picture beneath it there, as it's set (its rest).
    let top: { clip: Clip; box: [number, number, number, number] } | null = null;
    for (const clip of given === undefined ? project.clips : [given]) {
      if (clip.type !== "video") continue;
      if (given === undefined && (hidden.has(clip.track) || (order.get(clip.track) ?? -1) >= level)) continue;
      if (given === undefined && (!(clip.start <= blur.start && blur.start < clipEnd(clip)) || (clip.blend ?? "normal") !== "normal")) continue;
      const media = mediaOf(project, clip.media);
      if (media === undefined) continue;
      const [mw, mh] = [media.width || width, media.height || height];
      const fit = Math.min(width / mw, height / mh) * clip.transform.scale;
      const crop = clip.crop ?? { left: 0, right: 0, top: 0, bottom: 0 };
      const box: [number, number, number, number] = [
        clip.transform.x - mw * fit * (0.5 - (crop.left ?? 0)),
        clip.transform.y - mh * fit * (0.5 - (crop.top ?? 0)),
        clip.transform.x + mw * fit * (0.5 - (crop.right ?? 0)),
        clip.transform.y + mh * fit * (0.5 - (crop.bottom ?? 0)),
      ];
      if (given === undefined && (cx < box[0] || cx > box[2] || cy < box[1] || cy > box[3])) continue;
      if (top === null || (order.get(clip.track) ?? -1) > (order.get(top.clip.track) ?? -1)) top = { clip, box };
    }
    if (top === null || top.clip.type !== "video") continue;
    const moves = (top.clip.transform.shake ?? 0) > 0 || MOVES.some((name) => (top.clip.keyframes?.[name]?.length ?? 0) > 0);
    if (given === undefined && !moves) continue;
    blur.parent = top.clip.id;
    // Cut to the picture: a box spilling past its edge blurred the wallpaper beside the card.
    const [x0, y0] = [Math.max(cx - region.width! / 2, top.box[0]), Math.max(cy - region.height! / 2, top.box[1])];
    const [x1, y1] = [Math.min(cx + region.width! / 2, top.box[2]), Math.min(cy + region.height! / 2, top.box[3])];
    if (x1 <= x0 || y1 <= y0) continue;
    const same = x0 === cx - region.width! / 2 && y0 === cy - region.height! / 2 && x1 === cx + region.width! / 2 && y1 === cy + region.height! / 2;
    if (given !== undefined && same) continue;
    // A soft edge reaches past the box: where the box was cut to the picture's edge, a wide one blurred its border (N3on, 4:03).
    const feather = same ? region.feather : Math.min(region.feather ?? 0, (4 * height) / 1080);
    blur.blur = { ...region, x: Math.fround((x0 + x1) / 2), y: Math.fround((y0 + y1) / 2), width: Math.fround(x1 - x0), height: Math.fround(y1 - y0), feather: Math.fround(feather ?? 0) };
    bound.push(id);
  }
  return bound;
}

/** The subtitles' track, made (on top of every video track) if there isn't one. */
export function subtitlesTrack(project: Project): string {
  const existing = project.tracks.find((track) => track.subtitles === true);
  if (existing !== undefined) return existing.id;
  const id = freshId(project, "v");
  let after = 0;
  project.tracks.forEach((track, index) => {
    if (track.kind === "video") after = index + 1;
  });
  project.tracks.splice(after, 0, { id, kind: "video", hidden: false, muted: false, locked: false, subtitles: true });
  return id;
}

export function trackOf(project: Project, id: string): Track | undefined {
  const at = indexIn(project.tracks, id);
  return at < 0 ? undefined : project.tracks[at];
}

export function mediaOf(project: Project, id: string): Media | undefined {
  const at = indexIn(project.media, id);
  return at < 0 ? undefined : project.media[at];
}

/** Where track `id` is in the stack (0: the bottom), -1 when it isn't there: `project.tracks.findIndex` by id, kept. */
export function trackLevel(project: Project, id: string): number {
  return indexIn(project.tracks, id);
}

/**
 * The stretches of each video the timeline shows (seconds of it, by media id), in the timeline's order: what Edit.app's
 * window plays of it (native_preview.ts) and what a local-first project keeps of it when room is short
 * (local_first_room.ts).
 */
export function playedStretches(project: Pick<Project, "clips" | "settings">): Map<string, [number, number][]> {
  const rate = fps(project);
  const played = new Map<string, [number, number][]>();
  for (const clip of [...project.clips].sort((a, b) => a.start - b.start)) {
    if (clip.type !== "video") continue;
    const stretches = played.get(clip.media) ?? [];
    stretches.push(sourceStretch(clip, rate));
    played.set(clip.media, stretches);
  }
  return played;
}

/** The source seconds [from, to] a clip plays at `rate` (the project's `fps`), earliest first whatever its speed's sign. */
export function sourceStretch(clip: { source_in?: number; duration: number; speed?: number }, rate: number): [number, number] {
  const from = clip.source_in ?? 0;
  const to = from + (clip.duration / rate) * (clip.speed ?? 1);
  return from <= to ? [from, to] : [to, from];
}

// Lookups by id (clips, tracks, media), kept per list. Saved revisions'
// lists are frozen and shared between revisions (store.ts `frozenOver`); a
// copy being changed isn't, so what's kept is only a guess checked on every
// use: the place an id was last seen, taken when the item there still has
// that id (ids are unique, so that's `findIndex`'s answer), else looked for
// again. Never JavaScriptCore's `Object.isFrozen` on the list: on a frozen
// array it walks every element, which made a lookup per clip quadratic (Dec
// 4, an M1 Air: holds of 40 s to 3 min 42 s, "isFrozen ← clipOf"). Until Dec
// 5 only a frozen list was indexed, and the audits' and tools' own helpers
// (`level`, `index`: `tracks.findIndex` inside a walk of every clip) went
// through every track for every clip (#78: "findIndex ← level ← find" holding
// the thread 13.4 s for a POST /mcp on a 1,700-blur edit).
const places = new WeakMap<readonly { id: string }[], { at: Map<string, number>; frozen: boolean }>();
export function indexIn(list: readonly { id: string }[], id: string): number {
  let index = places.get(list);
  if (index === undefined) {
    // Asked once a list (one walk, as indexing it is): a frozen list's index is the whole truth, a miss included.
    index = { at: new Map(), frozen: Object.isFrozen(list) };
    for (let at = list.length - 1; at >= 0; at--) index.at.set(list[at]!.id, at);
    places.set(list, index);
  }
  const guess = index.at.get(id);
  if (guess !== undefined && list[guess]?.id === id) return guess;
  if (index.frozen && guess === undefined) return -1;
  const at = list.findIndex((item) => item.id === id);
  if (at >= 0) index.at.set(id, at);
  else index.at.delete(id);
  return at;
}

export function clipOf(project: Project, id: string): Clip | undefined {
  const at = indexIn(project.clips, id);
  return at < 0 ? undefined : project.clips[at];
}

/** Last frame covered by any clip. */
export function duration(project: Project): number {
  let end = 0;
  for (const clip of project.clips) end = Math.max(end, clipEnd(clip));
  return end;
}

/** Frames per second: `settings.fps`, ×1000/1001 when `settings.ntsc` (edit-core `Project::fps`). */
export function fps(project: Pick<Project, "settings">): number {
  const whole = Math.max(project.settings.fps, 1);
  return project.settings.ntsc === true ? (whole * 1000) / 1001 : whole;
}

/** The rate as people say it: "30", "23.976". */
export function rateText(settings: { fps: number; ntsc?: boolean }): string {
  if (settings.ntsc !== true) return String(settings.fps);
  return (Math.round((settings.fps * 1000 * 1000) / 1001) / 1000).toString();
}

/** One-based display index for a track among tracks of its kind (V1, A2…). */
export function trackLabel(project: Project, id: string): string | null {
  const track = trackOf(project, id);
  if (track === undefined) return null;
  const index = project.tracks.filter((other) => other.kind === track.kind).findIndex((other) => other.id === id);
  if (index < 0) return null;
  return `${track.kind === "video" ? "V" : "A"}${index + 1}`;
}

/**
 * The span between the in and out points as frames [start, end), or null
 * when neither is set. A missing in is the start; a missing out, the end.
 */
export function inOut(project: Project): [number, number] | null {
  const markIn = project.mark_in ?? null;
  const markOut = project.mark_out ?? null;
  if (markIn === null && markOut === null) return null;
  const total = duration(project);
  const start = Math.min(markIn ?? 0, Math.max(total - 1, 0));
  const end = Math.min(markOut === null ? total : markOut + 1, total);
  return end > start ? [start, end] : null;
}

/**
 * Whether frames [start, end) hold anything to subtitle: all of it without
 * segments, else the frames inside footage segments.
 */
export function subtitledSpans(project: Project, start: number, end: number): [number, number][] {
  const segments = project.segments ?? [];
  const spans: [number, number][] =
    segments.length === 0
      ? end > start
        ? [[start, end]]
        : []
      : segments
          .filter((segment) => segment.kind === "footage")
          .map((segment): [number, number] => [Math.max(segment.start, start), Math.min(segment.end, end)])
          .filter(([from, to]) => to > from);
  // A reused finished video has its subtitles burned in, whatever the segments say; not where they were taken out (its stretch cleaned or blurred: ours go there).
  const reused = reusedSpans(project).flatMap((span) => withoutCleaned(project, span));
  if (reused.length === 0) return spans;
  const out: [number, number][] = [];
  for (const span of spans) {
    let pieces: [number, number][] = [span];
    for (const [from, to] of reused) {
      pieces = pieces.flatMap(([a, b]): [number, number][] => (to <= a || from >= b ? [[a, b]] : ([[a, Math.min(b, from)], [Math.max(a, to), b]] as [number, number][]).filter(([x, y]) => y > x)));
    }
    out.push(...pieces);
  }
  return out;
}

/** The label of a script block that plays a finished video of ours whole (a narration's "Reuse: <link>" note). */
export const REUSE_LABEL = "Reuse (the whole video)";
/** The label of a script block that plays one case of a finished video of ours (a narration's "(Reuse)" link with a "Case N" comment), found in it once it's downloaded (reuse_cases.ts). */
export const reuseCaseLabel = (number: number): string => `Reuse (case ${number})`;
/** The case a block's label plays of a finished video, or null. */
export function reuseCaseOf(label: string): number | null {
  const found = /^Reuse \(case (\d+)\)$/.exec(label);
  return found === null ? null : Number(found[1]);
}
/** Whether a block's label plays a finished video of ours: whole, or one of its cases. */
export const reusedLabel = (label: string): boolean => label === REUSE_LABEL || reuseCaseOf(label) !== null;
export const WHOLE_SOURCE_LABEL = "Source (the whole video)";
export const REUSED_SCRIPT_NOTE = "Reused script (preserve ranges and cut-in words): ";
export function reusedScriptBlock(block: ScriptBlock): boolean {
  return (block.notes ?? []).some((note) => note.startsWith(REUSED_SCRIPT_NOTE));
}

/**
 * A script range whose file the person went on without at the import (its
 * file can't be downloaded: deleted, never shared): the range stays in the
 * script and holds its place in the edit as a black card of its length, so
 * the rest is laid out as written (Nov 18, JJ's School Bookkeeper: the
 * interview's 19 ranges taken out of the script left a 2:44 edit of a 25-minute
 * one). The note names the file.
 */
export const GONE_WITHOUT_NOTE = "Gone without (it couldn't be downloaded): ";
export function goneWithout(block: ScriptBlock): boolean {
  return block.kind === "footage" && (block.notes ?? []).some((note) => note.startsWith(GONE_WITHOUT_NOTE));
}
/**
 * Beside `GONE_WITHOUT_NOTE` on a range the import laid out without by itself (its file surely gone, or failing try
 * after try), the person not answered yet: why it didn't come, in plain words. The top bar's cloud says it with
 * Retry now, another link, or keeping its parts black, which takes this note off.
 */
export const UNANSWERED_NOTE = "Laid out without it, the person not answered yet: ";
/** Why a range's file didn't come in, when the import went on without it by itself and the person hasn't answered; else null. */
export function unanswered(block: ScriptBlock): string | null {
  if (!goneWithout(block)) return null;
  const note = (block.notes ?? []).find((one) => one.startsWith(UNANSWERED_NOTE));
  return note === undefined ? null : note.slice(UNANSWERED_NOTE.length);
}
/** The name of the file a range gone without is from (as its note keeps it). */
export function goneWithoutName(block: ScriptBlock): string | null {
  const note = (block.notes ?? []).find((one) => one.startsWith(GONE_WITHOUT_NOTE));
  return note === undefined ? null : note.slice(GONE_WITHOUT_NOTE.length);
}

/**
 * Each media's footage: a cleaned copy's original (`Media::cleaned_from`), else itself. A clip playing the cleaned
 * copy plays its original's script range (#91: after a clean, the audit called those ranges "clip gone").
 */
export function footageIds(project: Project): (id: string) => string {
  const of = new Map(project.media.flatMap((one) => (one.cleaned_from ? [[one.id, one.cleaned_from] as const] : [])));
  return (id) => of.get(id) ?? id;
}

/** The media of the finished videos a script reuses, whole or a case of them (their subtitles and mutes are burned in). */
export function reusedMedia(project: Project): Set<string> {
  const out = new Set<string>();
  for (const block of project.script?.blocks ?? []) {
    if (block.kind === "footage" && reusedLabel(block.label) && typeof block.media === "string") out.add(block.media);
  }
  return out;
}

/** Frames [a, b) less those under the old removal's strips or tracked blurs (clean_strips.ts `NAME`, `TRACKED`: their text gone there). */
function withoutCleaned(project: Project, [a, b]: [number, number]): [number, number][] {
  let out: [number, number][] = [[a, b]];
  for (const clip of project.clips) {
    const name = clip.name ?? "";
    if (!((clip.type === "video" && name.startsWith("Subtitles removed · ")) || (clip.type === "adjustment" && name.startsWith("Text blur · ")))) continue;
    const [from, to] = [clip.start, clipEnd(clip)];
    out = out.flatMap(([x, y]): [number, number][] => (to <= x || from >= y ? [[x, y]] : ([[x, Math.min(y, from)], [Math.max(x, to), y]] as [number, number][]).filter(([p, q]) => q > p)));
  }
  return out;
}

/** Where on the timeline (frames) a reused finished video plays. */
export function reusedSpans(project: Project): [number, number][] {
  const media = reusedMedia(project);
  if (media.size === 0) return [];
  return project.clips
    .filter((clip) => (clip.type === "video" || clip.type === "audio") && media.has(clip.media))
    .map((clip): [number, number] => [clip.start, clipEnd(clip)]);
}

export function clipEnd(clip: Clip): number {
  return clip.start + clip.duration;
}

/** The stretches of a media (seconds into it) the timeline's sound plays: one per audio clip of it on a track that's heard (what's kept, kept_hearing.ts). */
export function soundUses(project: Project, mediaId: string): [number, number][] {
  const rate = fps(project);
  return project.clips.flatMap((clip): [number, number][] =>
    // Sound with its music taken out plays its source's words (music_removed.ts).
    clip.type === "audio" && soundSourceId(project, clip.media) === mediaId && trackOf(project, clip.track)?.muted !== true ? [[clip.source_in, clip.source_in + (clip.duration / rate) * clip.speed]] : [],
  );
}

export function clipContains(clip: Clip, frame: number): boolean {
  return frame >= clip.start && frame < clipEnd(clip);
}

/**
 * An adjustment or solid that belongs to the cut at `frame` and moves with
 * it: one ending on it (a dip into it) or centred on it (a whip through it).
 */
export function marksCut(clip: Clip, frame: number): boolean {
  return (
    (clip.type === "adjustment" || clip.type === "solid") &&
    (clipEnd(clip) === frame || (clip.start < frame && clip.start + Math.trunc(clip.duration / 2) === frame))
  );
}

/** The media a video or audio clip plays. */
export function clipMedia(clip: Clip): string | null {
  return clip.type === "video" || clip.type === "audio" ? clip.media : null;
}

/** The media of the footage a clip plays (footageOf): for sound with its music taken out, the video it came from. */
export function footageMedia(project: Project, clip: Clip): Media | undefined {
  const id = footageOf(project, clip);
  return id === null ? undefined : mediaOf(project, id);
}

/** The footage a clip plays: its media, or for sound with its music taken out, the source it was cleaned from. */
export function footageOf(project: Project, clip: Clip): string | null {
  const id = clipMedia(clip);
  return id === null ? null : soundSourceId(project, id);
}

/** How long a mute takes to fade out and back in, outside its stretch (seconds). */
export const MUTE_FADE_SECONDS = 0.012;

/**
 * The gain a clip's mutes leave at `time` (seconds of the source): 1 away
 * from every mute, 0 inside one, a cosine ramp within MUTE_FADE_SECONDS of one.
 */
export function muteGain(mutes: Mute[], time: number): number {
  return mutes.reduce((gain, mute) => {
    const distance = Math.max(mute.from - time, time - mute.to, 0);
    const ramp = (1 - Math.cos(Math.PI * Math.min(distance / MUTE_FADE_SECONDS, 1))) / 2;
    return Math.min(gain, ramp);
  }, 1);
}

/** Audio this short is a sound effect, wherever it came from (edit-core's sections.rs). */
const SOUND_EFFECT_SECONDS = 3.0;

/**
 * A sound effect (a bundled sound, one from the team's library, or any very
 * short audio): it's heard, never transcribed.
 */
export function isSoundEffect(media: Media): boolean {
  return media.kind === "audio" && (media.library !== undefined || media.duration <= SOUND_EFFECT_SECONDS || inSfxFolder(media.path));
}

/** The library half a file in `<home>/library/<music|sfx>/<checksum>/` is from; null elsewhere. */
export function libraryKindOf(path: string): "music" | "sfx" | null {
  const parts = path.split(/[/\\]/).reverse();
  if (parts[3] !== "library") return null;
  return parts[2] === "music" ? "music" : parts[2] === "sfx" ? "sfx" : null;
}

/**
 * Bundled sounds are written to `<Edit's home>/sfx/`, the team
 * library's sounds and music to `<Edit's home>/library/<music|sfx>/<checksum>/`.
 */
function inSfxFolder(path: string): boolean {
  const parts = path.split(/[/\\]/).reverse().slice(1);
  return parts[0] === "sfx" || parts[2] === "library";
}

// ---------------------------------------------------------------------------
// Keyframes (edit-core's eval.rs), in f32 as edit-core has them.

const f = Math.fround;
const F32_EPSILON = 1.1920929e-7;

/** Value of a keyframe track at `frame`. Holds the first/last value outside the keyed range. */
export function sample(keys: Keyframe[], frame: number): number | null {
  const first = keys[0];
  if (first === undefined) return null;
  const at = f(frame);
  if (keys.length === 1 || at <= f(first.frame)) return f(first.value);
  for (let index = 0; index + 1 < keys.length; index++) {
    const from = keys[index]!;
    const to = keys[index + 1]!;
    if (at < f(to.frame)) {
      if ((from.ease ?? "in_out") === "hold") return f(from.value);
      const [p1, p2] = segmentHandles(from, to);
      return bezierValue(from, to, p1, p2, at);
    }
  }
  return f(keys[keys.length - 1]!.value);
}

/**
 * The two inner control points of the segment `from`→`to` as (frame, value):
 * each end's explicit handle, else the one its `ease` preset implies.
 */
export function segmentHandles(from: Keyframe, to: Keyframe): [[number, number], [number, number]] {
  const span = Math.max(f(f(to.frame) - f(from.frame)), F32_EPSILON);
  const [presetOut, presetIn] = presetHandles(from.ease ?? "in_out", f(f(f(to.value) - f(from.value)) / span));
  const out = from.handle_out ?? presetOut;
  const inn = to.handle_in ?? presetIn;
  const a = Math.min(Math.max(f(out.influence), 0), 1);
  const b = Math.min(Math.max(f(inn.influence), 0), 1);
  return [
    [f(f(from.frame) + f(a * span)), f(f(from.value) + f(f(f(out.speed) * a) * span))],
    [f(f(to.frame) - f(b * span)), f(f(to.value) - f(f(f(inn.speed) * b) * span))],
  ];
}

/**
 * The handles a preset ease stands for, given the segment's average slope
 * (value per frame). Matches the CSS cubic easings.
 */
export function presetHandles(kind: Ease, slope: number): [Handle, Handle] {
  // cubic-bezier(x1, y1, x2, y2) on a unit segment.
  const [x1, y1, x2, y2] = (
    {
      linear: [1 / 3, 1 / 3, 2 / 3, 2 / 3],
      hold: [1 / 3, 1 / 3, 2 / 3, 2 / 3],
      in: [0.32, 0, 0.67, 0],
      out: [0.33, 1, 0.68, 1],
      in_out: [0.65, 0, 0.35, 1],
    } as const
  )[kind].map(f) as [number, number, number, number];
  const s = f(slope);
  return [
    { speed: f(f(s * y1) / x1), influence: x1 },
    { speed: f(f(s * f(1 - y2)) / f(1 - x2)), influence: f(1 - x2) },
  ];
}

/**
 * Value of the cubic through `from`, `p1`, `p2`, `to` at `frame`. Influences
 * in [0, 1] keep frame monotonic in the curve parameter, so solve for it.
 */
function bezierValue(from: Keyframe, to: Keyframe, p1: [number, number], p2: [number, number], frame: number): number {
  const cubic = (a: number, b: number, c: number, d: number, u: number) => {
    const v = f(1 - u);
    const t1 = f(f(f(v * v) * v) * a);
    const t2 = f(f(f(f(3 * v) * v) * u) * b);
    const t3 = f(f(f(f(3 * v) * u) * u) * c);
    const t4 = f(f(f(u * u) * u) * d);
    return f(f(f(t1 + t2) + t3) + t4);
  };
  const fromFrame = f(from.frame);
  const toFrame = f(to.frame);
  const x = (u: number) => cubic(fromFrame, p1[0], p2[0], toFrame, u);
  let lo = 0;
  let hi = 1;
  let u = Math.min(Math.max(f(f(frame - fromFrame) / Math.max(f(toFrame - fromFrame), F32_EPSILON)), 0), 1);
  for (let step = 0; step < 30; step++) {
    const at = x(u);
    if (Math.abs(f(at - frame)) < f(1e-4)) break;
    if (at < frame) lo = u;
    else hi = u;
    u = f(f(0.5) * f(lo + hi));
  }
  return cubic(f(from.value), p1[1], p2[1], f(to.value), u);
}

/** A preset's progress curve, for built-in motion (text animation). */
export function ease(kind: Ease, t: number): number {
  const x = f(t);
  switch (kind) {
    case "linear":
      return x;
    case "in":
      return f(f(x * x) * x);
    case "out": {
      const r = f(1 - x);
      return f(1 - f(f(r * r) * r));
    }
    case "in_out": {
      if (x < 0.5) return f(f(f(f(4 * x) * x) * x));
      const r = f(f(-2 * x) + 2);
      return f(1 - f(f(f(r * r) * r) / 2));
    }
    case "hold":
      return 0;
  }
}

// ---------------------------------------------------------------------------
// Edit primitives other packages share.

/**
 * Moves clips down onto the track below wherever it's empty for the clip's
 * whole span, so nothing floats above a gap; clips that overlap in time keep
 * their order. The first track of each kind (the footage) is left as it is.
 * Then drops tracks left empty. Returns [clips moved, tracks removed].
 *
 * Each clip is checked against the clips on the track below alone, kept by
 * track as they move (Dec 5, #78: it walked every clip of the project for
 * each clip it tried, and looked each up by id from the start of the list,
 * for every pair of tracks and again each pass: "some ← tidyTracks ←
 * applyWith" in a hold of 18.6 s for one agent plan on a 1,700-blur edit).
 * The same clips move to the same tracks as before.
 * `only`: just those clips move (a plan's tidy: what it placed). Dec 5, #77: every plan packed the whole edit down, so
 * a track the agent had just read held other clips by its next call (zegcy: the B-roll went from one track to another
 * between saves, blurs aimed at its track landed on key lines, "the track ids I aimed at now hold key lines and name
 * tags"), and the agent re-read the tracks before every batch. What the agent didn't touch now stays on its track;
 * `remove`: which empty tracks may go (by default every empty non-first, non-subtitle track). An explicit tidy can
 * pass only the tracks the turn itself added, so an unrelated empty track isn't taken away with them.
 */
export function tidyTracks(project: Project, only?: (clip: Clip) => boolean, remove?: (track: Project["tracks"][number]) => boolean): [number, number] {
  let moved = 0;
  const onTrack = new Map<string, Clip[]>();
  // Each track's clips are tried in the project's order, as they always were (of two that overlap, the first moves).
  const order = new Map<Clip, number>(project.clips.map((clip, at) => [clip, at]));
  for (const clip of project.clips) {
    const list = onTrack.get(clip.track);
    if (list === undefined) onTrack.set(clip.track, [clip]);
    else list.push(clip);
  }
  for (;;) {
    let changed = false;
    for (const kind of ["video", "audio"] as const) {
      // The subtitles keep their own track: nothing moves onto it or off it.
      const tracks = project.tracks
        .filter((track) => track.kind === kind && track.subtitles !== true)
        .map((track) => [track.id, track.locked, `${track.hidden === true}/${track.muted === true}`] as const);
      // From the second track up, each onto the one below (never into the
      // first), only between tracks shown and heard alike.
      for (let index = 1; index + 1 < tracks.length; index++) {
        const [below, belowLocked, belowState] = tracks[index]!;
        const [here, hereLocked, hereState] = tracks[index + 1]!;
        if (belowLocked || hereLocked || belowState !== hereState) continue;
        const from = onTrack.get(here);
        if (from === undefined || from.length === 0) continue;
        let into = onTrack.get(below);
        if (into === undefined) onTrack.set(below, (into = []));
        const stayed: Clip[] = [];
        from.sort((a, b) => order.get(a)! - order.get(b)!);
        for (const clip of from) {
          if (only !== undefined && !only(clip)) {
            stayed.push(clip);
            continue;
          }
          const start = clip.start;
          const end = clipEnd(clip);
          if (into.some((other) => other.start < end && start < clipEnd(other))) {
            stayed.push(clip);
            continue;
          }
          clip.track = below;
          into.push(clip);
          moved += 1;
          changed = true;
        }
        onTrack.set(here, stayed);
      }
    }
    if (!changed) break;
  }
  const before = project.tracks.length;
  const firsts = (["video", "audio"] as const)
    .map((kind) => project.tracks.find((track) => track.kind === kind)?.id)
    .filter((id): id is string => id !== undefined);
  const used = new Set(project.clips.map((clip) => clip.track));
  project.tracks = project.tracks.filter(
    (track) => firsts.includes(track.id) || used.has(track.id) || track.subtitles === true || (remove !== undefined && !remove(track)),
  );
  return [moved, before - project.tracks.length];
}

/**
 * The track for a clip laid over `parent` (a blur bound to its shot) given no track of its own: the next video track
 * above the parent's when it's free for `start`-`end` and isn't the subtitles', else a new one put in just above the
 * parent's. Dec 5, #77: given no track, a parented blur went on the lowest free track, V2, under the B-roll it was
 * for; now it sits right over its shot, under whatever was over that shot (text, graphics), wherever the shot is.
 */
export function trackAbove(project: Project, parent: Clip, start: number, end: number): string {
  const at = project.tracks.findIndex((track) => track.id === parent.track);
  let next = -1;
  for (let index = at + 1; index < project.tracks.length; index++) {
    if (project.tracks[index]!.kind === "video") {
      next = index;
      break;
    }
  }
  const above = next < 0 ? undefined : project.tracks[next]!;
  if (above !== undefined && above.subtitles !== true && above.locked !== true && !project.clips.some((clip) => clip.track === above.id && clip.start < end && start < clipEnd(clip))) return above.id;
  const id = freshId(project, "v");
  const own = project.tracks[at]!;
  project.tracks.splice(at + 1, 0, { id, kind: "video", hidden: own.hidden, muted: own.muted, locked: false });
  return id;
}

/**
 * Two clips a plan left overlapping on one track (a sound moved into the next,
 * a picture lengthened over its neighbour): the one the plan placed (not in
 * `placed`, or placed elsewhere) goes onto a new track just above its own, so
 * it still shows over everything it was over and under everything it was
 * under; tidyTracks packs it down after. The subtitles' track is left to
 * fail validation. Returns the clips moved.
 */
export function separateOverlaps(project: Project, placed: Map<string, string>): string[] {
  const moved: string[] = [];
  const touched = (clip: Clip) => placed.get(clip.id) !== `${clip.track}/${clip.start}/${clip.duration}`;
  for (let guard = 0; guard < 200; guard++) {
    let found: Clip | null = null;
    for (const track of project.tracks) {
      if (track.subtitles === true) continue;
      const here = project.clips.filter((clip) => clip.track === track.id).sort((a, b) => a.start - b.start);
      for (let index = 1; index < here.length && found === null; index++) {
        for (let back = index - 1; back >= 0 && found === null; back--) {
          const a = here[back]!;
          const b = here[index]!;
          if (clipEnd(a) <= b.start) continue;
          found = touched(b) ? b : touched(a) ? a : b;
        }
      }
      if (found !== null) break;
    }
    if (found === null) break;
    const own = project.tracks.findIndex((track) => track.id === found!.track);
    const kind = project.tracks[own]!.kind;
    const id = freshId(project, kind === "video" ? "v" : "a");
    project.tracks.splice(own + 1, 0, { id, kind, hidden: project.tracks[own]!.hidden, muted: project.tracks[own]!.muted, locked: false });
    found.track = id;
    moved.push(found.id);
  }
  return moved;
}

/** What insertTime did. */
export interface Inserted {
  /** Clips that moved right. */
  moved: number;
  /** Clips that play longer across it (the clipped ones, beds, B-roll, subtitles). */
  lengthened: number;
}

/**
 * Puts `frames` more frames into the timeline at `at`, on every track (the
 * reverse of remove_time): what starts at or after it moves right, what plays
 * across it plays on longer (its keyframes and words past `at` moving with
 * the rest). For a cut that clips a word: the clips in `lengthen` end at `at`
 * and play on into the new frames (the out point that cut "sir." short), so
 * the cut moves to `at + frames` and the subtitles and captions ending on it,
 * and a flash, dip, coded effect or whoosh across it or ending on it (on any
 * track), go with it; the clips in `early` start at `at` and
 * start that much sooner in their source (an in point that cut into a word),
 * the cut staying at `at` with the subtitles starting on it. A bed or a shot
 * whose source runs out ends where it did.
 */
export function insertTime(project: Project, at: number, frames: number, lengthen: Set<string>, early: Set<string>): Inserted {
  const done: Inserted = { moved: 0, lengthened: 0 };
  if (frames <= 0) return done;
  // Real rate (×1000/1001 on NTSC), as fps() above: raw settings.fps drifts.
  const fps = project.settings.ntsc === true ? (Math.max(project.settings.fps, 1) * 1000) / 1001 : Math.max(project.settings.fps, 1);
  const cutMoves = lengthen.size > 0;
  const subtitles = new Set(project.tracks.filter((track) => track.subtitles === true).map((track) => track.id));
  const short = Math.round(2 * fps);
  const shift = (keys: Record<string, Keyframe[]> | undefined, from: number) => {
    for (const list of Object.values(keys ?? {})) for (const key of list) if (key.frame >= from) key.frame += frames;
  };
  const shiftWords = (clip: Clip, from: number) => {
    if (clip.type === "text" && clip.word_times !== undefined) clip.word_times = clip.word_times.map((time) => (time >= from ? time + frames : time));
  };
  // Seconds of source left after the clip's end (media without a length: plenty).
  const sourceLeft = (clip: Clip) => {
    if (clip.type !== "video" && clip.type !== "audio") return Number.POSITIVE_INFINITY;
    const media = mediaOf(project, clip.media);
    if (media === undefined || media.kind === "image" || !(media.duration > 0)) return Number.POSITIVE_INFINITY;
    return media.duration - (clip.source_in + (clip.duration / fps) * clip.speed);
  };
  const cutStays = early.size > 0;
  // What marks a cut, not a stretch: a short flash, dip or coded effect (v1-flash) on any track, or a sound effect.
  const mark = (clip: Clip) => {
    if (subtitles.has(clip.track) || clip.duration > short) return false;
    if (clip.type === "solid" || clip.type === "adjustment") return true;
    if (clip.type === "video") return mediaOf(project, clip.media)?.effect !== undefined;
    if (clip.type !== "audio") return false;
    const media = footageMedia(project, clip);
    return media?.kind === "audio";
  };
  // A sound or picture that ends on the cut to lead into it (a whoosh, a flash out): never a voice-over piece.
  const leadsIn = (clip: Clip) => {
    if (!mark(clip)) return false;
    if (clip.type !== "audio") return true;
    const media = mediaOf(project, clip.media);
    return media !== undefined && isSoundEffect(media);
  };
  for (const clip of project.clips) {
    const end = clipEnd(clip);
    const speed = clip.type === "video" || clip.type === "audio" ? clip.speed : 1;
    if (lengthen.has(clip.id) && end === at) {
      clip.duration += frames;
      done.lengthened++;
    } else if (early.has(clip.id) && clip.start === at) {
      if (clip.type === "video" || clip.type === "audio") clip.source_in = Math.max(clip.source_in - (frames / fps) * speed, 0);
      clip.duration += frames;
      shift(clip.keyframes, 0);
      done.lengthened++;
    } else if ((subtitles.has(clip.track) || clip.type === "text") && cutMoves && clip.start < at && Math.abs(end - at) <= 1) {
      // The subtitle or caption of the word that now finishes (a caption is on any track: #29).
      clip.duration += frames;
      done.lengthened++;
    } else if (cutMoves && clip.start < at && Math.abs(end - at) <= 1 && leadsIn(clip)) {
      // A whoosh or flash that ends on the cut: still ends on it.
      clip.start += frames;
      done.moved++;
    } else if ((subtitles.has(clip.track) || (cutStays && clip.type === "text")) && !cutMoves && Math.abs(clip.start - at) <= 1) {
      clip.start = Math.min(clip.start, at);
      clip.duration += frames;
      shiftWords(clip, 1);
      done.lengthened++;
    } else if (cutStays && !cutMoves && Math.abs(clip.start - at) <= 1 && mark(clip)) {
      // A flash or whoosh on an in point that stays: it stays with it.
    } else if (clip.start >= at) {
      clip.start += frames;
      done.moved++;
    } else if (end > at) {
      const own = at - clip.start;
      // A short text across a plain insertion stays as it was; across a cut that moves, its words go on with the speech.
      const shortText = clip.type === "text" && !subtitles.has(clip.track) && clip.duration <= short && !cutMoves && !cutStays;
      if (mark(clip) || shortText) {
        // A flash, a dip, a whoosh across the cut: with the cut.
        if (cutMoves) {
          clip.start += frames;
          done.moved++;
        }
      } else if (sourceLeft(clip) >= (frames / fps) * speed) {
        clip.duration += frames;
        shift(clip.keyframes, own);
        shiftWords(clip, own);
        done.lengthened++;
      }
    }
  }
  if (project.mark_in !== undefined && project.mark_in !== null && project.mark_in >= at) project.mark_in += frames;
  if (project.mark_out !== undefined && project.mark_out !== null && project.mark_out >= at) project.mark_out += frames;
  for (const segment of project.segments ?? []) {
    if (segment.start >= at) segment.start += frames;
    if (segment.end > at) segment.end += frames;
  }
  for (const marker of project.markers ?? []) if (marker.frame >= at) marker.frame += frames;
  // Marked stretches as segments: one across the insertion takes it in (the engine's ripple warps them the same way).
  for (const range of project.ranges ?? []) {
    if (range.start >= at) range.start += frames;
    if (range.end > at) range.end += frames;
  }
  return done;
}

/**
 * Takes the frames [start, end) out of the timeline on every track (remove_time,
 * the engine's): what plays across it is cut, what's inside goes, what comes
 * after moves back. `project` is changed in place (a store update's copy).
 */
export function cutTime(project: Project, start: number, end: number): Rippled {
  const cut = native().removeTime({ json: jsonForSerde(project) }, start, end);
  const next = JSON.parse(cut.json) as Project;
  for (const key of Object.keys(project)) delete (project as unknown as Record<string, unknown>)[key];
  Object.assign(project, next);
  return cut.rippled;
}

/**
 * Lowest track of `kind` free over [start, end); adds a track when none is.
 * Text and graphics prefer tracks above the main footage.
 */
export function freeTrack(project: Project, kind: TrackKind, start: number, end: number): string {
  return freeTrackFrom(project, kind, kind === "video" ? 1 : 0, start, end);
}

/**
 * Where a clip refused for overlapping another on its track could go (#109): a track of its kind free over its span
 * (past V1, the footage's), or how to make one. The clip named is the one this change moved. "" when `message` isn't an
 * overlap refusal.
 */
export function overlapHint(before: Project | null, project: Project, message: string): string {
  const match = /^clips (\S+) and (\S+) overlap on track /u.exec(message);
  if (match === null) return "";
  const [a, b] = [clipOf(project, match[1]!), clipOf(project, match[2]!)];
  if (a === undefined || b === undefined) return "";
  const moved = (clip: Clip) => {
    const was = before === null ? undefined : clipOf(before, clip.id);
    return was === undefined || was.track !== clip.track || was.start !== clip.start || was.duration !== clip.duration;
  };
  const clip = moved(a) && !moved(b) ? a : b;
  const kind = trackOf(project, clip.track)?.kind;
  if (kind === undefined) return "";
  const free = project.tracks
    .filter((track) => track.kind === kind && track.subtitles !== true && track.locked !== true)
    .slice(kind === "video" ? 1 : 0)
    .find((track) => !project.clips.some((other) => other.id !== clip.id && other.track === track.id && other.start < clipEnd(clip) && clip.start < clipEnd(other)));
  return free === undefined
    ? ` (no ${kind} track is free there: update_clip ${clip.id} {"track": "new"} puts it on one of its own)`
    : ` (track ${free.id}, ${trackLabel(project, free.id)}, is free there: {"track": "${free.id}"} on ${clip.id})`;
}

/**
 * `value` (a tool's arguments) with each id of media dropped from the project for another that took its place
 * (`Media::replaced`: a cleaned copy's earlier copies, a still grabbed again, #110) swapped for that one, and which were
 * swapped. Anything that is in the project is left as it is.
 */
export function withSuccessors<T>(project: Project, value: T): { value: T; swapped: [string, string][] } {
  const taking = new Map<string, string>();
  for (const media of project.media) for (const id of media.replaced ?? []) taking.set(id, media.id);
  if (taking.size === 0) return { value, swapped: [] };
  const here = new Set([...project.media.map((media) => media.id), ...project.clips.map((clip) => clip.id), ...project.tracks.map((track) => track.id)]);
  const swapped = new Map<string, string>();
  const walk = (one: unknown): unknown => {
    if (typeof one === "string") {
      const now = here.has(one) ? undefined : taking.get(one);
      if (now === undefined) return one;
      swapped.set(one, now);
      return now;
    }
    if (Array.isArray(one)) return one.map(walk);
    if (typeof one === "object" && one !== null) return Object.fromEntries(Object.entries(one).map(([key, inner]) => [key, walk(inner)]));
    return one;
  };
  const walked = walk(value) as T;
  return swapped.size === 0 ? { value, swapped: [] } : { value: walked, swapped: [...swapped] };
}

/** The lowest track of `kind` free for the span, after the first `skip` of them. */
export function freeTrackFrom(project: Project, kind: TrackKind, skip: number, start: number, end: number): string {
  const busy = (track: string) =>
    project.clips.some((clip) => clip.track === track && clip.start < end && start < clipEnd(clip));
  const candidates = project.tracks
    .filter((track) => track.kind === kind && track.subtitles !== true)
    .slice(skip)
    .map((track) => track.id);
  for (const track of candidates) {
    if (!busy(track)) return track;
  }
  return addTrack(project, kind);
}

type Json = null | boolean | number | string | Json[] | { [key: string]: Json };

/** Whether a patch asks for a colour: the words' or their name label's. */
export function asksColour(patch: Record<string, unknown>): boolean {
  const style = patch.style;
  if (typeof style !== "object" || style === null) return false;
  const label = (style as Record<string, unknown>).label;
  return (style as Record<string, unknown>).color !== undefined || (typeof label === "object" && label !== null && (label as Record<string, unknown>).color !== undefined);
}

/**
 * Whether a patch can change whose words a clip is or their colour (a label,
 * a colour, a clip name): then every person gets one colour again.
 */
export function touchesPeople(patch: Record<string, unknown>): boolean {
  if (patch.name !== undefined) return true;
  const style = patch.style;
  return (
    typeof style === "object" &&
    style !== null &&
    ((style as Record<string, unknown>).label !== undefined || (style as Record<string, unknown>).color !== undefined)
  );
}

/**
 * A clip (as JSON) changed by a merge patch. The intro's speaker captions
 * (`caption_speakers`) never carry a name label above them: that's for
 * subtitles only, so a patch giving one a label (a relabel across a speaker's
 * clips, say) leaves it off.
 */
export function mergeClip(clip: Record<string, unknown>, patch: unknown): Record<string, unknown> {
  const merged = merge(clip as Json, patch as Json) as Record<string, unknown>;
  const name = merged.name;
  if (typeof name === "string" && name.startsWith(CAPTION_PREFIX)) {
    const style = merged.style;
    if (typeof style === "object" && style !== null && !Array.isArray(style)) {
      delete (style as Record<string, unknown>).label;
    }
  }
  return merged;
}

/**
 * RFC 7386 JSON merge patch. Objects are changed in place (as serde_json's
 * merge changes its target); the result is returned because a patch that isn't
 * an object replaces the target outright.
 */
export function merge(target: Json, patch: Json): Json {
  if (typeof patch !== "object" || patch === null || Array.isArray(patch)) {
    return patch === null ? target : patch;
  }
  const object: { [key: string]: Json } =
    typeof target === "object" && target !== null && !Array.isArray(target) ? target : {};
  for (const [key, value] of Object.entries(patch)) {
    if (value === null) delete object[key];
    else object[key] = merge(object[key] ?? null, value);
  }
  return object;
}
