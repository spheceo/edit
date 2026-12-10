// What fills the frame. Footage and pictures sit on screen at "scale 1 = fit
// the frame", so a 720×480 interrogation tape (3:2), a 4:3 interview or a
// portrait photo showed black bars on a 16:9 edit, and many tapes carry a few
// black pixels of their own at an edge. The team, on Helpful Wife (Oct 20):
// "throughout this entire video, we need to do so that there are no black
// bars on the footage". So:
// - `fill`: the scale (and x/y) that fills the frame with a media's picture,
//   its own black borders cropped past; footage is placed that way.
// - `borders`: those borders, found once per file (`borders-v2.json` in its
//   cache dir), in the background: rows and columns at an edge that stay
//   black through the file, words inside them or not. A re-upload's black bar
//   with a name in it is a border like any other (Sphe, Nov 26, on Trooper's
//   "Christian Morphis" bar, blurred by the agent: "the bar is unecessary and
//   the agent needs to learn this"); cropdetect counted the name as picture.
// - `letterboxed`: the audit's issue for a picture on screen with black round
//   it: it doesn't fill the frame and nothing beneath it does either.
// - `holds` / `zoom_past_source`: the closest a footage file's resolution
//   holds, and the audit's issue for a clip scaled past it (#67, Female
//   Felons, Dec 2: teasers rested at 1.6–2.2× on a 1280-px source, "why are we
//   so zoomed in?"). A source pixel may spread over at most MOST_UPSCALE of
//   the frame's (720p holds ~1.33× the filled frame at 1080p, 1080p 2×), and
//   a subtle punch-in (SUBTLE, the channel lesson's 1.08–1.15) is always
//   held. The interrogation checks that ask for closer framing (`teaser_wide`,
//   `room_wide`) ask only for that subtle range and never past `holds`, so the
//   audit no longer pulls agents back to deep zooms a channel's lessons
//   (`framing-fill-not-crop`) rule out. How close, and how much of the room,
//   is the channel's to set (Dec 5, the rest of #67: the checks read their
//   thresholds from the channel, `interrogation-structure`'s `punch_in` and
//   `room_share`, so a lesson that says "rest at fill" is set once and the
//   audit stops asking against it).

import * as fs from "node:fs";

import * as addons from "./addons.ts";
import * as diag from "./diag.ts";
import { clipFrom } from "./clips.ts";
import type { Clip, Media, Project } from "./model.ts";
import { isReal } from "./native/index.ts";
import { join } from "./paths.ts";
import { clipEnd, freshId, mediaOf, trackOf, trackLevel } from "./project.ts";
import { round } from "./rust.ts";
import * as tools from "./tools.ts";

/** The analysis's file in the media's cache dir; a new method is a new file. */
const FILE = "borders-v2.json";

/** Shares of the picture that are black border on each side. */
export type Borders = { left: number; right: number; top: number; bottom: number };

const NONE: Borders = { left: 0, right: 0, top: 0, bottom: 0 };

/** A border thinner than this share is noise, not a border. */
const THIN = 0.004;
/** Past this share on a side it's not a border but a dark picture. */
const THICK = 0.3;

type VideoClip = Extract<Clip, { type: "video" }>;
/** What finding borders needs of a media (a probed file will do). */
type Picture = Pick<Media, "path" | "name" | "kind" | "duration" | "width" | "height">;

const known = new Map<string, Borders>();
const finding = new Set<string>();

function cacheFile(media: Pick<Media, "path">): string | null {
  // A cloud file (its path a URL) is read as well: a team's every file is one, so a URL left out meant no project's borders were ever found.
  if (!isReal()) return null;
  const dir = tools.mediaCache(media.path);
  return dir === null ? null : join(dir, FILE);
}

/** A media's black borders when they've been found (null: not yet). */
export function cachedBorders(media: Pick<Media, "path">): Borders | null {
  const hit = known.get(media.path);
  if (hit !== undefined) return hit;
  const file = cacheFile(media);
  if (file === null) return null;
  try {
    const given = JSON.parse(fs.readFileSync(file, "utf8")) as Borders;
    const borders = { left: given.left ?? 0, right: given.right ?? 0, top: given.top ?? 0, bottom: given.bottom ?? 0 };
    known.set(media.path, borders);
    return borders;
  } catch {
    return null;
  }
}

/** Darker than this (of 255) is black. */
const DARK = 24;
/** A pixel that's black in this share of the frames is border (a subtitle in a letterbox comes and goes). */
const STAYS = 0.8;
/** A row or column with this share of border pixels is border: the words in a bar never fill it. */
const MOSTLY = 0.8;
/** Frames looked at, spread through the file (one shot's dark moment never reads as border). */
const LOOKS = 12;
/** The frames' width as read (their height is kept, so a bar's rows are exact). */
const READ_WIDTH = 320;

/**
 * The borders of `frames` (grey, `width` × `height` each): from each edge, the
 * rows or columns that stay black through them, a bar's words (white, still)
 * or a letterbox's subtitles (coming and going) included.
 */
