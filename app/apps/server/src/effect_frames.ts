// Edit's pictures of an edit with its coded effects drawn live where their renders aren't of their code yet (#48,
// Dec 2): render_frame, contact_sheet and check_shots for the agent, `edit frame` and `edit stills` from a shell, a
// frame the app saves or shows (routes.ts `framePng`). Until now those pictures showed what's under such an effect in
// its place until its whole render was done: 5 to 45 minutes on kenobi before the agent, or the person, could see one
// frame of a changed graphic. An effect is a function of t, so the frames asked are drawn now from its code
// (effects.ts `drawFrames`, about a second): the same page, at the project's size, at the moment of its render's frame
// the clip shows there, its PNG put in the render's place for that frame alone, and the engine draws the edit over and
// under it as it will the render. What can't be drawn here (its code isn't on this computer, its page fails) is said
// under the picture, as before.
//
// Each frame with an effect drawn live is its own engine job (its effect's picture differs frame by frame, and a
// media is one file in a job), its project the edit's with that effect's media swapped for the frame's PNG; a contact
// sheet's cells are then composed here (the engine's own sheet, `composeSheet`).

import type { App } from "./app.ts";
import * as diag from "./diag.ts";
import * as effects from "./effects.ts";
import * as localPreviews from "./local_previews.ts";
import type { Media } from "./model.ts";
import { native, type EncodedImage, type RawImage, type SheetSpec } from "./native/index.ts";
import { DEFAULT_SETTINGS, fps as fpsOf, newProject } from "./project.ts";
import * as seams from "./seams.ts";
import type { Live } from "./store.ts";
import * as tools from "./tools.ts";

/** What the pictures show of the effects not rendered from their code yet. */
export interface Shown {
  /** Drawn live from their code, with the timeline frames they're drawn in. */
  live: { effect: string; frames: number[] }[];
  /** Not drawn: what's under them (or an older render) shows in their place. */
  missing: { effect: string; why: string }[];
}

export interface Asked {
  maxSide: number;
  priority: "agent" | "ui";
  encode: "agent" | "png";
  /** One contact sheet of the frames (the engine's sheet.rs) rather than a picture each. */
  sheet?: SheetSpec;
}

/** Engine jobs at once: the agent's queue takes 16 waiting (render.rs `submit`), the UI's 8. */
const AT_ONCE = 4;

/** One effect's media swapped in a frame: its clip's frame of the render, by index. */
interface Swap {
  media: Media;
  effect: string;
  index: number;
}

/**
 * The frames of `found` as `asked`, with each effect not rendered from its code yet drawn live in them; `images` null
 * when none is drawn (draw them as ever), and null altogether when no such effect shows at any of `frames`. A failure
 * drawing an effect is said in `shown.missing`, the picture made without it.
 */
