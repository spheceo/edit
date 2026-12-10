// Covering a cut-in with B-roll in one go, the house way: the
// shots the agent picked, butted end to end across the cut-in, each slowed,
// pushed in using native frame sampling, the B-roll look over them, the
// vertical drop into the cut, and the placeholder card and words gone with
// the voice-over moved onto A1. The agent picks the shots; this does the
// rest, so a cut-in is one tool call instead of dozens. The tool itself (one
// store update, then optical flow for the shots that asked) is edit_tools.ts's.

import { clipFrom } from "./clips.ts";
import * as fs from "node:fs";
import * as diag from "./diag.ts";
import * as tools from "./tools.ts";
import * as commentaryGraphics from "./commentary_graphics.ts";
import * as screen from "./desktop_screen.ts";
import * as framing from "./framing.ts";
import type { Project } from "./model.ts";
import { addTrack, clipEnd, clipOf, fps as fpsOf, freshId, mediaOf } from "./project.ts";
import { isReal, native } from "./native/index.ts";
import * as onscreen from "./onscreen.ts";
import { display, fixed, jsonForSerde, round } from "./rust.ts";
import * as seams from "./seams.ts";
import { NARRATION_ROOM } from "./voiceover.ts";
import { field, optional, readStruct, required, SerdeError, type Struct } from "./serde.ts";
import { compoundedSlowdown } from "./slowed_media.ts";

interface Shot {
  /** Footage or a picture (a picture goes on as a Photo Viewer on the desktop); none with `desktop`. */
  media: string | null;
  /** Seconds into the media. */
  source_in: number;
  /** Timeline seconds where the shot starts (the first defaults to the cut-in's start). */
  at: number | null;
  name: string | null;
  speed: number | null;
  /** Scale at the shot's first and last frame (multiplied by `scale`). */
  push: [number, number] | null;
  x: number | null;
  y: number | null;
  scale: number | null;
  smooth: boolean | null;
  /** A picture's label in its Photo Viewer: "illustrative image" ("actual image" is dropped: only a picture filling the screen has it). */
  label: string | null;
  /** A Windows screen for this shot's span: {windows, exit, open} as the desktop op's. */
  desktop: Record<string, unknown> | null;
}

interface Args {
  cut_in: unknown;
  shots: Shot[];
  look: boolean;
  /** "none" (the default: the transition is placed separately) or "drop" (the vertical drop). */
  into: string | null;
  /** Dissolve between shots of different moments (default true). */
  dissolve: boolean;
  /** The footage's scale at the cut-in's first and last frame: one zoom across all its shots. */
  push: [number, number] | null;
}

// Option fields here are kept as null (the struct is only read, never written).
const keep = <T extends ReturnType<typeof optional>>(spec: T) => ({ ...spec, skip: undefined });

const SHOT: Struct = {
  name: "Shot",
  fields: [
    keep(optional("media", "string")),
    field("source_in", "f64", 0),
    keep(optional("at", "f64")),
    keep(optional("name", "string")),
    keep(optional("speed", "f64")),
    keep(optional("push", { array: "f64", length: 2 })),
    keep(optional("x", "f64")),
    keep(optional("y", "f64")),
    keep(optional("scale", "f64")),
    keep(optional("smooth", "bool")),
    keep(optional("label", "string")),
    keep(optional("desktop", "any")),
  ],
};

const ARGS: Struct = {
  name: "Args",
  fields: [
    required("cut_in", "any"),
    required("shots", { vec: { struct: SHOT } }),
    field("look", "bool", true),
    keep(optional("into", "string")),
    field("dissolve", "bool", true),
    keep(optional("push", { array: "f64", length: 2 })),
  ],
};

/**
 * A cut-in: its number among the script's narration blocks (1-based, as
 * "Cut-in N" in clip and media names), its card, its words and voice-over.
 */
export interface CutIn {
  number: number;
  card: string | null;
  voiceover: string | null;
  start: number;
  end: number;
}

