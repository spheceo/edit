// The disk an export or a review link needs, asked before the farm's worker starts one (#40, Dec 1: kenobi at 98%
// disk took a 47-minute export needing ~8 GB, and Edit found out partway through). The worker asks as it takes the
// task (run.ts): the space the export's file, its chunks and a review copy need, counted by the export's own
// `expectedBytes` and `exportNeed` (exports.ts), the cache let go of first as far as it can. Short even then, the
// task goes back to the queue without counting an attempt, so the farm places it on another machine or it waits,
// saying why, instead of starting into a wall. Each task is decided by its own need: one that fits goes, whatever
// another was refused. What's kept is only for the farm's one heavy yes or no (its heartbeat and the next claim,
// farm/index.ts): no while less is free than the smallest need refused here, so a task that can't fit isn't taken
// again and again, and work that would fit isn't held back by a bigger one's.

import type { App } from "../app.ts";
import { readExportFolder } from "../export_folder.ts";
import { nextShareOptions } from "../reviews.ts";
import { expectedBytes, type ExportSizes, lastChunks, reviewBytes, room, roomShort, roomWanted } from "../exports.ts";
import type { ExportOptions, Project } from "../model.ts";
import { isFile } from "../paths.ts";
import { duration, fps } from "../project.ts";
import * as storage from "../storage.ts";

const GB = 1e9;

/** The smallest need refused here for the disk and still not free: where, how much, and why, in words. Null: none. */
let short: { dir: string; need: number; why: string } | null = null;

/** Why new heavy work waits here for the disk, or null; cleared once the smallest refused need is free (`free` stands in, in tests). */
export function diskWhy(free: (path: string) => number = room.free): string | null {
  if (short === null) return null;
  if (free(short.dir) >= short.need) {
    short = null;
    return null;
  }
  return short.why;
}

/**
 * What an export of `project` (a review link's, with its copy) writes here, counted as the export itself counts it as
 * it starts (exports.ts: `expectedBytes` from this project's last export here, else the pixel estimate, and the last
 * file brought back when it's gone): so the farm's yes and the export's agree.
 */
export function exportSizes(app: App, project: Project, options: ExportOptions, review: boolean): ExportSizes {
  const plan = { start: 0, end: duration(project), width: project.settings.width, height: project.settings.height, audio: true };
  const rate = options.fps ?? fps(project);
  const last = lastChunks(app.store.cacheDir(), project.id);
  return {
    bytes: expectedBytes(options, plan, rate, last),
    review: review ? reviewBytes(duration(project) / fps(project)) : 0,
    restore: last !== null && !isFile(last.output) ? last.size : 0,
  };
}

/**
 * Whether `project`'s export (a review link's too, with its copy) has room here: null, or why not, the cache cleaned
 * first as far as it goes. `given`: an export task's options; a review link's are its share's own (the last Share's,
 * for YouTube, as reviews.ts exports it). Short, new heavy work waits here until the smallest need refused is free (`diskWhy`).
 */
export async function roomForTask(app: App, project: Project, review: boolean, given: Partial<ExportOptions> = {}): Promise<string | null> {
  const asked = review ? { ...nextShareOptions(app.store.home, project.id), preset: "youtube" as const } : given;
  const options = { ...app.native.exportDefaults(), ...asked } as ExportOptions;
  const sizes = exportSizes(app, project, options, review);
  const cache = app.store.cacheDir();
  const output = readExportFolder(app.store.home).path;
  let missing = roomShort(sizes, 0, cache, output);
  if (missing > 0 && room.make !== null) {
    try {
      await room.make(roomWanted(sizes, cache, output) + storage.keepFreeBytes(cache));
    } catch {
      // What the cache couldn't give is counted below.
    }
    missing = roomShort(sizes, 0, cache, output);
  }
  if (missing <= 0) return null;
  const has = room.free(cache);
  const need = has + missing;
  const why = `the disk: ${review ? "this review link" : "this export"} needs about ${Math.ceil(need / GB)} GB free, ${Math.max(0, Math.floor(has / GB))} GB is`;
  // Kept only while it's the smallest refused (and still short): work smaller than it may fit and is still taken.
  diskWhy();
  if (short === null || need < short.need) short = { dir: cache, need, why };
  return why;
}

/** Tests start clean. */
export function resetDisk(): void {
  short = null;
}