export function bordersOf(frames: Uint8Array[], width: number, height: number): Borders {
  if (frames.length === 0 || width <= 0 || height <= 0) return NONE;
  const black = new Uint8Array(width * height);
  const need = Math.ceil(frames.length * STAYS);
  for (let index = 0; index < width * height; index++) {
    let dark = 0;
    for (const frame of frames) if ((frame[index] ?? 255) < DARK) dark++;
    black[index] = dark >= need ? 1 : 0;
  }
  const row = (y: number) => {
    let sum = 0;
    for (let x = 0; x < width; x++) sum += black[y * width + x]!;
    return sum / width >= MOSTLY;
  };
  const column = (x: number) => {
    let sum = 0;
    for (let y = 0; y < height; y++) sum += black[y * width + x]!;
    return sum / height >= MOSTLY;
  };
  const run = (count: number, edge: (index: number) => boolean) => {
    let n = 0;
    while (n < count && edge(n)) n++;
    return n;
  };
  const side = (share: number) => (share < THIN || share > THICK ? 0 : round(share * 10000) / 10000);
  return {
    left: side(run(width, column) / width),
    right: side(run(width, (n) => column(width - 1 - n)) / width),
    top: side(run(height, row) / height),
    bottom: side(run(height, (n) => row(height - 1 - n)) / height),
  };
}

/** One grey frame of `path` at `seconds`, `READ_WIDTH` wide and its own height tall (null: none there). */
async function greyFrame(path: string, seconds: number, height: number): Promise<Uint8Array | null> {
  const remote = tools.isUrl(path) ? ["-protocol_whitelist", tools.protocols(path), ...tools.urlArgs(path)] : [];
  const command = [tools.ffmpeg(), "-hide_banner", "-nostdin", "-loglevel", "error", "-ss", String(seconds), ...remote, "-i", path, "-an", "-frames:v", "1", "-vf", `scale=${READ_WIDTH}:${height}`, "-f", "rawvideo", "-pix_fmt", "gray", "-"];
  // Nobody waits on it but the agent's first look: below the player and exports (tools.lowPriority).
  const child = Bun.spawn(tools.lowPriority(command), { stdin: "ignore", stdout: "pipe", stderr: "ignore" });
  const [bytes] = await Promise.all([new Response(child.stdout).arrayBuffer(), child.exited]);
  return bytes.byteLength >= READ_WIDTH * height ? new Uint8Array(bytes, 0, READ_WIDTH * height) : null;
}

/** Finds a media's borders (FFmpeg reads a frame at a dozen places through it), cached. */
export async function findBorders(media: Picture): Promise<Borders> {
  const cached = cachedBorders(media);
  if (cached !== null) return cached;
  const file = cacheFile(media);
  if (file === null || (media.kind !== "video" && media.kind !== "image")) return NONE;
  const height = Math.max(media.height ?? 0, 0);
  if (height === 0) return NONE;
  const times = media.kind === "video" ? Array.from({ length: LOOKS }, (_, index) => (media.duration ?? 0) * (0.05 + (0.9 * index) / (LOOKS - 1))) : [0];
  let borders = NONE;
  try {
    const frames: Uint8Array[] = [];
    for (const seconds of times) {
      const frame = await greyFrame(media.path, seconds, height);
      if (frame !== null) frames.push(frame);
    }
    // Too few read (a cloud file out of reach): nothing kept, looked for again next time.
    if (frames.length < Math.ceil(times.length / 2)) return NONE;
    borders = bordersOf(frames, READ_WIDTH, height);
  } catch (error) {
    diag.warn("media", `finding ${media.name}'s borders: ${diag.messageOf(error)}`);
    return NONE;
  }
  known.set(media.path, borders);
  try {
    fs.writeFileSync(file, JSON.stringify(borders));
  } catch {
    // Found again next time.
  }
  return borders;
}

/**
 * A picture over its alpha (a cleaned strip, an effect's subtitles): see-through
 * round what it draws by design, so it has no borders and never fills the frame
 * (Nov 26: once cloud files were read, every Trooper strip read as letterboxed).
 */
function seeThrough(media: object): boolean {
  const one = media as { stacked_alpha?: boolean | null; cleans?: unknown };
  return one.stacked_alpha === true || one.cleans != null;
}

/** Starts finding a media's borders in the background (once at a time per file). */
export function warmBorders(media: Picture): void {
  if (seeThrough(media) || cachedBorders(media) !== null || finding.has(media.path) || cacheFile(media) === null) return;
  finding.add(media.path);
  void findBorders(media).finally(() => finding.delete(media.path));
}

/**
 * The transform that fills the frame with `media`'s picture (its own black
 * borders cropped past), centred: scale relative to the renderer's fit, and
 * the x/y that centres what's left once the borders are gone.
 */
export function fill(project: Project, media: Media, borders: Borders | null = cachedBorders(media)): { scale: number; x: number; y: number } {
  const { width: W, height: H } = project.settings;
  const [w, h] = [Math.max(media.width ?? W, 1), Math.max(media.height ?? H, 1)];
  const b = borders ?? NONE;
  const fit = Math.min(W / w, H / h);
  const [cw, ch] = [w * (1 - b.left - b.right), h * (1 - b.top - b.bottom)];
  // A hair over, so a rounding pixel never shows at an edge.
  const scale = Math.max(W / (cw * fit), H / (ch * fit)) * 1.004;
  const x = -((b.left - b.right) / 2) * w * fit * scale;
  let y = -((b.top - b.bottom) / 2) * h * fit * scale;
  // A photo taller than the frame keeps its top, where the faces are (a
  // portrait cropped through its middle showed a man from the nose down).
  if (media.kind === "image") {
    const shown = ch * fit * scale;
    y += Math.min(shown * (0.5 - FACE_HEIGHT), Math.max((shown - H) / 2, 0));
  }
  return { scale: round(scale * 10000) / 10000, x: round(x * 10) / 10, y: round(y * 10) / 10 };
}

