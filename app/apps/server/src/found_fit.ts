// The finder's boxes measured again on this machine, each cut to the words read inside it. The finder's boxes reach
// well past their words: a caption's plate measured on the room around it, a channel's mark grown into a flat stall
// door it took for its plate, a caption that took stray words beside it (Nov 29, At Work: a two-line caption on a
// black plate about 990×146 under a box of 1219×326 over the man's hands; BODYCAMGOAT, 474×66, under 832×153; Sphe:
// "have the blur size be just enough to fit"). Reading the file again on RunPod would read every project's files again,
// so each box is read here instead, with the engine's own reader (the one text_blur.ts tracks with), free:
//
// - at its middle frame, or at three frames across one that stays a while (a label held for minutes);
// - the lines read whose middle is inside it are its words; their box, padded as the finder pads a caption (a third of
//   a line's height across, an eighth down), is its new box, never past the old one;
// - where nothing is read inside it (a mark too faint to read, a frame between two captions), it stays as it was.
//
// A file is measured once, in the background, one at a time, after its record is read and while nothing plays; the
// boxes are kept beside the record (found.ts `Fitted`) and the projects showing the file are planned again, so their
// blurs are laid again at the new sizes.

import type { App } from "./app.ts";
import * as cloudMedia from "./cloud_media.ts";
import * as diag from "./diag.ts";
import * as found from "./found.ts";
import type { Media } from "./model.ts";
import { native, type Box, type ScreenText } from "./native/index.ts";
import * as playing from "./playing.ts";
import * as fs from "node:fs";

/** Reads asked of the engine at once (it gives way to a play between them). */
const CHUNK = 30;
/** A box on longer than this (frames) is read at three frames across it, not one. */
const LONG = 90;

/** The frames a box is read at: its middle, or three across it when it stays a while (inside the file's frames). */
export function framesOf(mask: found.Mask, frames: number, covered: [number, number][], fps: number): number[] {
  const inside = (f: number) => Math.max(0, Math.min(frames - 1, Math.round(f)));
  // One there all through the file ([-1, 10^9]): read where the finder looked.
  if (mask[0] < 0 && mask[1] >= frames) {
    const spans = covered.length > 0 ? covered : [[0, frames / fps] as [number, number]];
    return [...new Set(spans.flatMap(([a, b]) => [a + 0.25 * (b - a), a + 0.5 * (b - a), a + 0.75 * (b - a)]).map((t) => inside(t * fps)))].slice(0, 9);
  }
  const [a, b] = [inside(mask[0]), inside(mask[1])];
  if (b - a < LONG) return [Math.round((a + b) / 2)];
  return [a + Math.round((b - a) / 6), Math.round((a + b) / 2), b - Math.round((b - a) / 6)];
}

/** A box cut to the words read inside it (lines in pixels), padded as a caption is; as it was where none is read. */
export function fitMask(mask: found.Mask, lines: { b: Box; t: string }[]): found.Mask {
  const [f0, f1, x0, y0, x1, y1, kind] = mask;
  const mine = lines.filter((line) => {
    const [cx, cy] = [(line.b[0] + line.b[2]) / 2, (line.b[1] + line.b[3]) / 2];
    return /\p{L}|\p{N}/u.test(line.t) && line.b[2] > line.b[0] && line.b[3] > line.b[1] && cx >= x0 && cx <= x1 && cy >= y0 && cy <= y1;
  });
  if (mine.length === 0) return mask;
  // Their words are the line with the most letters and lines of about its height: the picture's own lettering inside
  // the box (POLICE on a patrol car, read as "BOU" 134 px tall under a 48 px caption at 0:13) is never theirs.
  const letters = (line: { t: string }) => (line.t.match(/\p{L}|\p{N}/gu) ?? []).length;
  const main = mine.reduce((best, line) => (letters(line) > letters(best) ? line : best));
  const high = (line: { b: Box }) => line.b[3] - line.b[1];
  const kept = mine.filter((line) => high(line) <= 1.5 * high(main) && high(line) >= 0.6 * high(main));
  mine.length = 0;
  mine.push(...kept);
  const heights = mine.map((line) => line.b[3] - line.b[1]).sort((a, b) => a - b);
  const h = heights[Math.floor(heights.length / 2)]!;
  const [across, down] = [0.3 * h, Math.max(6, 0.12 * h)];
  const words = mine.reduce<Box>((all, line) => [Math.min(all[0], line.b[0]), Math.min(all[1], line.b[1]), Math.max(all[2], line.b[2]), Math.max(all[3], line.b[3])], [Infinity, Infinity, -Infinity, -Infinity]);
  const box: found.Mask = [f0, f1, Math.max(x0, Math.floor(words[0] - across)), Math.max(y0, Math.floor(words[1] - down)), Math.min(x1, Math.ceil(words[2] + across)), Math.min(y1, Math.ceil(words[3] + down)), kind];
  return box[4] > box[2] && box[5] > box[3] ? box : mask;
}

/** Files measured or being measured (by source), and the projects to plan again when each is done. */
const queue: { source: string; media: Media; projects: Set<string> }[] = [];
const done = new Set<string>();
let busy: Promise<void> | null = null;

