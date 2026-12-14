// Blurs sized to what they hide (#79, Dec 5). czs45 and zegcy (Cuffed & Caught) came out with blurs too heavy to
// publish: ~1,700 blur layers, ~570 of them fixed "Logo blur" boxes, and case 4's subtitle bands 1,100–2,473 px wide and
// 300–540 px tall for subtitles of about 900×150; in one zegcy frame nearly the whole picture was blurred, people with
// it. Nothing said so until a person watched it. The audit now does, for still region blurs (a box or an oval that
// stays put; a tracked blur follows a face or a mark and is sized to it):
//
// - `blur_too_big`: one box wider than `WIDE` or taller than `TALL` of the frame, or over `AREA` of it. A subtitle
//   band is about half the frame's width and a sixth of its height; a logo's box far less.
// - `blur_heavy`: a stretch where still region blurs together cover more than `HEAVY` of the picture.
// - `blur_over_face`: a logo/label cover over a detected face in the footage beneath it.
// - `blur_over_graphic`: a logo/label cover over our own text or picture underneath it.
//
// A blur keeps what it covers in `purpose` (`child`, `face`, `logo`, `label`); older projects are read from their
// names. Logo and label covers are also capped to `WIDE`/`TALL` when `track_region` writes them. A whole-frame blur
// (no region: the blurred backdrop behind a card or an icon) is a look, not a cover, and isn't counted.

import { captionSize } from "./captions_core.ts";
import { coversOf } from "./clean_view.ts";
import * as faces from "./faces.ts";
import type { Clip, Project, TextClip, VideoClip } from "./model.ts";
import { clipEnd, fps as fpsOf, mediaOf, sample, trackLevel, trackOf } from "./project.ts";

/** A still box blur wider than this share of the frame covers more than a subtitle band. */
export const WIDE = 0.75;
/** …or taller than this (a two-line band is ~0.16). */
export const TALL = 0.35;
/** …or bigger than this share of the picture. */
export const AREA = 0.2;
/** Still region blurs on at once covering more than this share of the picture is too much blur. */
export const HEAVY = 0.25;
/** Cells across and down the frame the covered share is measured on. */
const GRID: [number, number] = [64, 36];

type Box = { x0: number; y0: number; x1: number; y1: number };
/** A box in project pixels from the frame's centre, as faces.ts's boxes. */
export type FrameBox = [number, number, number, number];

type Purpose = "child" | "face" | "logo" | "label";

/**
 * What a cover is for: its explicit `purpose`, else what its long-standing
 * name says (older projects have no purpose field). An unlabelled box stays
 * undefined, so a face-sized one can still count as a face cover; a logo,
 * watermark or label cover never does.
 */
export function blurPurpose(clip: Clip): Purpose | undefined {
  const given = clip.type === "adjustment" ? clip.blur?.purpose : undefined;
  if (given !== undefined && given !== null) return given;
  const name = (clip.name ?? "").toLowerCase();
  if (/logo|watermark|mark blur/u.test(name)) return "logo";
  if (/label|subtitle|text blur|burned-in/u.test(name)) return "label";
  if (/child/u.test(name)) return "child";
  if (/face|censor|redaction/u.test(name)) return "face";
  return undefined;
}

function keyed(clip: Clip, param: string, base: number, local: number): number {
  const keys = clip.keyframes?.[param];
  return keys !== undefined && keys.length > 0 ? (sample(keys, local) ?? base) : base;
}

/**
 * A blur's box at a timeline frame, project pixels from the frame's centre
 * ([x0, y0, x1, y1]); null where it isn't up or has no strength. Unlike
 * `stillBlurBox` this follows tracked x/y/size keyframes.
 */