/** Where a photo's faces usually are: this share of its height from the top. */
const FACE_HEIGHT = 0.35;

/** The value of a keyframed parameter at `frame` (clip-relative), linear between keys. */
function at(keys: { frame: number; value: number }[] | undefined, frame: number, still: number): number {
  if (keys === undefined || keys.length === 0) return still;
  if (frame <= keys[0]!.frame) return keys[0]!.value;
  for (let index = 1; index < keys.length; index++) {
    const [a, b] = [keys[index - 1]!, keys[index]!];
    if (frame <= b.frame) return a.value + ((b.value - a.value) * (frame - a.frame)) / Math.max(b.frame - a.frame, 1);
  }
  return keys[keys.length - 1]!.value;
}

/** Whether a video clip's picture (its borders and crop cut away) covers the whole frame at every key. */
export function covers(project: Project, clip: VideoClip, media: Media): boolean {
  if (Math.abs(clip.transform?.rotation ?? 0) > 0.01) return true;
  const { width: W, height: H } = project.settings;
  const [w, h] = [Math.max(media.width ?? W, 1), Math.max(media.height ?? H, 1)];
  const b = cachedBorders(media) ?? NONE;
  const crop = clip.crop ?? { left: 0, right: 0, top: 0, bottom: 0 };
  const [l, r, t, bo] = [
    Math.max(b.left, crop.left ?? 0),
    Math.max(b.right, crop.right ?? 0),
    Math.max(b.top, crop.top ?? 0),
    Math.max(b.bottom, crop.bottom ?? 0),
  ];
  const fit = Math.min(W / w, H / h);
  const keys = clip.keyframes ?? {};
  const frames = new Set<number>([0, Math.max(clip.duration - 1, 0)]);
  for (const name of ["x", "y", "scale"] as const) for (const key of keys[name] ?? []) frames.add(key.frame);
  for (const frame of frames) {
    const scale = at(keys.scale, frame, clip.transform?.scale ?? 1) * fit;
    const x = at(keys.x, frame, clip.transform?.x ?? 0);
    const y = at(keys.y, frame, clip.transform?.y ?? 0);
    // The picture's kept part on screen, from the frame's centre.
    const left = x + (l - 0.5) * w * scale;
    const right = x + (0.5 - r) * w * scale;
    const top = y + (t - 0.5) * h * scale;
    const bottom = y + (0.5 - bo) * h * scale;
    if (left > -W / 2 + 1 || right < W / 2 - 1 || top > -H / 2 + 1 || bottom < H / 2 - 1) return false;
  }
  return true;
}

/** Black, or near it: a solid that's a backing or a dip, not a picture. */
function blackSolid(clip: Clip): boolean {
  return clip.type === "solid" && Math.max(clip.fill[0], clip.fill[1], clip.fill[2]) <= 0.08;
}

/**
 * Pictures on screen with black round them (the audit's `letterboxed`): a
 * video clip of footage or a photo that doesn't fill the frame while nothing
 * beneath it does (a black "backing" solid is no picture). Framed pictures
 * (evidence cards, windows) and a page with a gradient over it (an outro's
 * mugshot beside its words) are designed that way.
 */
export function letterboxed(project: Project): Record<string, unknown>[] {
  const out: Record<string, unknown>[] = [];
  const level = (track: string) => trackLevel(project, track);
  const shown = (clip: Clip) => {
    const track = trackOf(project, clip.track);
    return track !== undefined && !track.hidden;
  };
  const coverAt = new Map<string, boolean>();
  const fills = (clip: Clip): boolean => {
    if (clip.type === "solid") return !blackSolid(clip) && (clip.gradient === undefined || clip.gradient === null) && (clip.opacity ?? 1) >= 0.99;
    if (clip.type !== "video" || (clip.opacity ?? 1) < 0.99) return false;
    let hit = coverAt.get(clip.id);
    if (hit === undefined) {
      const media = mediaOf(project, clip.media);
      hit = media !== undefined && media.kind !== "audio" && covers(project, clip, media);
      coverAt.set(clip.id, hit);
    }
    return hit;
  };
  const pictures = project.clips.filter((clip) => shown(clip) && (clip.type === "video" || clip.type === "solid"));
  for (const clip of pictures) {
    if (clip.type !== "video" || (clip.frame !== undefined && clip.frame !== null)) continue;
    // The Windows screen's pieces sit in its windows, which are designed (and fill their screens themselves).
    if (/Desktop · /u.test(clip.name ?? "")) continue;
    const media = mediaOf(project, clip.media);
    if (media === undefined || (media.kind !== "video" && media.kind !== "image") || seeThrough(media)) continue;
    if ((clip.opacity ?? 1) < 0.5 || fills(clip)) continue;
    const designed = project.clips.some(
      (other) => other.type === "solid" && other.gradient !== undefined && other.gradient !== null && shown(other) && other.start < clipEnd(clip) && clipEnd(other) > clip.start,
    );
    if (designed && media.kind === "image") continue;
    // Looked at a few times across it: is anything beneath it filling the frame?
    const own = level(clip.track);
    const samples = [0.1, 0.35, 0.65, 0.9].map((share) => clip.start + Math.floor(clip.duration * share));
    const bare = samples.filter(
      (frame) => !pictures.some((other) => other !== clip && level(other.track) < own && other.start <= frame && frame < clipEnd(other) && fills(other)),
    ).length;
    if (bare < 2) continue;
    out.push({ clip: clip.id, start: clip.start, media: media.id });
  }
  return out;
}

