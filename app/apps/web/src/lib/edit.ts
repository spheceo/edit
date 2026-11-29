import { peopleProblem } from "./people";
import type { Clip, Handle, Keyframe, Media, Project, Track } from "./types";

export const clipEnd = (clip: Clip) => clip.start + clip.duration;
export const projectDuration = (project: Project) => project.clips.reduce((end, clip) => Math.max(end, clipEnd(clip)), 0);

function mediaOf(project: Project, id: string): Media | undefined {
  return project.media.find((media) => media.id === id);
}

function trackLabel(project: Project, track: Track): string {
  if (track.subtitles) return "Subs";
  const index = project.tracks.filter((other) => other.kind === track.kind && !other.subtitles).findIndex((other) => other.id === track.id);
  return `${track.kind === "video" ? "V" : "A"}${index + 1}`;
}

/** Mirrors edit-core::animatable_params for validation. */
function animatableParams(clip: Clip): string[] {
  switch (clip.type) {
    case "video": return ["x", "y", "scale", "rotation", "shake", "opacity", "crop.left", "crop.right", "crop.top", "crop.bottom"];
    case "text": return ["x", "y", "scale", "rotation", "shake", "opacity", "size", "tracking", "glow.radius", "glow.strength", "leader.x", "leader.y"];
    case "adjustment": return ["shake", "glitch", "exposure", "contrast", "saturation", "temperature", "vignette", "vignette_x", "vignette_y", "vignette_size", "leak", "leak_x", "lens", "blur", "blur.x", "blur.y", "blur.width", "blur.height", "opacity"];
    case "solid": return ["opacity"];
    case "waveform": return ["x", "y", "scale", "rotation", "opacity", "gain", "glow.radius", "glow.strength"];
    case "audio": return ["volume_db"];
  }
}

type Ease = Keyframe["ease"];

// Keyframe segments are cubic beziers in (frame, value), as in edit-core eval.rs.

/** cubic-bezier(x1, y1, x2, y2) each preset stands for. */
const PRESET_BEZIER: Record<Ease, [number, number, number, number]> = {
  linear: [1 / 3, 1 / 3, 2 / 3, 2 / 3],
  hold: [1 / 3, 1 / 3, 2 / 3, 2 / 3],
  in: [0.32, 0, 0.67, 0],
  out: [0.33, 1, 0.68, 1],
  in_out: [0.65, 0, 0.35, 1],
};

/** The [out, in] handles a preset implies for a segment with this average slope (value per frame). */
export function presetHandles(ease: Ease, slope: number): [Handle, Handle] {
  const [x1, y1, x2, y2] = PRESET_BEZIER[ease];
  return [
    { speed: (slope * y1) / x1, influence: x1 },
    { speed: (slope * (1 - y2)) / (1 - x2), influence: 1 - x2 },
  ];
}

/** The segment's effective [out of `from`, into `to`] handles: explicit, else from `from.ease`. */
export function effectiveHandles(from: Keyframe, to: Keyframe): [Handle, Handle] {
  const span = Math.max(1e-6, to.frame - from.frame);
  const [out, inn] = presetHandles(from.ease, (to.value - from.value) / span);
  return [from.handle_out ?? out, to.handle_in ?? inn];
}

/** The two inner control points as [frame, value] pairs. */
export function controlPoints(from: Keyframe, to: Keyframe): [[number, number], [number, number]] {
  const span = Math.max(1e-6, to.frame - from.frame);
  const [out, inn] = effectiveHandles(from, to);
  const a = Math.min(1, Math.max(0, out.influence));
  const b = Math.min(1, Math.max(0, inn.influence));
  return [
    [from.frame + a * span, from.value + out.speed * a * span],
    [to.frame - b * span, to.value - inn.speed * b * span],
  ];
}

const cubic = (a: number, b: number, c: number, d: number, u: number) => {
  const v = 1 - u;
  return v * v * v * a + 3 * v * v * u * b + 3 * v * u * u * c + u * u * u * d;
};
const cubicSlope = (a: number, b: number, c: number, d: number, u: number) => {
  const v = 1 - u;
  return 3 * v * v * (b - a) + 6 * v * u * (c - b) + 3 * u * u * (d - c);
};

/** Curve parameter at `frame` (frame is monotonic in it); same bisection as edit-core. */
function solve(from: Keyframe, to: Keyframe, p1: number[], p2: number[], frame: number) {
  let lo = 0;
  let hi = 1;
  let u = Math.min(1, Math.max(0, (frame - from.frame) / Math.max(1e-6, to.frame - from.frame)));
  for (let i = 0; i < 30; i++) {
    const at = cubic(from.frame, p1[0], p2[0], to.frame, u);
    if (Math.abs(at - frame) < 1e-4) break;
    if (at < frame) lo = u;
    else hi = u;
    u = 0.5 * (lo + hi);
  }
  return u;
}

