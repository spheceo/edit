// Cached transcript coverage, so a model need not compare
// thousands of words against hundreds of subtitle clips by hand, and quote
// callouts away from the words that point to them. No transcription or paid
// calls: the transcripts given are the ones already made.

import * as addons from "./addons.ts";
import type { Clip, Project } from "./model.ts";
import { clipEnd, duration as durationOf, footageIds, footageMedia, fps as fpsOf, reusedSpans, trackOf } from "./project.ts";
import { byteLength, charCount, chars, isAlphanumeric, round, splitWhitespace, toI64, trim } from "./rust.ts";
import * as seams from "./seams.ts";
import { soundSourceId } from "./music_removed.ts";
import { compareKeys } from "./stable.ts";
import type { Transcript } from "./transcribe.ts";

export function subtitleCoverage(project: Project, transcripts: Map<string, Transcript>): unknown {
  return coverage(project, transcripts).report;
}

type Gap = [number, number, string, string, string, string];

function coverage(project: Project, transcripts: Map<string, Transcript>): { report: unknown; groups: Gap[] } {
  const fps = fpsOf(project);
  // The intro too, its speaker captions counting: Helpful Wife's teasers,
  // split for punch-ins, left their new halves heard with nothing on screen.
  const from = 0;
  const sound = seams.subtitles.footageSound(project, from, durationOf(project));
  const spans = project.clips
    .filter((clip) => {
      if (clip.type !== "text") return false;
      const track = trackOf(project, clip.track);
      if (track === undefined || track.hidden) return false;
      // Stacked lines (overlap) sit on tracks of their own: Predator Doctor's
      // 55 read as 40 stretches of speech with nothing on screen.
      return track.subtitles === true || /^(Caption|Subtitle)/u.test(clip.name ?? "");
    })
    .map((clip) => [clip.start, clipEnd(clip)] as [number, number]);
  let checked = 0;
  const missing: [number, number, string, string, string, string][] = [];
  const unavailable: string[] = [];
  for (const clip of sound) {
    if (clip.type !== "audio") continue;
    const transcript = transcripts.get(clip.media);
    if (transcript === undefined) {
      unavailable.push(clip.media);
      continue;
    }
    const sourceEnd = clip.source_in + (clip.duration / fps) * clip.speed;
    for (const word of transcript.words) {
      const source = (word.start + word.end) / 2.0;
      if (source < clip.source_in || source >= sourceEnd || seams.subtitles.tokens(word.text).length === 0) continue;
      const frame = toI64(Math.floor(clip.start + ((source - clip.source_in) / clip.speed) * fps));
      if (
        frame < from ||
        (project.segments ?? []).some((segment) => segment.start <= frame && frame < segment.end && segment.kind !== "footage")
      ) {
        continue;
      }
      const voice = word.speaker ?? null;
      const named = voice !== null && transcript.speakers !== undefined && Object.hasOwn(transcript.speakers, voice) ? transcript.speakers[voice]! : null;
      const name = named ?? "Speaker";
      const given = voice !== null && transcript.roles !== undefined && Object.hasOwn(transcript.roles, voice) ? transcript.roles[voice]! : null;
      const role = seams.subtitles.roleOf(given, name);
      if (seams.subtitles.hiddenRole(role)) continue;
      checked += 1;
      if (spans.some(([start, end]) => start <= frame && frame < end)) continue;
      const start = clip.start / fps + (word.start - clip.source_in) / clip.speed;
      const end = clip.start / fps + (word.end - clip.source_in) / clip.speed;
      missing.push([start, end, clip.id, clip.media, name, word.text]);
    }
  }
  const count = missing.length;
  missing.sort((a, b) => a[0] - b[0]);
  const groups: [number, number, string, string, string, string][] = [];
  for (const [start, end, clip, media, speaker, word] of missing) {
    const last = groups[groups.length - 1];
    if (last !== undefined && last[2] === clip && last[4] === speaker && start - last[1] <= 0.5 && byteLength(last[5]) < 240) {
      last[1] = Math.max(last[1], end);
      last[5] += ` ${word}`;
    } else {
      groups.push([start, end, clip, media, speaker, word]);
    }
  }
  const missingTranscripts = [...new Set(unavailable)].sort(compareKeys);
  const examples = groups.slice(0, 20).map(([start, end, clip, media, speaker, words]) => ({ start, end, clip, media, speaker, words }));
  const report = {
    checked_words: checked,
    uncovered_words: count,
    uncovered_spans: groups.length,
    examples_seconds: examples,
    missing_transcripts: missingTranscripts,
    scope: "Temporal coverage of cached, visible footage speech, the intro's captions included; does not verify subtitle wording or speaker correctness.",
  };
  return { report, groups };
}

/** Words too common to tie a quote to the moment it's spoken. */
const COMMON = [
  "about", "after", "again", "always", "been", "because", "before", "being", "could", "didn't", "does", "doesn't",
  "doing", "don't", "even", "every", "from", "going", "gonna", "have", "here", "it's", "just", "know", "like",
  "little", "made", "make", "maybe", "much", "never", "nothing", "okay", "only", "really", "said", "says", "should",
  "some", "something", "still", "that", "that's", "their", "them", "then", "there", "there's", "these", "they",
  "they're", "thing", "think", "this", "those", "very", "wanna", "want", "well", "were", "what", "what's", "when",
  "where", "which", "while", "with", "would", "yeah", "your", "you're",
];

/** Words that say nothing about which line is meant, even two together. */
const SLIGHT = ["a", "an", "and", "the", "to", "of", "in", "on", "or", "it", "is", "at"];

/** A word as compared: lower case, letters and digits only, its ending taken off ("mopped", "mopping" → "mopp"). */
export function stem(given: string): string {
  const kept = chars(given.toLowerCase())
    .filter((c) => isAlphanumeric(c) || c === "'")
    .join("");
  const word = kept.replace(/^'+|'+$/gu, "");
  for (const ending of ["ing", "ed", "es", "s"]) {
    if (word.endsWith(ending)) {
      const root = word.slice(0, word.length - ending.length);
      if (charCount(root) >= 3) return root;
    }
  }
  return word;
}

/** Whether a text clip is a quote callout: words in quotation marks on screen, not a subtitle or a speaker caption. */
function isQuote(project: Project, clip: Clip): string | null {
  if (clip.type !== "text") return null;
  const name = clip.name ?? null;
  if (trackOf(project, clip.track)?.subtitles === true || (name !== null && (name.startsWith("Subtitle") || name.startsWith("Caption")))) {
    return null;
  }
  const text = trim(clip.text);
  const quoted = (text.startsWith("“") || text.startsWith('"')) && (text.endsWith("”") || text.endsWith('"'));
  return quoted ? text : null;
}

/** Audit windows use the frame-sorted timeline words. Build them only when
 * a graphic needs checking, and visit just the speech within its window. */
