// The media package's MCP tools (list_library, add_from_library, set_loudness,
// voice_polish, level_footage, measure_audio, smooth_slow_motion, map_view, media_masks) and routes (the
// library, the map pages Chrome renders, the Drive link and the agent panel).
// `registerMediaTools()` registers the tools (the server's entry point calls
// it, as it calls registerEditingTools); `routes(router)` adds the routes.

import type { App } from "./app.ts";
import * as broll from "./broll.ts";
import { readAttached, type Attached } from "./chat_attachments.ts";
import { CHAT_PICTURES, fetchPicture, keptPicture } from "./chat_pictures.ts";
import { subKey } from "./agent.ts";
import * as archive from "./archive.ts";
import * as missingMedia from "./missing_media.ts";
import * as diag from "./diag.ts";
import { join } from "./paths.ts";
import * as drive from "./drive.ts";
import * as editNotes from "./edit_notes.ts";
import * as effects from "./effects.ts";
import { cachedTranscripts } from "./edit_tools.ts";
import * as footageLevels from "./footage_levels.ts";
import { isBug } from "./guard.ts";
import { ApiError, bad, notFound } from "./http/errors.ts";
import { keyedPath } from "./http/host.ts";
import { badShape, readBytes, readJson, type RouteContext, type Router } from "./http/router.ts";
import * as library from "./library.ts";
import * as listening from "./listen.ts";
import * as modelChoice from "./model_choice.ts";
import { playheadContext } from "./playhead.ts";
import { handlerFor, registerTool, text, type Content, type ToolCall } from "./mcp/registry.ts";
import type { AudioClip, Media } from "./model.ts";
import { native } from "./native/index.ts";
import { clipEnd, clipOf, duration, fps as fpsOf, mediaOf, trackLabel, trackOf } from "./project.ts";
import { asInt, compareStrings, f32, fixed, round, signed } from "./rust.ts";
import * as seams from "./seams.ts";
import * as progress from "./progress.ts";
import { read, SerdeError, unexpected } from "./serde.ts";
import { stableStringify } from "./stable.ts";
import * as teachingDraft from "./teaching_draft.ts";
import { budgetProblem } from "./turn_budget.ts";

/** Who agent edits come from. */
const ORIGIN = "agent";


const num = (value: unknown): number | null => (typeof value === "number" ? value : null);
const bool = (value: unknown): boolean | null => (typeof value === "boolean" ? value : null);

/** `serde_json::from_value::<Vec<String>>`, its error as serde words it after `prefix`. */
function strings(value: unknown, prefix = ""): string[] {
  try {
    return read({ vec: "string" }, value ?? null) as string[];
  } catch (error) {
    if (error instanceof SerdeError) throw new Error(`${prefix}${error.message}`);
    throw error;
  }
}

function live(app: App, id: string) {
  const found = app.store.get(id);
  if (found === null) throw new Error("project vanished");
  return found;
}

async function listLibrary({ app, args }: ToolCall): Promise<Content[]> {
  const listing = await (app.library as library.Library).list(bool(args.refresh) ?? false);
  let out = "The team's sound library (Google Drive). Place one with add_from_library {id}.\n";
  let heading: [string, string] | null = null;
  for (const sound of listing.sounds) {
    if (heading === null || heading[0] !== sound.kind || heading[1] !== sound.category) {
      heading = [sound.kind, sound.category];
      out += `\n${sound.kind === "music" ? "Music" : "Sound effects"} / ${sound.category}:\n`;
    }
    out += `- ${sound.id} | ${sound.name}${sound.note !== undefined ? ` — ${sound.note}` : ""}\n`;
  }
  if (listing.guide !== "") out += `\nUsage guide (from the library's Doc):\n${listing.guide}\n`;
  return text(out);
}

/**
 * The stretch of a file of several hits that is its hit at `hit` alone: from
 * just before that burst to a moment after it, never into the next; null when
 * that burst is longer than a hit plays (a long whoosh: LONG_MOMENT's way).
 */
async function oneHit(path: string, duration: number, hit: number): Promise<{ lead: number; seconds: number } | null> {
  const bursts = await library.hitsOf(path, duration).catch(() => []);
  if (bursts.length < 2) return null;
  const own = bursts.findIndex(([from, to]) => hit >= from - 0.02 && hit <= to + 0.02);
  const burst = bursts[own];
  if (burst === undefined || burst[1] - burst[0] > seams.sfx.HIT_PLAY) return null;
  const from = Math.max(burst[0] - 0.01, 0);
  const next = bursts[own + 1]?.[0] ?? duration;
  const to = Math.min(burst[1] + 0.15, next - 0.01, duration);
  return { lead: Math.max(hit - from, 0), seconds: to - from };
}

/** Sounds whose moment is one sharp hit: nothing before it should play. */
const SHARP = /shutter|camera|click|impact|\bhit\b|boom|thud|slam|stinger/iu;

