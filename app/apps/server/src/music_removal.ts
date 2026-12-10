// Taking the music out from under footage's voices, and bringing a moment of
// the original back (Sphe and JJ, Nov 23: a source with music under the
// dialogue). `remove_music` sends only the stretches the edit plays through
// the relay (ElevenLabs' Voice Isolator, $0.12 a minute) and points those sounds
// at the cleaned file, which keeps the source's clock, so cuts, mutes, subtitles
// and words all stay as they are and no word is transcribed again.
//
// Isolation can drop a quiet word. A loudness check against the transcript was
// tried on 534 words and rejected: it missed 15% of known losses and flagged
// words that were fine. So the team says where they hear one, and
// `bring_back_sound` crossfades to the original for just that stretch; asked
// again with other times, it replaces it (longer, shorter, or undone).

import * as fs from "node:fs";

import type { App } from "./app.ts";
import { cachedTranscript, transcriptOf } from "./captions_core.ts";
import * as diag from "./diag.ts";
import { importPaths } from "./import.ts";
import { registerTool, text } from "./mcp/registry.ts";
import type { Clip, Media, Project, Word } from "./model.ts";
import {
  cleanedInfo,
  cleanedMarker,
  cleanedOf,
  covers,
  gaps,
  MARK,
  merged,
  missing,
  sourceRange,
  type AudioClip,
  type Stretch,
} from "./music_removed.ts";
import * as cloud from "./cloud.ts";
import * as paidWork from "./paid.ts";
import { isFile, join, parent } from "./paths.ts";
import { clipEnd, fps as fpsOf, freshId, mediaOf } from "./project.ts";
import * as relay from "./relay.ts";
import * as seams from "./seams.ts";
import { stableStringify } from "./stable.ts";
import { ffmpeg, run, saidOf } from "./tools.ts";

/** Seconds of source cleaned past each end of a sound: room for a small trim or a crossfade. */
const HANDLE = 1;
/** The relay takes up to 10 minutes a request (isolate.ts). */
const MOST_SECONDS = 540;
/** How long the crossfade to the original and back is, by default (frames). */
const FADE_FRAMES = 6;
/** How far past a word an edge is moved so it doesn't cut through it (seconds). */
const WORD_GUARD = 0.04;
/** What a brought-back piece is called on the timeline, and how it's told apart. */
export const ORIGINAL_SOUND = "Original sound";

const isOriginalPiece = (clip: AudioClip) => clip.name === ORIGINAL_SOUND || clip.name?.startsWith(`${ORIGINAL_SOUND} · `) === true;
const withoutLabel = (name: string | undefined) => {
  if (name === ORIGINAL_SOUND) return undefined;
  return name?.startsWith(`${ORIGINAL_SOUND} · `) ? name.slice(ORIGINAL_SOUND.length + 3) : name;
};

function isFootageSound(project: Project, clip: Clip): clip is AudioClip {
  if (clip.type !== "audio") return false;
  const media = mediaOf(project, clip.media);
  return media !== undefined && media.has_audio && media.library === undefined && media.effect === undefined && !seams.voiceover.isVoiceover(project, clip);
}

/** The sounds in frames from–to that remove_music should clean, by the source they play. */
/** Which sounds remove_music cleans, wherever they are. */
function cleanableIn(project: Project): (clip: Clip) => clip is AudioClip {
  // A muted track isn't heard, so it's never paid for.
  const muted = new Set(project.tracks.filter((track) => track.muted).map((track) => track.id));
  return (clip): clip is AudioClip => !muted.has(clip.track) && isFootageSound(project, clip) && !isOriginalPiece(clip) && !oneSide(clip);
}

export function soundsToClean(project: Project, from: number, to: number): Map<string, AudioClip[]> {
  const out = new Map<string, AudioClip[]>();
  const cleanable = cleanableIn(project);
  for (const clip of project.clips) {
    if (clipEnd(clip) <= from || clip.start >= to || !cleanable(clip)) continue;
    const media = mediaOf(project, clip.media)!;
    const source = cleanedInfo(media)?.of ?? media.id;
    out.set(source, [...(out.get(source) ?? []), clip]);
  }
  return out;
}

/**
 * A sound playing one side of its source: the cleaned file is one channel, so
 * it would bring back the side left out. It stays on the original.
 */
const oneSide = (clip: AudioClip) => clip.channel === "left" || clip.channel === "right";

/** Footage sounds in frames from–to left with their music because they play one side of the source. */
export function oneSidedIn(project: Project, from: number, to: number): number {
  const muted = new Set(project.tracks.filter((track) => track.muted).map((track) => track.id));
  return project.clips.filter((clip) => clipEnd(clip) > from && clip.start < to && !muted.has(clip.track) && isFootageSound(project, clip) && oneSide(clip)).length;
}

/** The seconds of its source a sound plays within frames from–to: what's asked for is all that's sent. */
export function playedIn(project: Project, clip: AudioClip, from: number, to: number): Stretch {
  const rate = fpsOf(project);
  const at = (frame: number) => clip.source_in + ((frame - clip.start) / rate) * clip.speed;
  return [at(Math.max(clip.start, from)), at(Math.min(clipEnd(clip), to))];
}

/**
 * The part of each sound inside frames from–to plays the cleaned file, the
 * rest staying as it was, with a crossfade where a take carries on across the
 * edge. Returns how many sounds moved.
 */
