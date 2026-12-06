// A sound placed on a silent stretch of its file (#108, nightly-118: a riser's source_in sat in the quiet part of its
// file, so it played nothing, and only the reviewer's ear caught it: "sfx wrong placed here..."). The audit lists each
// such clip (`sound_silent`), and add_clip and update_clip(s) say it as they place or move one, naming where its file
// is heard so the fix is one source_in.
//
// What's read is the waveform Edit makes of every file with sound as it's imported (media.ts `peaks.bin`: one byte per
// 1/PEAKS_PER_SECOND s, the peak as round(sqrt(peak) * 255)), so nothing is measured here. Each file's is read once off
// the server's thread and kept while it doesn't change. A file whose waveform isn't made yet is passed over.
// Footage's own sound is left alone: a quiet stretch of a recording is ordinary.

import * as fs from "node:fs";

import type { App } from "./app.ts";
import type { AudioClip, Project } from "./model.ts";
import { PEAKS_PER_SECOND } from "./media.ts";
import { footageMedia, fps as fpsOf, mediaOf, trackOf } from "./project.ts";
import { fixed } from "./rust.ts";

/** A peak below this (dBFS) is silence: a sound played over nothing louder plays nothing anyone hears. */
export const SILENT_DB = -50;

/** The waveform byte at `SILENT_DB`: bytes at or below it are silent. */
const SILENT_BYTE = Math.floor(Math.sqrt(10 ** (SILENT_DB / 20)) * 255);

/** A waveform byte as dBFS. */
const dbOf = (byte: number): number => (byte <= 0 ? -Infinity : 40 * Math.log10(byte / 255));

/** Each file's waveform as read, while its file is the same (size and time). */
const kept = new Map<string, { size: number; mtimeMs: number; peaks: Uint8Array }>();
const KEPT_MOST = 500;

/** A file's waveform (`peaksPath`), read off the thread and kept; null when it isn't made yet. */
async function peaksOf(peaksPath: string): Promise<Uint8Array | null> {
  let stat: fs.Stats;
  try {
    stat = await fs.promises.stat(peaksPath);
  } catch {
    return null;
  }
  const known = kept.get(peaksPath);
  if (known !== undefined && known.size === stat.size && known.mtimeMs === stat.mtimeMs) return known.peaks;
  let peaks: Uint8Array;
  try {
    peaks = new Uint8Array(await fs.promises.readFile(peaksPath));
  } catch {
    return null;
  }
  kept.delete(peaksPath);
  kept.set(peaksPath, { size: stat.size, mtimeMs: stat.mtimeMs, peaks });
  while (kept.size > KEPT_MOST) kept.delete(kept.keys().next().value!);
  return peaks;
}

export interface SilentSound {
  kind: "sound_silent";
  clip: string;
  start: number;
  /** Source seconds it plays. */
  from: number;
  to: number;
  /** Its loudest peak there (dBFS), rounded; null: nothing at all. */
  peak_db: number | null;
  /** Where its file is heard (source seconds), or null: nowhere. */
  heard: [number, number] | null;
  fix: string;
}

/**
 * Sounds of `project` that play only silence of their file (`ids`: these clips only). Muted ones, those turned down
 * to nothing, and footage's own sound are passed over.
 */
export async function silentSounds(app: App, project: Project, ids?: ReadonlySet<string>): Promise<SilentSound[]> {
  const fps = fpsOf(project);
  const out: SilentSound[] = [];
  // Each file's waveform asked once however many clips play it.
  const read = new Map<string, Promise<Uint8Array | null>>();
  for (const clip of project.clips) {
    if (clip.type !== "audio" || (ids !== undefined && !ids.has(clip.id))) continue;
    const audio = clip as AudioClip;
    if (audio.volume_db <= -40 || trackOf(project, clip.track)?.muted === true) continue;
    const media = mediaOf(project, audio.media);
    if (media === undefined || media.kind !== "audio" || footageMedia(project, clip)?.kind === "video") continue;
    const path = app.media.paths(media.path).peaks;
    if (!read.has(path)) read.set(path, peaksOf(path));
    const peaks = await read.get(path)!;
    if (peaks === null || peaks.length === 0) continue;
    const from = audio.source_in;
    const to = from + (clip.duration / fps) * (audio.speed ?? 1);
    const first = Math.max(0, Math.floor(from * PEAKS_PER_SECOND));
    const last = Math.min(peaks.length, Math.ceil(to * PEAKS_PER_SECOND));
    if (last <= first) continue;
    let loudest = 0;
    for (let at = first; at < last; at++) loudest = Math.max(loudest, peaks[at]!);
    if (loudest > SILENT_BYTE) continue;
    const start = peaks.findIndex((byte) => byte > SILENT_BYTE);
    let end = peaks.length - 1;
    while (end >= 0 && peaks[end]! <= SILENT_BYTE) end -= 1;
    const heard: [number, number] | null = start < 0 ? null : [start / PEAKS_PER_SECOND, (end + 1) / PEAKS_PER_SECOND];
    const peak = dbOf(loudest);
    out.push({
      kind: "sound_silent",
      clip: clip.id,
      start: clip.start,
      from: Math.round(from * 100) / 100,
      to: Math.round(to * 100) / 100,
      peak_db: Number.isFinite(peak) ? Math.round(peak) : null,
      heard,
      fix:
        heard === null
          ? `${media.name} is silent throughout: use another sound, or delete it`
          : `it plays ${fixed(from, 2)}–${fixed(to, 2)} s of ${media.name}, silent there; the file is heard from ${fixed(heard[0], 2)} s to ${fixed(heard[1], 2)} s: move source_in into that (update_clip)`,
    });
  }
  return out;
}

/** What a tool that placed or moved sounds says of those that play only silence: "" when none does. */
export async function silentNote(app: App, project: Project | null, ids: readonly string[]): Promise<string> {
  if (project === null || ids.length === 0) return "";
  const silent = await silentSounds(app, project, new Set(ids));
  return silent.map((one) => `\nwarning: ${one.clip} plays nothing (peak ${one.peak_db === null ? "none" : `${one.peak_db} dBFS`}): ${one.fix}`).join("");
}

/** For tests: forget the waveforms read. */
export function forgetForTests(): void {
  kept.clear();
}