/** The audit's `letterboxed`: the clips with black round them, one issue per file (an edit's footage is hundreds of clips). */
export function letterboxedIssues(project: Project): Record<string, unknown>[] {
  const byMedia = new Map<string, { clip: string; start: number }[]>();
  for (const one of letterboxed(project)) {
    const list = byMedia.get(one.media as string) ?? [];
    list.push({ clip: one.clip as string, start: one.start as number });
    byMedia.set(one.media as string, list);
  }
  const out: Record<string, unknown>[] = [];
  for (const [id, clips] of byMedia) {
    const media = mediaOf(project, id)!;
    const want = fill(project, media);
    clips.sort((a, b) => a.start - b.start);
    out.push({
      kind: "letterboxed",
      media: media.id,
      name: media.name,
      clips: clips.length,
      first: clips.slice(0, 8).map((one) => one.clip),
      start: clips[0]!.start,
      fill_scale: want.scale,
      fix: "op fill_frame (every clip of it, keeping each push and punch-in), or put a photo in a designed graphic (film_look full frame; file_viewer, photo_inset over footage)",
    });
  }
  return out;
}

/**
 * `{"op":"fill_frame"}` (optionally `clips: [ids]`, or `start`/`end` frames):
 * every picture with black round it scaled up to fill the frame, its pushes
 * and punch-ins kept (every scale key times the same factor) and its x/y
 * kept inside the picture so no edge shows.
 */
export function fillFrame(project: Project, args: Record<string, unknown>): Record<string, unknown> {
  const only = Array.isArray(args.clips) ? new Set(args.clips.map(String)) : null;
  const from = typeof args.start === "number" ? args.start : null;
  const to = typeof args.end === "number" ? args.end : null;
  const { width: W, height: H } = project.settings;
  const changed: string[] = [];
  for (const one of letterboxed(project)) {
    const clip = project.clips.find((own) => own.id === one.clip);
    if (clip === undefined || clip.type !== "video") continue;
    if (only !== null && !only.has(clip.id)) continue;
    if ((from !== null && clipEnd(clip) <= from) || (to !== null && clip.start >= to)) continue;
    const media = mediaOf(project, clip.media)!;
    const borders = cachedBorders(media) ?? NONE;
    const crop = clip.crop;
    const b = {
      left: Math.max(borders.left, crop?.left ?? 0),
      right: Math.max(borders.right, crop?.right ?? 0),
      top: Math.max(borders.top, crop?.top ?? 0),
      bottom: Math.max(borders.bottom, crop?.bottom ?? 0),
    };
    const want = fill(project, media, b);
    const keys = clip.keyframes?.scale;
    const smallest = keys !== undefined && keys.length > 0 ? Math.min(...keys.map((key) => key.value)) : (clip.transform.scale ?? 1);
    const factor = Math.max(want.scale / Math.max(smallest, 0.01), 1);
    clip.transform = { ...clip.transform, scale: round((clip.transform.scale ?? 1) * factor * 10000) / 10000 };
    if (keys !== undefined) for (const key of keys) key.value = round(key.value * factor * 10000) / 10000;
    // x/y inside the picture at each scale: its kept part's edges past the frame's.
    const [w, h] = [Math.max(media.width ?? W, 1), Math.max(media.height ?? H, 1)];
    const fit = Math.min(W / w, H / h);
    const clamp = (value: number, scale: number, axis: "x" | "y") => {
      const [size, frame, lo, hi] = axis === "x" ? [w, W, b.left, b.right] : [h, H, b.top, b.bottom];
      const centre = ((lo - hi) / 2) * size * fit * scale;
      const room = Math.max(((1 - lo - hi) * size * fit * scale - frame) / 2, 0);
      return round(Math.min(Math.max(value, -centre - room), -centre + room) * 10) / 10;
    };
    const scaleAt = (frame: number) => at(clip.keyframes?.scale, frame, clip.transform.scale ?? 1);
    // A photo goes where fill puts it (its top kept); footage keeps its own framing, inside the picture.
    const y0 = media.kind === "image" && (clip.keyframes?.y ?? []).length === 0 ? want.y : (clip.transform.y ?? 0);
    clip.transform = { ...clip.transform, x: clamp(clip.transform.x ?? 0, smallestScale(clip), "x"), y: clamp(y0, smallestScale(clip), "y") };
    for (const axis of ["x", "y"] as const) {
      for (const key of clip.keyframes?.[axis] ?? []) key.value = clamp(key.value, scaleAt(key.frame), axis);
    }
    changed.push(clip.id);
  }
  return { filled: changed.length, clips: changed.slice(0, 40) };
}

/** A clip this op put behind the sharp picture, named with the sharp clip's id. */
export const BLUR_PLATE = "Blur plate · ";
/** The bars' blur at a 1080-wide frame (~35 leaves a face unrecognisable). */
const BAR_BLUR = 48;

/**
 * `{"op":"blur_bars"}` (optionally `clips: [ids]`): a wide picture in a tall
 * frame, or a tall one in a wide frame, shown whole and centred, over a
 * blurred copy of itself that fills the bars. The crop's pan and punch-in go.
 * A designed still (a callout, a photo with a frame) is left as it is. Asked
 * for one Short (Sphe, Nov 3: zoom out, blurred bars top and bottom), not the
 * way every Short is framed.
 */