export function moveToCleaned(project: Project, ids: readonly string[], original: string, cleaned: string, stretches: readonly Stretch[], from: number, to: number): number {
  // Where each sound is, taken before any razor: splitting one sound splits those linked to it on other tracks too,
  // so after the splits a sound is found by its track and place, not by its id.
  const places = ids.flatMap((id) => {
    const clip = project.clips.find((one): one is AudioClip => one.id === id && one.type === "audio" && one.media === original);
    if (clip === undefined || clipEnd(clip) <= from || clip.start >= to) return [];
    const [start, end] = playedIn(project, clip, from, to);
    if (!covers(stretches, start, end)) return [];
    return [{ track: clip.track, from: Math.max(clip.start, from), to: Math.min(clipEnd(clip), to) }];
  });
  for (const place of places) {
    for (const frame of [place.from, place.to]) {
      const through = audioAt(project, place.track, (one) => one.media === original && one.start < frame && clipEnd(one) > frame);
      if (through !== undefined) splitLinked(project, through, frame);
    }
  }
  let count = 0;
  for (const place of places) {
    const inside = audioAt(project, place.track, (one) => one.media === original && one.start === place.from && clipEnd(one) === place.to);
    if (inside === undefined) continue;
    const before = audioAt(project, inside.track, (one) => clipEnd(one) === inside.start && one.media === original && continues(project, one, inside));
    const after = audioAt(project, inside.track, (one) => one.start === clipEnd(inside) && one.media === original && continues(project, inside, one));
    inside.media = cleaned;
    if (before !== undefined) inside.crossfade = FADE_FRAMES;
    if (after !== undefined) after.crossfade = FADE_FRAMES;
    count++;
  }
  return count;
}

/** ElevenLabs refuses anything shorter (Nov 24, a 3 s test: "below the minimum of 4.6 seconds"): a little over, to be safe. */
export const LEAST_SECONDS = 5;

/**
 * What's sent, as requests ElevenLabs takes: each stretch at least
 * `least` seconds (grown about its middle, within the source's `length`),
 * then cut into equal pieces no longer than `most`, so none is a sliver.
 */
export function requests(stretches: readonly Stretch[], length: number, most = MOST_SECONDS, least = LEAST_SECONDS): Stretch[] {
  if (stretches.length > 0 && length < least) throw new Error(`this footage is ${length.toFixed(1)} s long: music removal needs at least ${least} s of it`);
  const grown = merged(
    stretches.map(([from, to]): Stretch => {
      if (to - from >= least) return [from, to];
      const start = Math.min(Math.max(0, (from + to) / 2 - least / 2), length - least);
      return [start, start + least];
    }),
  );
  return grown.flatMap(([from, to]) => {
    const count = Math.ceil((to - from) / most - 1e-9);
    const size = (to - from) / count;
    return Array.from({ length: count }, (_, index): Stretch => [from + index * size, index === count - 1 ? to : from + (index + 1) * size]);
  });
}

const seconds = (value: number) => value.toFixed(3);

/** The one WAV format the relay takes, so it can read the billed length from the file (relay's isolate.ts). */
export function wavCommand(input: string, [from, to]: Stretch, out: string): string[] {
  return [ffmpeg(), "-nostdin", "-v", "error", "-y", "-ss", seconds(from), "-t", seconds(to - from), "-i", input, "-vn", "-ac", "1", "-ar", "44100", "-c:a", "pcm_s16le", "-map_metadata", "-1", "-fflags", "+bitexact", "-flags:a", "+bitexact", out];
}

/**
 * How long one request may go unanswered before it's sent again (Woman Swears,
 * Nov 30: a request the relay never answered held remove_music for good, and
 * every call after it waited behind it until the agent's 15 minutes ran out,
 * three times over). A minute and a half, or one and a half times the audio
 * sent when that's longer: ElevenLabs answers 35 s of it in a few seconds.
 */
export const isolateTiming = {
  answerMs: (seconds: number): number => Math.max(90, seconds * 1.5) * 1000,
  /** After "too many at once" (the relay takes 30 a minute): long enough for its minute to move on. */
  busyMs: 20_000,
};

/** Pieces sent at once: 36 of one footage, sent one by one, ran past the agent's 15 minutes by themselves. */
export const AT_ONCE = 4;

/** What a piece is cut from, with a fresh cloud link asked for when the one it had is refused. */
export interface RemovalInput {
  path: string;
  refresh?: () => Promise<string>;
  name?: string;
}

/** Whether FFmpeg's failure was the cloud refusing the read rather than the sound itself. */
function accessRefused(error: unknown): boolean {
  return /(?:403|forbidden|access denied)/iu.test(saidOf(error));
}

/** A cloud 403 in plain words, without the signed URL FFmpeg names in its own error. */
function refusedInput(input: RemovalInput, refreshed: boolean): Error {
  const what = input.name === undefined ? "the footage" : input.name;
  return new Error(`the cloud refused to read ${what} for music removal: access was denied (403)${refreshed ? ", with a fresh link too" : ""}`);
}