/** Has each of `files` (a project's footage the finder has read) measured, in the background; `id` is planned again when each is. */
export function ensure(app: App, id: string, files: { media: Media; source: string }[]): void {
  if (native().screenTextStretch === undefined || native().screenTextStretchRead === undefined) return;
  for (const { media, source } of files) {
    if (done.has(source)) continue;
    const record = found.recordOf(app, source)?.record ?? null;
    if (record === null || record.masks.length === 0) continue;
    if (fs.existsSync(found.fitFileOf(app, source))) {
      try {
        const fit = JSON.parse(fs.readFileSync(found.fitFileOf(app, source), "utf8")) as found.Fitted;
        if (fit.of === found.masksHash(record)) {
          done.add(source);
          continue;
        }
      } catch {
        // Unreadable: measured again.
      }
    }
    const waiting = queue.find((one) => one.source === source);
    if (waiting !== undefined) waiting.projects.add(id);
    else queue.push({ source, media, projects: new Set([id]) });
  }
  drain(app);
}

function drain(app: App): void {
  if (busy !== null) return;
  busy = (async () => {
    for (let next = queue.shift(); next !== undefined; next = queue.shift()) {
      try {
        await measure(app, next.source, next.media);
        done.add(next.source);
        found.refitted(app, next.source, [...next.projects]);
      } catch (error) {
        // Left as the finder made them; tried again at the next restart.
        done.add(next.source);
        diag.warn("removal", `${next.media.name}: its blur boxes couldn't be measured again (they stay as the finder made them): ${diag.messageOf(error)}`);
      }
    }
  })().finally(() => {
    busy = null;
    if (queue.length > 0) drain(app);
  });
}

async function measure(app: App, source: string, media: Media): Promise<void> {
  const read0 = found.recordOf(app, source);
  if (read0 === null) return;
  const { record, base } = read0;
  const started = Date.now();
  const [W, H] = [record.width, record.height];
  const fps = record.fps > 0 ? record.fps : 30;
  const frames = Math.max(1, Math.floor((media.duration ?? 0) * fps));
  // The reads each box needs, by frame.
  const wanted = new Map<number, number[]>();
  base.masks.forEach((mask, at) => {
    for (const frame of framesOf(mask, frames, record.covered, fps)) wanted.set(frame, [...(wanted.get(frame) ?? []), at]);
  });
  // Read only where their boxes are: the region round all of them.
  const all = base.masks.reduce<Box>((box, m) => [Math.min(box[0], m[2] / W), Math.min(box[1], m[3] / H), Math.max(box[2], m[4] / W), Math.max(box[3], m[5] / H)], [1, 1, 0, 0]);
  const region: Box = [Math.max(0, all[0]), Math.max(0, all[1]), Math.min(1, all[2]), Math.min(1, all[3])];
  const input = await cloudMedia.originalInput(app.store.cacheDir(), media);
  const engine = native();
  const id = engine.screenTextStretch!(input, [W, H], fps, region);
  const read = new Map<number, { b: Box; t: string }[]>();
  try {
    const order = [...wanted.keys()].sort((a, b) => a - b);
    for (let i = 0; i < order.length; i += CHUNK) {
      await playing.whenIdle();
      const part = order.slice(i, i + CHUNK);
      const lines = (await engine.screenTextStretchRead!(id, part.map((frame) => frame / fps), [])) as ScreenText[][];
      part.forEach((frame, j) => read.set(frame, (lines[j] ?? []).map((line) => ({ t: line.t, b: [line.b[0] * W, line.b[1] * H, line.b[2] * W, line.b[3] * H] as Box }))));
    }
  } finally {
    engine.screenTextStretchClose?.(id);
  }
  // Each box's lines: those read at each of its frames.
  const linesOf = new Map<number, { b: Box; t: string }[]>();
  for (const [frame, ats] of wanted) for (const at of ats) linesOf.set(at, [...(linesOf.get(at) ?? []), ...(read.get(frame) ?? [])]);
  const masks = base.masks.map((mask, at) => fitMask(mask, linesOf.get(at) ?? []));
  const fit: found.Fitted = { version: 1, of: found.masksHash(record), masks };
  const file = found.fitFileOf(app, source);
  fs.writeFileSync(`${file}.tmp`, JSON.stringify(fit));
  fs.renameSync(`${file}.tmp`, file);
  const area = (m: found.Mask) => (m[4] - m[2]) * (m[5] - m[3]);
  const before = record.masks.reduce((sum, m) => sum + area(m), 0);
  const after = masks.reduce((sum, m) => sum + area(m), 0);
  const cut = masks.filter((m, at) => area(m) < area(record.masks[at]!)).length;
  diag.info("removal", `${media.name}: its ${masks.length} blur boxes measured again in ${Math.round((Date.now() - started) / 1000)} s (${wanted.size} frames read): ${cut} cut to their words, ${Math.round((100 * after) / Math.max(1, before))}% of the area they had`);
}

/** For tests: nothing remembered. */
export function reset(): void {
  queue.length = 0;
  done.clear();
}