export function blurBoxAt(project: Project, clip: Clip, frame: number): FrameBox | null {
  if (clip.type !== "adjustment" || clip.blur == null || frame < clip.start || frame >= clipEnd(clip)) return null;
  const blur = clip.blur;
  const local = frame - clip.start;
  const radius = keyed(clip, "blur", blur.radius ?? 0, local);
  const mosaic = blur.mosaic ?? 0;
  if (radius <= 0 && mosaic <= 0 && blur.style !== "smooth") return null;
  const width = Math.max(keyed(clip, "blur.width", blur.width ?? 0, local), 0);
  const height = Math.max(keyed(clip, "blur.height", blur.height ?? 0, local), 0);
  const [fw, fh] = [project.settings.width, project.settings.height];
  if (width <= 0 || height <= 0) return [-fw / 2, -fh / 2, fw / 2, fh / 2];
  const x = keyed(clip, "blur.x", blur.x ?? 0, local);
  const y = keyed(clip, "blur.y", blur.y ?? 0, local);
  return [x - width / 2, y - height / 2, x + width / 2, y + height / 2];
}

function area(box: FrameBox): number {
  return Math.max(box[2] - box[0], 0) * Math.max(box[3] - box[1], 0);
}

function intersection(a: FrameBox, b: FrameBox): number {
  return Math.max(Math.min(a[2], b[2]) - Math.max(a[0], b[0]), 0) * Math.max(Math.min(a[3], b[3]) - Math.max(a[1], b[1]), 0);
}

/** How much of `box` `cover` covers. */
export function coveredShare(box: FrameBox, cover: FrameBox): number {
  return intersection(box, cover) / Math.max(area(box), 1);
}

function transformAt(clip: VideoClip | TextClip, frame: number): { x: number; y: number; scale: number; rotation: number } {
  const base = clip.transform ?? { x: 0, y: 0, scale: 1, rotation: 0 };
  const local = frame - clip.start;
  return {
    x: keyed(clip, "x", base.x ?? 0, local),
    y: keyed(clip, "y", base.y ?? 0, local),
    scale: keyed(clip, "scale", base.scale ?? 1, local),
    rotation: keyed(clip, "rotation", base.rotation ?? 0, local),
  };
}

/** The frame box a media clip's whole picture takes at `frame` (rotation ignored, as faces.inFrame's is). */
function mediaBox(project: Project, clip: VideoClip, frame: number): FrameBox | null {
  const media = mediaOf(project, clip.media);
  if (media === undefined) return null;
  const [fw, fh] = [project.settings.width, project.settings.height];
  const [mw, mh] = [media.width || fw, media.height || fh];
  const transform = transformAt(clip, frame);
  const fit = Math.min(fw / mw, fh / mh) * transform.scale;
  const w = mw * fit;
  const h = mh * fit;
  return [transform.x - w / 2, transform.y - h / 2, transform.x + w / 2, transform.y + h / 2];
}

/** The frame box our own text roughly takes at `frame`. */
function textBox(clip: TextClip, frame: number): FrameBox {
  const [w0, h0] = captionSize(clip.text, clip.style);
  const transform = transformAt(clip, frame);
  const sized = clip.style.size > 0 ? keyed(clip, "size", clip.style.size, frame - clip.start) / clip.style.size : 1;
  const w = w0 * transform.scale * sized;
  const h = h0 * transform.scale * sized;
  return [transform.x - w / 2, transform.y - h / 2, transform.x + w / 2, transform.y + h / 2];
}

/** Our own graphic underneath a cover: a text clip, or a picture clip (not footage). */
function graphicBox(project: Project, clip: Clip, frame: number): FrameBox | null {
  if (clip.type === "text") return textBox(clip, frame);
  if (clip.type === "video" && mediaOf(project, clip.media)?.kind === "image") return mediaBox(project, clip, frame);
  return null;
}

/** Every value `param` takes over the clip: its own and its keyframes'. */
function valuesOf(clip: Clip, param: string, base: number): number[] {
  const keys = (clip.keyframes as Record<string, { value: number }[]> | undefined)?.[param] ?? [];
  return [base, ...keys.map((key) => key.value)];
}