/** A stretch with its music taken out, and how many seconds were sent for it (none when it was kept from a try that failed later). */
export async function isolatedPiece(given: string | RemovalInput, dir: string, [from, to]: Stretch, signal?: AbortSignal): Promise<{ file: string; sent: number }> {
  const input = typeof given === "string" ? { path: given } : given;
  const out = join(dir, `${Math.round(from * 1000)}-${Math.round(to * 1000)}.mp3`);
  if (fs.existsSync(out) && fs.statSync(out).size > 0) return { file: out, sent: 0 };
  const wav = `${out}.wav`;
  const partial = `${out}.partial`;
  const cut = (path: string) => run(wavCommand(path, [from, to], wav), { background: true, ...(signal === undefined ? {} : { signal }) });
  try {
    await cut(input.path);
  } catch (first) {
    if (!accessRefused(first)) throw first;
    if (input.refresh === undefined) throw refusedInput(input, false);
    const fresh = await input.refresh();
    try {
      await cut(fresh);
    } catch (second) {
      if (accessRefused(second)) throw refusedInput(input, true);
      throw second;
    }
  }
  try {
    await paidWork.paid(async () => {
      const within = isolateTiming.answerMs(to - from);
      for (let attempt = 0; ; attempt++) {
        // Each try has its own time: one the relay never answers is sent again, never waited on for good.
        const late = AbortSignal.timeout(within);
        const answer = await (async () => {
          const response = await fetch(`${relay.url()}/v1/isolate`, {
            method: "POST",
            headers: { ...(await relay.signedHeaders()), "content-type": "audio/wav" },
            body: Bun.file(wav),
            signal: signal === undefined ? late : AbortSignal.any([signal, late]),
          });
          if (!response.ok) return response;
          await Bun.write(partial, response);
          await fs.promises.rename(partial, out);
          return response;
        })().catch((error: unknown) => {
          if (signal?.aborted === true) throw error;
          const why = late.aborted ? `no answer in ${Math.round(within / 1000)} s` : diag.messageOf(error);
          if (attempt >= 2) throw new Error(`${relay.UNREACHABLE}: ${why}`);
          return null;
        });
        if (answer?.ok === true) return;
        // Busy (too many at once) or the relay's gateway: sent again after a wait.
        if (answer !== null && (![429, 502, 503, 504].includes(answer.status) || attempt >= 2)) {
          const said = await answer.text().catch(() => "");
          let reason = said.slice(0, 300);
          try {
            reason = (JSON.parse(said) as { error?: string }).error ?? reason;
          } catch {
            // Not JSON: its first words.
          }
          throw new Error(`music removal was refused (${answer.status}): ${reason}`);
        }
        await Bun.sleep(answer?.status === 429 ? isolateTiming.busyMs : 2000 * (attempt + 1));
      }
    });
  } finally {
    await fs.promises.rm(wav, { force: true });
    await fs.promises.rm(partial, { force: true });
  }
  return { file: out, sent: to - from };
}

/** One removal per source at a time, whoever asks (the agent, MCP, two projects): they share its pieces and its folder. */
const cleaning = new Map<string, Promise<unknown>>();
async function oneAtATime<T>(key: string, work: () => Promise<T>): Promise<T> {
  const ahead = cleaning.get(key) ?? Promise.resolve();
  const mine = ahead.catch(() => undefined).then(work);
  const held = mine.catch(() => undefined);
  cleaning.set(key, held);
  try {
    return await mine;
  } finally {
    if (cleaning.get(key) === held) cleaning.delete(key);
  }
}

/** A stretch of a cleaned piece to lay in: `from`–`to` of the source, read from `at` seconds into the piece's file. */
export interface Laid {
  file: string;
  from: number;
  to: number;
  at: number;
}

/**
 * The new pieces, cut to what isn't cleaned yet: a piece grown to ElevenLabs'
 * least length can reach into stretches cleaned before, where the cleaned file
 * already has sound, and the mix only adds. Everywhere else the file is
 * silence, so laying a piece there replaces nothing and doubles nothing.
 */
export function layout(pieces: readonly { file: string; from: number; to: number }[], had: readonly Stretch[]): Laid[] {
  return pieces.flatMap((piece) => gaps([[piece.from, piece.to]], had).map(([from, to]): Laid => ({ file: piece.file, from, to, at: from - piece.from })));
}

/** The cleaned file: what was cleaned before, with the new stretches laid in at their times, by the sample; silence elsewhere. */
export async function buildFile(givenBase: string | RemovalInput | null, pieces: readonly Laid[], length: number, out: string, signal?: AbortSignal): Promise<void> {
  const base = typeof givenBase === "string" || givenBase === null ? (givenBase === null ? null : { path: givenBase }) : givenBase;
  const format = "aformat=sample_fmts=fltp:sample_rates=44100:channel_layouts=mono";
  const sample = (time: number) => Math.round(time * 44100);
  const command = (basePath: string | null): string[] => {
    const inputs = basePath === null ? ["-f", "lavfi", "-t", seconds(length), "-i", "anullsrc=r=44100:cl=mono"] : ["-i", basePath];
    for (const piece of pieces) inputs.push("-i", piece.file);
    const laid = pieces.map((piece, index) => {
      const start = sample(piece.at);
      const count = sample(piece.to) - sample(piece.from);
      return `[${index + 1}:a]${format},atrim=start_sample=${start}:end_sample=${start + count},asetpts=PTS-STARTPTS,adelay=${sample(piece.from)}S:all=1[p${index}]`;
    });
    const graph = [`[0:a]${format}[base]`, ...laid, `[base]${pieces.map((_, index) => `[p${index}]`).join("")}amix=inputs=${pieces.length + 1}:normalize=0:duration=first[out]`].join(";");
    return [ffmpeg(), "-nostdin", "-v", "error", "-y", ...inputs, "-filter_complex", graph, "-map", "[out]", "-t", seconds(length), "-c:a", "flac", out];
  };
  const options = { background: true, ...(signal === undefined ? {} : { signal }) };
  if (base === null) {
    await run(command(null), options);
    return;
  }
  try {
    await run(command(base.path), options);
  } catch (first) {
    if (!accessRefused(first)) throw first;
    if (base.refresh === undefined) throw refusedInput(base, false);
    const fresh = await base.refresh();
    try {
      await run(command(fresh), options);
    } catch (second) {
      if (accessRefused(second)) throw refusedInput(base, true);
      throw second;
    }
  }
}

/** Seconds from–to (either open) as the frames that cover them; an empty or reversed span is refused before it's rounded. */
export function spanFrames(rate: number, from: number | null, to: number | null): [number, number] {
  if (to !== null && !(to > (from ?? 0))) throw new Error("end must be after start");
  return [from === null ? 0 : Math.floor(from * rate), to === null ? Number.MAX_SAFE_INTEGER : Math.ceil(to * rate)];
}

