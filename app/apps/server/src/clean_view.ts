// What of a footage the edit ever shows, for its clean (#66, mjso6: every use of the Drunk Trooper footage was zoomed
// `scale 1.4, y +76`, so viewers saw only source y 0.093–0.807, x 0.14–0.86, yet the 82-minute clean inpainted the
// burned subtitle band below that and smeared faces at the top edge removing a label nobody could see).
//
// - Where in the picture: each clip of the footage shows a box of its source, from the renderer's own placement
//   (edit-render's video layer: the picture fitted inside the frame, scaled about its centre, moved by x/y in project
//   pixels, its crop cut off its edges), the box widened by `MARGIN` of the frame. A clip whose framing moves (x, y,
//   scale or crop keyframes eased by a preset, never past their values) shows the union of its extremes. Anything not
//   worked out exactly here counts as the whole picture: a turn, a shake, a parent it moves with, bezier handles that
//   could overshoot, a footage or project of unknown size.
// - When: a clip's stretches not wholly covered by a clip above it (`coversOf`): a video, opaque, full-frame, plain
//   (no keyframes, crop, turn, shake, border, blend, fade or see-through file), on a shown track. Its fades and one
//   frame either side of it are counted as showing what's beneath.
// - Derived uses (clean.ts `derivedOf`: a still grabbed from it, footage or a frame given to an effect) see the whole
//   picture over what they took.
//
// A detection or region is left out of the clean only when no view sees any of it at any moment it's there; a footage
// with no clips at all is all seen (its clean is the whole file, as before).

import type { Clip, Media, Project } from "./model.ts";
import { fps as fpsOf, mediaOf } from "./project.ts";

/** [x0, y0, x1, y1] as shares of the source picture, from its top left. */
export type Rect = [number, number, number, number];

/** Seconds of a source seen through `rect`. */
export interface View {
  from: number;
  to: number;
  rect: Rect;
}

export const WHOLE: Rect = [0, 0, 1, 1];
/** Share of the frame a clip's box is widened by on every side. */
const MARGIN = 0.02;
/** Seconds either side of a view a thing on screen still counts as seen in it. */
const PAD = 0.5;

type VideoClip = Clip & { type: "video"; media: string; source_in?: number; speed?: number };

const isVideo = (clip: Clip): clip is VideoClip => clip.type === "video";

/** A clip's keyframes on `path` (none when it has none). */
function keysOf(clip: Clip, path: string): { value: number; handle_in?: unknown; handle_out?: unknown }[] {
  return (clip.keyframes as Record<string, { value: number; handle_in?: unknown; handle_out?: unknown }[]> | undefined)?.[path] ?? [];
}

/** Every value `path` takes over the clip (its own and its keyframes'), or null when an eased curve may pass them. */
function valuesOf(clip: Clip, path: string, base: number): number[] | null {
  const keys = keysOf(clip, path);
  if (keys.some((key) => key.handle_in != null || key.handle_out != null)) return null;
  return [base, ...keys.map((key) => key.value)];
}