export function findCutIn(project: Project, which: unknown): CutIn {
  const script = project.script;
  if (script === undefined || script === null) throw new Error("the project has no script");
  const narrations: [string | null, string | null][] = [];
  for (const block of script.blocks) {
    if (block.kind === "narration") narrations.push([block.clip ?? null, block.voiceover ?? null]);
  }
  let index: number;
  if (typeof which === "number") {
    if (!Number.isInteger(which) || which < 1 || which - 1 >= narrations.length) {
      throw new Error(`cut_in is 1 to ${narrations.length}`);
    }
    index = which - 1;
  } else if (typeof which === "string") {
    index = narrations.findIndex(([card, voiceover]) => card === which || voiceover === which);
    if (index < 0) throw new Error(`${which} isn't a cut-in's card or voice-over`);
  } else {
    throw new Error("cut_in is its number (1-based) or its card's clip id");
  }
  const found = narrations[index];
  if (found === undefined) throw new Error("no such cut-in");
  const card = found[0] !== null && clipOf(project, found[0]) !== undefined ? found[0] : null;
  const voiceover = found[1] !== null && clipOf(project, found[1]) !== undefined ? found[1] : null;
  const spanning = clipOf(project, card ?? voiceover ?? "");
  if ((card ?? voiceover) === null || spanning === undefined) {
    throw new Error(`cut-in ${index + 1} has neither a card nor a voice-over on the timeline`);
  }
  if (card !== null) return { number: index + 1, card, voiceover, start: spanning.start, end: clipEnd(spanning) };
  // Covered before (its card went): the cut-in is the voice-over and the room the footage leaves either side of it
  // (NARRATION_ROOM), not the voice-over alone (E3, Nov 1: covered again, its shots began 8 frames late, the
  // narration with them).
  const room = Math.round(NARRATION_ROOM * fpsOf(project)) + 1;
  const footage = project.clips.filter((clip) => clip.type === "video" && typeof clip.link === "string" && !(clip.name ?? "").includes("B-roll"));
  const before = footage.map(clipEnd).filter((end) => end <= spanning.start && end >= spanning.start - room);
  const after = footage.map((clip) => clip.start).filter((start) => start >= clipEnd(spanning) && start <= clipEnd(spanning) + room);
  return {
    number: index + 1,
    card,
    voiceover,
    start: before.length > 0 ? Math.max(...before) : spanning.start,
    end: after.length > 0 ? Math.min(...after) : clipEnd(spanning),
  };
}

function videoTracks(project: Project): string[] {
  return project.tracks.filter((track) => track.kind === "video" && track.subtitles !== true).map((track) => track.id);
}

function busy(project: Project, track: string, start: number, end: number): boolean {
  return project.clips.some((clip) => clip.track === track && clip.start < end && start < clipEnd(clip));
}

/** The lowest video track above `below` (any track when null) that's free for the span; a new one on top when none is. */
function freeAbove(project: Project, below: string | null, start: number, end: number): string {
  const tracks = videoTracks(project);
  const at = below === null ? -1 : tracks.indexOf(below);
  const from = at < 0 ? 1 : at + 1;
  for (const track of tracks.slice(from)) {
    if (!busy(project, track, start, end)) return track;
  }
  return addTrack(project, "video");
}

/** A free video track above everything playing in the span. */
function freeOnTop(project: Project, start: number, end: number): string {
  const tracks = videoTracks(project);
  const top = [...tracks].reverse().find((track) => busy(project, track, start, end)) ?? null;
  return freeAbove(project, top, start, end);
}

function clipOfFields(fields: Record<string, unknown>) {
  try {
    return clipFrom(fields);
  } catch (error) {
    if (error instanceof SerdeError) throw new Error(`clip: ${error.message}`);
    throw error;
  }
}

/**
 * Pure plan operation: the caller validates and commits the whole section
 * once. Expensive optical flow is an explicit shot option, never automatic work.
 */
/**
 * Whether a slowed shot is smoothed unless it says otherwise: the server
 * turns it on where VideoToolbox smooths a shot in seconds (the user wants
 * slowed footage smooth almost always); FFmpeg's minutes a shot kept it opt-in.
 */
let smoothByDefault = false;
export function setSmoothByDefault(on: boolean): void {
  smoothByDefault = on;
}

/** Seconds as m:ss. */
const clock = (seconds: number): string => `${Math.floor(seconds / 60)}:${String(Math.floor(seconds % 60)).padStart(2, "0")}`;

/** Frames two B-roll shots of different moments dissolve over. */
const DISSOLVE = 12;

/** The footage's zoom across a cut-in when nothing says otherwise: one slow push from the first frame to the last. */
const PUSH: [number, number] = [1, 1.1];

/** How much of a shot's opening is checked for a scene cut: a shorter flash is a glimpse of the shot before it. */
export const OPENING_GLIMPSE_SECONDS = 0.5;
/** Small greyscale frames the opening is compared as (the seats scan's shape, but every frame). */
const OPENING_WIDE = 64;
const OPENING_HIGH = 36;
/** A jump between neighbouring frames this big (brightness removed) is a cut: seats.rs's threshold. */
const OPENING_CUT = 0.16;
/** ffmpeg's read of an opening is bounded: a cloud or drive path that can't answer never holds the edit up. */
const OPENING_SCAN_TIMEOUT_MS = 8_000;

