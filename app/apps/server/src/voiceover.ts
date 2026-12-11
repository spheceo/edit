// Voice-overs for the script's cut-ins. The recordings read
// the cut-ins' text, so each cut-in's words are found in their transcripts and
// that stretch of audio is laid where the cut-in is. The cut-in is lengthened
// to it and everything after moves with it, so the timeline stays butted.

import { voiceOf } from "./channels.ts";
import * as fs from "node:fs";

import type { App } from "./app.ts";
import { parseTranscript, transcriptOf } from "./captions_core.ts";
import { clipFrom } from "./clips.ts";
import * as diag from "./diag.ts";
import { copyFile, ioMessage } from "./files.ts";
import * as footageLevels from "./footage_levels.ts";
import { isBug } from "./guard.ts";
import { importPaths } from "./import.ts";
import type { Clip, Media, Project, ScriptBlock, SpokenBy } from "./model.ts";
import { native } from "./native/index.ts";
import { addTrack, clipEnd, clipMedia, clipOf, cutTime, footageMedia, fps as fpsOf, freshId, insertTime, isSoundEffect, marksCut, mediaOf, trackOf } from "./project.ts";
import { fileName, join } from "./paths.ts";
import { f32Saved, isAlphanumeric, isWhitespace, jsonForSerde, round, splitWhitespace, toI64, trim } from "./rust.ts";
import * as seams from "./seams.ts";
import * as takeVoice from "./take_voice.ts";
import { caseNarration } from "./case_insertion.ts";
import { moveMarks } from "@edit/types/marks";
import type { Word } from "./transcribe.ts";
import { speakIn, type Take, type VoiceProject } from "./voice.ts";
import * as narrationHold from "./narration_hold.ts";

/** Lead-in kept before the first word and tail after the last (seconds). */
const LEAD = 0.12;
const TAIL = 0.3;
/**
 * The cut-in's picture before the narration starts and after it ends: where
 * speech runs on, the footage's cut falls between two words and can't leave
 * room (script.CUT_IN_PAD), and the narration came in on the next frame (JJ:
 * "the voiceover starts before the real sound audio is finished… doesn't
 * overlap at either end"); the transition into the cut-in lands before the
 * voice too ("we start the voiceover before we have actually had our visual
 * transition").
 */
export const NARRATION_ROOM = 0.25;
/** Share of a cut-in's words that must be heard for a stretch to count as reading it. */
const LEAST_MATCH = 0.5;

/** Waits (tests make them instant). */
export const timing = {
  sleep: (ms: number) => Bun.sleep(ms),
  now: () => performance.now(),
};

type Json = unknown;

/** The project as it is now (a copy to change in place). */
function replaceContents(target: Project, source: Project): void {
  for (const key of Object.keys(target) as (keyof Project)[]) delete target[key];
  Object.assign(target, source);
}

/**
 * Places voice-overs on the cut-ins: `media` (default: audio that isn't on the
 * timeline and isn't a sound effect). Placing again replaces what it placed.
 */
/** Edit's own stand-in voice's takes ("<project> (voice-over) - Cut-in 11.mp3"). */
const STAND_IN = /\(voice-over\) - Cut-in \d+/u;