export function blurBars(project: Project, args: Record<string, unknown>): Record<string, unknown> {
  const only = Array.isArray(args.clips) ? new Set(args.clips.map(String)) : null;
  const chosen = project.clips.filter((clip): clip is VideoClip => {
    if (clip.type !== "video" || (clip.name ?? "").startsWith(BLUR_PLATE) || clip.frame != null) return false;
    if (only !== null && !only.has(clip.id)) return false;
    if (project.clips.some((other) => other.name === `${BLUR_PLATE}${clip.id}`)) return false;
    const media = mediaOf(project, clip.media);
    return media !== undefined && media.kind === "video" && leavesBars(project, media);
  });
  if (chosen.length === 0) return { plates: 0, clips: [] };
  const under = Math.min(...chosen.map((clip) => trackLevel(project, clip.track)));
  const plateTrack = freshId(project, "v");
  const blurTrack = freshId(project, "v");
  const track = (id: string) => ({ id, kind: "video" as const, hidden: false, muted: false, locked: false });
  project.tracks.splice(Math.max(under, 0), 0, track(plateTrack), track(blurTrack));
  const made: string[] = [];
  for (const clip of chosen) {
    const placed = fill(project, mediaOf(project, clip.media)!);
    const plate = structuredClone(clip);
    plate.id = freshId(project, "c");
    plate.track = plateTrack;
    plate.name = `${BLUR_PLATE}${clip.id}`;
    delete plate.link;
    delete plate.frame;
    plate.transform = { ...plate.transform, x: placed.x, y: placed.y, scale: placed.scale, rotation: 0 };
    dropMoveKeys(plate);
    project.clips.push(plate);
    clip.transform = { ...clip.transform, x: 0, y: 0, scale: 1, rotation: 0 };
    delete clip.crop;
    dropMoveKeys(clip);
    made.push(clip.id);
  }
  const radius = round((BAR_BLUR * project.settings.width) / 1080);
  const blurs: string[] = [];
  for (const [start, end] of merged(chosen.map((clip) => [clip.start, clipEnd(clip)] as [number, number]))) {
    const id = freshId(project, "c");
    project.clips.push(clipFrom({ id, track: blurTrack, start, duration: end - start, name: "Blur bars", type: "adjustment", opacity: 1, blur: { radius } }));
    blurs.push(id);
  }
  return { plates: made.length, clips: made, blurs };
}

/** x, y and scale keys are the crop's pan. Opacity and the rest stay, so a fade still matches. */
function dropMoveKeys(clip: VideoClip): void {
  if (clip.keyframes === undefined) return;
  delete clip.keyframes.x;
  delete clip.keyframes.y;
  delete clip.keyframes.scale;
  if (Object.keys(clip.keyframes).length === 0) delete clip.keyframes;
}

/** Fit leaves a bar: the picture's shape is not the frame's. */
function leavesBars(project: Project, media: Media): boolean {
  const { width: W, height: H } = project.settings;
  const [w, h] = [Math.max(media.width ?? W, 1), Math.max(media.height ?? H, 1)];
  const fit = Math.min(W / w, H / h);
  return w * fit < W - 4 || h * fit < H - 4;
}

/** Overlapping and touching spans, joined. */
function merged(spans: [number, number][]): [number, number][] {
  const sorted = [...spans].sort((a, b) => a[0] - b[0]);
  const out: [number, number][] = [];
  for (const [start, end] of sorted) {
    const last = out[out.length - 1];
    if (last !== undefined && start <= last[1]) last[1] = Math.max(last[1], end);
    else out.push([start, end]);
  }
  return out;
}

/** A clip's smallest scale (its keys', else its own). */
function smallestScale(clip: VideoClip): number {
  const keys = clip.keyframes?.scale;
  return keys !== undefined && keys.length > 0 ? Math.min(...keys.map((key) => key.value)) : (clip.transform.scale ?? 1);
}

/** Starts finding the borders of every picture on the timeline not read yet; the files still being read. */
export function pending(project: Project): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  for (const clip of project.clips) {
    if (clip.type !== "video") continue;
    const media = mediaOf(project, clip.media);
    if (media === undefined || seen.has(media.id) || (media.kind !== "video" && media.kind !== "image")) continue;
    seen.add(media.id);
    if (cachedBorders(media) === null && cacheFile(media) !== null) {
      warmBorders(media);
      out.push(media.name);
    }
  }
  return out;
}

/** The most frame pixels one source pixel may spread over before the picture reads soft. */
const MOST_UPSCALE = 2;
/** A punch-in this close (÷ the filled frame) is subtle, held by any source: the channel lesson's 1.08–1.15. */
const SUBTLE = 1.15;

/** The closest clip scale `media`'s resolution holds in `project`'s frame (renderer scale; never under what fills it plus a subtle punch-in). */
export function holds(project: Project, media: Media): number {
  const { width: W, height: H } = project.settings;
  const [w, h] = [Math.max(media.width ?? W, 1), Math.max(media.height ?? H, 1)];
  const fit = Math.min(W / w, H / h);
  return round(Math.max(fill(project, media).scale * SUBTLE, MOST_UPSCALE / fit) * 1000) / 1000;
}

/** The most of one side `clip` crops away, its keyframes included. */
function cropShare(clip: VideoClip, side: "left" | "right" | "top" | "bottom"): number {
  const base = clip.crop?.[side] ?? 0;
  return Math.max(base, ...(clip.keyframes?.[`crop.${side}`] ?? []).map((key) => key.value), 0);
}