/** The box of its source `clip` shows over its length (shares, `MARGIN` added); `WHOLE` when it can't be known exactly. */
export function seenRect(project: Project, clip: Clip, media: Media | undefined): Rect {
  if (!isVideo(clip) || media === undefined) return WHOLE;
  const width = project.settings?.width ?? 0;
  const height = project.settings?.height ?? 0;
  if (!(width > 0 && height > 0 && media.width > 0 && media.height > 0) || clip.parent) return WHOLE;
  const transform = clip.transform ?? { x: 0, y: 0, scale: 1, rotation: 0 };
  const rotation = valuesOf(clip, "rotation", transform.rotation ?? 0);
  const shake = valuesOf(clip, "shake", transform.shake ?? 0);
  if (rotation === null || shake === null || rotation.some((one) => one !== 0) || shake.some((one) => one !== 0)) return WHOLE;
  const xs = valuesOf(clip, "x", transform.x ?? 0);
  const ys = valuesOf(clip, "y", transform.y ?? 0);
  const scales = valuesOf(clip, "scale", transform.scale ?? 1);
  if (xs === null || ys === null || scales === null || scales.some((one) => !(one > 0))) return WHOLE;
  const crop = clip.crop ?? { left: 0, right: 0, top: 0, bottom: 0 };
  const side = (name: "left" | "right" | "top" | "bottom") => valuesOf(clip, `crop.${name}`, crop[name] ?? 0);
  const sides = (["left", "right", "top", "bottom"] as const).map(side);
  if (sides.some((one) => one === null)) return WHOLE;
  const [left, right, top, bottom] = sides.map((one) => Math.min(1, Math.max(0, Math.min(...one!))));
  const fit = Math.min(width / media.width, height / media.height);
  // The source's share at the frame's edges, for each extreme of the framing (each bound is monotone in x, y and scale).
  let [u0, v0, u1, v1] = [1, 1, 0, 0];
  for (const scale of [Math.min(...scales), Math.max(...scales)]) {
    const [shownW, shownH] = [media.width * fit * scale, media.height * fit * scale];
    for (const x of [Math.min(...xs), Math.max(...xs)]) {
      const leftEdge = width / 2 + x - shownW / 2;
      u0 = Math.min(u0, -leftEdge / shownW);
      u1 = Math.max(u1, (width - leftEdge) / shownW);
    }
    for (const y of [Math.min(...ys), Math.max(...ys)]) {
      const topEdge = height / 2 + y - shownH / 2;
      v0 = Math.min(v0, -topEdge / shownH);
      v1 = Math.max(v1, (height - topEdge) / shownH);
    }
  }
  const clamp = (value: number) => Math.min(1, Math.max(0, value));
  return [clamp(Math.max(u0, left!) - MARGIN), clamp(Math.max(v0, top!) - MARGIN), clamp(Math.min(u1, 1 - right!) + MARGIN), clamp(Math.min(v1, 1 - bottom!) + MARGIN)];
}

/** Whether `clip` hides everything beneath it for its length (see the top): a plain, opaque, full-frame video. */
function hidesBeneath(project: Project, clip: Clip): boolean {
  if (!isVideo(clip) || clip.parent) return false;
  const media = mediaOf(project, clip.media);
  if (media === undefined || media.kind !== "video" || media.stacked_alpha || media.effect != null || media.cleans != null) return false;
  if (!(media.width > 0 && media.height > 0)) return false;
  if (Object.values(clip.keyframes ?? {}).some((keys) => (keys as unknown[]).length > 0)) return false;
  if ((clip.opacity ?? 1) < 0.999 || (clip.blend ?? "normal") !== "normal" || clip.frame != null) return false;
  const crop = clip.crop;
  if (crop !== undefined && (crop.left > 0 || crop.right > 0 || crop.top > 0 || crop.bottom > 0)) return false;
  const transform = clip.transform ?? { x: 0, y: 0, scale: 1, rotation: 0 };
  if ((transform.rotation ?? 0) !== 0 || (transform.shake ?? 0) !== 0) return false;
  const width = project.settings?.width ?? 0;
  const height = project.settings?.height ?? 0;
  if (!(width > 0 && height > 0)) return false;
  const fit = Math.min(width / media.width, height / media.height) * (transform.scale ?? 1);
  const [halfW, halfH] = [(media.width * fit) / 2, (media.height * fit) / 2];
  const [cx, cy] = [width / 2 + (transform.x ?? 0), height / 2 + (transform.y ?? 0)];
  return cx - halfW <= 0.5 && cx + halfW >= width - 0.5 && cy - halfH <= 0.5 && cy + halfH >= height - 0.5;
}

/** A covering clip: the video track it's on (its place in the stack) and the timeline frames it hides wholly. */
export interface Cover {
  level: number;
  from: number;
  to: number;
}