export async function place(app: App, id: string, given: string[] | null, only?: Set<string>, expected?: Map<string, string>): Promise<Json> {
  const live = app.store.get(id);
  if (live === null) throw new Error("no such project");
  const project = live.project;
  let recordings: Media[];
  if (given !== null) {
    recordings = given.map((mediaId) => {
      const found = mediaOf(project, mediaId);
      if (found === undefined) throw new Error(`no media ${mediaId}`);
      return found;
    });
  } else {
    // Recordings not on the timeline yet, and the ones already placed (to place again).
    const placed = placedVoiceovers(project);
    recordings = project.media.filter(
      (media) =>
        media.kind === "audio" &&
        !isSoundEffect(media) &&
        (placed.includes(media.id) || !project.clips.some((clip) => clipMedia(clip) === media.id)),
    );
    // Edit's own stand-in takes read the script word for word, so they'd
    // always win the match: with the team's recording there, they stand
    // aside and the recording is placed everywhere it reads.
    const real = recordings.filter((media) => !STAND_IN.test(media.name));
    if (real.length > 0) recordings = real;
  }
  if (recordings.length === 0) throw new Error("no voice-over recordings: import the audio first");
  const heard: [string, Word[]][] = [];
  for (const media of recordings) heard.push([media.id, await transcript(app, media)]);

  const [, report] = await app.store.update(id, "agent", (project) => {
    const fps = fpsOf(project);
    const blocks = structuredClone(project.script?.blocks ?? []);
    // What it placed before goes where it places again; the cut-ins keep the
    // length they were given. Recordings named by hand (`given`) replace only
    // the cut-ins they read: the others keep their voice-overs.
    const previous = new Map<number, string>();
    blocks.forEach((block, index) => {
      if (block.kind === "narration" && block.voiceover !== undefined && block.voiceover !== null) previous.set(index, block.voiceover);
    });
    const before = project.clips.find((clip) => [...previous.values()].includes(clip.id))?.track;
    // A voice polished in this edit (voice_polish) stays polished in the takes placed after it.
    const polish = project.clips.find((clip) => clip.type === "audio" && clip.voice !== undefined && isVoiceover(project, clip));
    const voice = polish?.type === "audio" ? polish.voice : undefined;
    const track = before !== undefined && trackOf(project, before) !== undefined ? before : addTrack(project, "audio");
    const drop = (index: number) => {
      const old = previous.get(index);
      if (old !== undefined) project.clips = project.clips.filter((clip) => clip.id !== old);
    };

    const report: Json[] = [];
    const voiceovers = new Map<number, string>();
    // Check the recovery snapshot once, before placing the first line ripples
    // later placeholders. Re-checking after each ripple would skip those lines.
    const permitted = expected === undefined ? only : new Set(narrationRecovery(project)
      .flatMap((line) => line.state === "missing" && line.clip &&
        expected.get(line.clip) === narrationSnapshot(project, line.clip) ? [line.clip] : []));
    const [matches, byOrder] = readings(blocks, heard);
    blocks.forEach((block, index) => {
      if (block.kind === "narration" && permitted && (!block.clip || !permitted.has(block.clip))) {
        const kept = previous.get(index);
        if (kept && clipOf(project, kept)) voiceovers.set(index, kept);
        return;
      }
      if (block.kind !== "narration" || block.clip === undefined || block.clip === null) return;
      const found = clipOf(project, block.clip);
      if (found === undefined) return;
      const card = structuredClone(found);
      const wanted = wordsOf(block.text);
      const best = matches.get(index) ?? null;
      const preview = splitWhitespace(block.text).slice(0, 8).join(" ");
      const missing = { cut_in: preview, placed: false, why: "its words weren't found in the recordings" };
      const prior = previous.get(index);
      const priorClip = prior === undefined ? undefined : clipOf(project, prior);
      const standIn = priorClip !== undefined && STAND_IN.test(mediaOf(project, clipMedia(priorClip) ?? "")?.name ?? "");
      // A cut-in no recording reads keeps the stand-in it had, never silence.
      const kept = given !== null || standIn ? prior : undefined;
      const unread = () => {
        if (kept !== undefined && clipOf(project, kept) !== undefined) {
          voiceovers.set(index, kept);
          report.push({ cut_in: preview, kept, why: standIn ? "the recording doesn't read it: it stays on the stand-in voice" : "the recordings given don't read it: its voice-over stays" });
        } else {
          drop(index);
          report.push(missing);
        }
      };
      if (best === null) {
        unread();
        return;
      }
      const [media, words, aligned] = best;
      const match = byOrder.has(index) ? aligned : widen(wanted, words.map((word) => normalize(word.text)), aligned);
      // Breathing room, without reaching into the words around it.
      const first = words[match.first];
      const last = words[match.last];
      if (first === undefined || last === undefined) {
        unread();
        return;
      }
      const ending = match.first > 0 ? words[match.first - 1]?.end : undefined;
      const starting = words[match.last + 1]?.start;
      const from = Math.max(first.start - LEAD, ending === undefined ? 0 : (ending + first.start) / 2, 0);
      const recording = recordings.find((item) => item.id === media)!;
      const to = Math.min(recording.duration, last.end + TAIL, starting === undefined ? Number.MAX_VALUE : (last.end + starting) / 2);
      // A transcript can end at the file's edge. Keep only whole frames that
      // exist; adding the trailing pause used to extend narration into silence.
      const available = Math.floor((recording.duration - from) * fps + 1e-7);
      if (available < 1) {
        unread();
        return;
      }
      const length = Math.min(available, Math.trunc(Math.max(round((to - from) * fps), 1)));
      drop(index);

      // The cut-in (and its words) takes the voice-over's length and a breath either side; what follows moves.
      const room = Math.round(NARRATION_ROOM * fps);
      const spans = length + 2 * room;
      const delta = spans - card.duration;
      const oldEnd = clipEnd(card);
      if (only) {
        for (const segment of project.segments ?? []) {
          if (segment.start >= oldEnd) segment.start += delta;
          if (segment.end >= oldEnd) segment.end += delta;
        }
        // The in and out points, markers and stretches marked to export (one ending on the cut-in takes its new length).
        moveMarks(project, oldEnd, delta);
      }
      for (const other of project.clips) {
        const partner = other.id === card.id || (card.link !== undefined && card.link !== null && other.link === card.link);
        if (partner) other.duration = spans;
        else if (other.start >= oldEnd || (other.start > card.start && marksCut(other, oldEnd))) other.start += delta;
      }
      const clipId = freshId(project, "c");
      project.clips.push(
        clipFrom({
          id: clipId,
          track,
          start: card.start + room,
          duration: length,
          color: "green",
          name: "Voice-over",
          type: "audio",
          media,
          source_in: from,
          speed: 1,
          volume_db: 0,
          ...(voice !== undefined ? { voice } : {}),
        }),
      );
      voiceovers.set(index, clipId);
      report.push({
        at_seconds: card.start / fps,
        clip: clipId,
        cut_in: preview,
        cut_in_frames_longer: delta,
        heard: `${first.text} … ${last.text}`,
        media,
        placed: true,
        seconds: round((length / fps) * 100) / 100,
        words_matched: byOrder.has(index) ? "by order: the recording between the readings either side" : `${match.matched}/${wanted.length}`,
      });
    });
    project.script?.blocks.forEach((block, index) => {
      if (block.kind !== "narration") return;
      const placedClip = voiceovers.get(index);
      if (placedClip === undefined) delete block.voiceover;
      else block.voiceover = placedClip;
    });
    return report;
  });
  // Voice-overs sit at the footage's loudness, so the narration is as loud as what's said on screen.
  const placedClips = (report as { clip?: unknown }[]).flatMap((entry) => (typeof entry.clip === "string" ? [entry.clip] : []));
  const now = app.store.get(id);
  if (now === null) throw new Error("project vanished");
  let gains: [string, number][] = [];
  try {
    const target = await seams.library.footageLoudness(now.project);
    for (const clipId of placedClips) {
      const clip = clipOf(now.project, clipId);
      if (clip === undefined) continue;
      try {
        gains.push([clipId, await seams.library.gainTo(now.project, clip, target)]);
      } catch (error) {
        if (isBug(error)) throw error;
      }
    }
  } catch (error) {
    if (isBug(error)) throw error;
    gains = [];
  }
  await app.store.update(id, "agent", (project) => {
    for (const [clipId, gain] of gains) {
      const clip = project.clips.find((own) => own.id === clipId);
      if (clip?.type === "audio") clip.volume_db = f32Saved(gain);
    }
  });
  // And the footage's speech at theirs: a quiet interrogation room played 15 LU
  // under the narration ("increase the audio of the footage to … match the
  // sort of average volume for the voiceover"). Gains already set are kept.
  try {
    const placed = app.store.get(id);
    if (placed !== null && gains.length > 0) {
      const { levels } = await footageLevels.levelFootage(app, placed.project, undefined, true);
      await footageLevels.apply(app, id, levels, "agent");
    }
  } catch (error) {
    if (isBug(error)) throw error;
    diag.warn("voiceover", `footage not levelled to the voice-overs: ${diag.messageOf(error)}`);
  }
  return report;
}

/**
 * Speaks the script's cut-ins with the house voice (ElevenLabs) and lays the
 * takes on them: the last step of a script import. A voice-over an earlier run
 * left half spoken carries on instead of starting again.
 */
export async function generate(app: App, id: string, missingOnly = false): Promise<Json> {
  // A hold never pays for voice, whoever reaches this (an import, a reset, the agent). The agent's
  // generate_voiceover drafts the lines and clears the hold only once a later turn approves them (#133).
  const current = app.store.get(id);
  if (current !== null ? narrationHold.heldFor(app.store.home, current.project) !== null : narrationHold.held(app.store.home, id)) return { media: [], narration_held: true };
  if (missingOnly) {
    let active = recoveries.get(app);
    if (!active) { active = new Map(); recoveries.set(app, active); }
    const running = active.get(id);
    if (running) return running;
    const work = generateMissing(app, id).finally(() => active!.delete(id));
    active.set(id, work);
    return work;
  }
  const live = app.store.get(id);
  if (live === null) throw new Error("no such project");
  const lines = seams.voice.narrationLines(live.project);
  if (lines.length === 0) return { media: [] };
  const name = `${live.project.name} (voice-over)`;
  const project = await forProject(app, live.project, name, lines);
  // One at a time, in order: each line carries on from the one before.
  for (const line of project.lines) {
    if (line.chosen === null) await app.voices.generate(project.id, line.id);
  }
  return send(app, project.id, id);
}