/** Cleans the sounds in a span of the edit (all of it by default). Only what isn't cleaned yet is paid for. */
export async function removeMusic(app: App, id: string, from: number | null, to: number | null, signal?: AbortSignal): Promise<Record<string, unknown>> {
  const live = app.store.get(id);
  if (live === null) throw new Error("no such project");
  const [asked, until] = spanFrames(fpsOf(live.project), from, to);
  const cleanable = cleanableIn(live.project);
  const first = from === null ? asked : outOfFades(live.project, asked, "start", cleanable);
  const last = to === null ? until : outOfFades(live.project, until, "end", cleanable);
  const groups = soundsToClean(live.project, first, last);
  const sided = oneSidedIn(live.project, first, last);
  if (groups.size === 0) throw new Error(sided > 0 ? "the footage sound there plays one side of its source (left or right), which music removal can't keep apart" : "there's no footage sound in that span");
  // A sound shorter than a request can be (a shutter's 0.2 s, imported rather than from the library) has no
  // dialogue to clean: left as it is, never the error that failed the whole call after every footage was cleaned
  // (Woman Swears, Nov 30).
  const short = [...groups.keys()].flatMap((one) => {
    const source = mediaOf(live.project, one);
    return source !== undefined && source.duration < LEAST_SECONDS ? [source] : [];
  });
  for (const source of short) groups.delete(source.id);
  if (groups.size === 0) throw new Error(`the only sound there is shorter than ${LEAST_SECONDS} s (${short.map((one) => one.name).join(", ")}): too short to have music taken out`);
  let paidSeconds = 0;
  let moved = 0;
  for (const originalId of groups.keys()) {
    const source = mediaOf(live.project, originalId);
    if (source === undefined) continue;
    const key = new Bun.CryptoHasher("sha256").update(source.cloud?.source ?? source.path).digest("hex").slice(0, 24);
    const [sent, changed] = await oneAtATime(key, () => cleanSource(app, id, originalId, key, first, last, signal));
    paidSeconds += sent;
    moved += changed;
  }
  return {
    sounds_cleaned: moved,
    seconds_sent: Math.round(paidSeconds * 10) / 10,
    cost_usd: Math.round((paidSeconds / 60) * 0.12 * 100) / 100,
    then: "Listen back. Where the team hears a word lost, use bring_back_sound at that moment.",
    ...(short.length > 0 ? { left_as_they_are: short.map((one) => one.name), too_short: `under ${LEAST_SECONDS} s, with no dialogue to clean` } : {}),
    ...(sided > 0 ? { left_with_music: sided, why: "they play one side of their source (left or right): cleaning makes one channel, which would bring back the side left out" } : {}),
  };
}

/** The old cleaned copy `from` gone for the new one `to`: everything that named it names the new one (its sounds, a waveform drawn from it). */
export function replaceCleaned(project: Project, from: string, to: string): void {
  for (const clip of project.clips) if ("media" in clip && clip.media === from) clip.media = to;
  project.media = project.media.filter((one) => one.id !== from);
}

/** What music removal reads for `media`: a whole copy here when this Mac still has one, else a fresh cloud link that can be signed again on a 403. */
async function removalInput(app: App, media: Media): Promise<RemovalInput> {
  if (isFile(media.path)) return { path: media.path, name: media.name };
  const keys = [...new Set([media.cloud?.original, media.cloud?.proxy].filter((key): key is string => typeof key === "string" && cloud.validKey(key)))];
  if (keys.length > 0) {
    const cache = app.store.cacheDir();
    const cloudMedia = await import("./cloud_media.ts");
    const original = media.cloud?.original;
    if (typeof original === "string" && cloud.validKey(original)) {
      const here = cloudMedia.localOriginal(cache, original, true);
      if (here !== null) return { path: here, name: media.name };
    }
    for (const key of keys) {
      const copy = cloudMedia.localPath(cache, key);
      if (isFile(copy)) return { path: copy, name: media.name };
    }
    const refresh = () => cloudMedia.originalInput(cache, media);
    const path = await refresh();
    if (path !== media.path || isFile(path)) return { path, refresh, name: media.name };
  }
  return { path: await app.media.analysisInput(media.path), name: media.name };
}