/**
 * The closest scale `clip`'s source holds, its crop taken into account. A crop in Edit leaves the remaining pixels
 * where they were rather than resizing them, so filling the frame with what is left of a heavily cropped picture
 * legitimately needs a larger transform scale than the uncropped file's fill; that scale is composition, not a
 * punch-in. Resolution still caps the visible picture at MOST_UPSCALE frame pixels per source pixel, and a subtle
 * punch above the crop-aware fill is always allowed.
 */
export function holdsClip(project: Project, media: Media, clip: VideoClip): number {
  const { width: W, height: H } = project.settings;
  const [w, h] = [Math.max(media.width ?? W, 1), Math.max(media.height ?? H, 1)];
  const fit = Math.min(W / w, H / h);
  const visibleW = w * Math.max(1 - cropShare(clip, "left") - cropShare(clip, "right"), 0.05);
  const visibleH = h * Math.max(1 - cropShare(clip, "top") - cropShare(clip, "bottom"), 0.05);
  const needed = Math.max(W / (visibleW * fit), H / (visibleH * fit)) * 1.004;
  return round(Math.max(needed * SUBTLE, MOST_UPSCALE / fit) * 1000) / 1000;
}

/** A zoom `capZoom` lowered: the clip, its media, and the scale before and after. */
export interface ZoomCap {
  clip: string;
  media: string;
  from: number;
  to: number;
}

/**
 * Lowers a clip's scale and scale keys to what its source's resolution holds
 * (`holdsClip`), when it is footage or a picture. Its crop is part of the
 * composition, so a cropped picture's needed fill scale doesn't count as a
 * punch-in; past that, the transform's scale is the source-to-frame pixel
 * ratio. Designed pictures and effect renders are left alone: they are made
 * for the frame rather than resolved from a camera original. Answers what
 * changed, or null.
 */
export function capZoom(project: Project, clip: Clip): ZoomCap | null {
  if (clip.type !== "video") return null;
  const media = mediaOf(project, clip.media);
  if (media === undefined || (media.kind !== "video" && media.kind !== "image") || media.width <= 0 || media.height <= 0) return null;
  if (typeof media.effect === "string" || seeThrough(media) || (clip.frame !== undefined && clip.frame !== null) || /Desktop · /u.test(clip.name ?? "")) return null;
  const most = holdsClip(project, media, clip);
  let largest = clip.transform.scale ?? 1;
  const keys = clip.keyframes?.scale;
  if (keys !== undefined) for (const key of keys) largest = Math.max(largest, key.value);
  if (largest <= most + 1e-6) return null;
  // Scale the whole move down proportionally rather than flattening every key to the cap: the punch-in keeps its
  // shape, with only its closest point at what the source holds.
  const factor = most / largest;
  clip.transform = { ...clip.transform, scale: round((clip.transform.scale ?? 1) * factor * 10000) / 10000 };
  if (keys !== undefined) {
    clip.keyframes = { ...(clip.keyframes ?? {}), scale: keys.map((key) => ({ ...key, value: round(key.value * factor * 10000) / 10000 })) };
  }
  return { clip: clip.id, media: media.id, from: round(largest * 1000) / 1000, to: round(most * 1000) / 1000 };
}

/** Every footage or picture clip in `project` capped by its source's resolution (`capZoom`). */
export function capZooms(project: Project): ZoomCap[] {
  return project.clips.flatMap((clip) => {
    const capped = capZoom(project, clip);
    return capped === null ? [] : [capped];
  });
}

/** A clip's largest scale (its keys', else its own). */
function largestScale(clip: VideoClip): number {
  const keys = clip.keyframes?.scale;
  return keys !== undefined && keys.length > 0 ? Math.max(...keys.map((key) => key.value)) : (clip.transform.scale ?? 1);
}

/**
 * The audit's `zoom_past_source`: footage on screen scaled closer than its
 * resolution holds (`holds`), resting or punched in; one issue per file.
 * Designed pictures (windows, framed cards, the Windows screen) are left out.
 */
export function zoomPastSourceIssues(project: Project): Record<string, unknown>[] {
  const byMedia = new Map<string, { media: string; clips: { clip: string; start: number }[]; largest: number }>();
  for (const clip of project.clips) {
    if (clip.type !== "video" || (clip.frame !== undefined && clip.frame !== null) || /Desktop · /u.test(clip.name ?? "")) continue;
    const track = trackOf(project, clip.track);
    if (track === undefined || track.hidden) continue;
    const media = mediaOf(project, clip.media);
    if (media === undefined || media.kind !== "video" || seeThrough(media)) continue;
    const largest = largestScale(clip);
    if (largest <= holdsClip(project, media, clip) * 1.005) continue;
    const key = `${media.id}/${round(holdsClip(project, media, clip) * 1000)}`;
    const own = byMedia.get(key) ?? { media: media.id, clips: [], largest: 0 };
    own.clips.push({ clip: clip.id, start: clip.start });
    own.largest = Math.max(own.largest, largest);
    byMedia.set(key, own);
  }
  const out: Record<string, unknown>[] = [];
  for (const [, own] of byMedia) {
    const media = mediaOf(project, own.media)!;
    const filled = fill(project, media).scale;
    const most = Math.max(...own.clips.map(({ clip: id }) => {
      const ownClip = project.clips.find((clip) => clip.id === id);
      return ownClip !== undefined && ownClip.type === "video" ? holdsClip(project, media, ownClip) : holds(project, media);
    }));
    own.clips.sort((a, b) => a.start - b.start);
    out.push({
      kind: "zoom_past_source",
      media: media.id,
      name: media.name,
      clips: own.clips.length,
      first: own.clips.slice(0, 8).map((one) => one.clip),
      start: own.clips[0]!.start,
      largest: round((own.largest / filled) * 100) / 100,
      holds: round((most / filled) * 100) / 100,
      max_scale: most,
      fix: `the ${media.width ?? "?"}×${media.height ?? "?"} source goes soft past ${round((most / filled) * 100) / 100}× the filled frame (clip scale ${most}): rest at fill and keep every punch-in and push at or under that, subtle (1.08–1.15×); clean_footage a watermark or subtitles rather than cropping past them`,
    });
  }
  return out;
}

