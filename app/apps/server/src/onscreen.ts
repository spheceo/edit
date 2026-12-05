// What the audit reads off the footage's picture, from caches filled in the
// background: another channel's calls to action burned into a re-upload
// (`source_cta`: the engine's screen_text.rs, Vision's text recognition),
// another channel's subtitles burned into it (`burned_subtitles`: the 18-Year-
// Old comp's Ava and Lola tapes showed theirs under ours, two subtitles at
// once) and
// B-roll shots that run across a cut in their footage (`broll_crosses_cut`:
// seats.ts's cuts) and, in a courtroom video, one camera picture cut up into
// short shots (`broll_recut`). Files not read yet start reading and are listed as
// pending, as the censor check's are.

import * as addons from "./addons.ts";
import * as diag from "./diag.ts";
import { Semaphore } from "./semaphore.ts";
import type { Clip, Media, Project } from "./model.ts";
import { native, isReal, type ScreenText } from "./native/index.ts";
import { clipEnd, fps as fpsOf, mediaOf, reusedMedia, trackOf } from "./project.ts";
import { compareStrings, round } from "./rust.ts";
import * as seats from "./seats.ts";

/** A channel's call to action: "SUBSCRIBE", "SUBSCRIBED", the bell, "like and subscribe". */
export const CTA = /subscrib|notification|hit the bell|turn on the bell|like (and|&) share/iu;

/** A burned-in subtitle line: low in the picture (its top below this share of the height)… */
const SUBTITLE_TOP = 0.72;
/** …centred (its middle within this share of the centre)… */
const SUBTITLE_CENTRE = 0.2;
/** …and words, not a camera's timestamp: mostly letters, two words or more. */
function subtitleLike(text: string): boolean {
  const letters = (text.match(/\p{L}/gu) ?? []).length;
  return letters >= 6 && letters >= text.replace(/\s/gu, "").length * 0.6 && text.trim().split(/\s+/u).length >= 2;
}
/** Seconds with a subtitle line before a clip counts as subtitled, and the share of them whose words differ (a credit doesn't change). */
const SUBTITLE_SECONDS = 3;
const SUBTITLE_CHANGING = 0.3;

/** Seconds of a shot at either end where a cut doesn't count (a frame or two of the next picture is the cut itself). */
const EDGE = 0.3;

/**
 * Seconds a courtroom B-roll shot runs before a cut to the same camera
 * picture stops reading as re-cutting it (`broll_recut`). A hearing's cameras
 * are fixed, so a bridge cut every second or two between punch-ins of one
 * picture is the same footage zoomed in and out (JJ, Nov 7: "it all feel
 * cheap… it's significantly better to just stay on the same piece of B-roll
 * footage and then zoom in on it").
 */
const RECUT = 5;

type VideoClip = Extract<Clip, { type: "video" }>;

/** The source seconds a video clip plays, [from, to). */
function played(project: Project, clip: VideoClip): [number, number] {
  const fps = fpsOf(project);
  return [clip.source_in, clip.source_in + (clip.duration / fps) * clip.speed];
}

/** The video clips seen (visible tracks) of footage files (not pictures, not Edit's own graphics). */
function footageClips(project: Project): [VideoClip, Media][] {
  const out: [VideoClip, Media][] = [];
  for (const clip of project.clips) {
    if (clip.type !== "video" || trackOf(project, clip.track)?.hidden === true) continue;
    const media = mediaOf(project, clip.media);
    if (media === undefined || media.kind !== "video" || (media.duration ?? 0) < 2) continue;
    out.push([clip, media]);
  }
  return out;
}

/** Files being read now, so each is read once at a time. */
const reading = new Set<string>();
/**
 * Files read at once: each is an FFmpeg over the whole file. Unbounded, two
 * edits' audits (a hundred excerpts each) ran 139 at once, the load passed
 * 300 and the server stopped answering (the run-through, Oct 28).
 */
const READS_AT_ONCE = new Semaphore(2);

/**
 * Files whose read failed, and when: not read again (nor waited on as being
 * read) for a while, as watermarks.ts's. Until Nov 22 one that could never be
 * read was "still being read" for good, and the end-of-turn check
 * (end_check.ts) waited its whole minute on it.
 */
const failed = new Map<string, number>();
const RETRY_MS = 10 * 60_000;

/** Whether reading a file's picture failed in the last ten minutes. */
export function couldNotRead(media: Media): boolean {
  const at = failed.get(media.path);
  return at !== undefined && Date.now() - at < RETRY_MS;
}