function speechWindow(project: Project, transcripts: Map<string, Transcript>) {
  let timeline: [number, string][] | undefined;
  const lowerBound = (words: [number, string][], frame: number) => {
    let left = 0;
    let right = words.length;
    while (left < right) {
      const middle = Math.floor((left + right) / 2);
      if (words[middle]![0] < frame) left = middle + 1;
      else right = middle;
    }
    return left;
  };
  return (from: number, to: number) => {
    const words = timeline ??= spokenWords(project, transcripts);
    return words.slice(lowerBound(words, from), lowerBound(words, to));
  };
}

/**
 * Quote callouts away from the words that point to them: a callout whose
 * telling words (not "like", "something") are heard within 10 s of it, in the
 * narration or the footage, but none while it's on screen (half a second
 * either side).
 */
export function calloutTiming(project: Project, transcripts: Map<string, Transcript>): unknown[] {
  const fps = fpsOf(project);
  const heard = speechWindow(project, transcripts);
  const near = toI64(round(0.5 * fps));
  const around = toI64(round(10.0 * fps));
  const issues: unknown[] = [];
  for (const clip of project.clips) {
    const text = isQuote(project, clip);
    if (text === null) continue;
    const telling = splitWhitespace(text)
      .filter((word) => !word.includes("*"))
      .map(stem)
      .filter((word) => charCount(word) >= 4 && !COMMON.includes(word));
    if (telling.length === 0) continue;
    const said = (from: number, to: number) => heard(from, to).filter(([, word]) => telling.includes(word)).map(([frame]) => frame);
    if (said(clip.start - near, clipEnd(clip) + near).length > 0) continue;
    // The narration under it paraphrasing it shares a few of its words.
    const words = splitWhitespace(text)
      .map(stem)
      .filter((word) => charCount(word) >= 2 && !SLIGHT.includes(word));
    const shared = new Set(
      heard(clip.start - near, clipEnd(clip) + near).filter(([, word]) => words.includes(word)).map(([, word]) => word),
    );
    if (shared.size >= 2) continue;
    let at: number | null = null;
    for (const frame of said(clip.start - around, clipEnd(clip) + around)) {
      if (at === null || Math.abs(frame - clip.start) < Math.abs(at - clip.start)) at = frame;
    }
    if (at !== null) issues.push({ kind: "callout_off_speech", clip: clip.id, start: clip.start, said_at: at, text });
  }
  // A desktop profile's lines type on as the narration says them (Corrupt
  // Cop's: "Text needs to be more synced overall"): each line's marker
  // ("desktop line") against where its telling words are heard.
  const slack = toI64(round(1.0 * fps));
  for (const marker of project.markers ?? []) {
    if (marker.name !== "desktop line") continue;
    const telling = tellingWords(marker.note ?? "");
    if (telling.length === 0) continue;
    const said = heard(marker.frame - around, marker.frame + around + 1).filter(([, word]) => telling.some((one) => sameWord(one, word))).map(([frame]) => frame);
    if (said.length === 0 || said.some((frame) => Math.abs(frame - marker.frame) <= slack)) continue;
    // Where its phrase starts: the nearest of its words heard, back to the
    // first of them said within 3 s before it.
    const nearest = said.reduce((best, frame) => (Math.abs(frame - marker.frame) < Math.abs(best - marker.frame) ? frame : best));
    const phrase = toI64(round(3.0 * fps));
    const at = Math.min(...said.filter((frame) => frame <= nearest && nearest - frame <= phrase));
    issues.push({ kind: "profile_line_off_speech", start: marker.frame, said_at: at, text: marker.note ?? "" });
  }
  return issues;
}

/** Text that isn't a graphic of its own: subtitles, captions and the countdown follow the words on their own terms. */
const FOLLOWS_SPEECH = ["Subtitle", "Caption", "Countdown", "Film look"];

/**
 * Words on screen that come after they're said (the team, four rounds running:
 * "Whenever we are about to say something, we need to have it visually in
 * front of us a second before, or at least a little bit before"): a text
 * graphic (a name, a label, a note, a quote, a date, a File Viewer's name)
 * or a desktop line whose telling words start being heard before it shows.
 * Words said more than 4 s before it are a recap, not this. `start_by` is
 * where it should start: 0.7 s before its words.
 */
export function textLate(project: Project, transcripts: Map<string, Transcript>): unknown[] {
  const fps = fpsOf(project);
  const heard = speechWindow(project, transcripts);
  const recap = toI64(round(4.0 * fps));
  const grace = toI64(round(0.2 * fps));
  const lead = toI64(round(0.7 * fps));
  const issues: unknown[] = [];
  // A text already up within half a second of its narration's start can't come
  // any earlier: its words are the bridge's first (nothing before it to go over).
  // The cut-in's picture starts the narration's room before its voice (NARRATION_ROOM):
  // a text up with that picture (on the flash into it) is up at its start too, and
  // earlier would be over the raw tape the house keeps clean (R2V, Nov 1: two
  // "(ILLUSTRATIVE)" labels flagged against the word said on the tape before).
  const narrations = project.clips.filter((clip) => clip.type === "audio" && clip.name === "Voice-over").map((clip) => clip.start);
  const opening = toI64(round(0.5 * fps));
  const room = toI64(round(ROOM_SECONDS * fps)) + grace;
  const atItsStart = (start: number) => narrations.some((from) => start >= from - room && start - from <= opening);
  const check = (start: number, until: number, text: string, extra: Record<string, unknown>) => {
    if (atItsStart(start)) return;
    const telling = tellingWords(text).slice(0, 3);
    if (telling.length === 0) return;
    const said = heard(start - recap, until).find(([, word]) => telling.some((one) => sameWord(one, word)));
    if (said === undefined) return;
    const first = said[0];
    if (first >= start - grace) return;
    if (start - first > recap) return;
    issues.push({ kind: "text_late", ...extra, start, said_at: first, start_by: Math.max(0, first - lead), text });
  };
  for (const clip of project.clips) {
    if (clip.type !== "text") continue;
    const name = clip.name ?? "";
    if (FOLLOWS_SPEECH.some((prefix) => name.startsWith(prefix))) continue;
    if (trackOf(project, clip.track)?.subtitles === true) continue;
    check(clip.start, clipEnd(clip), clip.text, { clip: clip.id });
  }
  for (const marker of project.markers ?? []) {
    if (marker.name !== "desktop line") continue;
    check(marker.frame, marker.frame + toI64(round(3.0 * fps)), marker.note ?? "", { desktop_line: true });
  }
  return issues;
}

/** Every word heard on the timeline (narration and footage, not muted tracks): its frame and stem. */
export function spokenWords(project: Project, transcripts: Map<string, Transcript>): [number, string][] {
  const fps = fpsOf(project);
  const heard: [number, string][] = [];
  for (const clip of project.clips) {
    if (clip.type !== "audio") continue;
    if (trackOf(project, clip.track)?.muted === true) continue;
    const transcript = transcripts.get(clip.media);
    if (transcript === undefined) continue;
    const to = clip.source_in + (clip.duration / fps) * clip.speed;
    for (const word of transcript.words) {
      const middle = (word.start + word.end) / 2.0;
      if (middle < clip.source_in || middle >= to) continue;
      heard.push([clip.start + toI64(round(((middle - clip.source_in) / clip.speed) * fps)), stem(word.text)]);
    }
  }
  return heard.sort((a, b) => a[0] - b[0]);
}