/**
 * A teaser and the room under a narration reach at least this close somewhere (the largest scale ÷ the filled
 * frame's): a subtle punch-in, unless the channel sets its own (`interrogation-structure` `punch_in`; 1 asks for none).
 */
const TEASER_CLOSE = 1.08;
/** The share of each bridge's room time that close, unless the channel sets its own (`room_share`; 0 asks for none). */
const ROOM_CLOSE_SHARE = 0.3;
/** A bridge at least this long shows pictures of what's said this share of its time. */
const BRIDGE_SECONDS = 8;
const BRIDGE_PICTURES = 0.4;

/**
 * An interrogation's opening and bridges, from its sections' parts: teasers
 * too wide or static (`teaser_wide`: "we must be more zoomed in", "we must
 * also utilize zooms more"), the first hook coming in unheard
 * (`hook_unmarked`: "a riser or something like that that suggests that we
 * are about to start our first cut"), and bridges that are the room again
 * instead of what's said (`bridge_unillustrated`: "we say a lot of things
 * right here in the voiceover that we could literally show").
 */
export function interrogationIssues(project: Project, parts: { start: number; end: number; kind: string }[], unmarked: (at: number) => string[]): Record<string, unknown>[] {
  if (!addons.has(project, "interrogation-structure")) return [];
  const out: Record<string, unknown>[] = [];
  const fps = project.settings.fps;
  const base = project.tracks.find((track) => track.kind === "video")?.id;
  const intro = parts.filter((part) => part.kind === "intro");
  // How close the channel asks for (its lessons, set once on the add-on): never past SUBTLE, never past the source.
  const close = Math.min(addons.setting(project, "interrogation-structure", "punch_in") ?? TEASER_CLOSE, SUBTLE);
  const share = addons.setting(project, "interrogation-structure", "room_share") ?? ROOM_CLOSE_SHARE;
  // Teasers.
  const teasers = project.clips.filter(
    (clip): clip is VideoClip =>
      clip.type === "video" && clip.track === base && mediaOf(project, clip.media)?.kind === "video" && intro.some((part) => clip.start >= part.start && clip.start < part.end),
  );
  const wide: { clip: string; close: number; still: boolean }[] = [];
  // At 1 the channel rests at fill: no teaser is too wide, nor too still.
  for (const clip of close > 1 ? teasers : []) {
    const media = mediaOf(project, clip.media)!;
    const reach = largestScale(clip) / fill(project, media).scale;
    const values = new Set((clip.keyframes?.scale ?? []).map((key) => round(key.value * 1000)));
    const still = values.size < 2;
    if (reach < close - 0.001 || still) wide.push({ clip: clip.id, close: reach, still });
  }
  if (wide.length > 0) {
    const closes = wide.map((one) => one.close).sort((a, b) => a - b);
    out.push({
      kind: "teaser_wide",
      clips: wide.length,
      of: teasers.length,
      first: wide.slice(0, 8).map((one) => one.clip),
      closeness_median: round(closes[Math.floor(closes.length / 2)]! * 100) / 100,
      static: wide.filter((one) => one.still).length,
      fix: `rest at fill and move subtly: a slow push or a punch-in on the line that lands, ${close}–${SUBTLE}× the filled frame, x/y on the person questioned, never past what the source holds (zoom_past_source); where the channel's lessons frame it otherwise they win, and are set once so this stops asking (set_addon interrogation-structure punch_in, room_share)`,
    });
  }
  // The room under a narration, held wide: "we need to be more zoomed in
  // here" (on the prologue's room). Per bridge (its shots share one push):
  // at least the channel's share of its room time as close as it asks.
  const rooms = new Map<string, { close: number; total: number; first: string }>();
  for (const clip of close > 1 && share > 0 ? project.clips : []) {
    if (clip.type !== "video" || clip.track === base || !(clip.name ?? "").includes("B-roll:")) continue;
    const media = mediaOf(project, clip.media);
    if (media === undefined || media.kind !== "video") continue;
    const bridge = /^(Cut-in \d+)/u.exec(clip.name ?? "")?.[1] ?? clip.id;
    const own = rooms.get(bridge) ?? { close: 0, total: 0, first: clip.id };
    const want = (close - 0.001) * fill(project, media).scale;
    for (let frame = 0; frame < clip.duration; frame += 3) {
      own.total += 1;
      if (at(clip.keyframes?.scale, frame, clip.transform.scale ?? 1) >= want) own.close += 1;
    }
    rooms.set(bridge, own);
  }
  const wideRooms = [...rooms.entries()].filter(([, own]) => own.total > 0 && own.close / own.total < share);
  if (wideRooms.length > 0) {
    out.push({
      kind: "room_wide",
      bridges: wideRooms.map(([bridge]) => bridge),
      fix: `the room under a narration moves in a little: at least ${Math.round(share * 100)}% of each bridge's room time at ${close}× the filled frame or more (a subtle push or punch-in on the person questioned, never past what the source holds: zoom_past_source); where the channel's lessons frame it otherwise they win, and are set once so this stops asking (set_addon interrogation-structure punch_in, room_share)`,
    });
  }
  // The first hook: the first narration after the first teaser.
  const firstIntro = intro[0];
  const hook = firstIntro === undefined ? undefined : parts.find((part) => part.kind === "broll" && part.start >= firstIntro.end);
  if (hook !== undefined) {
    const missing = unmarked(hook.start);
    if (missing.length > 0) out.push({ kind: "hook_unmarked", at: hook.start, missing });
  }
  // The person questioned introduced by THE NAME CALLOUT (a small boxed
  // name beside them), never big faint letters across the room ("we need to
  // add her name next to her in a different way").
  const k = project.settings.height / 1080;
  for (const person of project.people ?? []) {
    if (person.role !== "suspect") continue;
    // A voice the transcriber only knows by its role ("Suspect", "Suspect 2") isn't anyone to introduce.
    if (/^(suspect|man|woman|young (man|woman)|unknown|speaker[ _]?\d*)( \d+)?$/iu.test(person.name.trim())) continue;
    const words = person.name.split(/\s+/u).filter((word) => word.length > 2).map((word) => word.toLowerCase());
    const naming = project.clips.filter(
      (clip): clip is Extract<Clip, { type: "text" }> =>
        clip.type === "text" && !/^(Subtitle|Caption)/u.test(clip.name ?? "") && trackOf(project, clip.track)?.subtitles !== true && words.some((word) => clip.text.toLowerCase().includes(word)),
    );
    // A small boxed name beside them, or their photo in a File Viewer with the
    // name under it ("just have the text stand right under the image and then
    // just show the image in a file viewer").
    const callout = naming.some(
      (clip) =>
        (clip.style.size <= 44 * k && clip.style.background !== undefined && clip.style.background !== null) ||
        (clip.name ?? "").startsWith("File Viewer name"),
    );
    const faint = naming.filter((clip) => clip.style.size >= 70 * k && (clip.opacity ?? 1) < 0.85 && (clip.style.background === undefined || clip.style.background === null));
    if (!callout || faint.length > 0) {
      out.push({
        kind: "name_not_introduced",
        person: person.name,
        faint: faint.map((clip) => clip.id),
        fix: "THE NAME where the narration first names them over the room: their photo in a File Viewer beside them with the name and age under it (op file_viewer name), or with no photo a small black name box beside their head with a thin line from their shoulder; no big faint name",
      });
    }
  }
  // Each case's prologue (the narration after its teasers, up to the tape)
  // shows its place on a map ("Here, we need to have something else. We
  // need to have a map"): a map_view render there, or a pending one.
  for (let index = 0; index < parts.length; index++) {
    const part = parts[index]!;
    if (part.kind !== "broll" || parts[index - 1]?.kind !== "intro" || parts[index + 1]?.kind === "intro") continue;
    const mapped = project.clips.some((clip) => {
      if (clip.type !== "video" || clipEnd(clip) <= part.start || clip.start >= part.end) return false;
      return /^map-/u.test(mediaOf(project, clip.media)?.name ?? "");
    });
    if (!mapped) out.push({ kind: "prologue_without_map", start: part.start, end: part.end, fix: "map_view of the case's place (tone dark, the building glowing or a dot) with date_title (position bottom) and place_label: the intro skill's THE MAP" });
  }
  // Bridges (every narration from the first hook on).
  const level = (track: string) => trackLevel(project, track);
  const picture = (clip: Clip): boolean => {
    const track = trackOf(project, clip.track);
    if (track === undefined || track.hidden) return false;
    if (clip.type === "text") return !/^(Subtitle|Caption|Countdown|Film look · tag|Closing line)/u.test(clip.name ?? "");
    if (clip.type !== "video") return false;
    const media = mediaOf(project, clip.media);
    if (media === undefined) return false;
    return media.kind === "image" || /^map-/u.test(media.name) || /Desktop · |File Viewer/u.test(clip.name ?? "") || (clip.track !== base && level(clip.track) > 0 && media.kind === "video" && (clip.frame !== undefined && clip.frame !== null));
  };
  for (const part of parts) {
    if (part.kind !== "broll" || hook === undefined || part.start < hook.start || part.end - part.start < BRIDGE_SECONDS * fps) continue;
    const shown = new Uint8Array(part.end - part.start);
    for (const clip of project.clips) {
      if (!picture(clip)) continue;
      for (let frame = Math.max(clip.start, part.start); frame < Math.min(clipEnd(clip), part.end); frame++) shown[frame - part.start] = 1;
    }
    const share = shown.reduce((sum, one) => sum + one, 0) / shown.length;
    if (share < BRIDGE_PICTURES) {
      out.push({
        kind: "bridge_unillustrated",
        start: part.start,
        end: part.end,
        pictures_share: round(share * 100) / 100,
        fix: "show what it names as it's said: people (file_viewer with their name, photo_inset), places (map_view), records and articles, their words (red_quote); collect_images / use_found for what you don't have",
      });
    }
  }
  return out;
}