/** Reads in the background what isn't cached yet: the seconds of each file the timeline plays, then its cuts. */
function warm(media: Media, seconds: number[], cuts: boolean): void {
  if (!isReal() || reading.has(media.path) || couldNotRead(media)) return;
  reading.add(media.path);
  void (async () => {
    const release = await READS_AT_ONCE.acquire();
    try {
      if (seconds.length > 0) await native().screenTextDetect(media.path, [media.width ?? 1920, media.height ?? 1080], seconds);
      if (cuts) await seats.cutsOf(media.path);
    } catch (error) {
      failed.set(media.path, Date.now());
      diag.warn("audit", `reading ${media.name}'s picture: ${diag.messageOf(error)}`);
    } finally {
      release();
      reading.delete(media.path);
    }
  })();
}

/** A call to action's box (shares of the media's picture) in project pixels from the frame centre: x, y, width, height. */
function onFrame(project: Project, clip: VideoClip, media: Media, [x0, y0, x1, y1]: [number, number, number, number]): [number, number, number, number] {
  const { width, height } = project.settings;
  const mw = media.width ?? width;
  const mh = media.height ?? height;
  const fit = Math.min(width / mw, height / mh) * (clip.transform.scale ?? 1);
  const cx = ((x0 + x1) / 2 - 0.5) * mw * fit + clip.transform.x;
  const cy = ((y0 + y1) / 2 - 0.5) * mh * fit + clip.transform.y;
  return [round(cx), round(cy), round((x1 - x0) * mw * fit), round((y1 - y0) * mh * fit)];
}

/** The rect blurs over the frame (adjustments of radius 15 or more on tracks shown), found once an audit. */
function blursOf(project: Project): VideoBlur[] {
  const out: VideoBlur[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "adjustment" || trackOf(project, clip.track)?.hidden === true) continue;
    const blur = clip.blur;
    if (blur === undefined || blur === null || (blur.radius ?? 0) < 15) continue;
    out.push({ start: clip.start, end: clipEnd(clip), blur });
  }
  return out;
}
type VideoBlur = { start: number; end: number; blur: NonNullable<Extract<Clip, { type: "adjustment" }>["blur"]> };

/** Whether a rect blur over the frame covers `box` (centre x, y, size) at `frame`. */
function blurred(blurs: readonly VideoBlur[], box: [number, number, number, number], frame: number): boolean {
  const [x, y, w, h] = box;
  return blurs.some(({ start, end, blur }) => {
    if (start > frame || end <= frame) return false;
    // A blur with no box blurs the whole frame.
    if (blur.width === undefined || blur.width === null || blur.width <= 0) return true;
    return Math.abs(x - (blur.x ?? 0)) + w / 2 <= blur.width / 2 + 8 && Math.abs(y - (blur.y ?? 0)) + h / 2 <= (blur.height ?? 0) / 2 + 8;
  });
}

/** The clip's scale and position at its first frame (a push starts there). */
function placed(clip: VideoClip): { scale: number; y: number } {
  return {
    scale: clip.keyframes?.scale?.[0]?.value ?? clip.transform.scale ?? 1,
    y: clip.keyframes?.y?.[0]?.value ?? clip.transform.y ?? 0,
  };
}

/**
 * Another channel's subtitles burned into the footage the clip plays, still
 * on the frame: lines low and centred whose words change. The fix cleans
 * them off the ranges the edit plays (clean_footage), never a scale-up or crop
 * past them, which costs the picture its resolution (#67: a re-upload's
 * footage sat at 1.4× to crop out its overlays). A clip already placed or
 * cropped past them is left alone.
 */