/** One source's sounds in frames first–last cleaned, read afresh once it's this one's turn: seconds sent and sounds moved. */
async function cleanSource(app: App, id: string, originalId: string, key: string, first: number, last: number, signal?: AbortSignal): Promise<[number, number]> {
  const project = app.store.get(id)?.project;
  const original = project === undefined ? undefined : mediaOf(project, originalId);
  if (project === undefined || original === undefined) return [0, 0];
  // Chosen now, not when asked: a removal just before this one may have cut or moved them.
  const sounds = soundsToClean(project, first, last).get(originalId) ?? [];
  const before = cleanedOf(project, originalId);
  const had = before === undefined ? [] : (cleanedInfo(before)?.stretches ?? []);
  const wanted = merged(
    sounds.map((clip): Stretch => {
      const [start, end] = playedIn(project, clip, first, last);
      return [Math.max(0, start - HANDLE), Math.min(original.duration, end + HANDLE)];
    }),
  );
  const need = missing(wanted, had);
  let paidSeconds = 0;
  let cleanedId = before?.id;
  let stretches = had;
  if (need.length > 0) {
    // Its words first: the cleaned file shares them, so nothing is heard twice.
    await transcriptOf(app, original, project);
    const dir = join(app.store.cacheDir(), "music-removed", key);
    await fs.promises.mkdir(dir, { recursive: true });
    const input = await removalInput(app, original);
    const sent = requests(need, original.duration);
    // A few at once, in their order.
    const pieces: { file: string; from: number; to: number }[] = new Array(sent.length);
    let next = 0;
    // One failed: no more are sent (those done stay on disk for the next try).
    let failed = false;
    await Promise.all(
      Array.from({ length: Math.min(AT_ONCE, sent.length) }, async () => {
        while (next < sent.length && !failed) {
          const at = next++;
          const piece = sent[at]!;
          const { file, sent: seconds } = await isolatedPiece(input, dir, piece, signal).catch((error: unknown) => {
            failed = true;
            throw error;
          });
          pieces[at] = { file, from: piece[0], to: piece[1] };
          paidSeconds += seconds;
        }
      }),
    );
    const folder = join(app.store.uploadsDir(id), "music-removed");
    await fs.promises.mkdir(folder, { recursive: true });
    const out = join(folder, `${original.name.replace(/\.[^.]+$/u, "").replaceAll("/", "-")} (music removed ${Date.now()}).flac`);
    const base = before === undefined ? null : await removalInput(app, before);
    await buildFile(base, layout(pieces, had), original.duration, out, signal);
    const words = app.media.paths(fs.realpathSync(out)).transcript;
    await fs.promises.mkdir(parent(words) ?? dir, { recursive: true });
    await fs.promises.copyFile(app.media.paths(original.path).transcript, words);
    const [, added, errors] = await importPaths(app, id, [out], false, "voice");
    cleanedId = added[0];
    if (cleanedId === undefined) throw new Error(`Couldn't bring in the cleaned sound: ${errors.join("; ")}`);
    stretches = merged([...had, ...sent]);
    await fs.promises.rm(dir, { recursive: true, force: true });
  }
  if (cleanedId === undefined) return [paidSeconds, 0];
  const newId = cleanedId;
  const ids = sounds.map((clip) => clip.id);
  const [, changed] = await app.store.update(id, "agent", (draft) => {
    const media = mediaOf(draft, newId);
    if (media === undefined) throw new Error("the cleaned sound went missing");
    // Its own marker replaced; any other (a word kept unmuted) stays.
    // Read here, not before the isolation: a bring-back meanwhile may have kept a seam's crossfade on it.
    const current = before === undefined ? undefined : mediaOf(draft, before.id);
    const seams = current === undefined ? undefined : cleanedInfo(current)?.seams;
    media.markers = [...(media.markers ?? []).filter((marker) => marker.name !== MARK), cleanedMarker({ of: originalId, stretches, ...(seams === undefined ? {} : { seams }) })];
    if (before !== undefined && newId !== before.id) replaceCleaned(draft, before.id, newId);
    return moveToCleaned(draft, ids, originalId, newId, stretches, first, last);
  });
  return [paidSeconds, changed];
}

/** A free id for a part cut off `id`: `<the take's first id>~<n>`. */
function partId(project: Project, id: string): string {
  const take = id.split("~")[0]!;
  for (let n = 1; ; n++) {
    const candidate = `${take}~${n}`;
    if (!project.clips.some((clip) => clip.id === candidate || clip.link === candidate) && !project.tracks.some((track) => track.id === candidate) && !project.media.some((media) => media.id === candidate)) return candidate;
  }
}

/** What a cut at `frame` through `clip` cuts (splitLinked): it, what's linked to it and what follows it, all crossing the frame. */
function cutWith(project: Project, clip: Clip, frame: number): Clip[] {
  const crosses = (one: Clip) => one.start < frame && clipEnd(one) > frame;
  const group: Clip[] = [];
  const add = (one: Clip) => {
    if (group.includes(one)) return;
    group.push(one);
    for (const other of project.clips) {
      if (!crosses(other)) continue;
      if ((one.link !== undefined && other.link === one.link) || other.parent === one.id) add(other);
    }
  };
  if (crosses(clip)) add(clip);
  return group;
}

/**
 * The razor at `frame` through a clip, whatever's linked to it and whatever
 * follows it (an overlay parented to it), as the timeline's split does: each
 * part after the cut follows the part it's on.
 */
function splitLinked(project: Project, clip: Clip, frame: number): void {
  const group = cutWith(project, clip, frame);
  if (group.length === 0) return;
  const rate = fpsOf(project);
  const links = new Map<string, string>();
  const halves = new Map<string, string>();
  for (const one of group) {
    const offset = frame - one.start;
    const right = structuredClone(one);
    // Named after the clip it's cut from (<id>~<n>): the engine shakes and glitches a take by its first id, so the picture moves on as it did.
    right.id = partId(project, one.id);
    right.start = frame;
    right.duration = one.duration - offset;
    right.fade_in = 0;
    // A split's halves play straight on: no crossfade between them.
    if (right.type === "audio") delete right.crossfade;
    if (one.link !== undefined) {
      if (!links.has(one.link)) links.set(one.link, freshId(project, "l"));
      right.link = links.get(one.link)!;
    }
    if (right.type === "video" || right.type === "audio") right.source_in += (offset / rate) * right.speed;
    for (const keys of Object.values(right.keyframes ?? {})) for (const key of keys) key.frame -= offset;
    // Words said so far stay up: their times count from the clip's start (a word before it shows from the first frame).
    if (right.type === "text" && (right.animation.preset === "words" || right.animation.preset === "word")) right.word_times = wordTimes(right).map((time) => time - offset);
    // An entrance (fade, rise, pop, typewriter…) is the left part's: the right part is already up, not brought in again.
    else if (right.type === "text" && right.animation.preset !== "none") right.animation = { ...right.animation, preset: "none" };
    one.duration = offset;
    one.fade_out = 0;
    project.clips.push(right);
    halves.set(one.id, right.id);
  }
  for (const one of project.clips) {
    if (one.parent !== undefined && halves.has(one.parent) && one.start >= frame) one.parent = halves.get(one.parent)!;
  }
}

/** When each word of a text clip appears (frames from its start), as the engine reads them: its own times, then one per `stagger`. */
function wordTimes(clip: Extract<Clip, { type: "text" }>): number[] {
  const words = clip.text.split(/\s+/u).filter((word) => word.length > 0).length;
  const given = clip.word_times ?? [];
  return Array.from({ length: Math.max(words, given.length) }, (_, index) => given[index] ?? index * Math.max(clip.animation.stagger, 0));
}