export async function render(app: App, found: Live, frames: readonly number[], asked: Asked): Promise<{ images: EncodedImage[] | null; shown: Shown } | null> {
  const projectId = found.project.id;
  const stale = effects.needed(app.store, projectId).filter((effect) => !effect.fresh);
  if (stale.length === 0 || frames.length === 0) return null;
  await seams.cloudMedia.restoreStills(app, found.project);
  const base = localPreviews.localized(app.store.cacheDir(), found.project) ?? found.project;
  const fps = fpsOf(base);
  const byMedia = new Map(stale.map((effect) => [effect.media.id, effect]));
  const swaps: Swap[][] = frames.map(() => []);
  const missing = new Map<string, string>();
  for (const [at, frame] of frames.entries()) {
    for (const clip of base.clips) {
      if (clip.type !== "video" || frame < clip.start || frame >= clip.start + clip.duration) continue;
      const effect = byMedia.get(clip.media);
      if (effect === undefined) continue;
      // A frame of one clip of it each: a second clip of the same effect over it would need a media of its own.
      if (swaps[at]!.some((one) => one.effect === effect.name)) continue;
      if (effect.current === null) {
        missing.set(effect.name, "made on another computer, its code not here and its render not made there");
        continue;
      }
      const media = base.media.find((one) => one.id === clip.media)!;
      // The render's frame the engine shows here: the clip's moment of the effect, on its frame (edit_tools' floorFrameTime).
      const count = Math.max(1, Math.ceil(media.duration * fps - 1e-6));
      const time = clip.source_in + ((frame - clip.start) / fps) * clip.speed;
      const index = Math.min(Math.max(Math.floor(time * fps + 1e-6), 0), count - 1);
      swaps[at]!.push({ media, effect: effect.name, index });
    }
  }
  if (swaps.every((one) => one.length === 0)) return missing.size === 0 ? null : { images: null, shown: { live: [], missing: [...missing].map(([effect, why]) => ({ effect, why })) } };
  // Each effect's frames drawn, side by side (each its own page: effects.ts `inChrome`).
  const wanted = new Map<string, number[]>();
  for (const one of swaps.flat()) wanted.set(one.effect, [...(wanted.get(one.effect) ?? []), one.index]);
  const drawn = new Map<string, Map<number, string>>();
  await Promise.all(
    [...wanted].map(async ([effect, indexes]) => {
      try {
        drawn.set(effect, (await effects.drawFrames(app, projectId, effect, indexes)).files);
      } catch (error) {
        missing.set(effect, `couldn't be drawn from its code here: ${effects.firstLines(diag.messageOf(error))}`);
      }
    }),
  );
  const json = JSON.stringify(base);
  const { width, height } = base.settings;
  const live = new Map<string, number[]>();
  // Each frame's project: the edit's, its effects' media each the frame's picture (the same object's JSON, put in place).
  const inputs = frames.map((frame, at) => {
    let text: string | null = null;
    for (const one of swaps[at]!) {
      const file = drawn.get(one.effect)?.get(one.index);
      const was = JSON.stringify(one.media);
      if (file === undefined || !json.includes(was)) continue;
      const { effect_key: _key, stacked_alpha: _stacked, cloud: _cloud, ...rest } = one.media;
      const picture: Media = { ...rest, path: file, kind: "image", width, height, has_audio: false };
      text = (text ?? json).replace(was, () => JSON.stringify(picture));
      live.set(one.effect, [...(live.get(one.effect) ?? []), frame]);
    }
    return text;
  });
  const shown: Shown = { live: [...live].map(([effect, at]) => ({ effect, frames: at })), missing: [...missing].filter(([effect]) => !live.has(effect)).map(([effect, why]) => ({ effect, why })) };
  if (inputs.every((one) => one === null)) return { images: null, shown };
  if (asked.sheet === undefined) {
    const images = await each(frames, inputs, json, { ...asked });
    return { images, shown };
  }
  // A sheet: each cell drawn at least as big as the sheet will show it (`cellSide`), then composed as the engine does.
  const side = cellSide(width, height, frames.length, asked.sheet);
  const cells = await each(frames, inputs, json, { ...asked, maxSide: side, encode: "png", sheet: undefined });
  const raw = await Promise.all(cells.map(rgbaOf));
  return { images: [await native().composeSheet(raw, asked.sheet, asked.encode)], shown };
}

/** A picture of each frame, in order: those with nothing drawn live in one job, each other one in its own, `AT_ONCE` at a time. */
async function each(frames: readonly number[], inputs: (string | null)[], json: string, asked: Asked): Promise<EncodedImage[]> {
  const out: EncodedImage[] = Array.from({ length: frames.length });
  const jobs: (() => Promise<void>)[] = [];
  const plainAt = frames.flatMap((_, at) => (inputs[at] === null ? [at] : []));
  if (plainAt.length > 0) {
    jobs.push(async () => {
      const images = await native().renderFrames({ project: { json }, frames: plainAt.map((at) => frames[at]!), maxSide: asked.maxSide, priority: asked.priority, encode: asked.encode });
      for (const [n, at] of plainAt.entries()) out[at] = images[n]!;
    });
  }
  for (const [at, text] of inputs.entries()) {
    if (text === null) continue;
    jobs.push(async () => {
      const [image] = await native().renderFrames({ project: { json: text }, frames: [frames[at]!], maxSide: asked.maxSide, priority: asked.priority, encode: asked.encode });
      if (image === undefined) throw new Error("nothing was rendered");
      out[at] = image;
    });
  }
  let next = 0;
  await Promise.all(
    Array.from({ length: Math.min(AT_ONCE, jobs.length) }, async () => {
      while (next < jobs.length) await jobs[next++]!();
    }),
  );
  return out;
}