function levelled(frame: Buffer, at: number, size: number): Float64Array {
  const out = new Float64Array(size);
  let mean = 0;
  for (let index = 0; index < size; index++) mean += frame[at + index] ?? 0;
  mean /= Math.max(size, 1);
  for (let index = 0; index < size; index++) out[index] = (frame[at + index] ?? 0) - mean;
  return out;
}

function frameDistance(a: Float64Array, b: Float64Array): number {
  let total = 0;
  for (let index = 0; index < a.length; index++) total += Math.abs(a[index]! - b[index]!);
  return total / Math.max(a.length, 1) / 128.0;
}

/**
 * The first scene cut inside the opening of `frames` (greyscale, OPENING_WIDE × OPENING_HIGH,
 * `fps` a second), as seconds after the opening's first frame; null when the opening is one shot.
 */
export function openingSceneCutInFrames(frames: Buffer, fps: number, within = OPENING_GLIMPSE_SECONDS): number | null {
  const size = OPENING_WIDE * OPENING_HIGH;
  const count = Math.floor(frames.length / size);
  let before: Float64Array | null = null;
  for (let index = 0; index < count; index++) {
    const now = levelled(frames, index * size, size);
    if (before !== null && frameDistance(before, now) > OPENING_CUT) {
      const at = index / Math.max(fps, 1);
      if (at <= within + 1e-6) return at;
      return null;
    }
    if (index / Math.max(fps, 1) > within + 1e-6) break;
    before = now;
  }
  return null;
}

/** The media cache's record of opening scans (`opening-cuts-v1.json`): source opening start → cut seconds after it, or null. */
type OpeningCache = Record<string, number | null>;
const OPENING_CACHE_FILE = "opening-cuts-v1.json";

function openingCache(path: string): [string, OpeningCache] | null {
  const cache = tools.mediaCache(path);
  if (cache === null) return null;
  try {
    const value = JSON.parse(fs.readFileSync(`${cache}/${OPENING_CACHE_FILE}`, "utf8")) as unknown;
    if (typeof value !== "object" || value === null || Array.isArray(value)) return [`${cache}/${OPENING_CACHE_FILE}`, {}];
    const out: OpeningCache = {};
    for (const [key, cut] of Object.entries(value)) if (typeof cut === "number" || cut === null) out[key] = cut;
    return [`${cache}/${OPENING_CACHE_FILE}`, out];
  } catch {
    return [`${cache}/${OPENING_CACHE_FILE}`, {}];
  }
}

const openingKey = (start: number) => String(round(start * 1000) / 1000);

/** The opening cut already found for `path` at `start` (the audit never scans), undefined when never scanned. */
export function cachedOpeningSceneCut(path: string, start: number): number | null | undefined {
  const cache = openingCache(path);
  if (cache === null) return undefined;
  const key = openingKey(start);
  return Object.hasOwn(cache[1], key) ? cache[1][key]! : undefined;
}