/** A line's words that tie it to where it's said: not "like" or "a", four letters or more (or a number). */
function tellingWords(text: string): string[] {
  return splitWhitespace(text)
    .filter((word) => !word.includes("*"))
    .map(stem)
    .filter((word) => (charCount(word) >= 4 || /^\d+$/u.test(word)) && !COMMON.includes(word));
}

/** One word heard as another: the same stem, or one the start of the other ("sept" for "september"). */
function sameWord(a: string, b: string): boolean {
  if (a === b) return true;
  const [short, long] = charCount(a) <= charCount(b) ? [a, b] : [b, a];
  return charCount(short) >= 4 && long.startsWith(short);
}

/** A number written as the voice says it ("8 ARRESTED" over "eight people … arrested"). */
const NUMBER_WORDS = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen", "seventeen", "eighteen", "nineteen", "twenty"];

/**
 * The frame each of a title's words is said at, in order, between `from` and
 * `to` (Animation 9's words on the voice: the agent wrote them by hand from
 * get_edit_context and three plans of the horror run of Nov 9 were refused for
 * a count or a frame off). A word the voice doesn't say goes between its
 * neighbours; null when it says none of them there.
 */
export function wordFrames(words: string[], heard: [number, string][], from: number, to: number): number[] | null {
  const found: (number | null)[] = [];
  let after = from;
  for (const word of words) {
    const own = stem(word);
    const spoken = /^\d+$/u.test(own) && Number(own) < NUMBER_WORDS.length ? NUMBER_WORDS[Number(own)]! : own;
    const hit = own === "" ? undefined : heard.find(([frame, one]) => frame >= after && frame < to && (one === spoken || one === own || sameWord(spoken, one)));
    found.push(hit === undefined ? null : hit[0]);
    if (hit !== undefined) after = hit[0] + 1;
  }
  if (found.every((frame) => frame === null)) return null;
  const out: number[] = [];
  found.forEach((frame, index) => {
    if (frame !== null) {
      out.push(Math.max(frame, out[index - 1] ?? from));
      return;
    }
    const before = out[index - 1] ?? from;
    const next = found.slice(index + 1).find((one) => one !== null) ?? null;
    out.push(next !== null ? Math.round((before + next) / 2) : Math.min(before + 12, to - 1));
  });
  return out.map((frame) => Math.min(Math.max(frame, from), to - 1));
}

/**
 * The frames a desktop profile's `lines` type on, each where the narration
 * between `from` and `to` (frames) says it, in order: the first of its
 * telling words heard after the line before. Null for a line it never says.
 */
export function lineFrames(lines: string[], heard: [number, string][], from: number, to: number): (number | null)[] {
  let after = from;
  return lines.map((line) => {
    const telling = tellingWords(line.replace(/^[-•]\s*/u, ""));
    const found = heard.find(([frame, word]) => frame >= after && frame < to && telling.some((one) => sameWord(one, word)));
    if (found === undefined) return null;
    after = found[0] + 1;
    return found[0];
  });
}

/** Longer than this, a word's times are the transcriber's mistake. */
const LONGEST_WORD = 2.0;

const EXTEND = "extend_clip (no arguments fixes every one: the word plays to its end and the rest of the timeline moves on)";

/**
 * Footage cut inside a word: a clip of a video's own sound whose in or out
 * point falls in a word that goes on past it, unless the next clip carries
 * the same moment on (Corrupt Cop's "Unintentionally, sir." cut before "sir"
 * finished). Each with the second the word ends (or starts), to cut there.
 */