/** Speed (value per frame) inside the segment at `frame`. */
export function segmentSpeed(from: Keyframe, to: Keyframe, frame: number): number {
  if (from.ease === "hold") return 0;
  const [p1, p2] = controlPoints(from, to);
  const u = solve(from, to, p1, p2, frame);
  const dx = cubicSlope(from.frame, p1[0], p2[0], to.frame, u);
  const dv = cubicSlope(from.value, p1[1], p2[1], to.value, u);
  // At a zero-influence end dx vanishes; fall back to that end's handle speed.
  if (Math.abs(dx) < 1e-6) return effectiveHandles(from, to)[u < 0.5 ? 0 : 1].speed;
  return dv / dx;
}

/** Same as edit-core `sample`. */
export function sample(keys: Keyframe[], frame: number): number | undefined {
  if (!keys.length) return undefined;
  if (keys.length === 1 || frame <= keys[0].frame) return keys[0].value;
  for (let i = 0; i < keys.length - 1; i++) {
    const from = keys[i];
    const to = keys[i + 1];
    if (frame < to.frame) {
      if (from.ease === "hold") return from.value;
      const [p1, p2] = controlPoints(from, to);
      return cubic(from.value, p1[1], p2[1], to.value, solve(from, to, p1, p2, frame));
    }
  }
  return keys[keys.length - 1].value;
}

export const isAnimated = (clip: Clip, param: string) => (clip.keyframes?.[param]?.length ?? 0) > 0;

/** Value at absolute `frame`, honouring keyframes. */
/** Audio level at a timeline frame, including animation already saved on the clip. */
export function volumeAt(clip: Clip, frame: number): number {
  if (clip.type !== "audio") return 0;
  return sample(clip.keyframes?.volume_db ?? [], frame - clip.start) ?? clip.volume_db;
}

/** The checks edit-core's `Project::validate` runs, so a change the server would refuse is never shown. */
const finite = (value: unknown): boolean => typeof value === "number" ? Number.isFinite(value) : value !== null && typeof value === "object" ? Object.values(value).every(finite) : true;

export function validateProject(project: Project, options: { people?: boolean } = {}): string | null {
  if (!finite(project)) return `project numbers must be finite`;
  if (!Number.isSafeInteger(project.next_id) || project.next_id < 0) return `next_id must be a nonnegative safe integer`;
  if (![project.settings.width, project.settings.height, project.settings.fps].every((value) => Number.isSafeInteger(value) && value > 0)) return `settings must be positive integers`;
  if (project.settings.width > 8192 || project.settings.height > 8192) return `dimensions must be at most 8192`;
  const marks = [project.mark_in, project.mark_out].filter((mark): mark is number => mark != null);
  if (!marks.every((mark) => Number.isSafeInteger(mark) && mark >= 0)) return `in and out points must be frames from 0`;
  if (project.mark_in != null && project.mark_out != null && project.mark_in > project.mark_out) return `the in point must not come after the out point`;
  if (project.markers?.some((marker) => !Number.isSafeInteger(marker.frame) || marker.frame < 0)) return `timeline markers must be frames from 0`;
  const unique = (items: { id: string }[]) => items.every((item) => item.id.length > 0) && new Set(items.map((item) => item.id)).size === items.length;
  if (!unique(project.tracks) || !unique(project.media) || !unique(project.clips)) return `IDs must be nonempty and unique within each collection`;
  if (project.media.some((media) => media.duration < 0 || media.fps < 0 || media.markers?.some((marker) => marker.time < 0))) return `media timing must be nonnegative`;
  if (project.script?.blocks.some((block) => block.kind === "footage" && (!/^([a-zA-Z0-9_-]{1,200}|youtube:[a-zA-Z0-9_-]{11}|sha256:[a-fA-F0-9]{64}|post:[a-zA-Z0-9_-]{1,800}|feedback:[a-zA-Z0-9_-]{16,64}|review:p[a-zA-Z0-9_-]{0,63}\/\d{1,6})$/.test(block.file) || block.start < 0 || block.end <= block.start))) return `script footage needs a Drive ID, YouTube video, post, finished video or shared master and positive source range`;
  const tracks = new Map(project.tracks.map((track) => [track.id, track]));
  const byTrack = new Map<string, Clip[]>();
  for (const clip of project.clips) {
    const problem = clipProblem(project, tracks, clip);
    if (problem) return problem;
    const clips = byTrack.get(clip.track) ?? [];
    clips.push(clip);
    byTrack.set(clip.track, clips);
  }
  const overlap = overlapProblem(project, tracks, byTrack);
  if (overlap) return overlap;
  return options.people === false ? null : peopleProblem(project);
}