/** A still region blur's largest box, in shares of the frame from its top left; null for anything else. */
export function stillBlurBox(project: Project, clip: Clip): Box | null {
  if (clip.type !== "adjustment" || clip.blur == null) return null;
  const blur = clip.blur;
  if ((blur.radius ?? 0) <= 0 && (blur.mosaic ?? 0) <= 0 && blur.style !== "smooth") return null;
  const keys = (clip.keyframes ?? {}) as Record<string, unknown[] | undefined>;
  if ((keys["blur.x"]?.length ?? 0) > 0 || (keys["blur.y"]?.length ?? 0) > 0) return null;
  const width = Math.max(...valuesOf(clip, "blur.width", blur.width ?? 0));
  const height = Math.max(...valuesOf(clip, "blur.height", blur.height ?? 0));
  if (!(width > 0 && height > 0)) return null;
  const { width: fw, height: fh } = project.settings;
  if (!(fw > 0 && fh > 0)) return null;
  const cx = 0.5 + (blur.x ?? 0) / fw;
  const cy = 0.5 + (blur.y ?? 0) / fh;
  return { x0: cx - width / fw / 2, y0: cy - height / fh / 2, x1: cx + width / fw / 2, y1: cy + height / fh / 2 };
}

const shown = (project: Project, clip: Clip) => trackOf(project, clip.track)?.hidden !== true;

/** Share of the frame the boxes cover together (measured on `GRID`). */
function coverOf(boxes: Box[]): number {
  const [cols, rows] = GRID;
  let on = 0;
  for (let row = 0; row < rows; row++) {
    const y = (row + 0.5) / rows;
    for (let col = 0; col < cols; col++) {
      const x = (col + 0.5) / cols;
      if (boxes.some((b) => x >= b.x0 && x < b.x1 && y >= b.y0 && y < b.y1)) on++;
    }
  }
  return on / (cols * rows);
}

export type BlurIssue =
  | { kind: "blur_too_big"; clip: string; start: number; size: string; fix: string }
  | { kind: "blur_heavy"; start: number; end: number; covered: number; clips: string[]; fix: string }
  | { kind: "blur_over_face"; clip: string; start: number; at: number; over: string; fix: string }
  | { kind: "blur_over_graphic"; clip: string; start: number; at: number; over: string; fix: string }
  | { kind: "blur_over_cleaned"; clip: string; start: number; over: string; fix: string }
  | { kind: "blur_edge_gap"; clip: string; start: number; end: number; over: string; side: "in" | "out"; fix: string };