export function cutMidWord(project: Project, transcripts: Map<string, Transcript>): unknown[] {
  const fps = fpsOf(project);
  const margin = 0.06;
  const issues: unknown[] = [];
  const mediaById = new Map(project.media.map((m) => [m.id, m]));
  const voiceOvers = project.clips.filter((c) => c.type === "audio" && c.name === "Voice-over");
  const sounds = project.clips.filter(
    (clip) =>
      clip.type === "audio" &&
      clip.volume_db > -40 &&
      trackOf(project, clip.track)?.muted !== true &&
      mediaById.get(soundSourceId(project, clip.media))?.kind === "video",
  );
  const narrationNear = (frame: number, after: boolean) =>
    voiceOvers.some((other) => (after ? other.start >= frame && other.start - frame <= fps : clipEnd(other) <= frame && frame - clipEnd(other) <= fps));
  for (const clip of sounds) {
    if (clip.type !== "audio") continue;
    const transcript = transcripts.get(clip.media);
    if (transcript === undefined) continue;
    const from = clip.source_in;
    const to = clip.source_in + (clip.duration / fps) * clip.speed;
    const clipSource = soundSourceId(project, clip.media);
    const carried = (at: number, frame: number) =>
      sounds.some(
        (other) =>
          other !== clip &&
          other.type === "audio" &&
          soundSourceId(project, other.media) === clipSource &&
          Math.abs((frame === clip.start ? clipEnd(other) : other.start) - frame) <= 1 &&
          Math.abs((frame === clip.start ? other.source_in + (other.duration / fps) * other.speed : other.source_in) - at) <= 0.1,
      );
    // Beside a cut-in, even the start of a word at the cut is heard in the
    // narration's room (R3, Nov 1: 0.01–0.04 s of "Okay." and "shit" before the
    // narration): no margin there.
    const outMargin = narrationNear(clipEnd(clip), true) ? 0 : margin;
    const inMargin = narrationNear(clip.start, false) ? 0 : margin;
    for (const word of transcript.words) {
      // Fast reject words nowhere near the in or out cut points before allocating char arrays.
      if (word.start >= to - outMargin && word.start >= from - margin) continue;
      if (word.end + LONGEST_WORD < from && word.start + LONGEST_WORD < from) continue;
      if (word.start > from + inMargin && word.end + LONGEST_WORD < to) continue;
      // A "word" of several seconds is the transcriber's times gone wrong
      // (Mom Leaves 5 Kids' "picked" over 17 s), not one a cut clips.
      if (word.end - word.start > LONGEST_WORD) continue;
      // The transcriber can squeeze a word to a few hundredths of a second
      // ("sir." at 286.62–286.66): it's heard for at least ~0.2 s, longer by its letters.
      let ends = word.end;
      if (word.end - word.start < 0.15) {
        const letters = chars(word.text).filter((c) => isAlphanumeric(c)).length;
        ends = word.start + Math.max(0.2, 0.06 * letters);
      }
      if (word.start < to - outMargin && ends > to + margin && !carried(to, clipEnd(clip))) {
        issues.push({ kind: "cut_mid_word", clip: clip.id, at: clipEnd(clip), side: "out", word: trim(word.text), word_ends: round(ends * 100) / 100, fix: EXTEND });
      }
      if (word.start < from - margin && word.end > from + inMargin && !carried(from, clip.start)) {
        // Right after a narration, the end of the sentence before (R4V, Nov 1: "baby." heard as the footage came back) is trimmed
        // away; any other word is the line's own, extended over, never cut off (JJ, Nov 11: an intro teaser after its hook
        // played "Were out there last night" for "We were out there last night").
        const tail = inMargin === 0 && /[.?!…]["”’')\]]*$/u.test(trim(word.text));
        const fix = tail ? `trim its start to after the word (to ${round((word.end + 0.1) * 100) / 100} s in the source): it ends the sentence before, and an earlier start would run into the narration's room` : EXTEND;
        issues.push({ kind: "cut_mid_word", clip: clip.id, at: clip.start, side: "in", word: trim(word.text), word_starts: round(word.start * 100) / 100, fix });
      }
    }
  }
  return issues;
}

/** A gap between the narrator's words (s) that ends a phrase. */
const PHRASE_PAUSE = 0.6;

/**
 * The narrator's words cut off a voice-over: words of its recording just
 * before its in point or after its out point that no clip plays, running on
 * into it without a pause. Both horror drafts (Nov 5) began 0.7 s into the
 * opening line ("If you haven't been" gone, the narrator having reworded the
 * script) and lost "He also makes strange noises", "two." and "than you
 * might expect." elsewhere: whole words, which cut_mid_word doesn't see.
 * Each with the second its first (or last) word starts (or ends), for
 * extend_clip.
 */
export function narrationCutOff(project: Project, transcripts: Map<string, Transcript>): unknown[] {
  const fps = fpsOf(project);
  const issues: unknown[] = [];
  const voices = project.clips.filter((clip): clip is Extract<Clip, { type: "audio" }> => clip.type === "audio" && project.media.find((media) => media.id === clip.media)?.kind === "audio" && seams.voiceover.isVoiceover(project, clip));
  const span = (clip: Extract<Clip, { type: "audio" }>): [number, number] => [clip.source_in, clip.source_in + (clip.duration / fps) * clip.speed];
  const found: { phrase: [number, number]; pause: number; issue: { clip: string; side: string } & Record<string, unknown> }[] = [];
  for (const clip of voices) {
    const words = transcripts.get(clip.media)?.words ?? [];
    if (words.length === 0) continue;
    const [from, to] = span(clip);
    const played = (word: { start: number; end: number }) => voices.some((other) => other.media === clip.media && span(other)[0] <= word.start + 0.02 && span(other)[1] >= word.end - 0.02);
    const firstIn = words.findIndex((word) => word.start >= from - 0.02);
    const lastIn = words.length - 1 - [...words].reverse().findIndex((word) => word.end <= to + 0.02);
    if (firstIn < 0 || lastIn < firstIn) continue;
    const before: string[] = [];
    let start = firstIn;
    while (start > 0 && before.length < 12 && words[start]!.start - words[start - 1]!.end < PHRASE_PAUSE && !played(words[start - 1]!) && words[start - 1]!.end <= from + 0.02) {
      start -= 1;
      before.unshift(trim(words[start]!.text));
    }
    if (before.length > 0) found.push({ phrase: [start, firstIn - 1], pause: words[firstIn]!.start - words[firstIn - 1]!.end, issue: { kind: "narration_cut_off", clip: clip.id, at: clip.start, side: "in", words: before.join(" "), word_starts: round(words[start]!.start * 100) / 100,
      fix: "extend_clip (no arguments) starts the voice-over before them, moving what follows" } });
    const after: string[] = [];
    let end = lastIn;
    while (end < words.length - 1 && after.length < 12 && words[end + 1]!.start - words[end]!.end < PHRASE_PAUSE && !played(words[end + 1]!) && words[end + 1]!.start >= to - 0.02) {
      end += 1;
      after.push(trim(words[end]!.text));
    }
    if (after.length > 0) found.push({ phrase: [lastIn + 1, end], pause: words[lastIn + 1]!.start - words[lastIn]!.end, issue: { kind: "narration_cut_off", clip: clip.id, at: clipEnd(clip), side: "out", words: after.join(" "), word_ends: round(words[end]!.end * 100) / 100,
      fix: "extend_clip (no arguments) plays the voice-over on through them, moving what follows" } });
  }
  // A phrase lost between two lines belongs to the one it runs into with the shorter pause, never both (it'd be heard twice).
  for (const one of found) {
    const rival = found.find((other) => other !== one && other.issue.clip !== one.issue.clip && other.phrase[0] <= one.phrase[1] && one.phrase[0] <= other.phrase[1]);
    if (rival === undefined || one.pause < rival.pause || (one.pause === rival.pause && one.issue.side === "in")) issues.push(one.issue);
  }
  return issues;
}

/** Words the house style leaves unsubtitled (throwaway sounds). */
const FILLER = new Set(["um", "uh", "umm", "uhh", "mm", "hmm", "mhm", "mmhmm", "uhhuh", "ah", "oh", "er", "so", "like", "huh"]);

/**
 * Footage speech heard with nothing on screen (`unsubtitled_speech`): runs
 * of at least two real words (not fillers) under no subtitle or caption.
 */
export function unsubtitledSpeech(project: Project, transcripts: Map<string, Transcript>): unknown[] {
  const fps = fpsOf(project);
  return coverage(project, transcripts).groups
    .filter(([, , , , , words]) => splitWhitespace(words).filter((word) => !FILLER.has(word.toLowerCase().replace(/[^a-z]/gu, ""))).length >= 2)
    .flatMap(([start, end, clip, media, speaker, words]) => {
      const transcript = transcripts.get(media);
      // Scribe's non-speech tags say when its "words" are likely music or noise hallucinated as speech.
      const sound = project.clips.find((one) => one.id === clip && one.type === "audio");
      const sourceAt = sound?.type === "audio" ? (at: number) => sound.source_in + (at - sound.start / fps) * sound.speed : null;
      const [sourceFrom, sourceTo] = sourceAt === null ? [null, null] : [sourceAt(start), sourceAt(end)];
      const said = new Set(splitWhitespace(words).map((word) => word.toLowerCase().replace(/[^\p{L}\p{N}'-]+/gu, "")));
      const inside =
        transcript?.words.filter((word) => {
          if (!said.has(word.text.toLowerCase().replace(/[^\p{L}\p{N}'-]+/gu, ""))) return false;
          if (sourceFrom === null || sourceTo === null) return true;
          const middle = (word.start + word.end) / 2;
          return middle >= sourceFrom && middle < sourceTo;
        }) ?? [];
      const low = inside.filter((word) => (word.confidence ?? 1) < 0.5).length;
      const overlapping = (transcript?.events ?? []).filter((event) => sourceFrom !== null && sourceTo !== null && event.start < sourceTo && event.end > sourceFrom);
      const pieces: [number, number][] = [];
      for (const event of overlapping.sort((a, b) => a.start - b.start || a.end - b.end)) {
        const [from, to] = [Math.max(event.start, sourceFrom ?? event.start), Math.min(event.end, sourceTo ?? event.end)];
        const last = pieces.at(-1);
        if (last !== undefined && from <= last[1]) last[1] = Math.max(last[1], to);
        else pieces.push([from, to]);
      }
      const covered = pieces.reduce((sum, [from, to]) => sum + to - from, 0);
      const share = sourceFrom !== null && sourceTo !== null && sourceTo > sourceFrom ? covered / (sourceTo - sourceFrom) : 0;
      const labelled = [...new Set(overlapping.map((event) => event.label))];
      const mostlySound = share >= 0.5 && labelled.length > 0;
      // Every word unsure under a sound event isn't speech evidence at all: Scribe was hearing the noise.
      if (mostlySound && inside.length > 0 && low === inside.length) return [];
      const unsure = low * 2 >= Math.max(inside.length, 1) && low > 0;
      return [
        {
          kind: "unsubtitled_speech",
          clip,
          start: toI64(Math.floor(start * fps)),
          end: toI64(Math.ceil(end * fps)),
          speaker,
          words,
          ...(low > 0 ? { low_confidence_words: low } : {}),
          ...(mostlySound ? { sound_event: labelled.join(", "), sound_event_coverage: Math.round(share * 100) / 100 } : {}),
          fix: mostlySound
            ? `mostly ${labelled.join(" or ")} rather than speech: listen to this range; caption it only if the words are real`
            : unsure
              ? "heard unsure and with nothing on screen: transcribe this range again (transcribe with start/end and again: true), then caption it"
              : "heard with nothing on screen: caption it as the clips around it are (caption_speakers in the intro, add_subtitles after) over this span",
        },
      ];
    });
}

/** Each transcript's words by their middles, earliest first: [middle, index], made once a transcript (it's kept as one object until it changes). */
const middles = new WeakMap<Transcript, Float64Array[]>();

/**
 * The indexes of `transcript`'s words whose middle is in [from, to), in the transcript's order: found by search, not
 * by a walk of every word for each clip (Dec 5, #78: an edit of thousands of cuts walked a long tape's every word for
 * each of them).
 */
function wordsAmid(transcript: Transcript, from: number, to: number): number[] {
  let sorted = middles.get(transcript);
  if (sorted === undefined) {
    const order = transcript.words.map((word, index) => [(word.start + word.end) / 2.0, index] as const).sort((a, b) => a[0] - b[0] || a[1] - b[1]);
    sorted = [Float64Array.from(order, ([middle]) => middle), Float64Array.from(order, ([, index]) => index)];
    middles.set(transcript, sorted);
  }
  const [at, index] = sorted as [Float64Array, Float64Array];
  let [low, high] = [0, at.length];
  while (low < high) {
    const middle = (low + high) >> 1;
    if (at[middle]! < from) low = middle + 1;
    else high = middle;
  }
  const out: number[] = [];
  for (let k = low; k < at.length && at[k]! < to; k++) out.push(index[k]!);
  return out.sort((a, b) => a - b);
}

/** Every word heard on the timeline from the footage's own sound: its frame (its middle's, or its start's) and stem. */
function heardWords(project: Project, transcripts: Map<string, Transcript>, at: "middle" | "start" = "middle"): [number, string][] {
  const fps = fpsOf(project);
  const heard: [number, string][] = [];
  for (const clip of project.clips) {
    if (clip.type !== "audio" || trackOf(project, clip.track)?.muted === true) continue;
    if (footageMedia(project, clip)?.kind !== "video") continue;
    const transcript = transcripts.get(clip.media);
    if (transcript === undefined) continue;
    const to = clip.source_in + (clip.duration / fps) * clip.speed;
    for (const index of wordsAmid(transcript, clip.source_in, to)) {
      const word = transcript.words[index]!;
      const middle = (word.start + word.end) / 2.0;
      const time = at === "middle" ? middle : Math.max(word.start, clip.source_in);
      heard.push([clip.start + toI64(round(((time - clip.source_in) / clip.speed) * fps)), stem(word.text)]);
    }
  }
  return heard.sort((a, b) => a[0] - b[0]);
}

/** The first of `sorted` (by frame or start, earliest first) at or after `frame`. */
function firstAt(sorted: readonly ([number, ...unknown[]] | { start: number })[], frame: number): number {
  let [low, high] = [0, sorted.length];
  while (low < high) {
    const middle = (low + high) >> 1;
    const one = sorted[middle]!;
    if ((Array.isArray(one) ? one[0] : one.start) < frame) low = middle + 1;
    else high = middle;
  }
  return low;
}

/** Whether a time is inside any of `spans` ([from, to)), asked many times: the spans joined once, then a search a question. */
function spansCover(spans: [number, number][]): (at: number) => boolean {
  const joined: [number, number][] = [];
  for (const [from, to] of [...spans].filter(([from, to]) => to > from).sort((a, b) => a[0] - b[0])) {
    const last = joined.at(-1);
    if (last !== undefined && from <= last[1]) last[1] = Math.max(last[1], to);
    else joined.push([from, to]);
  }
  return (at) => {
    let [low, high] = [0, joined.length];
    while (low < high) {
      const middle = (low + high) >> 1;
      if (joined[middle]![0] <= at) low = middle + 1;
      else high = middle;
    }
    return low > 0 && at < joined[low - 1]![1];
  };
}

/**
 * Captions and subtitles whose words aren't what's said while they're up
 * (Mom & Teen's "Come on. Come out here." over "Come on, baby."; Mom Leaves 5
 * Kids' "fault. It's your"): of the line's words and those said under it, at
 * least two and 40% don't match (a word of the line matches one said within a
 * second of it; starred words aren't counted).
 */
export function textNotSaid(project: Project, transcripts: Map<string, Transcript>): unknown[] {
  // Each line looks only at the words and lines near it, found by search in lists sorted once (Dec 5, #78: it filtered
  // every word heard and every line for each line, "filter ← textNotSaid ← auditedGently" in holds of up to 47 s).
  const fps = fpsOf(project);
  const heard = heardWords(project, transcripts);
  const begun = heardWords(project, transcripts, "start");
  // A subtitle up this long after its first word is said reads as late. The
  // lead the subtitles themselves take is 0.3 s (subtitles.ts LEAD_MS), so a
  // line timed that way is never "late"; six frames (0.2 s at 30 fps) was
  // inside the house lead and flagged correct lines (#177).
  const late = toI64(round(0.3 * fps));
  const lead = toI64(Math.floor((seams.subtitles.LEAD_MS / 1000) * fps));
  const second = toI64(round(fps));
  const edge = toI64(round(0.15 * fps));
  const issues: unknown[] = [];
  // Where the footage's own sound plays (B-roll under a narration plays
  // silent): a subtitle or caption with none of it under it says words
  // nobody hears (the comp's teaser captioned Ava over the voice-over).
  const sound = project.clips.filter(
    (clip) =>
      clip.type === "audio" &&
      trackOf(project, clip.track)?.muted !== true &&
      footageMedia(project, clip)?.kind === "video",
  );
  const heardAt = spansCover([...sound.map((audio): [number, number] => [audio.start, clipEnd(audio)]), ...reusedSpans(project)]);
  const lines = project.clips.filter((clip) => clip.type === "text" && /^(Caption|Subtitle)/u.test(clip.name ?? ""));
  // Lines by when they start, and the longest, for the lines up beside each one.
  const byStart = [...lines].sort((a, b) => a.start - b.start);
  const longest = Math.max(0, ...lines.map((line) => line.duration));
  for (const clip of lines) {
    if (clip.type !== "text") continue;
    const middle = clip.start + clip.duration / 2;
    if (!heardAt(middle)) {
      issues.push({ kind: "subtitle_unheard", clip: clip.id, start: clip.start, text: clip.text, fix: "delete it: no footage sound plays under it (B-roll under a narration is silent; subtitles are for what's heard)" });
      continue;
    }
    if (heard.length === 0) continue;
    const shown = splitWhitespace(clip.text)
      .filter((word) => !word.includes("*"))
      .map(stem)
      .filter((word) => word !== "");
    // Late: its first two words said, one after the other, before it came up
    // (JJ, Oct 29–30: "the subtitles are slightly delayed at many places";
    // "we need to sync the subtitles throughout the entire video"): a line
    // left where it was when its footage moved, or timed by a transcript off.
    if ((clip.name ?? "").startsWith("Subtitle") && shown.length >= 2) {
      // The saying of its words nearest where it comes up: a phrase said twice
      // (the Bookkeeper's "Office manager?" and its answer a second later) is
      // late only if the nearest is.
      let said: number | null = null;
      for (let index = firstAt(begun, clip.start - second); index + 1 < begun.length; index++) {
        const [frame, word] = begun[index]!;
        if (frame < clip.start - second) continue;
        if (frame > clip.start + second) break;
        if (word === shown[0] && begun[index + 1]![1] === shown[1] && (said === null || Math.abs(frame - clip.start) < Math.abs(said - clip.start))) said = frame;
      }
      if (said !== null && clip.start - said > late) {
        issues.push({ kind: "subtitle_late", clip: clip.id, start: clip.start, said_at: said, start_by: Math.max(0, said - lead), text: clip.text, fix: "bring it up at start_by (a few frames before its first word), and the lines after it with it when they're late too (they moved with the footage, or the transcript was off: add_subtitles again over the span)" });
      }
    }
    if (shown.length < 3) continue;
    const near = heard.slice(firstAt(heard, clip.start - second), firstAt(heard, clipEnd(clip) + second)).map(([, word]) => word);
    if (near.length === 0) continue;
    const unheard = shown.filter((word) => !near.includes(word)).length;
    const under = heard.slice(firstAt(heard, clip.start + edge), firstAt(heard, clipEnd(clip) - edge)).map(([, word]) => word);
    // People talking over each other: the other's words are on the line
    // stacked with this one, not missing from it ("No. Absolutely not." under
    // the detective's "That was never in your mind whatsoever.").
    const alongside = byStart
      .slice(firstAt(byStart, clip.start - longest), firstAt(byStart, clipEnd(clip)))
      .filter((other) => other !== clip && other.start < clipEnd(clip) && clipEnd(other) > clip.start)
      .flatMap((other) => (other.type === "text" ? splitWhitespace(other.text).map(stem) : []));
    const unshown = under.filter((word) => !shown.includes(word) && !alongside.includes(word)).length;
    const off = unheard + unshown;
    if (off >= 2 && off / (shown.length + unshown) >= 0.4) {
      issues.push({ kind: "text_not_said", clip: clip.id, start: clip.start, text: clip.text });
    }
  }
  return issues;
}

/**
 * Footage that doesn't play its script range whole (Mom & Teen's first teaser
 * stopped before "Yeah, there it is. Goddamn it.": "It is really important
 * that we ensure that the intro and all clips in the video are exactly
 * according to the script"): each range's first and last words found again in
 * the transcript, and more than 0.4 s of it not played by any
 * clip of that media on the footage track (realign_script fixes the cut).
 */
export function offScript(project: Project, transcripts: Map<string, Transcript>): unknown[] {
  const fps = fpsOf(project);
  const base = project.tracks.find((track) => track.kind === "video")?.id;
  const footageOf = footageIds(project);
  const issues: unknown[] = [];
  for (const block of project.script?.blocks ?? []) {
    if (block.kind !== "footage" || block.media == null) continue;
    const transcript = transcripts.get(block.media) ?? { words: [] };
    const offset = block.media_start ?? 0;
    // Where the range plays: found again by its first and last words when the Doc names them, else its own times.
    const [given, until] = block.cut ?? [block.start, block.end];
    const [foundIn, foundOut] = block.words != null && transcript.words.length > 0 ? seams.script.align(transcript.words, null, block.words, block.start - offset, block.end - offset) : [null, null];
    const [cutIn, cutOut] = foundIn !== null && foundOut !== null ? [foundIn, foundOut] : [given - offset, until - offset];
    if (!(cutOut > cutIn)) continue;
    // The range's clip and the footage clips that carry it on, butted on the
    // timeline (a cut for B-roll over it), each picking up within a second of
    // where the last left off: the same moment played elsewhere doesn't count.
    // A recording without picture (a 911 call) plays as sound on any track.
    const call = project.media.find((media) => media.id === block.media)?.kind === "audio";
    const footage = project.clips.filter((clip) => (clip.type === "audio" ? call && soundSourceId(project, clip.media) === block.media : clip.type === "video" && !call && clip.track === base && footageOf(clip.media) === footageOf(block.media!)));
    const span = (clip: Clip): [number, number] => {
      const from = clip.type === "video" || clip.type === "audio" ? clip.source_in : 0;
      const speed = clip.type === "video" || clip.type === "audio" ? clip.speed : 1;
      return [from, from + (clip.duration / fps) * speed];
    };
    // A pause cut out of the range (dead air in a teaser) skips only silence:
    // the next piece may pick up later as long as no word was skipped.
    const words = transcript.words.filter((word) => word.end > cutIn + 0.02 && word.start < cutOut - 0.02 && trim(word.text) !== "");
    const silent = (from: number, to: number) => !words.some((word) => word.end > from + 0.05 && word.start < to - 0.05);
    let current = block.clip == null ? undefined : footage.find((clip) => clip.id === block.clip);
    const played: [number, number][] = [];
    // Its clip gone (cut away, moved, or rebuilt from another recording): what
    // of the range plays anywhere on the footage track counts, the rest is
    // missing (Oct 30: She Left Him's intro lost six ranges this way, and the
    // audit skipped them all).
    const gone = current === undefined;
    if (gone) for (const clip of footage) if (span(clip)[1] > cutIn && span(clip)[0] < cutOut) played.push(span(clip));
    while (current !== undefined) {
      played.push(span(current));
      const [, ends] = span(current);
      const after: Clip = current;
      current = footage.find((clip) => {
        if (clip.start !== clipEnd(after)) return false;
        const picks = span(clip)[0];
        return Math.abs(picks - ends) < 1 || (picks > ends && picks - ends < 15 && silent(ends, picks));
      });
    }
    played.sort((a, b) => a[0] - b[0]);
    // What's not played: the range's words (the stretch before its first and
    // after its last word count as time, as before; pauses between don't).
    let missing = 0;
    const covered = (from: number, to: number) => played.reduce((sum, [a, b]) => sum + Math.max(Math.min(b, to) - Math.max(a, from), 0), 0);
    if (words.length === 0) {
      // Only inside the range: the clips that carry it on past its end don't
      // count their gaps (R3V, Nov 1: a one-second range in silence read as
      // 38.8 s not played, the pieces after it picking up in the silence).
      let at = cutIn;
      for (const [from, to] of played) {
        if (to <= cutIn || from >= cutOut) continue;
        missing += Math.max(Math.min(from, cutOut) - at, 0);
        at = Math.max(at, Math.min(to, cutOut));
      }
      missing += Math.max(cutOut - at, 0);
    } else {
      for (const word of words) {
        const [from, to] = [Math.max(word.start, cutIn), Math.min(word.end, cutOut)];
        missing += Math.max(to - from - covered(from, to), 0);
      }
    }
    if (missing > 0.4) {
      issues.push({
        kind: "off_script",
        range: block.label,
        ...(gone ? { clip_gone: true } : { clip: block.clip }),
        script_seconds: [round(cutIn * 100) / 100, round(cutOut * 100) / 100],
        seconds_not_played: round(missing * 10) / 10,
        fix: gone ? "its clip is gone: put the range back where the script has it, from its own recording, its first word to its last" : "realign_script, or put the range back whole",
      });
    }
  }
  return issues;
}

/**
 * Script ranges played out of the script's order (`script_order`): each
 * range should first play after the one before it does (a teaser replayed
 * later in the body is fine). She Left Him's interview-room teasers had moved
 * into the body ("the clips in the entire intro are not correct according to
 * the script"; "the script is followed 100%").
 */
export function scriptOrder(project: Project): unknown[] {
  const fps = fpsOf(project);
  const base = project.tracks.find((track) => track.kind === "video")?.id;
  const footageOf = footageIds(project);
  // Each range's starts on the timeline, in the script's order.
  const ranges: { label: string; starts: number[] }[] = [];
  for (const block of project.script?.blocks ?? []) {
    if (block.kind !== "footage" || block.media == null) continue;
    const offset = block.media_start ?? 0;
    const [from, to] = (block.cut ?? [block.start, block.end]).map((second) => second - offset) as [number, number];
    const starts = project.clips
      .filter((clip) => clip.type === "video" && clip.track === base && footageOf(clip.media) === footageOf(block.media!) && clip.source_in < to - 0.1 && clip.source_in + (clip.duration / fps) * clip.speed > from + 0.1)
      .map((clip) => clip.start)
      .sort((a, b) => a - b);
    if (starts.length > 0) ranges.push({ label: block.label, starts });
  }
  // The most ranges that play in the script's order (one start each), so one
  // range matched late (its tape reused further on) doesn't make every range
  // after it read as out of order (loop 7 R4, Helpful Son: 69 flags, the fresh
  // read: "the audit is being thrown by the repeats").
  const best: number[][] = ranges.map((range) => range.starts.map(() => 1));
  const from: ([number, number] | null)[][] = ranges.map((range) => range.starts.map(() => null));
  for (let i = 0; i < ranges.length; i++) {
    for (let c = 0; c < ranges[i]!.starts.length; c++) {
      const start = ranges[i]!.starts[c]!;
      for (let j = Math.max(0, i - 400); j < i; j++) {
        for (let d = 0; d < ranges[j]!.starts.length; d++) {
          if (ranges[j]!.starts[d]! <= start + fps && best[j]![d]! + 1 > best[i]![c]!) {
            best[i]![c] = best[j]![d]! + 1;
            from[i]![c] = [j, d];
          }
        }
      }
    }
  }
  let end: [number, number] | null = null;
  ranges.forEach((range, i) => range.starts.forEach((_, c) => {
    if (end === null || best[i]![c]! > best[end[0]]![end[1]]!) end = [i, c];
  }));
  const kept = new Set<number>();
  for (let at: [number, number] | null = end; at !== null; at = from[at[0]]![at[1]]!) kept.add(at[0]);
  const issues: unknown[] = [];
  let before: string | null = null;
  ranges.forEach((range, i) => {
    if (!kept.has(i)) issues.push({ kind: "script_order", range: range.label, plays_at_seconds: round((range.starts[0]! / fps) * 10) / 10, script_has_it_after: before, fix: "move it to where the script has it: after the range before it" });
    else before = range.label;
  });
  return issues;
}

/** Room between the footage's voice and the narration at a cut-in's either end (seconds; Edit leaves 0.4: script.CUT_IN_PAD). */
const ROOM_SECONDS = 0.25;

/**
 * Narration over the footage's own sound (`voiceover_in_footage`): a
 * voice-over that starts while the footage still plays with its sound, or the
 * footage's sound coming back while the narration still talks. The team, on
 * the Bookkeeper: "VO starts here where we are still inside the footage -
 * critical mistake throughout the entire video"; "we start the real sound
 * before we are out of the cut in. Small mistakes like these may not happen
 * anywhere in the video". A fade over the cut (the sounds dissolving) and a
 * few frames either side are fine.
 */
export function narrationInFootage(project: Project, transcripts: Map<string, Transcript> = new Map()): unknown[] {
  if (addons.has(project, "essay-checks") || addons.has(project, "short-form")) return [];
  const fps = fpsOf(project);
  const near = Math.round(fps / 5);
  const audible = (clip: Clip): boolean => clip.type === "audio" && clip.volume_db > -30 && trackOf(project, clip.track)?.muted !== true;
  const narrations = project.clips.filter((clip) => audible(clip) && seams.voiceover.isVoiceover(project, clip));
  const footage = project.clips.filter((clip) => audible(clip) && "media" in clip && footageMedia(project, clip)?.kind === "video");
  const issues: unknown[] = [];
  // The words the footage says, on the timeline ([start, end] frames): the
  // clips can meet cleanly while a voice still runs into the narration
  // (Bookkeeper, its fixed v5: six cut-ins started under 0.3 s after a word,
  // two inside it; JJ: "the voiceover starts before the real sound audio is
  // finished… doesn't overlap at either end").
  const room = Math.round(ROOM_SECONDS * fps);
  const spoken: [number, number][] = [];
  for (const sound of footage) {
    if (sound.type !== "audio") continue;
    const words = transcripts.get(sound.media)?.words ?? [];
    const to = sound.source_in + (sound.duration / fps) * sound.speed;
    for (const word of words) {
      if (word.end <= sound.source_in || word.start >= to) continue;
      spoken.push([Math.round(sound.start + ((Math.max(word.start, sound.source_in) - sound.source_in) / sound.speed) * fps), Math.round(sound.start + ((Math.min(word.end, to) - sound.source_in) / sound.speed) * fps)]);
    }
  }
  for (const said of narrations) {
    const last = Math.max(-Infinity, ...spoken.filter(([, until]) => until <= said.start + fps && until > said.start - 3 * fps).map(([, until]) => until));
    const next = Math.min(Infinity, ...spoken.filter(([from]) => from >= clipEnd(said) - fps && from < clipEnd(said) + 3 * fps).map(([from]) => from));
    const seconds = (frames: number) => round((Math.abs(frames) / fps) * 100) / 100;
    if (said.start - last < room) {
      const when = said.start < last ? `${seconds(last - said.start)} s before the footage's last word ends` : `only ${seconds(said.start - last)} s after the footage's last word`;
      issues.push({ kind: "voiceover_in_footage", at: said.start, clip: said.id, speech_until: last, fix: `the narration starts ${when}: leave ${ROOM_SECONDS} s or more (the footage plays a little longer into its room tone, or the narration comes in later)` });
      continue;
    }
    if (next - clipEnd(said) < room) {
      const when = next < clipEnd(said) ? `${seconds(clipEnd(said) - next)} s before the narration ends` : `only ${seconds(next - clipEnd(said))} s after the narration ends`;
      issues.push({ kind: "voiceover_in_footage", at: clipEnd(said), clip: said.id, speech_from: next, fix: `the footage's voice comes back ${when}: leave ${ROOM_SECONDS} s or more (the footage comes back earlier in its room tone, or the narration ends sooner)` });
    }
  }
  for (const said of narrations) {
    for (const sound of footage) {
      if (sound.start < said.start - near && clipEnd(sound) - sound.fade_out > said.start + near) {
        issues.push({ kind: "voiceover_in_footage", at: said.start, clip: said.id, footage: sound.id, footage_until: clipEnd(sound), fix: "start the narration once the footage and its sound are out (after the transition), or end the footage there" });
        break;
      }
      if (sound.start > said.start + near && sound.start + sound.fade_in < clipEnd(said) - near) {
        issues.push({ kind: "voiceover_in_footage", at: sound.start, clip: said.id, footage: sound.id, narration_until: clipEnd(said), fix: "bring the footage (picture and sound) back once the narration has ended, or end the narration first" });
        break;
      }
    }
  }
  return issues;
}

/**
 * Footage shown before the video gets to it (`footage_ahead`): a picture over
 * a cut-in after the intro taken from a script range that only plays later
 * (more than ~45 s on: a cut-in teasing what comes right after it is fine).
 * The team, She Left Him: "It is a complete no-go to show this footage right
 * here, as this is something that appears later in the video"; "Throughout the
 * entire video, we need to ensure that we don't show footage that obviously is
 * something we haven't seen yet".
 */
export function footageAhead(project: Project, introEnd: number): unknown[] {
  const fps = fpsOf(project);
  const base = project.tracks.find((track) => track.kind === "video")?.id;
  const span = (clip: Clip): [number, number] => (clip.type === "video" ? [clip.source_in, clip.source_in + (clip.duration / fps) * clip.speed] : [0, 0]);
  const footageOf = footageIds(project);
  // Where each script range first plays: its footage on the main track with its sound.
  const ranges = (project.script?.blocks ?? []).flatMap((block) => {
    if (block.kind !== "footage" || block.media == null) return [];
    const offset = block.media_start ?? 0;
    const [from, to] = (block.cut ?? [block.start, block.end]).map((second) => second - offset) as [number, number];
    const plays = project.clips.filter((clip) => clip.type === "video" && clip.track === base && footageOf(clip.media) === footageOf(block.media!) && span(clip)[0] < to - 0.1 && span(clip)[1] > from + 0.1 && project.clips.some((sound) => sound.type === "audio" && footageOf(sound.media) === footageOf(clip.media) && sound.start < clipEnd(clip) && clipEnd(sound) > clip.start && sound.volume_db > -30));
    return plays.length === 0 ? [] : [{ label: block.label, media: footageOf(block.media), from, to, at: Math.min(...plays.map((clip) => clip.start)) }];
  });
  const issues: unknown[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "video" || clip.start < introEnd) continue;
    const [from, to] = span(clip);
    // Every range that has this moment (a recap can be in two): the first to play decides.
    const showing = ranges.filter((range) => range.media === footageOf(clip.media) && Math.min(range.to, to) - Math.max(range.from, from) > 0.5).sort((a, b) => a.at - b.at);
    const later = showing[0];
    if (later === undefined || later.at <= clipEnd(clip) + 45 * fps) continue;
    issues.push({ kind: "footage_ahead", clip: clip.id, at: clip.start, shows: later.label, which_plays_at_seconds: round((later.at / fps) * 10) / 10, fix: "show what the video has reached instead (an earlier moment, a photo, a graphic): this footage only plays later" });
  }
  return issues;
}

/** Seconds of nothing said inside a teaser that the audit calls dead air: between two words, and at a clip's ends. */
const DEAD_BETWEEN = 0.9;
const DEAD_AT_END = 0.7;

/**
 * Dead air in the teasers (`spans`: the intro's footage stretches): a pause
 * inside a teaser clip where nothing is said (the team, on a two-second pause
 * in Helpful Wife's first teaser: "dead space like this must be removed").
 * Timeline frames to cut out (remove_time), each with its length.
 */
export function deadAir(project: Project, transcripts: Map<string, Transcript>, spans: [number, number][]): unknown[] {
  const fps = fpsOf(project);
  const issues: unknown[] = [];
  const timeline = (clip: Clip & { source_in: number; speed: number }, at: number) => clip.start + toI64(round(((at - clip.source_in) / clip.speed) * fps));
  for (const clip of project.clips) {
    if (clip.type !== "audio" || clip.volume_db <= -40 || trackOf(project, clip.track)?.muted === true) continue;
    if (footageMedia(project, clip)?.kind !== "video") continue;
    if (!spans.some(([start, end]) => clip.start >= start && clipEnd(clip) <= end)) continue;
    const transcript = transcripts.get(clip.media);
    if (transcript === undefined) continue;
    const from = clip.source_in;
    const to = clip.source_in + (clip.duration / fps) * clip.speed;
    const words = transcript.words.filter((word) => word.end > from && word.start < to && trim(word.text) !== "");
    if (words.length === 0) continue;
    const gaps: [number, number, number][] = [];
    const first = words[0]!;
    const last = words[words.length - 1]!;
    if (first.start - from >= DEAD_AT_END) gaps.push([from, first.start - 0.1, first.start - from]);
    for (let index = 1; index < words.length; index++) {
      const [before, after] = [words[index - 1]!, words[index]!];
      if (after.start - before.end >= DEAD_BETWEEN) gaps.push([before.end + 0.12, after.start - 0.12, after.start - before.end]);
    }
    if (to - last.end >= DEAD_AT_END) gaps.push([last.end + 0.15, to, to - last.end]);
    for (const [start, end, seconds] of gaps) {
      issues.push({
        kind: "dead_air",
        clip: clip.id,
        from: timeline(clip, start),
        to: timeline(clip, end),
        seconds: round(seconds * 10) / 10,
        fix: "remove_time over it (a jump cut inside the teaser: change the punch-in on it so it reads as a cut)",
      });
    }
  }
  return issues;
}