/** Whether `after` plays on from `before` in the same source (a split, not a real cut). */
function continues(project: Project, before: AudioClip, after: AudioClip): boolean {
  if (before.track !== after.track || clipEnd(before) !== after.start || before.speed !== after.speed) return false;
  return Math.abs(sourceRange(project, before)[1] - after.source_in) < 0.5 / fpsOf(project);
}

/** What differs between the two halves of a split: everything else (a level, a side, a crop, a look) must match to join them. */
const SEAM_FIELDS = new Set(["id", "start", "duration", "link", "source_in", "fade_in", "fade_out", "keyframes", "room", "crossfade", "word_times"]);
const playback = (clip: Clip) => stableStringify(Object.fromEntries(Object.entries(clip).filter(([key]) => !SEAM_FIELDS.has(key))));

/** Whether `after` is the same take carrying on from `before`, nothing to tell them apart at the seam. */
function sameTake(project: Project, before: Clip, after: Clip): boolean {
  // Parts of one clip only (partId): two clips the person cut apart shake and glitch apart (the engine seeds by take), so stay apart.
  if (before.id.split("~")[0] !== after.id.split("~")[0]) return false;
  // A text's right part had its entrance taken off by the split (splitLinked): the same text.
  const entered = before.type === "text" && after.type === "text" && after.animation.preset === "none" && before.animation.preset !== "words" && before.animation.preset !== "word" ? { ...after, animation: before.animation } : after;
  if (clipEnd(before) !== after.start || before.fade_out !== 0 || after.fade_in !== 0 || before.type !== after.type || playback(before) !== playback(entered)) return false;
  // Footage plays on in its source; anything else (an overlay) has no source to follow.
  if (
    (before.type === "video" || before.type === "audio") &&
    (after.type === "video" || after.type === "audio") &&
    Math.abs(before.source_in + (before.duration / fpsOf(project)) * before.speed - after.source_in) >= 0.5 / fpsOf(project)
  )
    return false;
  if (after.type === "audio" && (after.crossfade ?? 0) !== 0) return false;
  // A split leaves the words' times shifted back on the right, as its keys.
  if (before.type === "text" && after.type === "text") {
    const same = (a: number[], b: number[]) => a.length === b.length && a.every((time, index) => Math.abs(time - b[index]! - before.duration) < 1e-6);
    const words = before.animation.preset === "words" || before.animation.preset === "word";
    // Times only the words presets read are shifted by a split; any others are left as they were.
    if (words ? !same(wordTimes(before), wordTimes(after)) : JSON.stringify(before.word_times ?? []) !== JSON.stringify(after.word_times ?? [])) return false;
  }
  // A split leaves both halves the same keys, the right one's shifted back.
  const shifted = Object.fromEntries(Object.entries(after.keyframes ?? {}).map(([param, keys]) => [param, keys.map((key) => ({ ...key, frame: key.frame + before.duration }))]));
  return JSON.stringify(shifted) === JSON.stringify(before.keyframes ?? {});
}

/**
 * `left` and `right`, butted at a cut, joined again with whatever's linked to
 * each, when every pair is the same take (sameTake): what's after the cut
 * then follows the joined clip. Returns the ids kept, or null if they differ.
 */
function joinAcross(project: Project, left: Clip, right: Clip): string[] | null {
  const lefts = left.link === undefined ? [left] : project.clips.filter((clip) => clip.link === left.link);
  const rights = right.link === undefined ? [right] : project.clips.filter((clip) => clip.link === right.link);
  if (lefts.length !== rights.length) return null;
  const pairs = lefts.map((one) => [one, rights.find((other) => other.track === one.track)] as const);
  if (!pairs.every(([one, other]) => other !== undefined && sameTake(project, one, other))) return null;
  const gone = new Map<string, string>();
  for (const [one, other] of pairs) {
    one.duration += other!.duration;
    one.fade_out = other!.fade_out;
    gone.set(other!.id, one.id);
  }
  project.clips = project.clips.filter((clip) => !gone.has(clip.id));
  for (const clip of project.clips) if (clip.parent !== undefined && gone.has(clip.parent)) clip.parent = gone.get(clip.parent)!;
  return [...gone.values()];
}

/** The cut at `frame` taken out again where picture and sound both carry straight on, so tweaks leave no stray cuts. */
function rejoinAt(project: Project, frame: number): void {
  for (const right of project.clips.filter((clip): clip is AudioClip => clip.type === "audio" && clip.start === frame)) {
    if (!project.clips.includes(right)) continue;
    const left = project.clips.find((clip) => clip.type === "audio" && clip.track === right.track && clipEnd(clip) === frame);
    if (left === undefined) continue;
    const kept = joinAcross(project, left, right);
    if (kept !== null) rejoinFollowers(project, frame, new Set(kept));
  }
}

/** What follows rejoined footage (an overlay parented to it, and what's linked to that), cut at `frame` with it, joined again where nothing tells the parts apart. */
function rejoinFollowers(project: Project, frame: number, parents: Set<string>): void {
  const joined = new Set<string>();
  for (const right of project.clips.filter((clip) => clip.start === frame && clip.parent !== undefined && parents.has(clip.parent))) {
    if (!project.clips.includes(right)) continue;
    const left = project.clips.find((clip) => clip !== right && clip.track === right.track && clipEnd(clip) === frame && clip.parent === right.parent);
    if (left === undefined) continue;
    for (const id of joinAcross(project, left, right) ?? []) joined.add(id);
  }
  if (joined.size > 0) rejoinFollowers(project, frame, joined);
}

const audioAt = (project: Project, track: string, test: (clip: AudioClip) => boolean) =>
  project.clips.find((clip): clip is AudioClip => clip.type === "audio" && clip.track === track && test(clip));