/** Every clip that hides what's beneath it (`hidesBeneath`), with the frames it does: its fades and a frame each side left out. */
export function coversOf(project: Project): Cover[] {
  const levels = new Map((project.tracks ?? []).filter((track) => track.kind === "video").map((track, index) => [track.id, { index, hidden: track.hidden }]));
  const out: Cover[] = [];
  for (const clip of project.clips) {
    const level = levels.get(clip.track);
    if (level === undefined || level.hidden || !hidesBeneath(project, clip)) continue;
    const from = clip.start + Math.max(0, clip.fade_in ?? 0) + 1;
    const to = clip.start + clip.duration - Math.max(0, clip.fade_out ?? 0) - 1;
    if (to > from) out.push({ level: level.index, from, to });
  }
  return out;
}

/** A stretch of a clip's source that shows on screen: its seconds, earliest first, and the timeline frame it plays at. */
export interface Piece {
  from: number;
  to: number;
  at: number;
}

/** The stretches of `clip`'s source that show on screen (`covers` from `coversOf`): all of it but what a clip above hides. */
export function piecesOf(project: Project, clip: Clip, covers: Cover[], rate = fpsOf(project)): Piece[] {
  if (!isVideo(clip)) return [];
  const level = (project.tracks ?? []).filter((track) => track.kind === "video").findIndex((track) => track.id === clip.track);
  const end = clip.start + clip.duration;
  // The frames hidden, merged.
  const hidden = covers
    .filter((cover) => level >= 0 && cover.level > level && cover.to > clip.start && cover.from < end)
    .map((cover): [number, number] => [Math.max(cover.from, clip.start), Math.min(cover.to, end)])
    .sort((a, b) => a[0] - b[0]);
  const shown: [number, number][] = [];
  let at = clip.start;
  for (const [from, to] of hidden) {
    if (from > at) shown.push([at, from]);
    at = Math.max(at, to);
  }
  if (at < end) shown.push([at, end]);
  const sourceIn = clip.source_in ?? 0;
  const speed = clip.speed ?? 1;
  return shown.map(([from, to]) => {
    const a = sourceIn + ((from - clip.start) / rate) * speed;
    const b = sourceIn + ((to - clip.start) / rate) * speed;
    return { from: Math.min(a, b), to: Math.max(a, b), at: from };
  });
}

/** How `media`'s source (or a cleaned copy's, `ids`) is seen: each clip's pieces on screen through the box it shows. */
export function viewsOf(project: Project, ids: ReadonlySet<string>, covers = coversOf(project)): { views: View[]; pieces: Piece[]; clips: number } {
  const rate = fpsOf(project);
  const views: View[] = [];
  const pieces: Piece[] = [];
  let clips = 0;
  for (const clip of project.clips) {
    if (!isVideo(clip) || !ids.has(clip.media)) continue;
    clips += 1;
    const shown = piecesOf(project, clip, covers, rate);
    if (shown.length === 0) continue;
    const rect = seenRect(project, clip, mediaOf(project, clip.media));
    for (const piece of shown) {
      pieces.push(piece);
      views.push({ from: piece.from, to: piece.to, rect });
    }
  }
  return { views, pieces, clips };
}

/** Whether a box (shares) on screen from `from` to `to` (s) is seen in any view; else why not: never in the box any view shows, or never on screen then. */
export function unseen(views: readonly View[], box: Rect, from: number, to: number): "cropped" | "not shown" | null {
  let then = false;
  for (const view of views) {
    if (view.from > to + PAD || from > view.to + PAD) continue;
    then = true;
    const [x0, y0, x1, y1] = view.rect;
    if (box[0] < x1 && box[2] > x0 && box[1] < y1 && box[3] > y0) return null;
  }
  return then ? "cropped" : "not shown";
}

/** A box in source pixels (or shares, when every value is at most 1) as shares of a `width`×`height` picture; null when the size isn't known. */
export function shareOf(box: readonly number[], width: number, height: number): Rect | null {
  if (box.length !== 4) return null;
  if (box.every((value) => value <= 1)) return [box[0]!, box[1]!, box[2]!, box[3]!];
  if (!(width > 0 && height > 0)) return null;
  return [box[0]! / width, box[1]! / height, box[2]! / width, box[3]! / height];
}