function burnedSubtitles(
  project: Project,
  blurs: readonly VideoBlur[],
  clip: VideoClip,
  media: Media,
  text: Record<number, { t: string; b: [number, number, number, number] }[]>,
  from: number,
  to: number,
): { start: number; end: number; seconds: number; band_top: number; fix: string } | null {
  let seconds = 0;
  let top = 1;
  const words = new Set<string>();
  for (let second = Math.floor(from); second < to; second++) {
    const lines = (text[second] ?? []).filter(
      ({ t, b }) => b[1] >= SUBTITLE_TOP && Math.abs((b[0] + b[2]) / 2 - 0.5) <= SUBTITLE_CENTRE && subtitleLike(t),
    );
    if (lines.length === 0) continue;
    seconds += 1;
    for (const line of lines) {
      top = Math.min(top, line.b[1]);
      words.add(line.t.toLowerCase().replace(/[^\p{L}]/gu, ""));
    }
  }
  if (seconds < SUBTITLE_SECONDS || words.size < Math.max(2, seconds * SUBTITLE_CHANGING)) return null;
  const { width, height } = project.settings;
  const mw = media.width ?? width;
  const mh = media.height ?? height;
  const fit = Math.min(width / mw, height / mh);
  const { scale, y } = placed(clip);
  // Cropped off, or below the frame where the clip sits, or blurred over (add_subtitles burned_in "cover").
  if ((clip.crop?.bottom ?? 0) >= 1 - top) return null;
  const band = onFrame(project, clip, media, [0.2, top, 0.8, Math.min(1, top + 0.08)]);
  if (blurred(blurs, band, clip.start + Math.floor(clip.duration / 2))) return null;
  if (y + (top - 0.5) * mh * fit * scale >= height / 2 - 2) return null;
  return {
    start: clip.start,
    end: clipEnd(clip),
    seconds,
    band_top: round(top * 1000) / 1000,
    fix: `the footage has burned-in subtitles: call clean_footage (method "auto" adapts by scene exposure and detail; override any spot with ranges like "0:48-0:55=smooth" or "=keep") on the ranges this edit plays; never scale up or crop past them, which costs the picture its resolution`,
  };
}

/**
 * Calls to action on screen and B-roll across a cut: the issues, and the
 * files still being read (`pending`). Reads what isn't cached in the background.
 */
export function issues(project: Project): { issues: unknown[]; pending: string[] } {
  const fps = fpsOf(project);
  // Each file's caches read once (Dec 5, #78): they were read again for every clip playing it, a file read and its
  // JSON parsed on the server's thread each time ("screenTextCached ← issues ← auditedGently": 85 to 94% of holds of
  // 7 to 8 s on edits of thousands of clips), and every blur on the timeline walked for each second checked.
  const texts = new Map<string, Record<number, ScreenText[]>>();
  const textOf = (media: Media) => {
    let text = texts.get(media.path);
    if (text === undefined) texts.set(media.path, (text = native().screenTextCached(media.path) ?? {}));
    return text;
  };
  const cutsKnown = new Map<string, number[] | null>();
  const cutsOf = (media: Media) => {
    if (!cutsKnown.has(media.path)) cutsKnown.set(media.path, seats.cachedCuts(media.path));
    return cutsKnown.get(media.path)!;
  };
  const blurs = blursOf(project);
  const out: unknown[] = [];
  const pending = new Set<string>();
  const clips = footageClips(project);
  // Per file: the seconds the timeline plays, and whether any B-roll uses it.
  const wanted = new Map<string, { media: Media; seconds: Set<number>; broll: boolean }>();
  for (const [clip, media] of clips) {
    const entry = wanted.get(media.id) ?? { media, seconds: new Set<number>(), broll: false };
    const [from, to] = played(project, clip);
    for (let second = Math.floor(from); second < to; second++) entry.seconds.add(second);
    if (/B-roll/u.test(clip.name ?? "")) entry.broll = true;
    wanted.set(media.id, entry);
  }
  for (const { media, seconds, broll } of wanted.values()) {
    const text = textOf(media);
    const missing = [...seconds].filter((second) => !Object.hasOwn(text, second)).sort((a, b) => a - b);
    const cuts = broll ? cutsOf(media) : [];
    if ((missing.length > 0 || cuts === null) && !couldNotRead(media)) {
      pending.add(media.name);
      warm(media, missing, cuts === null);
    }
  }
  // Burned-in subtitles: one issue per file (a tape plays in many clips), its clips listed.
  const subtitled = new Map<string, Record<string, unknown> & { clips: string[]; seconds: number; end: number }>();
  // A finished video of ours plays with our own subtitles burned in (Helpful Wife's husband's interview).
  const ours = reusedMedia(project);
  // Our subtitles on the timeline.
  const subtitles = project.clips.filter((one) => one.type === "text" && (trackOf(project, one.track)?.subtitles === true || (one.name ?? "").startsWith("Subtitle")));
  for (const [clip, media] of clips) {
    const [from, to] = played(project, clip);
    // Calls to action, as stretches of timeline frames with the box to blur.
    const text = textOf(media);
    type Run = { start: number; end: number; box: [number, number, number, number]; text: string };
    let open: Run | null = null as Run | null;
    const close = () => {
      if (open !== null) out.push({ kind: "source_cta", clip: clip.id, start: open.start, end: open.end, text: open.text, blur_box: open.box });
      open = null;
    };
    for (let second = Math.floor(from); second < to; second++) {
      const seen = (text[second] ?? []).find((one) => CTA.test(one.t));
      const frame = clip.start + Math.max(0, Math.round(((second - from) / clip.speed) * fps));
      if (seen === undefined || frame >= clipEnd(clip)) {
        close();
        continue;
      }
      const box = onFrame(project, clip, media, seen.b);
      if (blurred(blurs, box, frame)) {
        close();
        continue;
      }
      const end = Math.min(clipEnd(clip), frame + Math.round(fps / clip.speed));
      if (open === null) open = { start: frame, end, box, text: seen.t };
      else {
        const was: Run = open;
        const [ox, oy, ow, oh] = was.box;
        const [nx, ny, nw, nh] = box;
        const left = Math.min(ox - ow / 2, nx - nw / 2);
        const right = Math.max(ox + ow / 2, nx + nw / 2);
        const top = Math.min(oy - oh / 2, ny - nh / 2);
        const bottom = Math.max(oy + oh / 2, ny + nh / 2);
        open = { ...was, end, box: [round((left + right) / 2), round((top + bottom) / 2), round(right - left), round(bottom - top)] };
      }
    }
    close();
    // A page scrolling in a horror browser window (horror_look.scrollingPages) is a web page's own words, never
    // subtitles (Nov 9: three flagged).
    const page = media.name.startsWith("Scroll · ");
    // Two sets at once only while ours are up over it (left off there, theirs are the subtitles), and not where
    // theirs are blurred (burned_subtitles.ts `cover`).
    const oursUp = subtitles.some((one) => one.start < clipEnd(clip) && clip.start < clipEnd(one));
    const burned = ours.has(media.id) || page || !oursUp ? null : burnedSubtitles(project, blurs, clip, media, text, from, to);
    if (burned !== null) {
      const seen = subtitled.get(media.id);
      if (seen === undefined) subtitled.set(media.id, { kind: "burned_subtitles", media: media.name, ...burned, clips: [clip.id] });
      else {
        seen.clips.push(clip.id);
        seen.seconds += burned.seconds;
        seen.end = Math.max(seen.end, burned.end);
      }
    }
    // A B-roll shot is one picture: none of its footage's cuts inside it.
    if (!/B-roll/u.test(clip.name ?? "")) continue;
    for (const cut of seats.lone(cutsOf(media) ?? [])) {
      if (cut <= from + EDGE || cut >= to - EDGE) continue;
      out.push({ kind: "broll_crosses_cut", clip: clip.id, at: clip.start + Math.round(((cut - from) / clip.speed) * fps), cut_seconds: cut });
      break;
    }
  }
  out.push(...subtitled.values());
  // A fixed camera held, not cut up: a courtroom's hearing, an interrogation's room (Nov 8).
  if (addons.has(project, "held-broll")) out.push(...recuts(project, clips, cutsOf));
  return { issues: out, pending: [...pending].sort() };
}