function originalOfPiece(project: Project, clip: AudioClip): Media | undefined {
  return isOriginalPiece(clip) ? cleanedOf(project, clip.media) : undefined;
}

/** A seam is the clip that starts it: its id stays as the timeline moves (a frame wouldn't). */
const seamKey = (clip: Clip) => clip.id;

/** The seams a brought-back piece set, and what they had before, kept on the cleaned file (Cleaned.seams). */
function seamsOf(media: Media): Record<string, number> {
  return { ...cleanedInfo(media)?.seams };
}
function setSeams(media: Media, seams: Record<string, number>): void {
  const info = cleanedInfo(media);
  if (info === null) return;
  const { seams: _, ...rest } = info;
  const marker = cleanedMarker(Object.keys(seams).length === 0 ? rest : { ...rest, seams });
  media.markers = (media.markers ?? []).map((one) => (one.name === MARK ? marker : one));
}

/**
 * Frames from–to play the original sound, crossfading in and out over `fade`
 * frames. Any brought-back piece touching that span is replaced by it, so
 * asking again with other times makes it longer or shorter. `undo`: the span
 * goes back to the cleaned sound.
 */
export function applyBringBack(project: Project, asked: number, until: number, fade: number, undo: boolean): { pieces: number; undone: number; from: number; to: number } {
  if (!(until > asked)) throw new Error("end must be after start");
  // What's cut: cleaned sound, and the brought-back pieces this replaces (undone first, then cut again).
  const cleanedSound = (clip: Clip) => clip.type === "audio" && (cleanedInfo(mediaOf(project, clip.media) ?? { markers: [] }) !== null || originalOfPiece(project, clip) !== undefined);
  const from = undo ? asked : outOfFades(project, asked, "start", cleanedSound);
  const to = undo ? until : outOfFades(project, until, "end", cleanedSound);
  let undone = 0;
  const seams = new Set<number>();
  for (const clip of project.clips) {
    if (clip.type !== "audio" || clipEnd(clip) <= from || clip.start >= to) continue;
    const cleaned = originalOfPiece(project, clip);
    if (cleaned === undefined) continue;
    seams.add(clip.start).add(clipEnd(clip));
    // Each seam gets back the crossfade it had before the piece (none, where the piece's own split made it).
    const kept = seamsOf(cleaned);
    const restore = (one: AudioClip) => {
      const key = seamKey(one);
      if ((kept[key] ?? 0) === 0) delete one.crossfade;
      else one.crossfade = kept[key];
      delete kept[key];
    };
    const after = audioAt(project, clip.track, (one) => one.start === clipEnd(clip) && one.media === cleaned.id);
    if (after !== undefined) restore(after);
    restore(clip);
    setSeams(cleaned, kept);
    clip.media = cleaned.id;
    const name = withoutLabel(clip.name);
    if (name === undefined) delete clip.name;
    else clip.name = name;
    undone++;
  }
  for (const seam of seams) rejoinAt(project, seam);
  if (undo) return { pieces: 0, undone, from, to };
  const targets = project.clips.filter((clip): clip is AudioClip => {
    if (clip.type !== "audio" || clipEnd(clip) <= from || clip.start >= to) return false;
    const media = mediaOf(project, clip.media);
    return media !== undefined && cleanedInfo(media) !== null;
  });
  if (targets.length === 0) throw new Error("no cleaned sound plays there: remove_music first, or that moment is already the original");
  for (const clip of targets) {
    splitLinked(project, clip, from);
    const inside = clip.start >= from ? clip : project.clips.find((one): one is AudioClip => one.type === "audio" && one.track === clip.track && one.start === from && one.media === clip.media);
    if (inside !== undefined) splitLinked(project, inside, to);
  }
  const middles = project.clips.filter((clip): clip is AudioClip => {
    if (clip.type !== "audio" || clip.start < from || clipEnd(clip) > to) return false;
    const media = mediaOf(project, clip.media);
    return media !== undefined && cleanedInfo(media) !== null;
  });
  for (const clip of middles) {
    const cleanedId = clip.media;
    const original = cleanedInfo(mediaOf(project, cleanedId)!)!.of;
    const cleanedMedia = mediaOf(project, cleanedId)!;
    const before = audioAt(project, clip.track, (one) => clipEnd(one) === clip.start && one.media === cleanedId && continues(project, one, clip));
    const after = audioAt(project, clip.track, (one) => one.start === clipEnd(clip) && one.media === cleanedId);
    // What a seam had before is kept, so undo puts it back (a cut's own crossfade, a level change's).
    const kept = seamsOf(cleanedMedia);
    const set = (one: AudioClip, value: number) => {
      const key = seamKey(one);
      if (!(key in kept)) kept[key] = one.crossfade ?? 0;
      one.crossfade = value;
    };
    clip.media = original;
    clip.name = clip.name === undefined ? ORIGINAL_SOUND : `${ORIGINAL_SOUND} · ${clip.name}`;
    // Where the take carries on, the fade asked for; at a real cut, what the cut had.
    set(clip, before === undefined ? (clip.crossfade ?? 0) : Math.max(fade, clip.crossfade ?? 0));
    if (after !== undefined) set(after, continues(project, clip, after) ? Math.max(fade, after.crossfade ?? 0) : (after.crossfade ?? 0));
    setSeams(cleanedMedia, kept);
  }
  return { pieces: middles.length, undone, from, to };
}

/**
 * Whether a clip's look is shaped over its whole length, so no cut through it
 * leaves it as it was: an adjustment whose shake builds, hits or swells over
 * the clip, or whips through its middle (eval.rs shake_offset reads the clip's
 * own time and length). A steady wiggle only reads the timeline's time.
 */
