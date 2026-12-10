// A smoothed slow-motion render is footage with its speed baked into new
// frames. The media carries this marker so the slowdown stays visible after
// the clip goes back to 1×, and tools never slow the baked copy a second time.

import type { Clip, Marker, Media, Project } from "./model.ts";
import { mediaOf } from "./project.ts";
import { display } from "./rust.ts";

export const SMOOTHED = "smoothed slow motion";

export interface Smoothed {
  /** The media the render was made from (null only for a render from before this was marked, known by its name). */
  of: string | null;
  /** Where in that media it started. */
  source_in: number;
  /** The speed baked into the render (0.85 means it plays at 85% speed). */
  speed: number;
}

/** What a media's smoothed-slow-motion marker says, or null for any other file. */
export function smoothedInfo(media: Pick<Media, "markers" | "name">): Smoothed | null {
  const note = media.markers?.find((marker) => marker.name === SMOOTHED)?.note;
  if (note !== undefined) {
    try {
      const parsed = JSON.parse(note) as { of?: unknown; source_in?: unknown; speed?: unknown };
      if (typeof parsed.of === "string" && typeof parsed.source_in === "number" && typeof parsed.speed === "number") {
        if (Number.isFinite(parsed.source_in) && parsed.speed > 0 && parsed.speed < 1) return { of: parsed.of, source_in: parsed.source_in, speed: parsed.speed };
      }
    } catch {
      // Read as a render from before the marker below.
    }
  }
  // Before the marker, the only record was the render's name (`clip-0.50x-<hash>.mp4`).
  const legacy = /-(\d+(?:\.\d+)?)x-[0-9a-f]{12}\.mp4$/iu.exec(media.name);
  if (legacy === null) return null;
  const speed = Number(legacy[1]);
  return speed > 0 && speed < 1 ? { of: null, source_in: 0, speed } : null;
}

export function smoothedMarker(info: Smoothed): Marker {
  return { time: 0, name: SMOOTHED, note: JSON.stringify(info) };
}

/** `media` with its smoothed-slow-motion marker replaced (its other points kept). */
export function markSmoothed(media: Media, info: Smoothed): void {
  media.markers = [...(media.markers ?? []).filter((marker) => marker.name !== SMOOTHED), smoothedMarker(info)];
}

/**
 * Why `clip` may not be slowed as it is, or null when it may. Only a new or
 * deeper slowdown is refused: an old clip already on such a render can still
 * be trimmed or moved.
 */
export function compoundedSlowdown(project: Project, clip: Clip, before?: Clip): string | null {
  if (clip.type !== "video" || clip.speed >= 0.999) return null;
  if (before !== undefined && (before.type === "video" || before.type === "audio") && before.media === clip.media && clip.speed >= before.speed - 1e-9) return null;
  const media = mediaOf(project, clip.media);
  if (media === undefined) return null;
  const smoothed = smoothedInfo(media);
  if (smoothed === null) return null;
  const original = smoothed.of === null ? "its original media" : `${smoothed.of}, the original it was rendered from`;
  return `${media.name} already has ${display(smoothed.speed)}× slow motion baked into it; slowing it again compounds it. Use ${original} instead`;
}
