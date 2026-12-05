// Words that leave the frame (Dec 5, #101): zegcy's "AND HOLD YOU DOWN" at
// 1:15 and czs45's "YOU UNDERSTAND…" at 0:00 slipped off the bottom edge as
// they rose in at an angle, and zegcy 0:39's caption was cut off on the left.
// Each caption was placed inside the frame where it rests (captions.ts
// `anchor`), but nothing looked at the rest of its life: its rise, its turn,
// its own scale and move keys. The audit's `text_off_frame` looks at every
// frame of each text clip's motion (every few frames, and each key) and says
// when its box, as the captions estimate it (`captionSize`), crosses an edge
// by more than SLACK.
//
// A text that moves with a picture (`parent`) is the engine's to place and is
// left out: its place depends on the parent's whole chain of moves.

import { captionSize } from "./captions_core.ts";
import type { Clip, Project } from "./model.ts";
import { sample } from "./project.ts";

type TextClip = Extract<Clip, { type: "text" }>;

/** How far past an edge (a share of the frame's height) a box may reach before it's said: the size is an estimate. */
const SLACK = 0.015;
/** Frames between looks through a clip's motion (each key is looked at too). */
const STEP = 3;

/** The text clip's box at `frame` (from its start): centre, half sizes, after its scale, turn and rise. */
function boxAt(clip: TextClip, frame: number, size: [number, number]): [number, number, number, number] {
  const keyed = (param: string, base: number) => {
    const keys = clip.keyframes?.[param];
    return keys !== undefined && keys.length > 0 ? (sample(keys, frame) ?? base) : base;
  };
  const x = keyed("x", clip.transform.x);
  let y = keyed("y", clip.transform.y);
  const scale = keyed("scale", clip.transform.scale ?? 1);
  const turn = (keyed("rotation", clip.transform.rotation ?? 0) * Math.PI) / 180;
  // A rising text starts below where it rests (eval.rs glyph_reveal: (1 − e) · size · 0.35, its first glyph lowest).
  if (clip.animation?.preset === "rise") {
    const t = Math.min(Math.max(frame / Math.max(clip.animation.duration ?? 1, 1), 0), 1);
    y += (1 - (1 - (1 - t) ** 3)) * clip.style.size * 0.35 * scale;
  }
  const [w, h] = [size[0] * scale, size[1] * scale];
  const halfW = (Math.abs(w * Math.cos(turn)) + Math.abs(h * Math.sin(turn))) / 2;
  const halfH = (Math.abs(w * Math.sin(turn)) + Math.abs(h * Math.cos(turn))) / 2;
  return [x, y, halfW, halfH];
}

/** The audit's issue for each text on a shown track whose box crosses the frame's edge somewhere in its life. */
export function textOffFrame(project: Project): Record<string, unknown>[] {
  const { width: W, height: H } = project.settings;
  const slack = H * SLACK;
  const hidden = new Set(project.tracks.filter((track) => track.hidden === true).map((track) => track.id));
  const out: Record<string, unknown>[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "text" || hidden.has(clip.track) || (clip.parent ?? null) !== null || clip.text.trim() === "" || (clip.opacity ?? 1) <= 0) continue;
    const size = captionSize(clip.text, clip.style);
    const frames = new Set<number>([0, clip.duration - 1]);
    for (let frame = 0; frame < Math.min(clip.duration, 90); frame += STEP) frames.add(frame);
    for (const keys of Object.values(clip.keyframes ?? {})) for (const key of keys ?? []) if (key.frame >= 0 && key.frame < clip.duration) frames.add(key.frame);
    let worst: { frame: number; edge: string; past: number } | null = null;
    for (const frame of [...frames].sort((a, b) => a - b)) {
      const [x, y, halfW, halfH] = boxAt(clip, frame, size);
      const past: [string, number][] = [
        ["left", -W / 2 - (x - halfW)],
        ["right", x + halfW - W / 2],
        ["top", -H / 2 - (y - halfH)],
        ["bottom", y + halfH - H / 2],
      ];
      for (const [edge, by] of past) if (by > slack && (worst === null || by > worst.past)) worst = { frame, edge, past: by };
    }
    if (worst === null) continue;
    out.push({
      kind: "text_off_frame",
      clip: clip.id,
      start: clip.start,
      at: clip.start + worst.frame,
      edge: worst.edge,
      px: Math.round(worst.past),
      text: clip.text.slice(0, 40),
      fix: `it reaches ${Math.round(worst.past)} px past the ${worst.edge} edge ${worst.frame === 0 ? "as it comes in" : `${worst.frame} frames in`}: move it in (x/y, or its keys) so every frame of its motion stays inside the frame, or shorten it`,
    });
  }
  return out;
}