const recoveries = new WeakMap<App, Map<string, Promise<Json>>>();

/** Only untouched import placeholders may be resized automatically. A deleted
 * voice-over or redesigned cut-in is editorial intent, not an unfinished import. */
interface NarrationRecovery { cut_in: number; clip?: string; state: "placed" | "missing" | "review"; why?: string }
export function narrationRecovery(project: Project): NarrationRecovery[] {
  let number = 0;
  return (project.script?.blocks ?? []).flatMap((block): NarrationRecovery[] => {
    if (block.kind !== "narration" || !trim(block.text)) return [];
    const cut_in = ++number;
    const card = clipOf(project, block.clip ?? "");
    if (clipOf(project, block.voiceover ?? "")?.type === "audio") return [{ cut_in, clip: block.clip ?? undefined, state: "placed" as const }];
    const untouched = !block.voiceover && card?.type === "solid" && /^Cut-in \d+$/u.test(card.name ?? "") &&
      card.duration === round(seams.script.CUT_IN_SECONDS * fpsOf(project)) && card.link &&
      !trackOf(project, card.track)?.locked && card.fill.every((value, index) => value === (index === 3 ? 1 : 0)) &&
      project.clips.some((clip) => clip.type === "text" && clip.link === card.link && clip.text === block.text) &&
      !project.clips.some((clip) => clip.link === card.link && trackOf(project, clip.track)?.locked) &&
      !project.clips.some((clip) => clip.id !== card.id && clip.link !== card.link &&
        (trackOf(project, clip.track)?.kind === "video" || (clip.type === "audio" &&
          (isVoiceover(project, clip) || (footageMedia(project, clip)?.kind === "audio" && !isSoundEffect(mediaOf(project, clip.media)!))))) &&
        clip.start < clipEnd(card) && clipEnd(clip) > card.start);
    // One add_cut_in placed is meant to be voiced, whatever plays across it (a music bed lengthened over the new time).
    const added = !block.voiceover && card?.type === "solid" && (block.notes ?? []).includes("Added cut-in");
    return [{ cut_in, ...(card ? { clip: card.id } : {}), state: untouched || added ? "missing" as const : "review" as const,
      ...(!untouched && !added ? { why: "Removed or edited cut-in/voice-over: preserve it and inspect before changing." } : {}) }];
  });
}

function narrationSnapshot(project: Project, id: string): string {
  const card = clipOf(project, id);
  return JSON.stringify(project.clips.filter((clip) => clip.id === id || (card?.link && clip.link === card.link)));
}

async function generateMissing(app: App, id: string): Promise<Json> {
  const live = app.store.get(id);
  if (!live) throw new Error("no such project");
  const state = narrationRecovery(live.project);
  const targets = state.flatMap((line) => line.state === "missing" && line.clip ? [line.clip] : []);
  if (!targets.length) return { media: [], narration: state };
  const expected = new Map(targets.map((clip) => [clip, narrationSnapshot(live.project, clip)]));
  // Keep the full list so an interrupted import finds the same saved takes;
  // only unvoiced lines are spoken/imported/placed.
  const voice = await forProject(app, live.project, `${live.project.name} (voice-over)`, seams.voice.narrationLines(live.project));
  const numbers = new Set(state.filter((line) => line.state === "missing").map((line) => line.cut_in));
  const chosen = new Set(app.voices.chosenTakes(voice.id).map(([number]) => number));
  for (const [index, line] of voice.lines.entries()) if (numbers.has(index + 1) && !chosen.has(index + 1)) await app.voices.generate(voice.id, line.id);
  const done = await send(app, voice.id, id, targets, numbers, expected);
  return { result: done, narration: narrationRecovery(app.store.get(id)!.project) };
}

/** Speak only this inserted case, keeping all earlier takes and cut-ins. */
export async function generateCase(app: App, id: string, request: string): Promise<Json> {
  const live = app.store.get(id);
  if (!live) throw new Error("no such project");
  // An inserted case's lines wait for the same yes as the rest of the narration (#133).
  if (narrationHold.heldFor(app.store.home, live.project) !== null) return { media: [], narration_held: true };
  const blocks = caseNarration(live.project, request);
  if (!blocks.length) return { media: [] };
  const targets = blocks.flatMap((block) => block.clip ? [block.clip] : []);
  if (targets.length !== blocks.length) throw new Error("Lay out the new case's cut-ins before voicing them.");
  const voice = await forProject(app, live.project, `${live.project.name} (case ${request})`, blocks.map((block, index): [string, string | null] => [block.text, `Added case line ${index + 1}`]));
  for (const line of voice.lines) if (line.chosen === null) await app.voices.generate(voice.id, line.id);
  return send(app, voice.id, id, targets);
}

/**
 * Why takes didn't come in, each reason once: 36 takes refused for one reason are one line, not 36 with every
 * take's long name (Dec 5: a voice-over's banner covered the whole player while Edit's sign-in couldn't renew).
 */