/** The audit's flags on blurs bigger than what they hide (see the top of this file). */
export function blurSizeIssues(project: Project): BlurIssue[] {
  const issues: BlurIssue[] = [];
  const still: { clip: Clip; box: Box }[] = [];
  for (const clip of project.clips) {
    if (!shown(project, clip)) continue;
    const box = stillBlurBox(project, clip);
    if (box === null) continue;
    const [w, h] = [box.x1 - box.x0, box.y1 - box.y0];
    const fullFrame = clip.type === "adjustment" && w >= 0.95 && h >= 0.95;
    // A full-frame rect blur is an intentional whole-frame backdrop (e.g. behind a narration card), same as omitting
    // width/height; a full-frame ellipse leaves the four corners sharp (#199).
    if (fullFrame && clip.blur?.shape === "rect") continue;
    if (fullFrame) {
      const px = `${Math.round(w * project.settings.width)}×${Math.round(h * project.settings.height)} px`;
      issues.push({
        kind: "blur_too_big",
        clip: clip.id,
        start: clip.start,
        size: `${px}, ${Math.round(w * 100)}% × ${Math.round(h * 100)}% of the frame`,
        fix: 'full-frame blur is an oval and leaves the four corners sharp: set shape: "rect" or omit width/height for a whole-frame blur',
      });
      continue;
    }
    still.push({ clip, box });
    if (w > WIDE || h > TALL || w * h > AREA) {
      const px = `${Math.round(w * project.settings.width)}×${Math.round(h * project.settings.height)} px`;
      issues.push({
        kind: "blur_too_big",
        clip: clip.id,
        start: clip.start,
        size: `${px}, ${Math.round(w * 100)}% × ${Math.round(h * 100)}% of the frame`,
        fix: "size it to the text or mark it covers with a small margin (look at the frame), or remove the overlay from the footage with clean_footage instead",
      });
    }
  }
  // Stretches between any blur starting or ending, each judged once.
  const edges = [...new Set(still.flatMap(({ clip }) => [clip.start, clipEnd(clip)]))].sort((a, b) => a - b);
  let open: { start: number; end: number; covered: number; clips: Set<string> } | null = null;
  const close = () => {
    if (open === null) return;
    issues.push({
      kind: "blur_heavy",
      start: open.start,
      end: open.end,
      covered: Math.round(open.covered * 100) / 100,
      clips: [...open.clips].slice(0, 8),
      fix: `blurs cover ${Math.round(open.covered * 100)}% of the picture here: shrink each to what it hides, drop ones over nothing, or clean the footage (clean_footage)`,
    });
    open = null;
  };
  for (let k = 0; k + 1 < edges.length; k++) {
    const [from, to] = [edges[k]!, edges[k + 1]!];
    const on = still.filter(({ clip }) => clip.start <= from && from < clipEnd(clip));
    const covered = on.length === 0 ? 0 : coverOf(on.map((one) => one.box));
    if (covered > HEAVY) {
      if (open !== null && open.end === from) {
        open.end = to;
        open.covered = Math.max(open.covered, covered);
        for (const one of on) open.clips.add(one.clip.id);
      } else {
        close();
        open = { start: from, end: to, covered, clips: new Set(on.map((one) => one.clip.id)) };
      }
    } else {
      close();
    }
  }
  close();

  // A logo/label cover is for a mark or words. When it lies over a detected
  // face, or over our own text or picture underneath it, it is the wide or
  // misplaced box #79 means, not a cover doing its job.
  const fps = fpsOf(project);
  const coverClips = project.clips.filter(
    (clip) => clip.type === "adjustment" && shown(project, clip) && ["logo", "label"].includes(blurPurpose(clip) ?? ""),
  );
  // Each source can span hundreds of cuts. Decode its face data once per
  // audit, only for overlapping footage. The next audit sees new detections.
  const bySource = new Map<string, faces.Faces | null>();
  const videoClips =
    coverClips.length === 0
      ? []
      : project.clips.flatMap((footage) => {
          if (footage.type !== "video" || !shown(project, footage)) return [];
          const media = mediaOf(project, footage.media);
          if (media === undefined || media.kind !== "video") return [];
          return [{ footage, media, level: trackLevel(project, footage.track), end: clipEnd(footage) }];
        });
  const opaqueCovers = coverClips.length === 0 ? [] : coversOf(project);
  const maxEdgeGap = Math.max(1, Math.round(fps * 5));
  const coveredAt = (footageLevel: number, frame: number): boolean =>
    opaqueCovers.some((c) => c.level > footageLevel && frame >= c.from && frame < c.to) ||
    coverClips.some((other) => trackLevel(project, other.track) > footageLevel && frame >= other.start && frame < clipEnd(other));

  for (const cover of coverClips) {
    const level = trackLevel(project, cover.track);
    const coverEnd = clipEnd(cover);
    let faceFound = false;
    let cleanedFound = false;
    for (const { footage, media, level: footageLevel, end: footageEnd } of videoClips) {
      if (footageLevel >= level) continue;
      const start = Math.max(cover.start, footage.start);
      const end = Math.min(coverEnd, footageEnd);
      if (end <= start) continue;
      const sourceAt = (frame: number) => footage.source_in + ((frame - footage.start) / fps) * footage.speed;

      // #178: a logo/label blur left sitting over footage already cleaned by clean_footage here.
      if (!cleanedFound && media.cleaned_from) {
        const fromS = sourceAt(start);
        const toS = sourceAt(end);
        const cleanedHere = media.cleaned_ranges == null || media.cleaned_ranges.some(([a, b]) => a <= fromS + 0.05 && toS <= b + 0.05);
        if (cleanedHere) {
          issues.push({
            kind: "blur_over_cleaned",
            clip: cover.id,
            start: cover.start,
            over: footage.id,
            fix: "this logo/label blur sits over footage already cleaned by clean_footage here: remove it if nothing remains underneath",
          });
          cleanedFound = true;
        }
      }

      // #198: a logo/label blur that starts or ends inside a footage clip leaves burned-in banners/subtitles
      // visible at the cut or transition edge (e.g. right where a cut-in's glitch transition ends).
      const inGap = cover.start - footage.start;
      if (inGap >= 1 && inGap <= maxEdgeGap && !coveredAt(footageLevel, footage.start)) {
        issues.push({
          kind: "blur_edge_gap",
          clip: cover.id,
          start: footage.start,
          end: cover.start,
          over: footage.id,
          side: "in",
          fix: `this logo/label blur starts ${inGap} frame${inGap === 1 ? "" : "s"} after footage clip ${footage.id}, leaving burned-in banners or subtitles visible at the cut/transition edge: start the blur at frame ${footage.start}`,
        });
      }
      const outGap = footageEnd - coverEnd;
      if (outGap >= 1 && outGap <= maxEdgeGap && !coveredAt(footageLevel, footageEnd - 1)) {
        issues.push({
          kind: "blur_edge_gap",
          clip: cover.id,
          start: coverEnd,
          end: footageEnd,
          over: footage.id,
          side: "out",
          fix: `this logo/label blur ends ${outGap} frame${outGap === 1 ? "" : "s"} before footage clip ${footage.id}, leaving burned-in banners or subtitles visible at the cut/transition edge: extend the blur to frame ${footageEnd}`,
        });
      }

      if (faceFound) continue;
      if (!bySource.has(media.path)) bySource.set(media.path, faces.cached(media.path));
      const cache = bySource.get(media.path);
      if (!cache) continue;
      const first = Math.max(0, Math.floor(sourceAt(start) * faces.RATE));
      const last = Math.ceil(sourceAt(end) * faces.RATE);
      for (let index = first; index <= last; index++) {
        const seen = cache.get(index);
        if (seen === undefined || seen.length === 0) continue;
        const source = index / faces.RATE;
        const frame = footage.start + ((source - footage.source_in) / footage.speed) * fps;
        if (frame < start || frame >= end) continue;
        const box = blurBoxAt(project, cover, frame);
        if (box === null) continue;
        const transform = transformAt(footage, frame);
        for (const face of seen) {
          const inFrame = faces.inFrame([media.width || project.settings.width, media.height || project.settings.height], transform, [project.settings.width, project.settings.height], face);
          if (coveredShare(inFrame, box) < 0.2) continue;
          issues.push({
            kind: "blur_over_face",
            clip: cover.id,
            start: cover.start,
            at: Math.round(frame),
            over: footage.id,
            fix: "this logo/label blur overlaps a face: shrink or move it to the mark or words it covers (a face cover needs purpose face or child in track_region)",
          });
          faceFound = true;
          break;
        }
        if (faceFound) break;
      }
    }

    let graphicFound = false;
    for (const graphic of project.clips) {
      if (graphicFound || graphic.id === cover.id || !shown(project, graphic) || trackLevel(project, graphic.track) >= level) continue;
      const start = Math.max(cover.start, graphic.start);
      const end = Math.min(clipEnd(cover), clipEnd(graphic));
      if (end <= start) continue;
      // Five moments across the overlap are enough for a cover/graphic
      // intersection (unlike face samples, there is no detector cache to
      // answer exactly), and keep a thousand-blur audit from walking every frame.
      const moments = [...new Set([0, 0.25, 0.5, 0.75, 1].map((share) => Math.min(end - 1, Math.floor(start + (end - start) * share))))];
      for (const frame of moments) {
        const box = blurBoxAt(project, cover, frame);
        const own = box === null ? null : graphicBox(project, graphic, frame);
        if (box === null || own === null) continue;
        const share = coveredShare(own, box);
        const blurShare = coveredShare(box, own);
        if (share < 0.15 && blurShare < 0.25) continue;
        issues.push({
          kind: "blur_over_graphic",
          clip: cover.id,
          start: cover.start,
          at: frame,
          over: graphic.id,
          fix: "this logo/label blur overlaps our own text or graphic underneath it: shrink or move the blur, or put our graphic on a lane above it",
        });
        graphicFound = true;
        break;
      }
    }
  }
  return issues;
}