/**
 * A courtroom's B-roll shots back to back in one camera picture of the same
 * file (none of its cuts between them), one of them under RECUT seconds: the
 * cut only changes the framing. A file whose cuts aren't read yet is pending
 * (issues lists it) and skipped here.
 */
function recuts(project: Project, clips: [VideoClip, Media][], cutsOf: (media: Media) => number[] | null): unknown[] {
  const fps = fpsOf(project);
  const shots = clips.filter(([clip]) => /B-roll/u.test(clip.name ?? "")).sort(([a], [b]) => a.start - b.start || compareStrings(a.id, b.id));
  const out: unknown[] = [];
  for (let index = 1; index < shots.length; index++) {
    const [before, media] = shots[index - 1]!;
    const [after] = shots[index]!;
    // Back to back: the next starts where this one ends (or inside its dissolve).
    if (after.media !== before.media || after.start <= before.start || after.start > clipEnd(before) + 1) continue;
    const shortest = Math.min(after.start - before.start, after.duration) / fps;
    if (shortest >= RECUT) continue;
    const cuts = cutsOf(media);
    if (cuts === null) continue;
    const [a0, a1] = played(project, before);
    const [b0, b1] = played(project, after);
    const [from, to] = [Math.min(a0, b0), Math.max(a1, b1)];
    if (seats.lone(cuts).some((cut) => cut > from + EDGE && cut < to - EDGE)) continue;
    out.push({
      kind: "broll_recut",
      clip: after.id,
      start: after.start,
      after: before.id,
      seconds: round(shortest * 10) / 10,
      fix: "one camera picture cut up: hold one shot across both (cover_cut_in with one shot there, its push doing the zoom), cutting only to a picture that's new (another camera, a tease, the Windows screen)",
    });
  }
  return out;
}

/** For tests: every file readable again. */
export function resetFailures(): void {
  failed.clear();
}