export function whyNot(errors: readonly string[]): string {
  const reasons = [...new Set(errors.map((error) => error.replace(/^.*? couldn't go to the cloud: /su, "")))];
  return reasons.length === 0 ? "nothing came in" : reasons.join("; ");
}

/**
 * Puts a voice-over's chosen takes into video project `id` and lays them on its
 * cut-ins (matched by their words, as with any recorded voice-over).
 */
export async function send(app: App, voiceId: string, id: string, targets?: string[], numbers?: Set<number>, expected?: Map<string, string>): Promise<Json> {
  const voice = app.voices.get(voiceId);
  const takes = app.voices.chosenTakes(voiceId).filter(([number]) => numbers === undefined || numbers.has(number));
  if (takes.length === 0) throw new Error("No lines have a chosen take yet.");
  if (app.store.get(id) === null) throw new Error("no such project");
  const dir = join(app.store.uploadsDir(id), "voice-over");
  const paths: string[] = [];
  try {
    fs.mkdirSync(dir, { recursive: true });
    for (const [number, label, take] of takes) {
      const name = label ?? `Line ${number}`;
      const file = join(dir, `${voice.name.replaceAll("/", "-")} - ${name}.mp3`);
      copyFile(take, file);
      paths.push(file);
    }
  } catch (error) {
    throw new Error(ioMessage(error));
  }
  const [, added, errors] = await importPaths(app, id, paths, false, "voice");
  if (added.length === 0) throw new Error(`Couldn't import the takes: ${whyNot(errors)}`);
  try {
    const report = await diag.timeAsync("voice", "voice: place in a project", () => place(app, id, [...added], targets ? new Set(targets) : undefined, expected));
    if (errors.length === 0) voiced(app, id);
    return { media: added, report };
  } finally {
    // After placing, so the script's cut-ins that play them have them too; kept on the media even when placing failed.
    await keepVoices(app, id, voice, takes, paths, added).catch((error: unknown) => {
      if (isBug(error)) throw error;
      diag.warn("voice", `${id}: the takes' voices weren't kept: ${diag.messageOf(error)}`);
    });
  }
}

/**
 * Every take came in and was placed: a line the project's import kept that its voice-over failed, or waits (for the
 * cloud, for credit), is said done, so no banner outlives what it was about (Dec 5: "The voice-over couldn't be made"
 * stayed on a project's screen two hours after the cloud was back, and after its cut-ins were voiced another way).
 */
export function voiced(app: App, id: string): void {
  const line = app.scripts.get(id)?.after?.find((one) => one.step === "voiceover");
  if (line === undefined || (line.state !== "failed" && line.state !== "waiting")) return;
  app.scripts.set(app, id, (job) => {
    job.after = (job.after ?? []).map((one) => (one.step === "voiceover" ? { step: "voiceover", state: "done" } : one));
    // Its import waited only on this: done now (the job table's wake finds nothing left: script.ts `carryOn`).
    if (job.state === "waiting" && job.error === line.note) {
      job.state = "done";
      delete job.error;
      delete job.retry_at;
    }
  });
}

/**
 * Each take's voice on the media it became (take_voice.ts, #45): matched by its file's name, which `send` gave it and
 * the import keeps.
 */
async function keepVoices(app: App, id: string, voice: VoiceProject, takes: [number, string | null, string][], paths: string[], added: string[]): Promise<void> {
  const project = app.store.get(id)?.project;
  if (project === undefined) return;
  const named = new Map<string, Take>();
  takes.forEach(([number], index) => {
    const line = voice.lines[number - 1];
    const take = line?.takes.find((one) => one.id === line.chosen);
    if (take !== undefined) named.set(fileName(paths[index]!) ?? "", take);
  });
  const records = new Map<string, SpokenBy>();
  const names = new Map<string, string | null>();
  for (const mediaId of added) {
    const media = mediaOf(project, mediaId);
    const take = media === undefined ? undefined : named.get(media.name);
    if (take === undefined) continue;
    const voiceId = take.settings.voice_id ?? "";
    if (!names.has(voiceId)) names.set(voiceId, await takeVoice.voiceName(app, project, voiceId));
    records.set(mediaId, takeVoice.recordOf(take, names.get(voiceId) ?? null));
  }
  await takeVoice.keep(app, id, records, "agent");
}

/**
 * The voice a project's voice-overs are made in (channels.ts `voiceOf`), and whether it's its channel's narrator as
 * the channel says it here: only that one moves a voice-over made in another voice onto it (#45). A style's or the
 * house voice, or a channel not known here (offline, its read failed), leaves a voice-over in the voice it was made
 * in, or the one picked for it.
 */
async function narrator(project: Project): Promise<{ voice: string | null; channel: boolean }> {
  const voice = await voiceOf(project);
  return { voice, channel: voice !== null && takeVoice.channelVoice(project)?.id === voice };
}

/** Video project `project`'s voice-over of these lines (voice.ts `forProject`), speaking in its channel's narrator now when that's known here. */
async function forProject(app: App, project: Project, name: string, lines: [string, string | null][]): Promise<VoiceProject> {
  const wanted = await narrator(project);
  const voice = app.voices.forProject(name, project.id, lines, wanted.voice);
  if (wanted.channel && speakIn(voice, wanted.voice!)) app.voices.save(voice);
  return voice;
}

/** How far a new take may be sped or slowed to fit its cut-in (`revoice`). */
const REVOICE_SPEEDS: [number, number] = [0.85, 1.2];

/**
 * Speaks cut-in `cutIn` (1-based) again in the project's voice (`voiceOf`), with `text`
 * when given (a word fixed: "himself" → "herself"; a house word reworded so
 * the narration needn't be muted), and puts the new take in place of its
 * voice-over, played at the speed that fits the cut-in as it is, so nothing
 * else on the timeline moves. The script's cut-in text follows. With
 * `stretch` (a cut-in reworded in its script, which may now say more or less),
 * a take too far from the cut-in's length to fit by speed plays as it is and
 * the time at the cut-in's end opens or closes to it.
 */
export async function revoice(app: App, id: string, cutIn: number, text: string | null, stretch = false): Promise<Json> {
  const live = app.store.get(id);
  if (live === null) throw new Error("no such project");
  const blocks = (live.project.script?.blocks ?? []).filter((block) => block.kind === "narration");
  const block = blocks[cutIn - 1];
  if (block === undefined || block.kind !== "narration") throw new Error(`there's no cut-in ${cutIn} (the script has ${blocks.length})`);
  const clipId = block.voiceover ?? null;
  const placed = clipId === null ? undefined : clipOf(live.project, clipId);
  if (placed === undefined || placed.type !== "audio") throw new Error(`cut-in ${cutIn} has no voice-over placed yet: place_voiceovers first`);
  const words = trim(text ?? block.text);
  if (words === "") throw new Error("text is empty");
  const label = `Cut-in ${cutIn}`;
  // This edit's voice-over (made on another machine, there's none here: one
  // is started from the script's lines, and only this line is spoken).
  const lines = seams.voice.narrationLines(live.project);
  let voice = app.voices
    .list()
    .map((summary) => app.voices.get((summary as { id: string }).id))
    .filter((own) => own.source === id && own.lines.some((line) => line.label === label))
    .sort((a, b) => b.modified_ms - a.modified_ms)[0];
  const wanted = await narrator(live.project);
  voice ??= app.voices.create(`${live.project.name} (voice-over)`, id, lines, wanted.voice);
  const line = voice.lines.find((own) => own.label === label);
  if (line === undefined) throw new Error(`the voice-over has no line for ${label}`);
  line.text = words;
  // Spoken in the project's voice now, whatever its voice-over was made in (#45: revoice_cut_in is voice_mismatch's fix).
  if (wanted.channel) speakIn(voice, wanted.voice!);
  app.voices.save(voice);
  // Spoken again in another voice (a voice_mismatch's fix), whose pace isn't the old one's: a take too far from the
  // cut-in's length to fit by speed plays as it is and the time at its end opens or closes to it, as for new words.
  const before = mediaOf(live.project, placed.media)?.spoken_by;
  if (before !== undefined && before.voice_id !== voice.voice.voice_id) stretch = true;
  const spoken = await diag.timeAsync("voice", "voice: revoice a cut-in", () => app.voices.generate(voice.id, line.id));
  const spokenLine = spoken.lines.find((own) => own.id === line.id);
  const take = spokenLine?.chosen ?? null;
  if (take === null) throw new Error("the line wasn't spoken");
  const made = spokenLine!.takes.find((own) => own.id === take)!;
  const record = takeVoice.recordOf(made, await takeVoice.voiceName(app, live.project, made.settings.voice_id ?? ""));
  const file = join(app.store.uploadsDir(id), "voice-over", `${voice.name.replaceAll("/", "-")} - ${label} (${take}).mp3`);
  try {
    fs.mkdirSync(join(app.store.uploadsDir(id), "voice-over"), { recursive: true });
    copyFile(app.voices.takePath(voice.id, take), file);
  } catch (error) {
    throw new Error(ioMessage(error));
  }
  const [, added, errors] = await importPaths(app, id, [file], false, "voice");
  const mediaId = added[0];
  if (mediaId === undefined) throw new Error(`Couldn't import the take: ${whyNot(errors)}`);
  const fps = fpsOf(live.project);
  const [saved, report] = await app.store.update(id, "agent", (project) => {
    const clip = clipOf(project, placed.id);
    const media = mediaOf(project, mediaId);
    if (clip === undefined || clip.type !== "audio" || media === undefined) throw new Error("the voice-over changed while the take was spoken");
    const seconds = clip.duration / fps;
    let speed = media.duration / seconds;
    let placedClip = clip;
    if (speed < REVOICE_SPEEDS[0] || speed > REVOICE_SPEEDS[1]) {
      if (!stretch) {
        throw new Error(
          `the new take is ${round(media.duration * 10) / 10} s and the cut-in ${round(seconds * 10) / 10} s: too far apart to fit by speed; reword it nearer the old length (the take is media ${mediaId})`,
        );
      }
      const frames = Math.max(Math.round(media.duration * fps), 1);
      const end = clip.start + clip.duration;
      // What ends with the cut-in (its B-roll, its card) plays on with it; what follows moves.
      if (frames > clip.duration) insertTime(project, end, frames - clip.duration, new Set(project.clips.filter((other) => clipEnd(other) === end && other.start >= clip.start).map((other) => other.id)), new Set());
      else cutTime(project, end - (clip.duration - frames), end);
      const again = clipOf(project, placed.id);
      if (again === undefined || again.type !== "audio") throw new Error("the voice-over changed while the take was spoken");
      placedClip = again;
      speed = 1;
    }
    placedClip.media = mediaId;
    media.spoken_by = record;
    placedClip.source_in = 0;
    placedClip.speed = f32Saved(speed);
    // Its house words are muted again by the next mute_house_words.
    placedClip.mutes = [];
    const own = (project.script?.blocks ?? []).filter((one) => one.kind === "narration")[cutIn - 1];
    if (own !== undefined && own.kind === "narration") own.text = words;
    return { cut_in: cutIn, clip: clip.id, media: mediaId, take_seconds: round(media.duration * 100) / 100, speed: round(speed * 1000) / 1000, text: words, voice: takeVoice.said(media) };
  });
  takeVoice.inScript(app, saved.project);
  // Its words, for get_edit_context's cut-in timings and the mutes.
  const media = mediaOf(saved.project, mediaId);
  if (media !== undefined) await transcript(app, media);
  return { ...report, rev: saved.rev, then: "run mute_house_words over the whole timeline (its mutes were cleared)" };
}

/** Whether any cut-in already plays a voice-over. */
export function anyPlaced(project: Project): boolean {
  return placedVoiceovers(project).length > 0;
}

/** Media the script's narration already plays as voice-overs. */
function placedVoiceovers(project: Project): string[] {
  return (project.script?.blocks ?? []).flatMap((block) => {
    if (block.kind !== "narration" || block.voiceover === undefined || block.voiceover === null) return [];
    const clip = clipOf(project, block.voiceover);
    const media = clip === undefined ? null : clipMedia(clip);
    return media === null ? [] : [media];
  });
}

/** How long a recording's transcription is waited for. */
const TRANSCRIBE_LIMIT_MS = 15 * 60 * 1000;

/**
 * Whether a recording's transcript is too thin to be its speech: a few words
 * for a long take (the transcriber once answered 19 s of narration with
 * ". latest 卧"), so it's transcribed once more.
 */
export function garbled(words: Word[], seconds: number): boolean {
  return seconds >= 8 && words.length < seconds / 4;
}

/** A recording's words, heard whole (`transcribed`), heard again when what came back can't be its reading (`garbled`). */
export async function transcript(app: App, media: Media): Promise<Word[]> {
  const words = await transcribed(app, media, false);
  if (!garbled(words, media.duration)) return words;
  diag.warn("voice", `${media.name}: ${words.length} words heard in ${round(media.duration)} s; transcribing it again`);
  return transcribed(app, media, true);
}

async function transcribed(app: App, media: Media, again: boolean): Promise<Word[]> {
  const path = media.path;
  // Heard whole: a take is one cut-in's reading, and its words are what places it. In a local-first project
  // (local_first.ts) a file is heard only where the timeline keeps it, and a take isn't kept anywhere until it's
  // placed: it came back with no words, again and again, and every cut-in "wasn't found in the recordings" (Nov 26,
  // four Cuffed & Caught compilations, until each agent heard every take itself with media_transcript).
  if (again) app.media.retranscribe(path, media.has_audio, true);
  else app.media.transcribe(path, media.has_audio, [], false, false, true);
  const started = timing.now();
  for (;;) {
    const status = app.media.status(path);
    if (status.transcript === "ready") {
      let text: string;
      try {
        text = fs.readFileSync(app.media.paths(path).transcript, "utf8");
      } catch (error) {
        throw new Error(ioMessage(error));
      }
      return parseTranscript(text).words;
    }
    if (status.transcript === "failed") throw new Error(`couldn't transcribe ${media.name}: ${status.transcript_error ?? ""}`);
    if (status.transcript === "waiting") throw new Error(`${media.name} has no words yet: ${status.transcript_error ?? "its transcription waits and Edit tries it again by itself."}`);
    if (timing.now() - started > TRANSCRIBE_LIMIT_MS) throw new Error(`transcribing ${media.name} is taking too long`);
    await timing.sleep(2000);
  }
}

/** A word as compared: lower case, letters and digits only. */
export function normalize(word: string): string {
  let out = "";
  for (const c of word) if (isAlphanumeric(c)) out += c.toLowerCase();
  return out;
}

export function wordsOf(text: string): string[] {
  const words: string[] = [];
  let current = "";
  for (const c of text) {
    if (isWhitespace(c) || c === "-" || c === "—" || c === "–") {
      words.push(current);
      current = "";
    } else {
      current += c;
    }
  }
  words.push(current);
  return words.map(normalize).filter((word) => word !== "");
}

/** Whether a written and a heard word are the same, allowing a slip of one letter in longer words. */
export function same(a: string, b: string): boolean {
  if (a === b) return true;
  const x = [...a];
  const y = [...b];
  if (Math.min(x.length, y.length) < 4 || Math.abs(x.length - y.length) > 1) return false;
  // Edit distance of at most one.
  let i = 0;
  let j = 0;
  let edits = 0;
  while (i < x.length && j < y.length) {
    if (x[i] === y[j]) {
      i += 1;
      j += 1;
      continue;
    }
    edits += 1;
    if (edits > 1) return false;
    if (x.length > y.length) i += 1;
    else if (x.length < y.length) j += 1;
    else {
      i += 1;
      j += 1;
    }
  }
  return edits + (x.length - i) + (y.length - j) <= 1;
}

/** A gap between words (s) that ends a phrase: an edge reaching over reworded words stops at one. */
const EDGE_PAUSE = 0.6;

/**
 * Where each narration cut-in is read in the recordings (index → recording,
 * its words, the stretch), and which of them were placed by order.
 */
export function readings(blocks: readonly ScriptBlock[], heard: readonly [string, Word[]][]): [Map<number, [string, Word[], Found]>, Set<number>] {
  // Each cut-in's reading: found by its words first.
  const matches = new Map<number, [string, Word[], Found]>();
  const byOrder = new Set<number>();
  blocks.forEach((block, index) => {
    if (block.kind !== "narration" || block.clip === undefined || block.clip === null) return;
    const wanted = wordsOf(block.text);
    let best: [string, Word[], Found] | null = null;
    for (const [media, words] of heard) {
      const match = find(wanted, words.map((word) => normalize(word.text)));
      // max_by_key keeps the last of equals.
      if (match !== null && (best === null || match.matched >= best[2].matched)) best = [media, words, match];
    }
    if (best !== null && best[2].matched >= wanted.length * LEAST_MATCH) matches.set(index, best);
  });
  // Then by order: a recording reads the script in order, so cut-ins whose
  // words weren't found (the narrator said them his own way, or read a
  // pasted article in his own words) are what's said between the readings
  // either side of them, or after the last one. Several in a row share that
  // stretch by their length in words, each cut moved to the longest pause
  // near it so no sentence is split. The last cut-in runs to the end of the
  // recording: what the narrator said after the script's last line is his.
  // The first horror edit (Nov 4): three cut-ins went to the stand-in voice
  // while 4 minutes of the narrator's recording went unused, among them a
  // whole last case the script didn't have.
  const narrated = blocks.flatMap((block, index) => (block.kind === "narration" && block.clip ? [index] : []));
  for (let at = 0; at < narrated.length; ) {
    if (matches.has(narrated[at]!)) { at++; continue; }
    let to = at;
    while (to + 1 < narrated.length && !matches.has(narrated[to + 1]!)) to++;
    const run = narrated.slice(at, to + 1);
    const prev = at > 0 ? matches.get(narrated[at - 1]!) : undefined;
    const next = to + 1 < narrated.length ? matches.get(narrated[to + 1]!) : undefined;
    at = to + 1;
    if (prev === undefined || (next !== undefined && next[0] !== prev[0])) continue;
    const words = prev[1];
    const first = prev[2].last + 1;
    const last = next === undefined ? words.length - 1 : next[2].first - 1;
    if (last - first + 1 < 3 * run.length) continue;
    const sizes = run.map((index) => Math.max(wordsOf((blocks[index] as { text: string }).text).length, 1));
    const total = sizes.reduce((sum, size) => sum + size, 0);
    let from = first;
    let seen = 0;
    run.forEach((index, n) => {
      seen += sizes[n]!;
      let until = last;
      if (n < run.length - 1) {
        const aim = first + Math.round(((last - first + 1) * seen) / total) - 1;
        const reach = Math.max(2, Math.round((last - first + 1) * 0.15));
        let best = aim;
        for (let k = Math.max(from + 2, aim - reach); k <= Math.min(last - 3, aim + reach); k++) {
          const gap = (words[k + 1]?.start ?? 0) - (words[k]?.end ?? 0);
          const bestGap = (words[best + 1]?.start ?? 0) - (words[best]?.end ?? 0);
          if (gap > bestGap) best = k;
        }
        until = Math.min(Math.max(best, from + 2), last - 3);
      }
      matches.set(index, [prev[0], words, { first: from, last: until, matched: until - from + 1 }]);
      byOrder.add(index);
      from = until + 1;
    });
  }
  // A line's first or last words said another way ("If you're not living
  // under a rock" read as "If you haven't been living under a rock": the
  // match began at "living" and the opening was cut, both horror drafts,
  // Nov 5): the reading reaches over the narrator's own words just before
  // or after it, as many as the script's unmatched edge words and two more,
  // never past a pause or into another line's reading; at its end, up to four
  // words more (he carried a sentence on past the script's last word).
  for (const [index, [media, words, found]] of matches) {
    if (byOrder.has(index)) continue;
    const written = wordsOf((blocks[index] as { text: string }).text);
    const said = words.map((word) => normalize(word.text));
    const others = [...matches.entries()].filter(([other, match]) => other !== index && match[0] === media).map(([, match]) => match[2]);
    const floor = Math.max(0, ...others.filter((other) => other.last < found.first).map((other) => other.last + 1));
    const ceil = Math.min(words.length - 1, ...others.filter((other) => other.first > found.last).map((other) => other.first - 1));
    const firstWritten = Math.max(0, written.findIndex((word) => same(word, said[found.first] ?? "")));
    const lastWritten = written.length - 1 - Math.max(0, [...written].reverse().findIndex((word) => same(word, said[found.last] ?? "")));
    let first = found.first;
    for (let budget = firstWritten > 0 ? firstWritten + 2 : 0; budget > 0 && first - 1 >= floor && words[first]!.start - words[first - 1]!.end < EDGE_PAUSE; budget--) first -= 1;
    let last = found.last;
    // A line he carried on past without a pause ("…goes far deeper than you might expect.") keeps the rest of his sentence.
    for (let budget = written.length - 1 - lastWritten + 4; budget > 0 && last + 1 <= ceil && words[last + 1]!.start - words[last]!.end < EDGE_PAUSE; budget--) last += 1;
    if (first !== found.first || last !== found.last) matches.set(index, [media, words, { ...found, first, last }]);
  }
  // The last cut-in read by its words runs on to the end of its recording, when
  // that's a reading of the whole script (two cut-ins or more), not one line's take.
  const lastIndex = narrated.at(-1);
  const final = lastIndex === undefined ? undefined : matches.get(lastIndex);
  const whole = final !== undefined && [...matches.values()].filter((match) => match[0] === final[0]).length >= 2;
  if (lastIndex !== undefined && final !== undefined && whole && !byOrder.has(lastIndex) && final[1].length - 1 - final[2].last >= 3) {
    matches.set(lastIndex, [final[0], final[1], { ...final[2], last: final[1].length - 1 }]);
    byOrder.add(lastIndex);
  }
  return [matches, byOrder];
}

/**
 * Where in `heard` the written words are read: the best local alignment
 * (Smith–Waterman: a word in common scores, a word missed or added costs).
 */
export interface Found {
  first: number;
  last: number;
  matched: number;
}

/**
 * A match widened over the block's edge words the alignment left out when
 * the recording says them a little differently: the script's "He's streamed
 * with Kanye West" read as "He streamed…" lost its "He" (the team, N3on v1:
 * "you have cut out 'he' in the voice over… It makes it sound really cheap").
 * An edge word comes back when it's one spoken word for one written one and
 * one starts the other ("he" in "hes").
 */
export function widen(written: string[], heard: string[], match: Found): Found {
  const near = (a: string | undefined, b: string | undefined) => a !== undefined && b !== undefined && a !== "" && b !== "" && (a.startsWith(b) || b.startsWith(a) || same(a, b));
  const out = { ...match };
  // Which written words the ends were aligned to: the nearest matching ones.
  const firstWritten = written.findIndex((word) => same(word, heard[match.first] ?? ""));
  const lastWritten = written.length - 1 - [...written].reverse().findIndex((word) => same(word, heard[match.last] ?? ""));
  for (let i = firstWritten - 1; i >= 0 && out.first > 0 && near(written[i], heard[out.first - 1]); i--) out.first -= 1;
  if (lastWritten < written.length) for (let i = lastWritten + 1; i < written.length && out.last + 1 < heard.length && near(written[i], heard[out.last + 1]); i++) out.last += 1;
  return out;
}

export function find(written: string[], heard: string[]): Found | null {
  const rows = written.length;
  const cols = heard.length;
  if (rows === 0 || cols === 0) return null;
  const width = cols + 1;
  const score = new Int32Array((rows + 1) * width);
  // A cell outside the table is no alignment.
  const cell = (i: number, j: number) => (i < 0 || j < 0 ? 0 : (score[i * width + j] ?? 0));
  let best: [number, number, number] = [0, 0, 0];
  for (let i = 1; i <= rows; i++) {
    const said = written[i - 1]!;
    for (let j = 1; j <= cols; j++) {
      const read = heard[j - 1]!;
      const diagonal = cell(i - 1, j - 1) + (same(said, read) ? 2 : -1);
      const up = cell(i - 1, j) - 1;
      const left = cell(i, j - 1) - 1;
      const value = Math.max(diagonal, up, left, 0);
      score[i * width + j] = value;
      if (value > best[0]) best = [value, i, j];
    }
  }
  if (best[0] === 0) return null;
  // Walk back to where the alignment starts, counting the words in common.
  let [, i, j] = best;
  const last = j - 1;
  let first = last;
  let matched = 0;
  while (i > 0 && j > 0 && cell(i, j) > 0) {
    const said = written[i - 1];
    const read = heard[j - 1];
    if (said === undefined || read === undefined) break;
    const here = cell(i, j);
    const hit = same(said, read);
    if (here === cell(i - 1, j - 1) + (hit ? 2 : -1)) {
      if (hit) {
        matched += 1;
        first = j - 1;
      }
      i -= 1;
      j -= 1;
    } else if (here === cell(i - 1, j) - 1) {
      i -= 1;
    } else {
      j -= 1;
    }
  }
  return { first, last, matched };
}

/**
 * Whether `clip` is a voice-over: one the script's narration plays, one
 * place_voiceovers laid ("Voice-over"), or a voice-over project's take
 * ("<voice-over> - Cut-in N").
 */
export function isVoiceover(project: Project, clip: Clip): boolean {
  if (clip.type !== "audio") return false;
  const narrated = (project.script?.blocks ?? []).some((block) => block.kind === "narration" && block.voiceover === clip.id);
  return (
    narrated ||
    (clip.name ?? "").startsWith("Voice-over") ||
    (mediaOf(project, clip.media)?.name.includes(" - Cut-in ") ?? false)
  );
}

/**
 * The sound of the script's source excerpts playing in frames `[from, to)`, in
 * order: the team (N3on v1): "the majority of the silence is cut out from the
 * video… word, word, word, word… unless the silence makes sense for dramatic
 * effect".
 */
export function excerptsIn(project: Project, from: number, to: number): Clip[] {
  const placed = new Set((project.script?.blocks ?? []).flatMap((block) => (block.kind === "footage" && block.clip != null ? [block.clip] : [])));
  const links = new Set(project.clips.filter((clip) => placed.has(clip.id) && clip.link != null).map((clip) => clip.link as string));
  return project.clips
    .filter((clip) => clip.type === "audio" && clip.start < to && clipEnd(clip) > from && (placed.has(clip.id) || (clip.link != null && links.has(clip.link))))
    .sort((a, b) => a.start - b.start);
}

/** The voice-over clips playing in frames `[from, to)`, in order. */
function voiceoversIn(project: Project, from: number, to: number): Clip[] {
  return project.clips
    .filter((clip) => clip.start < to && clipEnd(clip) > from && isVoiceover(project, clip))
    .sort((a, b) => a.start - b.start);
}

/**
 * The voice-overs heard in frames `[from, to)`: voice-over clips of sound files
 * on audio tracks that aren't muted (a video file's own sound is
 * `subtitles.footageSound`). Their house words are muted like the footage's.
 */
export function voiceoverSound(project: Project, from: number, to: number): Clip[] {
  return voiceoversIn(project, from, to).filter((clip) => {
    const track = trackOf(project, clip.track);
    if (track === undefined || track.kind !== "audio" || track.muted) return false;
    if (clip.type !== "audio") return false;
    const media = mediaOf(project, clip.media);
    return media !== undefined && media.kind !== "video";
  });
}

/**
 * A silence between two words of a voice-over, and the frames of the timeline
 * that shortening it takes out (`[from, to)`).
 */
export interface Pause {
  clip: string;
  /** The word before it and the one after. */
  between: [string, string];
  /** How long it is on the timeline (seconds). */
  seconds: number;
  from: number;
  to: number;
}

/**
 * The pauses in voice-over `clip` longer than `maxPause` seconds (on the
 * timeline) between two of its words, each shortened to about `keep`: what
 * stays is split evenly after the word before and before the word after, so no
 * word is touched, and the silence before its first word and after its last
 * are left alone.
 */
export function pauses(project: Project, clip: Clip, words: Word[], maxPause: number, keep: number): Pause[] {
  if (clip.type !== "audio") return [];
  const sourceIn = clip.source_in;
  const speed = clip.speed;
  const fps = fpsOf(project);
  const sourceOut = sourceIn + (clip.duration / fps) * speed;
  const heard = words
    .filter((word) => trim(word.text) !== "")
    .filter((word) => word.start >= sourceIn - 1e-6 && word.end <= sourceOut + 1e-6)
    .sort((a, b) => a.start - b.start);
  // Seconds of the source to frames of the timeline.
  const at = (seconds: number) => clip.start + ((seconds - sourceIn) / speed) * fps;
  const out: Pause[] = [];
  for (let index = 0; index + 1 < heard.length; index++) {
    const before = heard[index]!;
    const after = heard[index + 1]!;
    const seconds = (after.start - before.end) / speed;
    if (seconds <= maxPause) continue;
    const half = (keep / 2) * fps;
    const from = toI64(Math.ceil(at(before.end) + half));
    const to = toI64(Math.floor(at(after.start) - half));
    if (to > from) out.push({ clip: clip.id, between: [trim(before.text), trim(after.text)], seconds, from, to });
  }
  return out;
}

/**
 * The pauses to shorten in the voice-overs between frames `from` and `to`
 * (wholly inside it), and those left because someone in the footage is heard
 * over them.
 */
export function tightenPlan(
  project: Project,
  words: Map<string, Word[]>,
  from: number,
  to: number,
  maxPause: number,
  keep: number,
  footage = false,
): [Pause[], Pause[]] {
  const cut: Pause[] = [];
  const left: Pause[] = [];
  for (const clip of footage ? excerptsIn(project, from, to) : voiceoversIn(project, from, to)) {
    const media = clipMedia(clip);
    const heard = media === null ? undefined : words.get(media);
    if (heard === undefined) continue;
    for (const pause of pauses(project, clip, heard, maxPause, keep)) {
      if (pause.from < from || pause.to > to) continue;
      // A source excerpt's own gap is cut with its picture (a jump cut, word to word).
      if (footage || seams.subtitles.footageSound(project, pause.from, pause.to).length === 0) cut.push(pause);
      else left.push(pause);
    }
  }
  return [cut, left];
}

/** Takes `pauses` out of the timeline, latest first so each is where it was found; frames removed in all. */
export function removePauses(project: Project, found: Pause[]): number {
  const spans = found
    .map((pause): [number, number] => [pause.from, pause.to])
    .sort((a, b) => a[0] - b[0] || a[1] - b[1])
    .filter((span, index, all) => index === 0 || span[0] !== all[index - 1]![0] || span[1] !== all[index - 1]![1]);
  let removed = 0;
  for (const [from, to] of spans.reverse()) {
    const cut = native().removeTime({ json: jsonForSerde(project) }, from, to);
    replaceContents(project, JSON.parse(cut.json) as Project);
    removed += cut.rippled.frames;
  }
  return removed;
}

/**
 * Shortens the long pauses in the voice-overs between `from` and `to`
 * (timeline frames) to `keep` seconds, rippling the timeline (B-roll and all
 * after it follow). `dryRun` only lists them.
 */
export async function tighten(
  app: App,
  id: string,
  span: [number, number],
  maxPause: number,
  keep: number,
  dryRun: boolean,
  footage = false,
): Promise<Json> {
  const live = app.store.get(id);
  if (live === null) throw new Error("no such project");
  const project = live.project;
  const fps = fpsOf(project);
  const [from, to] = span;
  const media = (footage ? excerptsIn(project, from, to) : voiceoversIn(project, from, to)).flatMap((clip) => {
    const own = clipMedia(clip);
    return own === null ? [] : [own];
  });
  if (media.length === 0) throw new Error(footage ? "no source excerpt plays in that span" : "no voice-over plays in that span");
  const words = new Map<string, Word[]>();
  for (const mediaId of media) {
    if (words.has(mediaId)) continue;
    const found = mediaOf(project, mediaId);
    if (found === undefined) continue;
    // Footage's pauses are measured on Scribe's times: what the timeline keeps of it is heard (kept_hearing.ts).
    words.set(mediaId, footage ? (await transcriptOf(app, found, project)).words : await transcript(app, found));
  }
  const seconds = (frames: number) => round((frames / fps) * 100) / 100;
  const describe = (pause: Pause) => ({
    at: seconds(pause.from),
    between: `${pause.between[0]} … ${pause.between[1]}`,
    clip: pause.clip,
    pause: round(pause.seconds * 100) / 100,
    removed: seconds(pause.to - pause.from),
  });
  let cut: Pause[];
  let left: Pause[];
  let removed: number;
  if (dryRun) {
    [cut, left] = tightenPlan(project, words, from, to, maxPause, keep, footage);
    removed = cut.reduce((total, pause) => total + (pause.to - pause.from), 0);
  } else {
    [, [cut, left, removed]] = await app.store.update(id, "agent", (project): [Pause[], Pause[], number] => {
      const [cut, left] = tightenPlan(project, words, from, to, maxPause, keep, footage);
      return [cut, left, removePauses(project, cut)];
    });
  }
  return {
    dry_run: dryRun,
    left_alone: left.map(describe),
    note: "times are where each pause was before any was taken out",
    pauses: cut.map(describe),
    removed_seconds: seconds(removed),
  };
}

/**
 * Plays the voice-overs between frames `from` and `to` `speed` times faster
 * (pitch kept), with everything laid over them squeezed to match, and ripples
 * the rest: (the span actually sped, frames saved). Refuses a span with the
 * footage's own sound in it, which would speed up what people say.
 */
export function speedUp(project: Project, from: number, to: number, speed: number): [number, number, number] {
  if (!(speed >= 1.01 && speed <= 1.25)) throw new Error("speed must be between 1.01 and 1.25 (1.04–1.08 is usual)");
  const clips = voiceoversIn(project, from, to);
  if (clips.length === 0) throw new Error("no voice-over plays in that span");
  const first = Math.min(...clips.map((clip) => clip.start));
  const last = Math.max(...clips.map((clip) => clipEnd(clip)));
  const start = Math.max(from, first);
  const end = Math.min(to, last);
  const footage = seams.subtitles.footageSound(project, start, end).map((clip) => clip.id);
  if (footage.length > 0) {
    throw new Error(`the footage's own sound plays in that span (${footage.join(", ")}); speed only a stretch that's voice-over`);
  }
  // Music and sound effects over it keep their speed: only the narration (and
  // the picture laid over it) plays faster.
  const narration = new Set(voiceoversIn(project, start, end).map((clip) => clip.id));
  const hold = project.clips.filter((clip) => clip.type === "audio" && !narration.has(clip.id)).map((clip) => clip.id);
  const done = native().speedSpanHolding({ json: jsonForSerde(project) }, start, end, speed, hold);
  replaceContents(project, JSON.parse(done.json) as Project);
  return [start, end, done.rippled.frames];
}