async function addFromLibrary({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const soundId = typeof args.id === "string" ? args.id : null;
  if (soundId === null) throw new Error("id is required");
  const times = seams.editing.soundTimes(app.store, projectId, args);
  const [mediaId, sound, localPath] = await library.importSound(app, projectId, soundId, ORIGIN);
  const given = num(args.seconds);
  let seconds = given !== null && given > 0.0 ? given : null;
  const leadGiven = num(args.lead);
  let lead = leadGiven !== null && leadGiven >= 0.0 ? leadGiven : null;
  let fadeOut = Math.max(num(args.fade_out) ?? 0.0, 0.0);
  {
    // A file of several whooshes or hits plays one: its loudest.
    const media = mediaOf(live(app, projectId).project, mediaId);
    const hit = (media?.markers ?? []).find((marker) => marker.name === seams.sfx.HIT)?.time;
    // Several short hits in one file (three clicks in a second): that hit alone, up to the next.
    const one = seconds === null && media !== undefined && hit !== undefined && (media.markers ?? []).some((marker) => marker.name === seams.sfx.OTHER_HIT) ? await oneHit(media.path, media.duration, hit) : null;
    if (one !== null) {
      lead ??= one.lead;
      seconds = one.seconds;
      if (fadeOut === 0.0) fadeOut = Math.min(0.05, one.seconds / 3);
    } else if (seconds === null && sound.kind === "sfx" && media !== undefined && hit !== undefined && media.duration > seams.sfx.LONG_MOMENT && seams.sfx.MOMENT.test(sound.name)) {
      seconds = seams.sfx.HIT_PLAY;
      lead ??= Math.min(hit, (seams.sfx.HIT_PLAY * 2) / 3);
      if (fadeOut === 0.0) fadeOut = 0.25;
    } else if (seconds === null && sound.kind === "sfx" && media !== undefined && hit !== undefined && hit > 0.2 && SHARP.test(sound.name) && !/whoosh|swoosh|riser|build/iu.test(sound.name)) {
      // A short sharp sound whose hit comes late (a camera's focus beeps
      // before its shutter) plays from just before the hit, on the cut.
      lead ??= 0.1;
      seconds = media.duration - (hit - lead);
    }
  }
  let volumeDb = num(args.volume_db) ?? 0.0;
  let level = "";
  let target: number | null = null;
  const loudness = num(args.loudness);
  const under = num(args.under_speech);
  if (loudness !== null) {
    target = loudness;
  } else if (under !== null) {
    // The speech the voice-overs are matched to: the footage's own sound.
    const project = live(app, projectId).project;
    let speech: number;
    try {
      speech = await library.footageLoudness(project);
    } catch (error) {
      if (isBug(error)) throw error;
      throw new Error(
        `under_speech needs the edit's speech to measure (${diag.messageOf(error)}); give loudness in LUFS instead`,
      );
    }
    level = `; the speech is ${fixed(speech, 1)} LUFS`;
    target = speech - under;
  }
  if (target !== null) {
    const media = mediaOf(live(app, projectId).project, mediaId);
    if (media === undefined) throw new Error("sound media vanished");
    // The stretch that plays (around the hit when trimmed; see place_sound).
    const hit = (media.markers ?? []).find((marker) => marker.name === seams.sfx.HIT)?.time ?? 0.0;
    const from = seconds !== null && hit > 0.0 ? Math.max(hit - (lead ?? seconds / 2.0), 0.0) : 0.0;
    const length = Math.min(seconds ?? media.duration, media.duration - from);
    const measured = await library.loudness(localPath, from, length);
    // Never boost a near-silent stretch into noise.
    volumeDb = Math.min(Math.max(target - measured, -40.0), 12.0);
    level += `; it measures ${fixed(measured, 1)} LUFS, so volume ${signed(volumeDb, 1)} dB puts it at ${fixed(measured + volumeDb, 1)} LUFS`;
  }
  const placed = await seams.editing.placeSound(app.store, projectId, mediaId, sound.name, [], times, {
    volume_db: f32(volumeDb),
    seconds,
    lead,
    fade_out: fadeOut,
    color: sound.kind === "music" ? "green" : "yellow",
  });
  return text(`${placed}${level}`);
}

async function setLoudness({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const clipIds = strings(args.clip_ids);
  const project = live(app, projectId).project;
  const given = num(args.loudness);
  const target = given !== null ? given : await library.footageLoudness(project);
  const gains: [string, number][] = [];
  for (const clipId of clipIds) {
    const clip = clipOf(project, clipId);
    if (clip === undefined) throw new Error(`no clip ${clipId}`);
    gains.push([clipId, await library.gainTo(project, clip, target)]);
  }
  await app.store.update(projectId, ORIGIN, (edited) => {
    for (const [clipId, gain] of gains) {
      const clip = edited.clips.find((item) => item.id === clipId);
      if (clip?.type === "audio") clip.volume_db = f32(gain);
    }
  });
  return text(
    `set to ${fixed(target, 1)} LUFS: ${gains.map(([clipId, gain]) => `${clipId} volume ${signed(gain, 1)} dB`).join(", ")}`,
  );
}

/** The voice polishes a clip can take (edit-core's VoicePolish), and "none" to take one off. */
const VOICE_PRESETS = ["crisp", "none"] as const;

/**
 * A voice's polish on audio clips (#32, a review note: "for your VO, do you
 * think there's any way to make it sound more crisp?"): the clip's `voice`,
 * which the mix runs on its sound in playback, previews and the export
 * (edit-core voice.rs), so its file, words, mutes and re-voicing stay as
 * they are. Picture clips given stand for their linked sound.
 */
async function voicePolish({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const preset = typeof args.preset === "string" ? args.preset : "crisp";
  if (!(VOICE_PRESETS as readonly string[]).includes(preset)) throw new Error(`preset is ${VOICE_PRESETS.map((one) => `"${one}"`).join(" or ")} ("none" takes it off)`);
  const project = live(app, projectId).project;
  const sounds = new Set<string>();
  const soundOf = (id: string) => {
    const clip = clipOf(project, id);
    if (clip === undefined) throw new Error(`no clip ${id}`);
    const found = clip.type === "audio" ? [clip] : project.clips.filter((other) => other.type === "audio" && clip.link != null && other.link === clip.link);
    if (found.length === 0) throw new Error(`${id} has no sound`);
    for (const one of found) sounds.add(one.id);
  };
  if (bool(args.all_voiceovers) === true) {
    for (const clip of project.clips) if (seams.voiceover.isVoiceover(project, clip)) sounds.add(clip.id);
    if (sounds.size === 0) throw new Error("no voice-over in this edit");
  }
  if (typeof args.track === "string") {
    const track = project.tracks.find((one) => one.id === args.track || trackLabel(project, one.id) === args.track);
    if (track === undefined || track.kind !== "audio") throw new Error(`no audio track ${args.track}`);
    for (const clip of project.clips) if (clip.track === track.id) sounds.add(clip.id);
  }
  if (args.clips !== undefined && args.clips !== null) for (const id of strings(args.clips, "clips: ")) soundOf(id);
  if (sounds.size === 0) throw new Error("give clips, a track or all_voiceovers: true");
  const ids = [...sounds].sort(compareStrings);
  await app.store.update(projectId, ORIGIN, (edited) => {
    for (const id of ids) {
      const clip = edited.clips.find((item) => item.id === id);
      if (clip?.type !== "audio") continue;
      if (preset === "none") delete clip.voice;
      else clip.voice = preset as NonNullable<AudioClip["voice"]>;
    }
  });
  return text(
    preset === "none"
      ? `${ids.length} clip(s) as recorded again: ${ids.join(", ")}`
      : `${ids.length} clip(s) polished ${preset} (heard in playback and the export; the files, words and mutes are as they were, loudness kept): ${ids.join(", ")}`,
  );
}

async function levelFootage({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const project = live(app, projectId).project;
  const { target, levels } = await footageLevels.levelFootage(app, project, num(args.loudness) ?? undefined, bool(args.only_untouched) ?? false);
  await footageLevels.apply(app, projectId, levels, ORIGIN);
  if (levels.length === 0) {
    return text(
      bool(args.only_untouched) === true
        ? "every footage clip has been levelled already (only_untouched leaves those); run it without only_untouched to level them all again"
        : "no footage sound to level",
    );
  }
  const said = levels.map((level) =>
    level.speech === null
      ? `${level.clip} nothing said: ${signed(level.volume_db, 1)} dB`
      : `${level.clip} ${fixed(level.speech, 1)} LUFS → ${signed(level.volume_db, 1)} dB`,
  );
  return text(`footage speech to ${fixed(target, 1)} LUFS:\n${said.join("\n")}`);
}

async function measureAudio({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const project = live(app, projectId).project;
  const fps = fpsOf(project);
  const start = asInt(round((num(args.start) ?? 0.0) * fps));
  const endGiven = num(args.end);
  const end = endGiven === null ? duration(project) : asInt(round(endGiven * fps));
  const picked = "clip_ids" in args ? strings(args.clip_ids, "clip_ids: ") : null;
  interface Span {
    clip: string;
    name: string;
    track: string;
    from: number;
    to: number;
    path: string;
    source: number;
    seconds: number;
    gain: number;
  }
  const spans: Span[] = [];
  for (const clip of project.clips) {
    if (picked !== null && !picked.includes(clip.id)) continue;
    const track = trackOf(project, clip.track);
    if (track === undefined || track.muted) continue;
    if (clip.type !== "audio") continue;
    const audio = clip as AudioClip;
    const from = Math.max(clip.start, start);
    const to = Math.min(clipEnd(clip), end);
    const media = mediaOf(project, audio.media);
    if (media === undefined || !(to > from)) continue;
    spans.push({
      clip: clip.id,
      name: clip.name ?? media.name,
      track: clip.track,
      from: from / fps,
      to: to / fps,
      path: media.path,
      source: audio.source_in + ((from - clip.start) / fps) * audio.speed,
      seconds: ((to - from) / fps) * audio.speed,
      // The gain as edit-core holds it (an f32).
      gain: f32(audio.volume_db),
    });
  }
  spans.sort((a, b) => a.from - b.from);
  const labels = new Map<string, string>();
  for (const track of project.tracks) {
    const label = trackLabel(project, track.id);
    if (label !== null) labels.set(track.id, label);
  }
  // Each file is analysed once (a few side by side); every span is then arithmetic.
  await native().loudnessPrepare(spans.map((span) => span.path));
  const lines: string[] = [];
  for (const span of spans) {
    let heard: string;
    try {
      heard = `${fixed((await library.loudness(span.path, span.source, span.seconds)) + span.gain, 1)} LUFS`;
    } catch (error) {
      if (isBug(error)) throw error;
      heard = diag.messageOf(error);
    }
    const track = labels.get(span.track) ?? span.track;
    lines.push(
      `${span.clip} ${track} ${fixed(span.from, 2)}–${fixed(span.to, 2)}s ${span.name}: ${heard} (volume ${signed(span.gain, 1)} dB)`,
    );
  }
  return text(lines.length === 0 ? "no audio in that span" : lines.join("\n"));
}

async function smoothSlowMotion({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const clips = args.clip_ids === undefined || args.clip_ids === null ? [] : strings(args.clip_ids);
  if (typeof args.clip_id === "string") clips.push(args.clip_id);
  if (clips.length === 0) throw new Error("give clip_id or clip_ids");
  if (!(bool(args.wait) ?? false)) {
    const started = broll.smoothInBackground(app, projectId, clips);
    return text(
      `smoothing ${started.length} clip(s) in the background (${started.join(", ")}); each swaps in when done.${progress.lookAgain(projectId, ["smooth"])}`,
    );
  }
  const results = await Promise.allSettled(clips.map((clip) => broll.smoothSlowMotion(app, projectId, clip)));
  const out: string[] = [];
  const failed: string[] = [];
  results.forEach((result, index) => {
    if (result.status === "fulfilled") out.push(stableStringify(result.value));
    else if (isBug(result.reason)) throw result.reason;
    else failed.push(`${clips[index]}: ${diag.messageOf(result.reason)}`);
  });
  if (out.length === 0) throw new Error(failed.join("\n"));
  out.push(...failed.map((failure) => `failed ${failure}`));
  return text(out.join("\n"));
}

/** What's heard over a stretch of a file (listen.ts). */
async function listenTool({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const project = app.store.get(projectId)?.project;
  if (project === undefined) throw new Error("no such project");
  const id = typeof args.media_id === "string" ? args.media_id : null;
  if (id === null) throw new Error("media_id is required");
  const media = mediaOf(project, id);
  if (media === undefined) throw new Error(`no media ${id}`);
  const start = typeof args.start === "number" ? args.start : 0;
  const end = typeof args.end === "number" ? args.end : Math.min(media.duration, start + listening.MOST);
  return text(await listening.listen(app, media, start, end));
}

/**
 * Replaces a media file's source masks (#182). `masks` is the whole list: an
 * empty one takes them all off. Boxes are given in the source file's own
 * pixels (what look_at_media's zoom says) and stored normalized, so they hold
 * on the original, proxies and cloud copies alike and follow every clip's
 * crop, zoom and reframe.
 */
async function mediaMasks({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const project = live(app, projectId).project;
  const id = typeof args.media_id === "string" ? args.media_id : null;
  if (id === null) throw new Error("media_id is required");
  const media = mediaOf(project, id);
  if (media === undefined) throw new Error(`no media ${id}`);
  if (!Array.isArray(args.masks)) throw new Error("masks is a list of boxes (empty takes them off)");
  const number = (value: unknown) => (typeof value === "number" && Number.isFinite(value) ? value : null);
  const width = media.width, height = media.height;
  if (width <= 0 || height <= 0) throw new Error(`${id}'s size isn't known yet`);
  const masks = (args.masks as unknown[]).map((given, at): NonNullable<Media["masks"]>[number] => {
    const box = (typeof given === "object" && given !== null ? given : {}) as Record<string, unknown>;
    const [x, y, w, h] = [box.x, box.y, box.width, box.height].map(number);
    if ([x, y, w, h].some((one) => one === null) || x! < 0 || y! < 0 || w! <= 0 || h! <= 0 || x! + w! > width + 1 || y! + h! > height + 1) {
      throw new Error(`masks[${at}] is {x,y,width,height} in the media's own pixels, inside its ${width}x${height}`);
    }
    const finite = (name: string, fallback: number, least = 0): number => {
      const value = number(box[name]);
      if (box[name] !== undefined && (value === null || value < least)) throw new Error(`masks[${at}].${name} is a number at least ${least}`);
      return value ?? fallback;
    };
    const from = number(box.from), to = number(box.to);
    if (box.from !== undefined && (from === null || from < 0)) throw new Error(`masks[${at}].from is a source second`);
    if (box.to !== undefined && (to === null || to < 0)) throw new Error(`masks[${at}].to is a source second`);
    if (from !== null && to !== null && to <= from) throw new Error(`masks[${at}].to is after its from`);
    if (box.purpose !== undefined && !["child", "face", "logo", "label"].includes(String(box.purpose))) throw new Error(`masks[${at}].purpose is child, face, logo or label`);
    const radius = finite("radius", 35 * (height / 1080));
    return {
      x: f32(x! / width),
      y: f32(y! / height),
      width: f32(w! / width),
      height: f32(h! / height),
      radius: f32(radius),
      feather: f32(finite("feather", radius * 0.35)),
      shape: "rect",
      mosaic: f32(finite("mosaic", 0)),
      style: "gaussian",
      ...(box.purpose === undefined ? {} : { purpose: box.purpose as "child" | "face" | "logo" | "label" }),
      ...(from === null ? {} : { from }),
      ...(to === null ? {} : { to }),
    };
  });
  await app.store.update(projectId, ORIGIN, (edited) => {
    const found = mediaOf(edited, id);
    if (found !== undefined) found.masks = masks;
  });
  return text(
    masks.length === 0
      ? `${id}'s masks are off`
      : `${id} has ${masks.length} source mask${masks.length === 1 ? "" : "s"}: every clip, still, export and effect given this footage hides ${masks.length === 1 ? "that box" : "those boxes"}`,
  );
}

const TOOLS: [string, (call: ToolCall) => Promise<Content[]>][] = [
  ["list_library", listLibrary],
  ["add_from_library", addFromLibrary],
  ["set_loudness", setLoudness],
  ["voice_polish", voicePolish],
  ["level_footage", levelFootage],
  ["measure_audio", measureAudio],
  ["smooth_slow_motion", smoothSlowMotion],
  ["listen", listenTool],
  ["media_masks", mediaMasks],
];

/** Registers the media tools with the MCP server (once; later calls do nothing). */
export function registerMediaTools(): void {
  for (const [name, handler] of TOOLS) {
    if (handlerFor(name)?.handler === handler) continue;
    registerTool(name, handler);
  }
}

// ---------------------------------------------------------------------------
// Routes

/** A JSON answer with its keys sorted (stable.ts). */
function sortedJson(value: unknown, status = 200): Response {
  return new Response(stableStringify(value), { status, headers: { "content-type": "application/json" } });
}

/** A struct-shaped answer (serde's field order). */
function structJson(value: unknown): Response {
  return new Response(JSON.stringify(value), { headers: { "content-type": "application/json" } });
}

/** `Query<{ #[serde(default)] refresh: bool }>`. */
function refreshQuery(context: RouteContext<App>): boolean {
  const given = context.query.getAll("refresh");
  const value = given[given.length - 1];
  if (value === undefined) return false;
  if (value === "true") return true;
  if (value === "false") return false;
  throw new ApiError(400, "Failed to deserialize query string: refresh: provided string was not `true` or `false`", true);
}

/** A JSON body read as a struct of string fields (`required` must be there, the rest may be null). */
async function body(context: RouteContext<App>, name: string, required: string[], optional: string[] = []): Promise<Record<string, string | null>> {
  const value = await readJson<unknown>(context);
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw badShape(`invalid type: ${unexpected(value)}, expected struct ${name}`);
  }
  const given = value as Record<string, unknown>;
  const out: Record<string, string | null> = {};
  for (const field of [...required, ...optional].sort(compareStrings)) {
    const item = given[field];
    if (item === undefined || (item === null && optional.includes(field))) {
      out[field] = null;
      continue;
    }
    if (typeof item !== "string") throw badShape(`${field}: invalid type: ${unexpected(item)}, expected a string`);
    out[field] = item;
  }
  for (const field of required) {
    if (out[field] === null) throw badShape(`missing field \`${field}\``);
  }
  return out;
}

/** A failure for the UI (400 with its reason); a bug answers 500 as the server's own catch does. */
function failed(error: unknown): never {
  if (error instanceof ApiError || isBug(error)) throw error;
  throw bad(diag.messageOf(error));
}

/** The team's sound library (Drive), with its usage guide. */
async function libraryRoute(context: RouteContext<App>): Promise<Response> {
  const refresh = refreshQuery(context);
  try {
    const listing = await (context.app.library as library.Library).list(refresh);
    return structJson(library.listingJson(listing));
  } catch (error) {
    if (isBug(error)) throw error;
    throw new ApiError(503, diag.messageOf(error));
  }
}

/** Downloads a library sound (first time) and adds it to the project's media. */
async function libraryImportRoute(context: RouteContext<App>): Promise<Response> {
  const { app } = context;
  const id = context.params.id ?? "";
  const given = await body(context, "LibraryImportBody", ["origin", "sound"]);
  let media: string;
  try {
    [media] = await library.importSound(app, id, given.sound!, given.origin!);
  } catch (error) {
    failed(error);
  }
  const found = app.store.get(id);
  if (found === null) throw notFound("no such project");
  return sortedJson({ rev: found.rev, media, project: found.project });
}

/** The project's link to its export on Drive, once checked that the file is still there. */
async function driveLinkRoute(context: RouteContext<App>): Promise<Response> {
  const { app } = context;
  let file;
  try {
    file = await drive.checked(app.store, app.library, context.params.id ?? "");
  } catch (error) {
    if (isBug(error)) throw error;
    throw notFound(diag.messageOf(error));
  }
  return sortedJson({ drive: file });
}

/** Uploads a finished export to Drive again (after a failed upload); progress comes as `drive` events. */
async function driveUploadRoute(context: RouteContext<App>): Promise<Response> {
  const { app } = context;
  const given = await body(context, "ExportedQuery", ["path"]);
  const found = app.store.get(context.params.id ?? "");
  if (found === null) throw notFound("no such project");
  if (!app.exports.exported(given.path!)) throw notFound("not an export from this session");
  drive.start(app.store, app.library, found.project, given.path!);
  return sortedJson({ ok: true });
}

async function agentStatusRoute(context: RouteContext<App>): Promise<Response> {
  let status: unknown;
  try {
    status = await seams.agentPanel(context.app).status();
  } catch {
    status = { ready: false };
  }
  return sortedJson(status);
}

async function claudeSetupRoute(context: RouteContext<App>): Promise<Response> {
  const panel = seams.agentPanel(context.app);
  if (!panel.claudeSetup) throw bad("Claude setup is not available");
  if (context.request.method === "GET") return sortedJson(panel.claudeSetup());
  const given = await body(context, "ClaudeSetup", ["action"]);
  const action = given.action;
  if (action !== "diagnose" && action !== "repair" && action !== "login" && action !== "cancel") throw bad("action: expected diagnose, repair, login or cancel");
  return sortedJson(panel.claudeSetup(action));
}

/**
 * The person's pick in the chats' model menu: GET reads it, PUT saves
 * `{revision, effort, edit_effort}`, or `{project, model}`: that project's own
 * model (model_choice.ts).
 */
async function modelChoiceRoute(context: RouteContext<App>): Promise<Response> {
  modelChoice.use(context.app.store.home);
  if (context.request.method === "GET") return sortedJson(modelChoice.current());
  const given = await readJson(context);
  if (typeof given !== "object" || given === null || Array.isArray(given)) throw bad("expected {revision, effort}");
  const { project, model, projects: _whole, ...rest } = given as Record<string, unknown>;
  if (project !== undefined && (typeof project !== "string" || project === "" || typeof model !== "string")) throw bad("expected {project, model}");
  const saved = typeof project === "string" ? modelChoice.pickFor(project, model as string) : modelChoice.save({ ...modelChoice.current(), ...rest });
  seams.agentPanel(context.app).choiceChanged?.();
  return sortedJson(saved);
}

async function agentModelsRoute(context: RouteContext<App>): Promise<Response> {
  const refresh = refreshQuery(context);
  try {
    return sortedJson(await seams.agentPanel(context.app).models(refresh));
  } catch (error) {
    failed(error);
  }
}

/** The chat a request names: the project's own, or one of its sub-agents' (`?chat=review`). */
function chatKey(context: RouteContext<App>): string {
  const id = context.params.id ?? "";
  const sub = context.query.get("chat");
  if (sub === null || sub === "") return id;
  try {
    return subKey(id, sub);
  } catch (error) {
    throw bad(diag.messageOf(error));
  }
}

function agentChatRoute(context: RouteContext<App>): Response {
  const id = context.params.id ?? "";
  if (context.app.store.get(id) === null) throw notFound("no such project");
  return sortedJson(seams.agentPanel(context.app).chat(chatKey(context)));
}

/**
 * Messages being sent, by project and the id their page sent them with
 * (`send_id`): a send whose answer was lost (the connection dropped after the
 * server took it) and is sent again gets the first one's answer, not a second
 * message. Once it's in the chat, its entry or queued place says so
 * (`sentBefore`), through a restart too.
 */
const sending = new Map<string, Promise<Taken>>();

/** A message's answer: taken, and queued (an Edit V2 turn running) or not. */
type Taken = { ok: true; queued?: unknown };

/** The answer to a message already in project `id`'s chat by its `send_id`, or null. */
function sentBefore(app: App, id: string, sendId: string): Taken | null {
  const chat = seams.agentPanel(app).chat(id) as { entries?: { send_id?: string }[]; queue?: { send_id?: string }[] };
  const queued = chat.queue?.find((one) => one.send_id === sendId);
  if (queued !== undefined) return { ok: true, queued };
  return chat.entries?.some((one) => one.send_id === sendId) === true ? { ok: true } : null;
}

async function agentSendRoute(context: RouteContext<App>): Promise<Response> {
  const { app } = context;
  const id = context.params.id ?? "";
  const given = await body(context, "AgentMessage", ["text"], ["attachments", "budget_usd", "effort", "model", "playhead", "send_id"]);
  const said = given.text!.trim();
  if (said === "") throw bad("say something");
  // `edit do --budget`: this message's turn stops once it has spent that many US dollars. It rides the message
  // (agent.ts `Queued.budget`), so a message refused or sent again leaves no budget behind for another turn.
  const budget = given.budget_usd === null ? null : Number(given.budget_usd);
  if (budget !== null && budget > 1000) throw bad("budget_usd is a number of US dollars, at most 1000");
  if (budget !== null) {
    const problem = budgetProblem(budget);
    if (problem !== null) throw bad(`budget_usd is ${problem}`);
  }
  // A model or effort named (`edit do --model --effort`, a caller of its own) is one Claude Code takes here: refused
  // now with the names it does, never once the turn starts (#47).
  const refused = await seams.agentPanel(app).checkTurn?.(given.model ?? null, given.effort ?? null, id);
  if (refused) throw bad(refused);
  const sendId = given.send_id ?? null;
  if (sendId === null) return sortedJson(await takeMessage(context, said, given, null, budget));
  if (!/^[\w-]{1,100}$/u.test(sendId)) throw bad("send_id is up to 100 letters, digits, dashes and underscores");
  const key = `${id}\n${sendId}`;
  const first = sending.get(key);
  if (first !== undefined) return sortedJson(await first);
  if (app.store.get(id) !== null) {
    const before = sentBefore(app, id, sendId);
    if (before !== null) return sortedJson(before);
  }
  const taking = takeMessage(context, said, given, sendId, budget);
  sending.set(key, taking);
  try {
    return sortedJson(await taking);
  } finally {
    // In the chat by now (its entry or queued place), or refused: a refused one may be sent again.
    sending.delete(key);
  }
}

/** The person's message taken into the chat: sent now, or (Edit V2, a turn running) queued. */
async function takeMessage(context: RouteContext<App>, said: string, given: Record<string, string | null>, sendId: string | null, budget: number | null): Promise<Taken> {
  const { app } = context;
  const id = context.params.id ?? "";
  // Files attached to it, already in the project (chat_attachments.ts): a JSON list, as the fields here are strings.
  let attached: Attached[];
  try {
    attached = readAttached(given.attachments ?? null);
  } catch (error) {
    throw bad(diag.messageOf(error));
  }
  // The agent edits the project: a cloud project needs this machine's lock.
  try {
    await app.store.mayWrite(id);
  } catch (error) {
    if (isBug(error)) throw error;
    throw new ApiError(423, diag.messageOf(error));
  }
  // Sent from the editor: where its playhead is, read to the agent with the message.
  const frame = given.playhead === null ? Number.NaN : Number(given.playhead);
  const playhead = Number.isFinite(frame) ? frame : null;
  const running = (seams.agentPanel(app).chat(id) as { running?: boolean }).running === true;
  // One that will queue (Edit V2, a turn running) reads its context when it goes (agent.ts sendQueuedNow), not now.
  const read = running ? "" : await messageContext(app, id, playhead, true);
  const panel = seams.agentPanel(app);
  try {
    if (panel.message !== undefined) {
      const queued = await panel.message(id, said, given.model ?? null, given.effort ?? null, read, attached, playhead, sendId, budget);
      if (queued !== null) return { ok: true, queued };
    } else await panel.send(id, said, given.model ?? null, given.effort ?? null, read, attached);
  } catch (error) {
    failed(error);
  }
  return { ok: true };
}

/**
 * What the agent reads after a message, unseen in the chat: what's at the
 * editor's playhead (`playhead` its frame, null when not sent from the editor)
 * and, with `notes`, the team's queued notes, which ride the next message
 * whatever it says (Sphe, Nov 3: "implement the feedback" isn't needed to send
 * them); the ones the turn doesn't answer go back in the queue. With `notes`
 * (the turn goes now), an Edit V2 project's effects whose render failed for
 * their code since the agent last heard (effects.ts `untoldFailures`): renders
 * start after the turn that wrote them has ended. An Edit V2 chat's queued
 * message reads it as it goes (agent.ts `agentHooks.messageContext`).
 */
export async function messageContext(app: App, id: string, playhead: number | null, notes: boolean): Promise<string> {
  const live = app.store.get(id);
  if (live === null) return "";
  const at = playhead === null ? "" : playheadContext(live.project, playhead, cachedTranscripts(app, live.project, false));
  // Its footage cleared by the footage sweep (archive.ts): said plainly, so the agent asks for it back instead of failing on missing files.
  const cleared = archive.clearedOf(id) === null || archive.backRunning(id) ? at : `${CLEARED_NOTE}${at === "" ? "" : `\n\n${at}`}`;
  // Footage that didn't come in (missing_media.ts): said plainly with every message, so it's never cut around unsaid.
  const gone = await missingMedia.forAgent(app.store.home, live.project);
  const broken = [...(gone === "" ? [] : [gone]), ...(notes ? effects.untoldFailures(app, id) : [])];
  const said = broken.length === 0 ? "" : `\n\n(Edit, automatically) ${broken.join(" ")}`;
  const whereNow = said === "" || cleared === "" || cleared.startsWith("\n") ? `${said}${cleared}` : `${said}\n\n${cleared}`;
  // Its teaching draft (teaching_draft.ts), unseen by the person: the agent's own, read back with every message.
  const drafted = typeof live.project.channel === "string" && live.project.channel !== "" ? teachingDraft.context(teachingDraft.read(app.store, id)) : "";
  const where = drafted === "" ? whereNow : whereNow === "" ? drafted : `${whereNow}\n\n${drafted}`;
  const taken = !notes
    ? []
    : await editNotes.take(app, id).catch((error: unknown) => {
        diag.warn("notes", `${id}: taking queued notes for the message: ${diag.messageOf(error)}`);
        return [] as editNotes.AppNote[];
      });
  if (taken.length === 0) return apart(where);
  void editNotes.requeueAfterTurn(app, id, taken.map((note) => note.id)).catch((error: unknown) => diag.warn("notes", `${id}: putting unanswered notes back: ${diag.messageOf(error)}`));
  const told = editNotes.context(live.project, taken, editNotes.numbered(await editNotes.list(app, id).catch(() => taken)));
  return apart(`${where}${where === "" ? "" : "\n\n"}${told}`);
}

/** The context set apart from the person's words it follows: a paragraph of its own (it read "tighten the introThe team's own notes…"). */
const apart = (context: string): string => (context === "" || context.startsWith("\n") ? context : `\n\n${context}`);

/** What the agent is told with each message while a project's footage is cleared. */
export const CLEARED_NOTE =
  "This project's footage was cleared to save space after it was done and untouched for 30 days: its clips have no picture or sound until it's brought back, so looking at frames, rendering and exporting won't work. " +
  "Don't work around it or import anything again. Tell the person so in a line and ask them to bring the footage back: reopening the project shows Bring the footage back.";

/** Takes a queued message out of an Edit V2 chat (its Cancel). */
function agentQueueCancelRoute(context: RouteContext<App>): Response {
  const panel = seams.agentPanel(context.app);
  if (context.app.store.get(context.params.id ?? "") === null) throw notFound("no such project");
  if (panel.cancelQueued === undefined) throw bad("this chat has no queue");
  return sortedJson({ ok: true, cancelled: panel.cancelQueued(context.params.id ?? "", context.params.qid ?? "") });
}

/** Steer: the running turn stopped and the queued message sent in its place, in the same conversation (agent.ts `steer`). */
async function agentQueueSteerRoute(context: RouteContext<App>): Promise<Response> {
  const { app } = context;
  const id = context.params.id ?? "";
  const panel = seams.agentPanel(app);
  if (app.store.get(id) === null) throw notFound("no such project");
  if (panel.steer === undefined) throw bad("this chat has no queue");
  try {
    await app.store.mayWrite(id);
  } catch (error) {
    if (isBug(error)) throw error;
    throw new ApiError(423, diag.messageOf(error));
  }
  try {
    await panel.steer(id, context.params.qid ?? "");
  } catch (error) {
    failed(error);
  }
  return sortedJson({ ok: true });
}

async function agentPauseRoute(context: RouteContext<App>): Promise<Response> {
  const { app, params } = context;
  const id = app.store.resolve(params.id ?? null);
  if (app.store.get(id) === null) throw notFound("no such project");
  if (app.agents.pause === undefined) throw bad("this Edit cannot pause agent work");
  await app.agents.pause(id);
  return sortedJson({ ok: true, paused: true });
}

async function agentResumeRoute(context: RouteContext<App>): Promise<Response> {
  const { app, params } = context;
  const id = app.store.resolve(params.id ?? null);
  if (app.store.get(id) === null) throw notFound("no such project");
  if (app.agents.resume === undefined) throw bad("this Edit cannot resume agent work");
  await app.agents.resume(id);
  return sortedJson({ ok: true, paused: false });
}

async function agentStopRoute(context: RouteContext<App>): Promise<Response> {
  let dropped = 0;
  try {
    dropped = (await seams.agentPanel(context.app).stop(chatKey(context))) ?? 0;
  } catch (error) {
    failed(error);
  }
  return sortedJson({ ok: true, dropped });
}

/** Map pages' bodies (a moving shot's frames, its picture) may be large. */
const MAP_LIMIT = 64 << 20;

function mapPageRoute(context: RouteContext<App>): Response {
  return broll.mapPage(context.params.token ?? "");
}

async function mapShotRoute(context: RouteContext<App>): Promise<Response> {
  const bytes = await readBytes(context.request, context.bodyLimit);
  return new Response(null, { status: broll.mapShot(context.params.token ?? "", context.request.headers, bytes) });
}

async function mapFrameRoute(context: RouteContext<App>): Promise<Response> {
  const given = context.params.index ?? "";
  const index = /^\+?\d+$/.test(given) ? Number(given.replace("+", "")) : Number.NaN;
  if (!(index >= 0 && index <= 0xffff_ffff)) {
    throw new ApiError(400, `Invalid URL: Cannot parse \`${given}\` to a \`u32\``, true);
  }
  const bytes = await readBytes(context.request, context.bodyLimit);
  return new Response(null, { status: broll.mapFrame(context.params.token ?? "", index, bytes) });
}

/** A picture in Edit's chat (chat_pictures.ts): kept by content, so it never changes; one shown on another computer comes from the cloud. */
async function chatPictureRoute({ app, params }: RouteContext<App>): Promise<Response> {
  const id = params.id ?? "";
  const name = params.name ?? "";
  const folder = /^[\w-]+$/.test(id) ? join(app.store.uploadsDir(id), CHAT_PICTURES) : null;
  const file = folder === null ? null : (keptPicture(folder, name) ?? (await fetchPicture(id, folder, name)));
  if (file === null) throw notFound("No such picture.");
  return new Response(Bun.file(file), { headers: { "cache-control": "private, max-age=31536000, immutable" } });
}

/** The media package's routes. */
export function routes(router: Router<App>): void {
  router.get("/api/library", libraryRoute);
  router.post("/api/projects/{id}/library", libraryImportRoute);
  router.get("/api/projects/{id}/drive", driveLinkRoute);
  router.post("/api/projects/{id}/drive", driveUploadRoute);
  router.get("/api/agent", agentStatusRoute);
  router.get("/api/agent/claude", claudeSetupRoute);
  router.post("/api/agent/claude", claudeSetupRoute);
  router.get("/api/agent/models", agentModelsRoute);
  router.get("/api/models", modelChoiceRoute);
  router.put("/api/models", modelChoiceRoute);
  router.get("/api/projects/{id}/agent", agentChatRoute);
  router.post("/api/projects/{id}/agent", agentSendRoute);
  router.get("/api/projects/{id}/chat-pictures/{name}", chatPictureRoute);
  router.post("/api/projects/{id}/agent/stop", agentStopRoute);
  router.post("/api/projects/{id}/agent/pause", agentPauseRoute);
  router.post("/api/projects/{id}/agent/resume", agentResumeRoute);
  router.post("/api/projects/{id}/agent/queue/{qid}/cancel", agentQueueCancelRoute);
  router.post("/api/projects/{id}/agent/queue/{qid}/steer", agentQueueSteerRoute);
  // A map shot's page, opened by Chrome with no API token: its own address's token is the key (Dec 3: gated, refused).
  keyedPath("/api/maps/");
  router.get("/api/maps/{token}", mapPageRoute, { bodyLimit: MAP_LIMIT });
  router.post("/api/maps/{token}", mapShotRoute, { bodyLimit: MAP_LIMIT });
  router.post("/api/maps/{token}/frame/{index}", mapFrameRoute, { bodyLimit: MAP_LIMIT });
}
