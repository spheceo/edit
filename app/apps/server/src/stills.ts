// Frames grabbed from a project's footage as image media (`still_frame`, a freeze or a cut-in's picture). The file's
// name says where it's from, "<label> <time>s[ <x>-<y>-<w>x<h>] from <media>.png", so it travels with the project
// (every computer, the cloud) without a field of its own: a clean of that footage then grabs it again from the
// cleaned copy and moves its clips onto it (clean.ts `remakeStills`, #63: "Keri Mazzuca freeze 3694.70s.png", grabbed
// from m6 before its clean, leaked the creator's logo and mark into the review). One grabbed before this has no
// `from`: the clean lists it as maybe stale.

import * as fs from "node:fs";

import type { App } from "./app.ts";
import { ioMessage } from "./files.ts";
import { importPaths } from "./import.ts";
import type { Media } from "./model.ts";
import { native } from "./native/index.ts";
import { join } from "./paths.ts";
import { fixed, isAlphanumeric, takeChars, trim } from "./rust.ts";
import * as tools from "./tools.ts";

/** A region of the frame, in the media's own pixels. */
export interface Crop {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** Where a still is from, as its name says. `from` is null for one grabbed before its name said. */
export interface StillSource {
  label: string;
  time: number;
  crop: Crop | null;
  from: string | null;
}

const NAMED = /^(.*) (\d+(?:\.\d+)?)s(?: (\d+)-(\d+)-(\d+)x(\d+))?(?: from ([A-Za-z0-9_-]+))?\.png$/u;

/** Where the still named `name` is from; null when it isn't named as a grabbed still. */
export function stillSource(name: string): StillSource | null {
  const found = NAMED.exec(name);
  if (found === null) return null;
  const [, label, time, x, y, width, height, from] = found;
  return {
    label: label!,
    time: Number(time),
    crop: x === undefined ? null : { x: Number(x), y: Number(y), width: Number(width), height: Number(height) },
    from: from ?? null,
  };
}

/** A label as a file name takes it: letters, digits, spaces and hyphens, at most 60. */
export function stillLabel(name: string): string {
  return trim(takeChars([...name].map((char) => (isAlphanumeric(char) || char === " " || char === "-" ? char : "_")).join(""), 60));
}

/** Grabs `media`'s frame at `time` (s), or `crop` of it, into the project as image media (named as the top says); its id. */
export async function grabStill(app: App, projectId: string, media: Media, time: number, label: string, crop: Crop | null, origin: string): Promise<string> {
  const dir = app.store.uploadsDir(projectId);
  try {
    await fs.promises.mkdir(dir, { recursive: true });
  } catch (error) {
    throw new Error(ioMessage(error));
  }
  const at = `${label} ${fixed(time, 2)}s`;
  const out = join(dir, `${at} from ${media.id}.png`);
  await native().saveStill(structuredClone(media), time, out);
  let saved = out;
  if (crop !== null) {
    saved = join(dir, `${at} ${crop.x}-${crop.y}-${crop.width}x${crop.height} from ${media.id}.png`);
    await tools.run([tools.ffmpeg(), "-hide_banner", "-loglevel", "error", "-y", "-i", out, "-vf", `crop=${crop.width}:${crop.height}:${crop.x}:${crop.y}`, saved]);
    await fs.promises.rm(out, { force: true });
  }
  const [, added, errors] = await importPaths(app, projectId, [saved], false, origin);
  const still = added[0];
  if (still === undefined) throw new Error(`couldn't import the frame: ${errors.join("; ")}`);
  return still;
}
