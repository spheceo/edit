// Blurs sized to what they hide (#79, Dec 5). czs45 and zegcy (Cuffed & Caught) came out with blurs too heavy to
// publish: ~1,700 blur layers, ~570 of them fixed "Logo blur" boxes, and case 4's subtitle bands 1,100–2,473 px wide and
// 300–540 px tall for subtitles of about 900×150; in one zegcy frame nearly the whole picture was blurred, people with
// it. Nothing said so until a person watched it. The audit now does, for still region blurs (a box or an oval that
// stays put; a tracked blur follows a face or a mark and is sized to it):
//
// - `blur_too_big`: one box wider than `WIDE` or taller than `TALL` of the frame, or over `AREA` of it. A subtitle
//   band is about half the frame's width and a sixth of its height; a logo's box far less.
// - `blur_heavy`: a stretch where still region blurs together cover more than `HEAVY` of the picture.
//
// A whole-frame blur (no region: the blurred backdrop behind a card or an icon) is a look, not a cover, and isn't
// counted.

import type { Clip, Project } from "./model.ts";
import { clipEnd, trackOf } from "./project.ts";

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
  | { kind: "blur_heavy"; start: number; end: number; covered: number; clips: string[]; fix: string };

/** The audit's flags on blurs bigger than what they hide (see the top of this file). */
export function blurSizeIssues(project: Project): BlurIssue[] {
  const issues: BlurIssue[] = [];
  const still: { clip: Clip; box: Box }[] = [];
  for (const clip of project.clips) {
    if (!shown(project, clip)) continue;
    const box = stillBlurBox(project, clip);
    if (box === null) continue;
    still.push({ clip, box });
    const [w, h] = [box.x1 - box.x0, box.y1 - box.y0];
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
  return issues;
}