function shapedOverItsLength(clip: Clip): boolean {
  if (clip.type !== "adjustment" || clip.shake === undefined) return false;
  // Resolved as the engine does (model.rs Shake::resolved): each number given, else the preset's ("none" gives none).
  const { preset } = clip.shake;
  const envelope = clip.shake.envelope ?? (preset === "impact" ? "hit" : "steady");
  const motion = clip.shake.motion ?? (preset === "vertical" || preset === "horizontal" ? "drop" : "wiggle");
  // The amount as it's animated (its "shake" keys), a wiggle's never below nothing (shake_offset).
  const amounts = [clip.shake.amount ?? SHAKE_AMOUNT[preset], ...(clip.keyframes?.shake ?? []).map((key) => key.value)];
  const moves = motion === "drop" ? amounts.some((one) => one !== 0) : amounts.some((one) => one > 0);
  const rotation = clip.shake.rotation ?? SHAKE_ROTATION[preset];
  if (!moves && Math.abs(rotation) <= 0) return false;
  return envelope !== "steady" || motion === "drop";
}

/** Each shake preset's amount and rotation (model.rs ShakePreset::settings). */
const SHAKE_AMOUNT = { none: 0, handheld: 8, vertical: 540, horizontal: 540, impact: 160, earthquake: 60 } as const;
const SHAKE_ROTATION = { none: 0, handheld: 0.4, vertical: 0, horizontal: 0, impact: 3, earthquake: 1.5 } as const;

/**
 * `frame` moved out of anything a cut there would change, the span made wider
 * (earlier for its start, later for its end): a fade (each part's fade only
 * starts at its own edge) or a clip shaped over its length (shapedOverItsLength:
 * past the whole clip). Only what's cut counts: the sounds `cuts` picks crossing
 * the frame, and what's linked to them or follows them (cutWith). Each move is
 * outward to a clip's edge, so it ends.
 */
export function outOfFades(project: Project, frame: number, side: "start" | "end", cuts: (clip: Clip) => boolean): number {
  let at = frame;
  for (;;) {
    const cut = project.clips.filter(cuts).flatMap((clip) => cutWith(project, clip, at));
    const shaped = cut.find(shapedOverItsLength);
    if (shaped !== undefined) {
      at = side === "start" ? shaped.start : clipEnd(shaped);
      continue;
    }
    const clip = cut.find((one) => (one.start < at && at < one.start + one.fade_in) || (clipEnd(one) - one.fade_out < at && at < clipEnd(one)));
    if (clip === undefined) return at;
    const inFadeIn = clip.start < at && at < clip.start + clip.fade_in;
    at = inFadeIn ? (side === "start" ? clip.start : clip.start + clip.fade_in) : side === "start" ? clipEnd(clip) - clip.fade_out : clipEnd(clip);
  }
}

/** `time` (a source second) moved out of any word it falls in, earlier for a start and later for an end. */
export function offWord(words: readonly Word[], time: number, side: "start" | "end"): number {
  // The word the edge is in first, then any whose guard it still falls in, until it's clear of them all.
  let at = time;
  for (let step = 0; step <= words.length; step++) {
    const word = words.find((one) => one.start < at && at < one.end) ?? words.find((one) => one.start - WORD_GUARD < at && at < one.end + WORD_GUARD);
    if (word === undefined) return at;
    const moved = side === "start" ? word.start - WORD_GUARD : word.end + WORD_GUARD;
    if (moved === at) return at;
    at = moved;
  }
  return at;
}

function edgeOffWord(app: App, project: Project, frame: number, side: "start" | "end"): number {
  const clip = project.clips.find((one): one is AudioClip => {
    if (one.type !== "audio" || one.start > frame || clipEnd(one) < frame) return false;
    const media = mediaOf(project, one.media);
    return media !== undefined && (cleanedInfo(media) !== null || isOriginalPiece(one));
  });
  if (clip === undefined) return frame;
  const media = mediaOf(project, clip.media)!;
  const words = cachedTranscript(app, media)?.words ?? [];
  const rate = fpsOf(project);
  const source = clip.source_in + ((frame - clip.start) / rate) * clip.speed;
  const moved = offWord(words, source, side);
  const out = clip.start + ((moved - clip.source_in) / clip.speed) * rate;
  return side === "start" ? Math.max(clip.start, Math.floor(out)) : Math.min(clipEnd(clip), Math.ceil(out));
}

const secondsArg = (value: unknown, name: string): number | null => {
  if (value === undefined || value === null) return null;
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) throw new Error(`${name} is seconds on the timeline`);
  return value;
};

registerTool("remove_music", async ({ app, args, projectId, signal }) => {
  const done = await diag.timeAsync("music", "remove music", () => removeMusic(app, projectId, secondsArg(args.start, "start"), secondsArg(args.end, "end"), signal));
  return text(stableStringify(done));
});

registerTool("bring_back_sound", async ({ app, args, projectId }) => {
  const start = secondsArg(args.start, "start");
  const end = secondsArg(args.end, "end");
  if (start === null || end === null) throw new Error("start and end are required (seconds on the timeline)");
  const fadeSeconds = secondsArg(args.fade, "fade");
  const undo = args.undo === true;
  const live = app.store.get(projectId);
  if (live === null) throw new Error("no such project");
  const rate = fpsOf(live.project);
  const from = undo ? Math.round(start * rate) : edgeOffWord(app, live.project, Math.round(start * rate), "start");
  const to = undo ? Math.round(end * rate) : edgeOffWord(app, live.project, Math.round(end * rate), "end");
  const fade = fadeSeconds === null ? FADE_FRAMES : Math.max(2, Math.round(fadeSeconds * rate));
  const [saved, { from: start_frame, to: end_frame, ...report }] = await app.store.update(projectId, "agent", (project) => applyBringBack(project, from, to, fade, undo));
  return text(stableStringify({ ...report, start: start_frame / rate, end: end_frame / rate, fade_frames: fade, rev: saved.rev }));
});