/**
 * The longest side a sheet's cell can be (sheet.rs `plan`: at most `budget` tokens of 28 × 28 px for `count` cells of
 * the frame's shape, never wider than its 1988 px): each is drawn this big, and the sheet fits it down into its cell.
 */
export function cellSide(width: number, height: number, count: number, sheet: SheetSpec): number {
  const budget = sheet.budget ?? native().sheetBudget(count, false);
  const shape = Math.max(width, height) / Math.max(1, Math.min(width, height));
  const most = Math.sqrt(((budget * 28 * 28) / Math.max(1, count)) * shape) + 28;
  return Math.ceil(Math.min(Math.max(width, height), 1988, most));
}

/** A PNG's RGBA pixels (FFmpeg, off the server's thread). */
async function rgbaOf(image: EncodedImage): Promise<RawImage> {
  const child = Bun.spawn([tools.ffmpeg(), "-hide_banner", "-loglevel", "error", "-f", "png_pipe", "-i", "-", "-f", "rawvideo", "-pix_fmt", "rgba", "-"], { stdin: "pipe", stdout: "pipe", stderr: "pipe" });
  void child.stdin.write(image.data);
  void child.stdin.end();
  const [pixels, said, code] = await Promise.all([new Response(child.stdout).bytes(), new Response(child.stderr).text(), child.exited]);
  if (code !== 0 || pixels.length !== image.width * image.height * 4) throw new Error(`a cell of the sheet didn't read back: ${said.trim().split("\n").pop() || `FFmpeg ended ${code}`}`);
  return { width: image.width, height: image.height, pixels: Buffer.from(pixels) };
}

/** What `shown` says to whoever looks at the picture, in a line or two; null when every effect in it is rendered from its code. */
export function note(shown: Shown | null | undefined): string | null {
  if (shown === null || shown === undefined) return null;
  const lines: string[] = [];
  if (shown.live.length > 0) {
    const names = shown.live.map((one) => one.effect).join(", ");
    lines.push(`LIVE: ${names} drawn now from ${shown.live.length === 1 ? "its" : "their"} current code (${shown.live.length === 1 ? "its render isn't" : "their renders aren't"} done yet): the same page, size and inputs ${shown.live.length === 1 ? "its render draws" : "their renders draw"}, so this is what the export will show.`);
  }
  if (shown.missing.length > 0) {
    lines.push(`NOT DRAWN: ${shown.missing.map((one) => `${one.effect} (${one.why})`).join("; ")}. This picture shows what's under ${shown.missing.length === 1 ? "it" : "them"} (or an older render) in ${shown.missing.length === 1 ? "its" : "their"} place.`);
  }
  return lines.length === 0 ? null : lines.join("\n");
}

/**
 * The engine's frame renderer started once, a few seconds after Edit starts, with a blank frame of nothing: the first
 * frame a process draws pays for the graphics card's device and the renderer's pipelines, 5 to 10 s on mandalorian
 * (Dec 2: 5.1 s, then 0.33 s once warmed), which was the agent's first render_frame or `edit frame` (#48: 14.6 s cold
 * on kenobi). The app's covers made it on opening Home anyway; a headless Edit never had it before its first look.
 */
export function warmRenderer(afterMs = 5_000): void {
  const timer = setTimeout(() => {
    const started = Date.now();
    const blank = newProject("warm", "warm", { ...DEFAULT_SETTINGS, width: 64, height: 36 });
    native()
      .renderFrames({ project: { json: JSON.stringify(blank) }, frames: [0], maxSide: 0, priority: "ui", encode: "png" })
      .then(
        () => diag.info("render", `frame renderer warmed in ${((Date.now() - started) / 1000).toFixed(1)} s`),
        (error: unknown) => diag.info("render", `frame renderer not warmed: ${diag.messageOf(error)}`),
      );
  }, afterMs);
  timer.unref?.();
}