/**
 * The problems `validateProject` would find in `ids`' clips and on their
 * tracks alone, the rest of the project taken as checked: a drag's step is
 * checked by what moved, not by every number of a 2.4 MB edit each move.
 */
export function validateClips(project: Project, ids: string[]): string | null {
  const tracks = new Map(project.tracks.map((track) => [track.id, track]));
  const changed = new Set(ids);
  const affected = new Set<string>();
  const seen = new Set<string>();
  const byTrack = new Map<string, Clip[]>();
  for (const clip of project.clips) {
    if (clip.id.length === 0 || seen.has(clip.id)) return `IDs must be nonempty and unique within each collection`;
    seen.add(clip.id);
    if (!changed.has(clip.id)) continue;
    if (!finite(clip)) return `project numbers must be finite`;
    const problem = clipProblem(project, tracks, clip);
    if (problem) return problem;
    affected.add(clip.track);
  }
  for (const clip of project.clips) {
    if (!affected.has(clip.track)) continue;
    const clips = byTrack.get(clip.track) ?? [];
    clips.push(clip);
    byTrack.set(clip.track, clips);
  }
  return overlapProblem(project, tracks, byTrack);
}

/** What's wrong with one clip on its own (its track, times, media, keyframes). */
function clipProblem(project: Project, tracks: Map<string, Track>, clip: Clip): string | null {
  const track = tracks.get(clip.track);
  if (!track) return `a clip is on a track that no longer exists`;
  if (clip.duration <= 0) return `a clip would have no length`;
  if (![clip.start, clip.duration, clipEnd(clip)].every(Number.isSafeInteger)) return `clip times must be safe integer frames`;
  if (clip.start < 0) return `a clip would start before the beginning`;
  if ((clip.type === "audio") !== (track.kind === "audio")) return `a clip is on the wrong kind of track`;
  if ((clip.type === "video" || clip.type === "audio") && !mediaOf(project, clip.media)) return `a clip's media is missing`;
  if ((clip.type === "video" || clip.type === "audio") && (clip.source_in < 0 || clip.speed < 0.05 || clip.speed > 20)) return `source timing or speed is invalid`;
  if (clip.type === "video" && clip.crop) {
    const { left = 0, right = 0, top = 0, bottom = 0 } = clip.crop;
    if ([left, right, top, bottom].some((side) => !(side >= 0 && side < 1)) || left + right >= 0.99 || top + bottom >= 0.99) return `a crop must leave some of the picture`;
  }
  if (clip.type === "audio" && clip.mutes?.some((mute) => !(Number.isFinite(mute.from) && Number.isFinite(mute.to) && mute.from < mute.to))) return `a mute must run from before it ends`;
  if (clip.type === "solid" && clip.gradient && Math.abs(clip.gradient.from - clip.gradient.to) < 1e-3) return `a gradient's from and to must differ`;
  if (clip.fade_in < 0 || clip.fade_out < 0 || !Number.isSafeInteger(clip.fade_in) || !Number.isSafeInteger(clip.fade_out)) return `fades must be nonnegative integer frames`;
  for (const [param, keys] of Object.entries(clip.keyframes ?? {})) {
    if (!animatableParams(clip).includes(param)) return `a clip cannot animate ${param}`;
    if (!keys.length || keys.some((key, index) => index > 0 && key.frame <= keys[index - 1].frame)) return `keyframes must be in strictly increasing order`;
    if (keys.some((key) => [key.handle_in, key.handle_out].some((handle) => handle && (handle.influence <= 0 || handle.influence > 1)))) return `keyframe handle influence must be in (0, 1]`;
  }
  return null;
}

/** Two clips sharing frames on one track. */
function overlapProblem(project: Project, tracks: Map<string, Track>, byTrack: Map<string, Clip[]>): string | null {
  for (const [track, clips] of byTrack) {
    const sorted = [...clips].sort((a, b) => a.start - b.start);
    for (let i = 1; i < sorted.length; i++) {
      if (sorted[i].start < clipEnd(sorted[i - 1])) return `clips would overlap on ${trackLabel(project, tracks.get(track)!)}`;
    }
  }
  return null;
}
