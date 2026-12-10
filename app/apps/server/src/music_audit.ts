// Music beds as a viewer hears them. A bed that ends under the narration
// leaves dead air; a bed reset to source_in 0 every few seconds restarts the
// same opening phrase; the same piece brought back as separate passages wears
// thin. These checks read only the timeline (no media files): music clips are
// long audio/library music, narration is voiceover, and continuous pieces of
// one bed count as one passage rather than as repetitions.

import type { AudioClip, Media, Project } from "./model.ts";
import { clipEnd, fps as fpsOf, mediaOf } from "./project.ts";

type Issue = Record<string, unknown>;

/** Audio long enough to be a bed, or one the library already classifies as music. */
export function isMusic(media: Media | undefined): boolean {
  return media !== undefined && media.kind === "audio" && (media.library === "music" || media.duration >= 45);
}

function musicClips(project: Project): { clip: AudioClip; media: Media }[] {
  const out: { clip: AudioClip; media: Media }[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "audio") continue;
    const media = mediaOf(project, clip.media);
    if (media !== undefined && isMusic(media)) out.push({ clip, media });
  }
  return out.sort((a, b) => a.clip.start - b.clip.start);
}

interface Span {
  from: number;
  to: number;
}

function merged(spans: Span[]): Span[] {
  const out: Span[] = [];
  for (const span of spans.sort((a, b) => a.from - b.from)) {
    const last = out.at(-1);
    if (last !== undefined && span.from <= last.to + 1) last.to = Math.max(last.to, span.to);
    else out.push({ ...span });
  }
  return out;
}

/** Seconds under narration with no music bed at all, once some music exists elsewhere in the edit. */
export function musicMissingIssues(project: Project): Issue[] {
  const fps = fpsOf(project);
  const music = musicClips(project);
  if (music.length === 0) return [];
  const beds = merged(music.map(({ clip }) => ({ from: clip.start, to: clipEnd(clip) })));
  const narration = merged(project.clips.flatMap((clip) => (clip.type === "audio" && clip.name === "Voice-over" ? [{ from: clip.start, to: clipEnd(clip) }] : [])));
  const issues: Issue[] = [];
  /** A gap counts once it is this long; shorter ones are transitions or breaths. */
  const missingMost = 4 * fps;
  for (const spoken of narration) {
    let at = spoken.from;
    for (const bed of beds) {
      if (bed.to <= at) continue;
      if (bed.from >= spoken.to) break;
      if (bed.from > at && Math.min(bed.from, spoken.to) - at >= missingMost) {
        issues.push(issue(project, at, Math.min(bed.from, spoken.to)));
      }
      at = Math.max(at, bed.to);
      if (at >= spoken.to) break;
    }
    if (spoken.to - at >= missingMost) issues.push(issue(project, at, spoken.to));
  }
  return issues;

  function issue(_project: Project, from: number, to: number): Issue {
    return {
      kind: "music_missing_under_narration",
      start: from,
      end: to,
      seconds: round1((to - from) / fps),
      fix: "cover the narration with a continuous music bed: place one for the whole stretch (seconds long enough), continuing its source rather than restarting it, and fade it only where the bed should end",
    };
  }
}

function round1(value: number): number {
  return Math.round(value * 10) / 10;
}

/** Whether `next` is the natural continuation of `before` in the source (a deliberately looped or split bed). */
export function continues(before: AudioClip, next: AudioClip, media: Media, fps: number): boolean {
  if (before.media !== next.media) return false;
  const gap = Math.abs(next.start - clipEnd(before));
  if (gap > Math.max(2, Math.round(fps / 2))) return false;
  const played = before.duration / fps * before.speed;
  const expected = (before.source_in + played) % media.duration;
  return Math.abs(expected - next.source_in) <= 0.75 || Math.abs(expected + media.duration - next.source_in) <= 0.75;
}

/** Consecutive clips of one bed where the next starts the source over before the first has reached its end. */
export function musicRestartIssues(project: Project): Issue[] {
  const fps = fpsOf(project);
  const byMedia = new Map<string, { clip: AudioClip; media: Media }[]>();
  for (const use of musicClips(project)) byMedia.set(use.clip.media, [...(byMedia.get(use.clip.media) ?? []), use]);
  const issues: Issue[] = [];
  for (const uses of byMedia.values()) {
    for (let at = 1; at < uses.length; at++) {
      const before = uses[at - 1]!;
      const next = uses[at]!;
      if (next.clip.media !== before.clip.media || next.clip.source_in > 0.5) continue;
      const startsApart = (next.clip.start - before.clip.start) / fps;
      const gap = (next.clip.start - clipEnd(before.clip)) / fps;
      if (startsApart > 15 || gap > 1.5) continue;
      const played = before.clip.duration / fps * before.clip.speed;
      if (before.clip.source_in + played >= before.media.duration - 0.75) continue;
      if (continues(before.clip, next.clip, before.media, fps)) continue;
      issues.push({
        kind: "music_restarts_from_zero",
        clip: next.clip.id,
        start: next.clip.start,
        media: next.clip.media,
        name: next.media.name,
        apart_seconds: round1(startsApart),
        fix: `continue ${next.media.name} from where the previous piece reaches instead of starting it at 0 again; when the source itself ends, one loop back to 0 is right, but not every few seconds`,
      });
    }
  }
  return issues;
}

/** One continuous bed passage, with adjacent continuation pieces collapsed into one. */
export interface Passage {
  media: string;
  from: number;
  to: number;
  clips: AudioClip[];
}

export function musicPassages(project: Project): Passage[] {
  const fps = fpsOf(project);
  const passages: Passage[] = [];
  for (const use of musicClips(project)) {
    const last = passages.at(-1);
    if (last !== undefined && last.media === use.clip.media && continues(last.clips.at(-1)!, use.clip, use.media, fps)) {
      last.to = Math.max(last.to, clipEnd(use.clip));
      last.clips.push(use.clip);
    } else {
      passages.push({ media: use.clip.media, from: use.clip.start, to: clipEnd(use.clip), clips: [use.clip] });
    }
  }
  return passages;
}

/** Both music-bed checks. */
export function musicBedIssues(project: Project): Issue[] {
  return [...musicMissingIssues(project), ...musicRestartIssues(project)];
}