function rememberOpeningSceneCut(path: string, start: number, cut: number | null): void {
  const cache = openingCache(path);
  if (cache === null) return;
  const [file, all] = cache;
  all[openingKey(start)] = cut;
  try {
    fs.mkdirSync(file.slice(0, file.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(file, JSON.stringify(all));
  } catch {
    // Found again next time.
  }
}

/** The local input an opening scan reads: the file itself when it is one, else the cached light preview; null when neither is here. */
async function openingInput(path: string): Promise<string | null> {
  const here = async (file: string) => {
    try {
      await fs.promises.access(file);
      return true;
    } catch {
      return false;
    }
  };
  const preview = async () => {
    const cache = tools.mediaCache(path);
    const light = cache === null ? null : `${cache}/preview-light.mp4`;
    return light !== null && (await here(light)) ? light : null;
  };
  if (/^https?:\/\//u.test(path)) return preview();
  if (await here(path)) return path;
  return preview();
}

/**
 * The first scene cut inside `within` seconds after `start` in the video at `path` (seconds after `start`),
 * null when there is none or the footage can't be read here. The answer is cached either way when a scan ran.
 */
export async function openingSceneCut(path: string, start: number, fps: number, within = OPENING_GLIMPSE_SECONDS): Promise<number | null> {
  const cached = cachedOpeningSceneCut(path, start);
  if (cached !== undefined) return cached;
  const input = await openingInput(path);
  if (input === null) return null;
  const rate = Math.min(Math.max(fps > 0 ? fps : 30, 1), 60);
  const seconds = within + 1.5 / rate;
  let frames: Buffer;
  try {
    const out = await tools.run(
      [
        tools.ffmpeg(),
        "-hide_banner",
        "-loglevel",
        "error",
        "-ss",
        fixed(Math.max(start, 0), 3),
        "-i",
        input,
        "-map",
        "0:v:0",
        "-t",
        fixed(seconds, 3),
        "-vf",
        `fps=${fixed(rate, 3)},scale=${OPENING_WIDE}:${OPENING_HIGH},format=gray`,
        "-f",
        "rawvideo",
        "pipe:1",
      ],
      { timeoutMs: OPENING_SCAN_TIMEOUT_MS },
    );
    frames = Buffer.from(out);
  } catch (error) {
    diag.warn("cut-in", `opening scan of ${path} at ${fixed(start, 2)}s: ${diag.messageOf(error)}`);
    return null;
  }
  const cut = openingSceneCutInFrames(frames, rate, within);
  rememberOpeningSceneCut(path, start, cut);
  return cut;
}

/** Seconds of a B-roll pick read for the uploader's own intro, captions and typed lines (`trimOpeningGlimpses`). */
export const CREATOR_TEXT_LOOK_SECONDS = 12;

/**
 * Trims B-roll shot openings past a scene cut in their first half second. `shots` are the tool or plan's raw
 * objects; only video footage shots are touched, and a file that isn't local (or cached) is simply left as asked.
 * Returns how many were trimmed.
 */
export async function trimOpeningGlimpses(
  project: Project,
  shots: unknown[],
  scan: typeof openingSceneCut = openingSceneCut,
  textScan: typeof onscreen.creatorTextIn = onscreen.creatorTextIn,
): Promise<number> {
  let trimmed = 0;
  await Promise.all(
    shots.map(async (value) => {
      if (typeof value !== "object" || value === null || Array.isArray(value)) return;
      const shot = value as { media?: unknown; source_in?: unknown; desktop?: unknown };
      if (typeof shot.media !== "string" || typeof shot.source_in !== "number" || shot.desktop != null) return;
      const media = mediaOf(project, shot.media);
      if (media === undefined || media.kind !== "video") return;
      let sourceIn = shot.source_in;
      const cut = await scan(media.path, sourceIn, media.fps ?? 30);
      if (cut !== null && cut > 0 && cut <= OPENING_GLIMPSE_SECONDS + 1e-6) {
        sourceIn = round((sourceIn + cut + 1 / Math.max(media.fps ?? 30, 1)) * 1000) / 1000;
        shot.source_in = sourceIn;
        trimmed += 1;
      }
      // Keep the shot out of the uploader's own edit: their opening title card, captions and typed lines read as
      // the source video, not as evidence (#160). Twelve seconds covers the ordinary short B-roll pick; a leading
      // title card is trimmed past, one later in the shot refuses it so another stretch is chosen.
      const added = await textScan(media, sourceIn, CREATOR_TEXT_LOOK_SECONDS);
      if (added !== null) {
        if (added.from <= sourceIn + 0.5 && added.to < sourceIn + CREATOR_TEXT_LOOK_SECONDS - 0.2) {
          sourceIn = round((added.to + 0.1) * 1000) / 1000;
          shot.source_in = sourceIn;
          trimmed += 1;
        } else {
          throw new Error(`${media.name} has the uploader's own text at ${fixed(Math.max(added.from, sourceIn), 1)}s of the source${added.text === "" ? "" : ` (“${added.text}”)`}: choose a stretch outside its intro, captions and typed lines`);
        }
      }
    }),
  );
  return trimmed;
}

/**
 * The B-roll clips that open with a glimpse of another scene: a scene cut inside their first half second of source.
 * Scans only openings not already cached (the scan is a few frames of one short stretch, and its answer is kept).
 */
export async function openingGlimpseIssues(project: Project, scan: typeof openingSceneCut = openingSceneCut): Promise<unknown[]> {
  const out: unknown[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "video" || !(clip.name ?? "").includes("B-roll")) continue;
    const media = mediaOf(project, clip.media);
    if (media === undefined || media.kind !== "video") continue;
    const cut = await scan(media.path, clip.source_in, media.fps ?? 30);
    if (cut === null || cut > OPENING_GLIMPSE_SECONDS + 1e-6) continue;
    out.push({
      kind: "broll_opening_glimpse",
      clip: clip.id,
      start: clip.start,
      seconds: round(cut * 100) / 100,
      source_in: clip.source_in,
      fix: `start the shot after the scene cut ${fixed(cut, 2)}s into its source opening (cover_cut_in trims this itself); never leave a sub-${fixed(OPENING_GLIMPSE_SECONDS, 1)}s flash of the previous shot`,
    });
  }
  return out;
}

export function cover(project: Project, given: Record<string, unknown>, art: screen.Art | null = null): [Record<string, unknown>, string[]] {
  let args: Args;
  try {
    args = readStruct(ARGS, given) as unknown as Args;
  } catch (error) {
    if (error instanceof SerdeError) throw new Error(`arguments: ${error.message}`);
    throw error;
  }
  if (args.shots.length === 0) throw new Error("give at least one shot");
  args.shots.forEach((shot, index) => {
    if (shot.media === null && shot.desktop === null) throw new Error(`shot ${index + 1}: media (footage or a picture) or desktop (a Windows screen)`);
  });
  // One zoom across the whole cut-in, whatever the shots say: a push-in
  // restarting on every shot read as a beat (the team: "zoomed out to zoomed
  // in, zoomed out to zoomed in for all of them… have one big zoom").
  const [pushFrom, pushTo] = args.push ?? args.shots.find((shot) => shot.push !== null)?.push ?? PUSH;
  let drop: boolean;
  // The vertical drop only when asked: the team isn't a fan of it ("not a fan of this transition right here").
  if (args.into === "drop") drop = true;
  else if (args.into === null || args.into === "none") drop = false;
  else throw new Error(`into is drop or none, not ${args.into}`);
  const fps = fpsOf(project);
  const cut = findCutIn(project, args.cut_in);
  const prefix = `Cut-in ${cut.number} · `;
  // Where the intro ends, read before its card goes (the engine's parts: on its stub, in tests, nothing is checked).
  const introEnd =
    isReal() && (project.script?.blocks ?? []).some((block) => block.kind === "footage")
      ? Math.max(0, ...native().sections({ json: jsonForSerde(project) }).parts.filter((part) => part.kind === "intro").map((part) => part.end))
      : null;

  // Where each shot starts and ends, butted across the whole cut-in.
  const frame = (seconds: number) => Math.trunc(round(seconds * fps));
  const starts: number[] = [];
  args.shots.forEach((shot, index) => {
    let start: number;
    if (shot.at !== null) start = frame(shot.at);
    else if (index === 0) start = cut.start;
    else throw new Error(`shot ${index + 1} needs at (timeline seconds where it starts)`);
    // A first shot within a few frames of the cut-in's start starts it.
    if (index === 0 && Math.abs(start - cut.start) <= 6) start = cut.start;
    starts.push(start);
  });
  if (starts[0] !== cut.start) throw new Error(`the first shot must start the cut-in, at ${fixed(cut.start / fps, 2)} s`);
  const spans: [number, number][] = [];
  starts.forEach((start, index) => {
    const end = starts[index + 1] ?? cut.end;
    if (end <= start || end > cut.end) {
      throw new Error(
        `shot ${index + 1} has no room: shots start in order inside the cut-in (${fixed(cut.start / fps, 2)}–${fixed(cut.end / fps, 2)} s)`,
      );
    }
    spans.push([start, end]);
  });

  // A re-run replaces what it placed before.
  const [spanFrom, spanTo] = [cut.start - 6, cut.end + 6];
  project.clips = project.clips.filter((clip) => {
    const name = clip.name;
    const ours =
      typeof name === "string" && (name.startsWith(`${prefix}B-roll`) || name.startsWith(`${prefix}Horror · `) || name === `${prefix}vertical drop`);
    return !(ours && clip.start < spanTo && spanFrom < clipEnd(clip));
  });

  // The placeholder card and its words go; the narration keeps its voice-over.
  const removed: string[] = [];
  if (cut.card !== null) {
    const card = clipOf(project, cut.card);
    if (card !== undefined) {
      const cardLink = card.link ?? null;
      project.clips = project.clips.filter((clip) => {
        const words =
          clip.id !== card.id &&
          clip.type === "text" &&
          ((cardLink !== null && (clip.link ?? null) === cardLink) ||
            (clip.start === card.start && clip.duration === card.duration));
        const gone = clip.id === card.id || words;
        if (gone) removed.push(clip.id);
        return !gone;
      });
    }
    // The script keeps the card's id: a placed block whose clip is gone was
    // removed on purpose. Cleared, it read as never placed, and the next
    // script resume laid every covered card out again at the end.
  }

  // The shots, on the lowest free track above the footage.
  const shotsTrack = freeAbove(project, null, cut.start, cut.end);
  // Between shots of different moments, a dissolve (the team: "make a
  // dissolve here"): the shot going out runs DISSOLVE frames past the cut and
  // whichever of the two is on the upper track fades over them, so shots
  // alternate between two tracks. Cuts within one moment stay hard (one push-in).
  const video = (index: number) => {
    const shot = args.shots[index];
    return shot !== undefined && shot.desktop === null && shot.media !== null && mediaOf(project, shot.media)?.kind === "video";
  };
  const extend = args.shots.map((shot, index) => {
    const next = args.shots[index + 1];
    if (!args.dissolve || next === undefined || !video(index) || !video(index + 1)) return 0;
    const speed = Math.min(Math.max(shot.speed ?? 0.8, 0.05), 20);
    const [start, end] = spans[index]!;
    const ends = shot.source_in + ((end - start) / fps) * speed;
    const sameMoment = next.media === shot.media && Math.abs(next.source_in - ends) < 2;
    const room = (mediaOf(project, shot.media!)?.duration ?? 0) - ends;
    return sameMoment || room < (DISSOLVE / fps) * speed + 0.05 ? 0 : DISSOLVE;
  });
  const dissolving = extend.some((frames) => frames > 0);
  const upperTrack = dissolving ? freeAbove(project, shotsTrack, cut.start, cut.end) : shotsTrack;
  // Which track each shot is on: a new one after each dissolve.
  const onUpper: boolean[] = [];
  args.shots.forEach((_, index) => onUpper.push(index === 0 ? false : extend[index - 1]! > 0 ? !onUpper[index - 1] : onUpper[index - 1]!));
  // Which shots are Windows screens (a desktop, or a picture in a Photo Viewer on one).
  // Horror keeps its XP desktop for a video the story is about ("only… occasionally, mainly for showing
  // YouTube footage"): a picture there is its Animation 5 (horrorPicture), not a Photo Viewer.
  const horror = project.style === "horror";
  const isPicture = args.shots.map((shot) => horror && shot.desktop === null && shot.media !== null && mediaOf(project, shot.media)?.kind === "image");
  const isScreen = args.shots.map((shot, index) => !isPicture[index] && (shot.desktop !== null || (shot.media !== null && mediaOf(project, shot.media)?.kind === "image")));
  // The B-roll look over the footage shots (never over a desktop, which keeps
  // its colour): one adjustment per run of footage, fading in and out at every
  // edge, the cut-in's own too. Its vignette snapped on and off at each cut-in's
  // start and end (Dec 5, #103: 82 vignettes in zegcy and czs45's first edits,
  // the team's "it just abruptly cuts out the vignette" from Oct 21 again).
  let look: string | null = null;
  // Horror's analog look is Edit's, over the whole video (commentary_look): no second grade per cut-in.
  if (args.look && project.style !== "horror") {
    const track = freeAbove(project, upperTrack, cut.start, cut.end);
    const fade = Math.round(8 * (fps / 30));
    let index = 0;
    while (index < spans.length) {
      if (isScreen[index]) {
        index++;
        continue;
      }
      let last = index;
      while (last + 1 < spans.length && !isScreen[last + 1]) last++;
      const [from, to] = [spans[index]![0], spans[last]![1]];
      const id = freshId(project, "c");
      project.clips.push(
        clipOfFields({
          id,
          track,
          start: from,
          duration: to - from,
          color: "blue",
          name: `${prefix}B-roll look`,
          type: "adjustment",
          grade: { exposure: 0, contrast: 0, saturation: -0.6, temperature: 0, vignette: 0.3 },
          fade_in: Math.min(fade, Math.floor((to - from) / 4)),
          fade_out: Math.min(fade, Math.floor((to - from) / 4)),
          opacity: 1,
        }),
      );
      look ??= id;
      index = last + 1;
    }
  }
  // The footage's zoom at a frame of the cut-in.
  const zoomAt = (frame: number) => pushFrom + ((pushTo - pushFrom) * (frame - cut.start)) / Math.max(cut.end - cut.start - 1, 1);

  const placed: Record<string, unknown>[] = [];
  const smooth: string[] = [];
  args.shots.forEach((shot, index) => {
    const [start, end] = spans[index]!;
    // A Windows screen: the desktop asked for, or a picture in a Photo Viewer
    // on one (a picture is never bare B-roll). It opens from the footage
    // before it, zooming out of a Video Player playing on from there.
    if (isPicture[index]) {
      placed.push({ name: shot.name ?? `shot ${index + 1}`, picture: horrorPicture(project, shot.media!, start, end, prefix), start: start / fps, end: end / fps });
      return;
    }
    if (isScreen[index]) {
      const asked = shot.desktop ?? { windows: [{ app: "photo_viewer", media: shot.media, label: shot.label }] };
      // Read first, so a window the plan got wrong says what's wrong with it (Nov 9).
      let spec = screen.readSpec(project, asked, start, end, `${prefix}Desktop · `, `shot ${index + 1}: `);
      if (art === null) throw new Error(`shot ${index + 1}: the desktop's pictures weren't prepared (run it through apply_edit_plan)`);
      if (asked.open !== false) {
        // What plays after it: the next shot, else the footage after the cut-in.
        const after = args.shots[index + 1];
        const next =
          after !== undefined && !isScreen[index + 1] && after.media !== null
            ? { media: after.media, source_in: after.source_in, speed: Math.min(Math.max(after.speed ?? 0.8, 0.05), 20), zoom: (after.scale ?? 1) * zoomAt(end) }
            : index === args.shots.length - 1
              ? screen.footageAt(project, end, false, (name) => name.startsWith(prefix))
              : null;
        const before = args.shots[index - 1];
        const previous =
          index > 0 && before !== undefined && !isScreen[index - 1] && before.media !== null
            ? {
                media: before.media,
                source_in: before.source_in + ((start - spans[index - 1]![0]) / fps) * Math.min(Math.max(before.speed ?? 0.8, 0.05), 20),
                speed: Math.min(Math.max(before.speed ?? 0.8, 0.05), 20),
                zoom: (before.scale ?? 1) * zoomAt(start - 1),
              }
            : index === 0
              ? screen.footageBefore(project, start, (name) => name.startsWith(prefix))
              : null;
        spec = screen.openFrom(spec, previous, next);
      }
      const built = screen.build(project, spec, art);
      placed.push({ name: shot.name ?? `shot ${index + 1}`, desktop: built, start: start / fps, end: end / fps });
      return;
    }
    const media = mediaOf(project, shot.media!);
    if (media === undefined) throw new Error(`shot ${index + 1}: no media ${shot.media}`);
    if (media.kind === "audio") throw new Error(`shot ${index + 1}: ${shot.media} is audio`);
    const speed = Math.min(Math.max(shot.speed ?? 0.8, 0.05), 20);
    const duration = end - start + extend[index]!;
    const upper = onUpper[index]!;
    // The upper of a dissolving pair fades: in from the shot under it, or out over the next.
    const fadeIn = upper && index > 0 && extend[index - 1]! > 0 ? extend[index - 1]! : 0;
    const fadeOut = upper ? extend[index]! : 0;
    const needs = (duration / fps) * speed;
    if (!Number.isFinite(shot.source_in) || shot.source_in < 0) {
      throw new Error(`shot ${index + 1}: source_in must be finite and nonnegative`);
    }
    if (shot.source_in + needs > media.duration + 0.05) {
      throw new Error(
        `shot ${index + 1}: ${shot.media} runs out at ${fixed(media.duration, 2)} s; from ${fixed(shot.source_in, 2)} s at ${display(speed)}× this shot needs ${fixed(needs, 2)} s of it`,
      );
    }
    const label = shot.name ?? `shot ${index + 1}`;
    // Relative to filling the frame (its own black borders cropped past): never black bars.
    // Horror's tall reels are fitted instead: Edit stands each over its own
    // blurred, darkened copy (horror_look.ts fillReels; the user, Nov 4).
    const tall = project.style === "horror" && media.kind === "video" && media.height > media.width * 1.1;
    const filled = tall ? { scale: 1, x: 0, y: 0 } : framing.fill(project, media);
    const scale = (shot.scale ?? 1) * filled.scale;
    const [from, to] = [zoomAt(start), zoomAt(start + duration - 1)];
    const id = freshId(project, "c");
    const clip = clipOfFields({
      id,
      track: upper ? upperTrack : shotsTrack,
      start,
      duration,
      color: "cyan",
      name: `${prefix}B-roll: ${label}`,
      fade_in: fadeIn,
      fade_out: fadeOut,
      type: "video",
      media: media.id,
      source_in: Math.max(shot.source_in, 0),
      speed,
      transform: { x: shot.x ?? filled.x, y: shot.y ?? filled.y, scale, rotation: 0 },
      opacity: 1,
      keyframes: {
        scale: [
          { frame: 0, value: scale * from, ease: "linear" },
          { frame: Math.max(duration - 1, 1), value: scale * to, ease: "linear" },
        ],
      },
    });
    const compounded = compoundedSlowdown(project, clip);
    if (compounded !== null) throw new Error(`shot ${index + 1}: ${compounded}`);
    project.clips.push(clip);
    if (speed < 0.999 && (shot.smooth ?? smoothByDefault)) smooth.push(id);
    placed.push({
      clip: id,
      name: label,
      start: start / fps,
      end: end / fps,
      source: [shot.source_in, shot.source_in + needs],
    });
  });

  // Never a moment the story hasn't reached (the audit's footage_ahead, said
  // here so the first pass can't place one): zegcy's first edit had 20+ such
  // shots, 18 re-picked by hand (Dec 5, #103; the team, She Left Him: "it is a
  // complete no-go to show this footage right here, as this is something that
  // appears later in the video"). The intro's own cut-ins tease on purpose.
  const shotOf = new Map(placed.flatMap((one, index) => (typeof one.clip === "string" ? [[one.clip, index] as const] : [])));
  if (shotOf.size > 0 && introEnd !== null) {
    if (cut.start >= introEnd) {
      const ahead = (seams.editReview.footageAhead(project, introEnd) as { clip: string; shows: string; which_plays_at_seconds: number }[]).filter((one) => shotOf.has(one.clip));
      if (ahead.length > 0) {
        const said = ahead.map((one) => `shot ${shotOf.get(one.clip)! + 1} (${placed[shotOf.get(one.clip)!]!.name}) shows ${one.shows}, which only plays at ${clock(one.which_plays_at_seconds)}`);
        throw new Error(`${said.join("; ")}: a cut-in shows what the video has reached (an earlier moment, a photo, a graphic), never what's still to come. Nothing placed`);
      }
    }
  }

  // The vertical drop into the cut-in, straddling the cut above everything.
  let dropped: string | null = null;
  if (drop && cut.start >= 3) {
    const [start, end] = [cut.start - 3, cut.start + 3];
    const track = freeOnTop(project, start, end);
    const id = freshId(project, "c");
    project.clips.push(
      clipOfFields({
        id,
        track,
        start,
        duration: end - start,
        color: "blue",
        name: `${prefix}vertical drop`,
        type: "adjustment",
        grade: { exposure: 0, contrast: 0, saturation: 0, temperature: 0, vignette: 0 },
        shake: { preset: "vertical" },
        opacity: 1,
      }),
    );
    dropped = id;
  }

  // The voice-over onto A1 (the footage's sound track, free under B-roll), purple.
  let voiceover: Record<string, unknown> | null = null;
  if (cut.voiceover !== null) {
    const vo = cut.voiceover;
    const a1 = project.tracks.find((track) => track.kind === "audio")?.id ?? null;
    const own = clipOf(project, vo);
    const [start, end] = own === undefined ? [0, 0] : [own.start, clipEnd(own)];
    const free =
      a1 !== null &&
      !project.clips.some((clip) => clip.id !== vo && clip.track === a1 && clip.start < end && start < clipEnd(clip));
    if (a1 !== null && free && own !== undefined) {
      own.track = a1;
      own.color = "purple";
      voiceover = { clip: vo, moved_to_a1: true };
    } else {
      voiceover = { clip: vo, moved_to_a1: false, why: "A1 isn't free under it" };
    }
  }

  const report = {
    cut_in: cut.number,
    span: [cut.start / fps, cut.end / fps],
    shots: placed,
    look,
    vertical_drop: dropped,
    removed_card_and_words: removed,
    voiceover,
  };
  return [report, smooth];
}

/**
 * Horror's picture shot (its guide's Animation 5: "Images slide up using
 * position keyframes, with Gaussian blur keyframes applied to the movement.
 * Each image has a white outline with a glow effect and a drop shadow").
 */
function horrorPicture(project: Project, media: string, start: number, end: number, prefix: string): string[] {
  // The card stands over a blurred, darkened copy of the picture itself (nothing plays under a cut-in's shot).
  const shown = commentaryGraphics.card(project, { media, start, end, photo: true, backdrop: false });
  // Named for its cut-in, so covering it again replaces them.
  for (const id of shown.clips as string[]) { const clip = project.clips.find((c) => c.id === id); if (clip !== undefined) clip.name = `${prefix}${clip.name ?? ""}`; }
  return shown.clips as string[];
}
