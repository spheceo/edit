// Subtitled videos the way Repack makes them: every line said in the
// footage, in the speaker's colour (Montserrat 48 on a 75% black box, soft
// shadow, glow in the text's colour, bottom middle), held a second after its
// last word unless the next starts first, one at a time; and the house
// words muted in the sound (cosine ramps) and starred out on screen.
//
// The rules are Repack's (apps/web/src/domain/subtitles.ts: `subtitleCues`,
// `muteSuggestions`, `shownCues`), ported number for number. Not ported:
// people shown side by side when they talk over each other, subtitle
// ranges, positions under faces, and review of each mute (all are muted).
//
// Geometry that lands in the project (box sizes, places) is f32 as it was in
// Rust (`f32` after every step), so the saved numbers come out the same.

import * as fs from "node:fs";
import * as addons from "./addons.ts";
import type { App } from "./app.ts";
import { cachedTranscript, hex, subtitleRow, transcriptOf } from "./captions_core.ts";
import * as diag from "./diag.ts";
import { writeAtomic } from "./files.ts";
import type { Clip, Media, Mute, Project, Rgba, Segment, TextStyle, Transform } from "./model.ts";
import {
  addTrack,
  clipEnd,
  fps as fpsOf,
  freshId,
  mediaOf,
  reusedMedia,
  subtitledSpans,
  subtitlesTrack,
  trackOf,
} from "./project.ts";
import { byteLength, charCount, chars, f32, fixed, get, isAlphabetic, isAlphanumeric, isWhitespace, lines as linesOf, round, splitWhitespace, toI64, trim } from "./rust.ts";
import { movingSeats } from "./moving_seats.ts";
import * as seats from "./seats.ts";
import type {
  ClipMutes,
  Cue,
  Found,
  HouseWords,
  Kept,
  Line,
  SubtitleOptions,
  Suggestion,
  TimedWord,
} from "./seams.ts";
import * as seams from "./seams.ts";
import * as speakers from "./speakers.ts";
import { compareKeys } from "./stable.ts";
import { isSubtitled, SUBTITLE_NAME } from "./store.ts";
import { join } from "./paths.ts";
import { fixTurns } from "./turns.ts";
import * as changes from "./changes.ts";
import { soundSource, soundSourceId } from "./music_removed.ts";
import { spills as post } from "./ai_claude.ts";
import type { Transcript, Word } from "./transcribe.ts";

export type { ClipMutes, Cue, Found, HouseWords, Line, SubtitleOptions, Suggestion, TimedWord } from "./seams.ts";
export { isSubtitled };
// The package's tools register as it loads; the server adds its routes.
export { routes } from "./subtitles_tools.ts";

/** A text clip as a cleanup pass saw it, for saying afterwards which lines it reworded or deleted. */
export interface TextLineSnapshot {
  clip: string;
  name: string;
  start: number;
  end: number;
  text: string;
}

/** One line a cleanup pass reworded (`after`) or deleted (`after: null`). */
export interface TextLineChange {
  /** The line's id before the pass (a rebuild may have replaced the clip itself). */
  clip: string;
  /** Timeline frame the line started at before the pass. */
  start: number;
  before: string;
  after: string | null;
}

/** A cleanup pass's text diff, capped so a tool result stays small; `count` is before capping. */
export interface TextLineChanges {
  count: number;
  lines: TextLineChange[];
}

/** The text clips up between frames `from` and `to`, in timeline order. */
export function textLineSnapshots(project: Project, from: number, to: number): TextLineSnapshot[] {
  return project.clips
    .filter((clip) => clip.type === "text" && clip.start < to && clipEnd(clip) > from)
    .map((clip) => ({ clip: clip.id, name: clip.name ?? "", start: toI64(round(clip.start)), end: toI64(round(clipEnd(clip))), text: clip.type === "text" ? clip.text : "" }))
    .sort((a, b) => a.start - b.start || compareKeys(a.clip, b.clip));
}

/** At most `cap` changes plus how many there were. */
export function compactTextLineChanges(entries: readonly TextLineChange[], cap = 30): TextLineChanges | null {
  if (entries.length === 0) return null;
  return { count: entries.length, lines: entries.slice(0, cap) };
}

function overlapRatio(one: TextLineSnapshot, other: TextLineSnapshot): number {
  const overlap = Math.min(one.end, other.end) - Math.max(one.start, other.start);
  return overlap / Math.max(1, Math.min(one.end - one.start, other.end - other.start));
}

function centre(of: TextLineSnapshot): number {
  return (of.start + of.end) / 2;
}

/**
 * Which text lines a pass reworded or deleted. A clip kept in place is compared
 * with itself (the house-words pass's starring). A removed subtitle is compared
 * with the replacement overlapping it (an exact text first, so a line retimed or
 * rebuilt unchanged isn't a change); with none, it was deleted. Lines only added
 * are not changes of a line that was there, so they're left out.
 */
export function changedTextLines(before: readonly TextLineSnapshot[], after: readonly TextLineSnapshot[], rebuiltPrefix: string | null = null, cap = 30): TextLineChanges | null {
  const taken = new Set<number>();
  const byId = new Map<string, number>();
  const byText = new Map<string, number[]>();
  after.forEach((one, index) => {
    if (!byId.has(one.clip)) byId.set(one.clip, index);
    const same = byText.get(one.text) ?? [];
    same.push(index);
    byText.set(one.text, same);
  });
  const better = (old: TextLineSnapshot, a: [number, TextLineSnapshot] | null, b: [number, TextLineSnapshot]): [number, TextLineSnapshot] => {
    if (a === null) return b;
    const overlap = overlapRatio(old, b[1]) - overlapRatio(old, a[1]);
    if (overlap !== 0) return overlap > 0 ? b : a;
    return Math.abs(centre(b[1]) - centre(old)) < Math.abs(centre(a[1]) - centre(old)) ? b : a;
  };
  const entries: TextLineChange[] = [];
  for (const old of before) {
    const directIndex = byId.get(old.clip);
    if (directIndex !== undefined && !taken.has(directIndex)) {
      taken.add(directIndex);
      const now = after[directIndex]!;
      if (now.text !== old.text) entries.push({ clip: old.clip, start: old.start, before: old.text, after: now.text });
      continue;
    }
    if (rebuiltPrefix === null || !old.name.startsWith(rebuiltPrefix)) continue;
    let exact: [number, TextLineSnapshot] | null = null;
    for (const index of byText.get(old.text) ?? []) {
      if (!taken.has(index) && after[index]!.name.startsWith(rebuiltPrefix)) exact = better(old, exact, [index, after[index]!]);
    }
    let overlapping: [number, TextLineSnapshot] | null = null;
    if (exact === null) {
      after.forEach((one, index) => {
        if (!taken.has(index) && one.name.startsWith(rebuiltPrefix) && overlapRatio(old, one) >= 0.2) overlapping = better(old, overlapping, [index, one]);
      });
    }
    const found = exact ?? overlapping;
    if (found === null) {
      entries.push({ clip: old.clip, start: old.start, before: old.text, after: null });
      continue;
    }
    taken.add(found[0]);
    const replacement = found[1];
    if (replacement.text !== old.text) entries.push({ clip: old.clip, start: old.start, before: old.text, after: replacement.text });
  }
  entries.sort((a, b) => a.start - b.start || compareKeys(a.clip, b.clip));
  return compactTextLineChanges(entries, cap);
}

/**
 * The editors' word lists. Muted and starred out: "word = s**t" sets how
 * one is starred, otherwise its first letter stays ("f***").
 */
export const HOUSE_TERMS = [
  "fuck = f***",
  "fucking = f******",
  "bitch = b****",
  "bitches = b*****",
  "nigga = n****",
  "nigger",
  "ass = a**",
  "shit = s**t",
  "motherfucker = motherf*****",
  "motherfucking = motherf******",
  "cock",
  "choke",
  "dick",
  "neglect",
  "weed",
  "stab",
  "sex",
  "sexual",
  "grooming",
  "predator",
  "porn",
  "pornography",
  "strangulation",
  "suicide",
  "suicidal",
  "rape",
  "rapist",
  "overdose",
  "abuse",
  "crack",
  "cocaine",
  "fentanyl",
  "meth",
  "methamphetamine",
  "heroin",
  "nude",
  "nudity",
  "masturbate",
  // Repack only muted these; starred too since Nov 8 (Marc: "it doesn't star censor the subtitles").
  "kill",
  "shot",
  "shoot",
  "drug",
  "dead",
  "deadly",
  "marijuana",
] as const;
/** Internet Janitor's additional terms: precise silence, first-letter stars. */
export const COMMENTARY_TERMS = ["robbed", "robbery", "die", "dying", "death", "dead", "kill", "drug", "drugs", "marijuana", "murder", "shoot", "shot", "cunt", "faggot", "torture", "armed", "gun", "pussy"] as const;
/**
 * Horror's ban list (its guide: "it doesn't matter whether it's on voice over
 * or clips", cut to silence, never a beep): Internet Janitor's words and
 * their other forms.
 */
export const HORROR_TERMS = [...COMMENTARY_TERMS, "died", "dies", "killed", "killing", "killer", "killers", "murdered", "murderer", "murders", "shooting", "shootings", "shooter", "tortured", "guns", "molest", "molested", "molester", "molestation", "raped", "raping", "sexually", "robber", "robbers"] as const;
const starredTerm = (entry: string) => {
  const term = entry.split("=")[0]!.trim();
  return `${term} = ${starredInPlace(term)}`;
};
const commentaryTerms = [...HOUSE_TERMS, ...COMMENTARY_TERMS].map(starredTerm);
const horrorTerms = [...HOUSE_TERMS, ...HORROR_TERMS].map(starredTerm);
/** The style's own words on top of the house list (commentary, horror): the V1 table's, as the add-on's `list` names them. */
export const styleTerms = (style: string): string[] => style === "commentary" ? commentaryTerms : style === "horror" ? horrorTerms : [];
/**
 * The words muted and starred on top of the house's own, from the project's
 * `muted-words` add-on: its `list`'s (and the house list) and its own `words`.
 * None without it. A V1 project gets its style's, as `styleTerms` gives them.
 */
export function mutedWords(project: addons.Of): string[] {
  if (!addons.has(project, "muted-words")) return [];
  const listed = styleTerms(addons.setting(project, "muted-words", "list") ?? "");
  const own = addons.setting(project, "muted-words", "words") ?? [];
  return own.length === 0 ? listed : [...listed, ...own.map(starredTerm)];
}

/** The channel's own words starred on screen but left heard (`muted-words`' `starred` setting). */
export function starredOnlyWords(project: addons.Of): string[] {
  if (!addons.has(project, "muted-words")) return [];
  return (addons.setting(project, "muted-words", "starred") ?? []).map(starredTerm);
}

/** Every extra word starred on screen here: the muted ones (muted words are always starred too) and the starred-only ones. */
export function starredWords(project: addons.Of): string[] {
  return [...mutedWords(project), ...starredOnlyWords(project)];
}

/**
 * The one word list a channel's captions and subtitles are held to: the house's own list, the channel add-on's
 * extra words, and (only where a run is already a heavy-neglect one) the neglect list. `edit words` prints this;
 * the caption audit uses it, so what is applied and what is checked are the same list.
 */
export function wordList(project: addons.Of, neglect = false): string[] {
  return [...HOUSE_TERMS, ...(neglect ? NEGLECT_TERMS : []), ...starredWords(project)];
}

/** One problem the caption word-list audit found (`word_unstarred`, `caption_overstarred`). */
export interface WordIssue {
  [key: string]: unknown;
  kind: string;
  clip: string;
  start: number;
  text: string;
  word?: string;
  fix: string;
}

/** Letters, digits and stars only, lower-cased: how a starred word on screen is compared. */
function starKey(text: string): string {
  return chars(text.toLowerCase()).filter((c) => isAlphanumeric(c) || c === "*").join("");
}

/** Whether a starred pattern (`k*ds`, `k*****`) could be the concrete word `candidate` once each `*` is one letter. */
function starPatternFits(pattern: string, candidate: string): boolean {
  const [left, right] = [chars(pattern), chars(candidate.toLowerCase())];
  return left.length === right.length && left.every((c, index) => c === "*" || c === right[index]);
}

/** Whether two starred patterns can describe the same word: wherever both show a letter, it is the same letter. */
function starPatternsAgree(a: string, b: string): boolean {
  const [left, right] = [chars(a), chars(b)];
  return left.length === right.length && left.every((c, index) => c === "*" || right[index] === "*" || c === right[index]);
}

/** The concrete single-word forms `suggestions` may star for `term`: plurals, verb forms, and the term itself. */
function formCandidates(term: string): string[] {
  const out = new Set<string>([term, `${term}s`, `${term}es`]);
  for (const stem of verbStems(term)) {
    for (const suffix of ["ed", "ing", "in", "er", "ers", "en", "ive"]) out.add(`${stem}${suffix}`);
  }
  return [...out];
}

interface StarredMatcher {
  candidates: string[];
  displays: string[];
  compounds: string[];
}

/**
 * The starred words a list explains, built once for an audit. A star is an unknown letter: a word is explained when
 * some listed term (or a form `suggestions` would star) can fit under its visible letters. Entries' set displays
 * count too (`bitches = b*****`), and compounds such as chokeslamming are explained by their listed stem.
 */
function starredMatcher(entries: readonly string[]): StarredMatcher {
  const candidates = new Set<string>();
  const displays = new Set<string>();
  const compounds = new Set<string>();
  for (const entry of entries) {
    const [term, display] = parseTerm(entry);
    for (const part of tokens(term)) {
      for (const form of formCandidates(part)) candidates.add(form);
      for (const partAfter of COMPOUNDS[part] ?? []) compounds.add(`${part}${partAfter}`);
    }
    if (display !== null) {
      for (const word of splitWhitespace(display)) {
        const key = starKey(word);
        if (key !== "") displays.add(key);
      }
    }
  }
  return { candidates: [...candidates], displays: [...displays], compounds: [...compounds] };
}

function explainedStar(matcher: StarredMatcher, word: string): boolean {
  const pattern = starKey(word);
  if (pattern === "") return true;
  if (matcher.displays.some((display) => starPatternsAgree(pattern, display))) return true;
  if (matcher.candidates.some((candidate) => starPatternFits(pattern, candidate))) return true;
  return matcher.compounds.some((prefix) => {
    const head = chars(pattern).slice(0, chars(prefix).length).join("");
    return chars(pattern).length >= chars(prefix).length && starPatternFits(head, prefix);
  });
}

/** The words on a text clip as `suggestions` scans them (the same shape `starText` makes). */
function textAsWords(text: string): TimedWord[] {
  return splitWhitespace(text).map((word, index) => ({
    text: word,
    start_ms: index * 100.0,
    end_ms: index * 100.0 + 50.0,
    speaker: null,
  }));
}

const termKey = (term: string): string => tokens(term).join(" ");

interface KeptWordAt {
  term: string;
  at_ms: number;
}

/**
 * Terms deliberately left heard (and therefore left readable), as the media markers record them, made once for an
 * audit. The audit is synchronous and never transcribes, so it reads those markers directly rather than remaking
 * `houseWords`' kept list. Without this the audit would star a word the cleanup pass then un-stars, sending the
 * agent round in a loop.
 */
function keptUnmutedWords(project: Project): KeptWordAt[] {
  const fps = fpsOf(project);
  const end = Math.max(1, ...project.clips.map(clipEnd));
  const sound = [...footageSound(project, 0, end), ...seams.voiceover.voiceoverSound(project, 0, end)];
  const out: KeptWordAt[] = [];
  for (const clip of sound) {
    if (clip.type !== "audio") continue;
    const played = mediaOf(project, clip.media);
    if (played === undefined) continue;
    const media = soundSource(project, played);
    for (const marker of media.markers ?? []) {
      if (marker.name !== NOT_MUTED || marker.note === undefined) continue;
      const atMs = ((clip.start + ((marker.time - clip.source_in) / clip.speed) * fps) / fps) * 1000.0;
      out.push({ term: termKey(marker.note), at_ms: atMs });
    }
  }
  return out;
}

function keptTermsOnScreen(project: Project, text: Extract<Clip, { type: "text" }>, kept: readonly KeptWordAt[]): Set<string> {
  const fps = fpsOf(project);
  const [fromMs, toMs] = [(text.start / fps) * 1000.0 - 500.0, (clipEnd(text) / fps) * 1000.0 + 500.0];
  return new Set(kept.filter((one) => one.at_ms >= fromMs && one.at_ms <= toMs).map((one) => one.term));
}

/** Whether over-starring is this clip's concern: subtitles/captions and the charge/callout texts captions are checked against. */
function captionTextJudged(clip: Extract<Clip, { type: "text" }>): boolean {
  const name = (clip.name ?? "").toLowerCase();
  return name.startsWith("subtitle") || name.startsWith("caption") || ["charge", "callout", "quote"].some((part) => name.includes(part));
}

/**
 * The caption word-list audit (#137), kept here beside the list it checks so both change together. A house or
 * channel word left plain is a miss; neglect-only words (child, children, kid, kids and the violence list) explain
 * stars but are never required outside a neglect run, because `neglect` is a per-run choice rather than project
 * state. Stars are over-starring only when no house, channel, or neglect word could explain them, or when a caption
 * is mostly stars. The video title and words deliberately kept unmuted are skipped, as `starOnScreen` skips them.
 */
export function wordListIssues(project: Project): WordIssue[] {
  const channel = starredWords(project);
  const houseAndChannel = starredMatcher([...HOUSE_TERMS, ...channel]);
  const neglectOnly = starredMatcher(NEGLECT_TERMS);
  const explained = starredMatcher([...HOUSE_TERMS, ...NEGLECT_TERMS, ...channel]);
  // Build the combined house-plus-channel matcher once; every clip's `suggestions` call then reuses the cached lists.
  listsFor(false, channel);
  const keptWords = keptUnmutedWords(project);
  const issues: WordIssue[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "text" || trackOf(project, clip.track)?.hidden === true || isVideoTitle(project.name, clip.text)) continue;
    const text = clip.text;
    const kept = keptTermsOnScreen(project, clip, keptWords);
    const missed = suggestions(textAsWords(text), false, -Number.MAX_VALUE, Number.MAX_VALUE, channel).find((suggestion) => {
      const key = termKey(suggestion.term);
      return ![...kept].some((one) => key === one || isFormOf(key, one) || isFormOf(one, key));
    });
    if (missed !== undefined) {
      issues.push({
        kind: "word_unstarred",
        clip: clip.id,
        start: clip.start,
        word: missed.term,
        text: text.slice(0, 80),
        fix: `star ${JSON.stringify(missed.term)} here, as the channel's word list says`,
      });
    }
    if (!captionTextJudged(clip)) continue;
    const wordsOut = splitWhitespace(text).filter((word) => word !== "");
    const starredOnScreen = wordsOut.filter((word) => word.includes("*"));
    const unexplained = starredOnScreen.filter((word) => !explainedStar(explained, word));
    if (unexplained.length > 0) {
      issues.push({
        kind: "caption_overstarred",
        clip: clip.id,
        start: clip.start,
        word: unexplained[0],
        text: text.slice(0, 80),
        fix: `${JSON.stringify(unexplained[0])} is not on the channel's word list: write it plainly, or add the word to the list if the channel stars it`,
      });
    } else if (wordsOut.length >= 2) {
      // Neglect-only stars are always allowed: a heavy-neglect run can legitimately leave a line mostly about
      // children or violence, and the audit has no way to know whether that run was asked for. House/channel stars
      // still count toward a line so starred there is nothing left to read.
      const counted = starredOnScreen.filter((word) => !(explainedStar(neglectOnly, word) && !explainedStar(houseAndChannel, word)));
      if (counted.length * 2 >= wordsOut.length) {
        issues.push({
          kind: "caption_overstarred",
          clip: clip.id,
          start: clip.start,
          text: text.slice(0, 80),
          fix: "most of this line is stars, so nothing is left to read: keep ordinary words plain",
        });
      }
    }
  }
  return issues;
}
/** Muted and starred out too, only in a heavy neglect case. */
export const NEGLECT_TERMS = [
  "endangerment",
  "kick",
  "hit",
  "punch",
  "beat",
  "blood",
  "lash",
  "whoop",
  "butt",
  "slap",
  "strangle",
  // "risk of injury to a child", read in the charges (the team, on Mom Leaves 5 Kids: "mute child").
  "child",
  "children",
  "kid",
  "kids",
] as const;
/**
 * The listed words that are verbs: their other forms count as them too
 * ("punched", "hitting", "abusive", "fucker"; see `isFormOf`). Every
 * listed word also counts in the plural ("hits", "bitches").
 */
const VERBS = [
  "abuse",
  "beat",
  "choke",
  "drug",
  "fuck",
  "hit",
  "kick",
  "kill",
  "lash",
  "masturbate",
  "neglect",
  "overdose",
  "punch",
  "rape",
  "shoot",
  "slap",
  "stab",
  "strangle",
  "whoop",
];

/**
 * Whether `token` is `term` or a form of it: its plural, and for a verb its
 * past, participles and doers ("punch" → punched, punching, punchin',
 * puncher; "hit" → hitting; "choke" → choked, choking; "beat" → beaten;
 * "abuse" → abusive).
 */
export function isFormOf(token: string, term: string): boolean {
  if (token === term) return true;
  if (!token.startsWith(term)) return isVerbForm(token, term);
  const rest = token.slice(term.length);
  return rest === "s" || rest === "es" || isVerbForm(token, term) || (COMPOUNDS[term] ?? []).some((part) => rest.startsWith(part));
}

/**
 * Words a listed one is the start of, as one word: the Cop teaser's victim
 * said "chokeslamming", which kept its sound and letters. Only these: "ass"
 * starts "assume", "cock" "cockpit".
 */
const COMPOUNDS: Record<string, string[]> = { choke: ["slam", "hold"] };

function verbStems(term: string): string[] {
  if (!VERBS.includes(term)) return [];
  const letters = chars(term);
  const vowel = (c: string | undefined) => c !== undefined && "aeiou".includes(c);
  // hit → hitt-ing, slap → slapp-ed: a short vowel between two consonants.
  let doubled = false;
  if (letters.length >= 3) {
    const [a, b, c] = letters.slice(-3) as [string, string, string];
    doubled = !vowel(a) && vowel(b) && !vowel(c) && !"wxy".includes(c);
  }
  const base = term.endsWith("e") ? term.slice(0, -1) : term;
  return [base, ...(doubled ? [`${term}${letters[letters.length - 1]}`] : [])];
}

function isVerbForm(token: string, term: string): boolean {
  return verbStems(term).some(
    (stem) => token.startsWith(stem) && ["ed", "ing", "in", "er", "ers", "en", "ive"].includes(token.slice(stem.length)),
  );
}

/**
 * A muted word in the narration keeps its first sound ("bl-"), at most this
 * long (ms) and at most `VOICEOVER_ONSET_SHARE` of the word: a word cut out
 * whole from a voice reads as a mistake in the edit (the team, on "blood").
 */
const VOICEOVER_ONSET_MS = 120.0;
const VOICEOVER_ONSET_SHARE = 0.4;
/** The media marker that keeps a house word unmuted where it's said (`mute_house_words` keep). */
export const NOT_MUTED = "not muted";

/** Where a file's words were kept unmuted (ms into it). */
const notMutedAt = (media: Media): number[] => (media.markers ?? []).filter((marker) => marker.name === NOT_MUTED).map((marker) => marker.time * 1000.0);
/** Whether a suggested mute is one of those kept words. */
const keptUnmuted = (notMuted: readonly number[], suggestion: { start_ms: number; end_ms: number }): boolean =>
  notMuted.some((at) => at >= suggestion.start_ms - 250.0 && at <= suggestion.end_ms + 250.0);

/** A muted word is silenced from a little before it starts (ms). */
const MUTE_LEAD_MS = 30.0;
/** And a little after it ends (Repack's default padding, ms). */
const MUTE_PADDING_MS = 25.0;
/**
 * A word timed as an instant was said over someone else, earlier than its
 * time: its mute reaches back to the speaker's word before, at most this far.
 */
const COLLAPSED_REACH_MS = 1500.0;
/** How long a subtitle may stay after its last word, unless the next one starts first. */
export const DEFAULT_HOLD_MS = 1000.0;
/** Names the subtitle clips (as add_subtitles does), so either replaces the other. */
const NAME = SUBTITLE_NAME;

function collapsed(word: TimedWord): boolean {
  return word.end_ms - word.start_ms < 40.0;
}

/**
 * Repack's `subtitleCues`: a new subtitle on a change of speaker, a pause
 * over 750 ms, past 3.5 s, or past 52 characters; and after a sentence ends.
 */
export function segment(words: TimedWord[]): Cue[] {
  const cues: Cue[] = [];
  let from = 0;
  let to = 0;
  const flush = () => {
    if (to > from) {
      const part = words.slice(from, to);
      const first = part[0]!;
      cues.push({
        words: [from, to],
        start_ms: round(first.start_ms),
        end_ms: round(part.reduce((end, word) => Math.max(end, word.end_ms), -Number.MAX_VALUE)),
        text: part.map((word) => word.text).join(" "),
        speaker: first.speaker,
      });
    }
    from = to;
  };
  words.forEach((word, index) => {
    if (to > from) {
      const first = words[from]!;
      const last = words[to - 1]!;
      let joined = charCount(word.text);
      for (let at = from; at < to; at++) joined += charCount(words[at]!.text) + 1;
      if (
        word.speaker !== first.speaker ||
        // The same pause that still joins a muted phrase, so one
        // never spans two subtitles.
        word.start_ms - last.end_ms > 750.0 ||
        word.end_ms - first.start_ms > 3500.0 ||
        joined > 52
      ) {
        flush();
      }
    }
    if (to === from) {
      from = index;
      to = index;
    }
    to = index + 1;
    const end = chars(word.text).pop();
    if (end === "." || end === "!" || end === "?") flush();
  });
  flush();
  return cues;
}

/** Repack's tokeniser: /[\p{L}\p{N}]+(?:['’][\p{L}]+)?/gu on lowercase text. */
export function tokens(text: string): string[] {
  const all = chars(text.toLowerCase());
  const out: string[] = [];
  let at = 0;
  while (at < all.length) {
    if (!isAlphanumeric(all[at])) {
      at += 1;
      continue;
    }
    const start = at;
    while (isAlphanumeric(all[at])) at += 1;
    if ((all[at] === "'" || all[at] === "’") && isAlphabetic(all[at + 1])) {
      at += 1;
      while (isAlphabetic(all[at])) at += 1;
    }
    out.push(all.slice(start, at).join(""));
  }
  return out;
}

/** "shit = s**t" as the word and how it is starred; a plain word has no set form. */
export function parseTerm(entry: string): [string, string | null] {
  const parts = entry.split("=").map(trim);
  const term = parts[0] ?? "";
  const display = parts[1];
  return [term, display === undefined || display === "" ? null : display];
}

/** A listed word or phrase as `suggestions` matches it. */
interface Listed {
  key: string;
  term: string;
  display: string | null;
  parts: string[];
}

/**
 * The lists `suggestions` matches, longest first, with each entry's place found by its first word (`first`), and the
 * single words by the first letter another form of them starts with (`loose`, `looseAny` for one with none): a word
 * is tried only against the entries it could be, in the list's order. Every entry was tried at every word, twice
 * (Dec 2, #26: an effect's code, 77,000 words of it in a wave's numbers, took 3.8 s on mandalorian and held kenobi's
 * server 12 s in `every ← suggestions ← unstarredIn`). Made once for each list.
 */
interface Lists {
  listed: Listed[];
  first: Map<string, number[]>;
  loose: Map<string, number[]>;
  looseAny: number[];
}

const listsMade = new Map<string, Lists>();

/** The first letter of `text` (a whole code point, as `chars` has it), or "". */
const firstLetter = (text: string): string => {
  const point = text.codePointAt(0);
  return point === undefined ? "" : String.fromCodePoint(point);
};

function listsFor(neglect: boolean, extra: readonly string[]): Lists {
  const key = `${neglect ? 1 : 0}\u0000${extra.join("\u0000")}`;
  const made = listsMade.get(key);
  if (made !== undefined) return made;
  let listed: Listed[] = [];
  // A later entry with a set form ("word = w**d") replaces an earlier one.
  const add = (entry: string, override = false) => {
    const [term, display] = parseTerm(entry);
    const parts = tokens(term);
    const key = parts.join(" ");
    if (parts.length === 0) return;
    const fresh: Listed = { key, term, display, parts };
    const known = listed.findIndex((other) => other.key === key);
    if (known < 0) listed.push(fresh);
    else if (override) listed[known] = fresh;
  };
  for (const entry of HOUSE_TERMS) add(entry, true);
  if (neglect) {
    for (const entry of NEGLECT_TERMS) add(entry);
  }
  // A video's own words (a Doc's "Blur this"), muted and starred like the house's.
  for (const entry of extra) add(entry, entry.includes("="));
  // Longest first (a stable sort, as Rust's).
  listed = [...listed].sort((a, b) => b.parts.length - a.parts.length);
  const first = new Map<string, number[]>();
  const loose = new Map<string, number[]>();
  const looseAny: number[] = [];
  listed.forEach((term, index) => {
    const head = term.parts[0]!;
    first.set(head, [...(first.get(head) ?? []), index]);
    if (term.parts.length !== 1) return;
    // Every form of a word starts with it, or with it less a last "e" (`isFormOf`: "choke" → "choking").
    const stem = head.endsWith("e") ? head.slice(0, -1) : head;
    const letter = firstLetter(stem);
    if (letter === "") looseAny.push(index);
    else loose.set(letter, [...(loose.get(letter) ?? []), index]);
  });
  const lists = { listed, first, loose, looseAny };
  // Each video's own words make lists of their own: a few kept, never a pile.
  if (listsMade.size >= 32) listsMade.clear();
  listsMade.set(key, lists);
  return lists;
}

/** Two lists of places in the list, each in order, as one in order. */
function inOrder(a: readonly number[], b: readonly number[]): readonly number[] {
  if (b.length === 0) return a;
  if (a.length === 0) return b;
  return [...a, ...b].sort((x, y) => x - y);
}

/**
 * Repack's `muteSuggestions` with the house lists (and the neglect list
 * when `neglect`): whole words and phrases, longest first, a phrase's words
 * from one speaker with no pause over 750 ms; muted from 30 ms before the
 * first word (further back for a word timed as an instant) to 25 ms after
 * the last, within `fromMs`..`toMs`.
 */
export function suggestions(words: TimedWord[], neglect: boolean, fromMs: number, toMs: number, extra: readonly string[] = []): Suggestion[] {
  const stream: [string, number][] = [];
  words.forEach((word, index) => {
    for (const token of tokens(word.text)) stream.push([token, index]);
  });
  const { listed, first: byFirst, loose: byLetter, looseAny } = listsFor(neglect, extra);
  const out: Suggestion[] = [];
  let i = 0;
  while (i < stream.length) {
    const token = stream[i]![0];
    // Words as listed first; then another form of one ("punched").
    matched: for (const loose of [false, true]) {
      for (const at of loose ? inOrder(byLetter.get(firstLetter(token)) ?? [], looseAny) : (byFirst.get(token) ?? [])) {
        const term = listed[at]!;
        if (loose && term.parts.length !== 1) continue;
        if (i + term.parts.length > stream.length) continue;
        const found = stream.slice(i, i + term.parts.length);
        const fits = found.every(([token, index], j) => {
          const part = term.parts[j];
          if (part === undefined) return false;
          if (!(token === part || (loose && isFormOf(token, part)))) return false;
          if (j === 0) return true;
          const previous = found[j - 1]!;
          const word = words[index];
          const before = words[previous[1]];
          if (word === undefined || before === undefined) return false;
          return word.speaker === before.speaker && word.start_ms - before.end_ms <= 750.0;
        });
        if (!fits) continue;
        const firstIndex = found[0]![1];
        const lastIndex = found[found.length - 1]![1];
        const first = words[firstIndex];
        if (first === undefined) continue;
        let saidFrom = first.start_ms;
        if (collapsed(first)) {
          saidFrom = Math.max(first.start_ms - COLLAPSED_REACH_MS, 0.0);
          for (let back = firstIndex - 1; back >= 0; back--) {
            const before = words[back]!;
            if (before.end_ms <= saidFrom) break;
            if (before.speaker === first.speaker && !collapsed(before)) {
              saidFrom = before.end_ms;
              break;
            }
          }
        }
        const saidUntil = found.reduce((end, [, index]) => Math.max(end, words[index]?.end_ms ?? -Number.MAX_VALUE), -Number.MAX_VALUE);
        const startMs = round(Math.max(fromMs, saidFrom - MUTE_LEAD_MS));
        const endMs = round(Math.min(toMs, saidUntil + MUTE_PADDING_MS));
        const lastEnd = words[lastIndex]?.end_ms ?? -Number.MAX_VALUE;
        if (startMs < endMs && first.start_ms < toMs && lastEnd > fromMs) {
          // Another form is starred as written: "punched" → "p******".
          const token = found[0]![0];
          const [said, display] = loose && token !== term.key ? [token, null] : [term.term, term.display];
          out.push({
            term: said,
            display,
            word: firstIndex,
            at_ms: round(first.start_ms),
            start_ms: startMs,
            end_ms: endMs,
          });
        }
        i += term.parts.length - 1;
        break matched;
      }
    }
    i += 1;
  }
  return out;
}

/** A word starred out, its first letter kept: "n****". */
function starred(word: string): string {
  return chars(word)
    .map((c, i) => (i === 0 ? c : "*"))
    .join("");
}

/** `written` starred word for word, every space and punctuation mark left where it is (word timings count words). */
function starredInPlace(written: string): string {
  const out: string[] = [];
  let run = "";
  for (const c of chars(written)) {
    if (isAlphanumeric(c)) {
      run += c;
    } else {
      out.push(...chars(starred(run)));
      run = "";
      out.push(c);
    }
  }
  out.push(...chars(starred(run)));
  return out.join("");
}

/** A word's set form in the case it was written: "Shit" → "S**t". */
function inCase(display: string, written: string): string {
  const first = chars(written)[0];
  const upper = first !== undefined && first.toUpperCase() === first;
  const letters = chars(display);
  if (upper && letters.length > 0) return letters[0]!.toUpperCase() + letters.slice(1).join("");
  return display;
}

/**
 * Where `term` is written in `text` as whole words with any punctuation or
 * spacing between them (Repack's `termPattern`): char ranges, in order.
 */
function termSpans(text: string[], term: string): [number, number][] {
  const parts = tokens(term).map(chars);
  if (parts.length === 0) return [];
  const lower = text.map((c) => chars(c.toLowerCase())[0] ?? c);
  const word = (at: number) => isAlphanumeric(lower[at]);
  const spans: [number, number][] = [];
  let start = 0;
  scan: while (start < lower.length) {
    if (start > 0 && word(start - 1)) {
      start += 1;
      continue;
    }
    let at = start;
    for (let n = 0; n < parts.length; n++) {
      const part = parts[n]!;
      if (n > 0) {
        const gap = at;
        while (at < lower.length && !word(at)) at += 1;
        if (at === gap) {
          start += 1;
          continue scan;
        }
      }
      if (at + part.length > lower.length || part.some((c, j) => lower[at + j] !== c)) {
        start += 1;
        continue scan;
      }
      at += part.length;
    }
    if (word(at)) {
      start += 1;
      continue;
    }
    spans.push([start, at]);
    start = Math.max(at, start + 1);
  }
  return spans;
}

/**
 * A subtitle's text with its starred terms starred out: their set form
 * ("f***") in the written case, else each word's first letter and stars.
 */
export function star(text: string, found: Suggestion[], spare: readonly { term: string; nth: number }[] = []): string {
  let letters = chars(text);
  const done: string[] = [];
  for (const suggestion of found) {
    if (done.includes(suggestion.term)) continue;
    done.push(suggestion.term);
    const out: string[] = [];
    let at = 0;
    for (const [index, [from, to]] of termSpans(letters, suggestion.term).entries()) {
      out.push(...letters.slice(at, from));
      const written = letters.slice(from, to).join("");
      // An occurrence kept unmuted (`spare`: which of the term's occurrences, counting from 0) is left as said.
      if (spare.some((one) => one.term === suggestion.term && one.nth === index)) {
        out.push(...chars(written));
        at = to;
        continue;
      }
      if (suggestion.display !== null && splitWhitespace(inCase(suggestion.display, written)).length === splitWhitespace(written).length) {
        out.push(...chars(inCase(suggestion.display, written)));
      } else {
        // A display that joins or drops words would part the text from its word_times: star in place instead.
        out.push(...chars(starredInPlace(written)));
      }
      at = to;
    }
    out.push(...letters.slice(at));
    letters = out;
  }
  return letters.join("");
}

/**
 * Repack's `shownCues`, one at a time: each held `holdMs` after its last
 * word but never past the next one's start or `untilMs`; one starting while
 * another is up waits for it; one left no time is dropped. Lines of `silent`
 * speakers (radio, background talk: they talk over the conversation rather
 * than instead of it) are left out first and cut nothing short; lines of
 * `hidden` ones that aren't silent (only the narrator) still end the line
 * before them, then go.
 *
 * `together` (interrogations): people talking over each other are shown at
 * once. Each person's lines go one at a time; a line ends at the next one
 * that doesn't talk over it (the same person's, or anyone's starting after
 * it is said).
 */
export function shown(
  given: Line[],
  holdMs: number,
  fromMs: number,
  untilMs: number,
  together: boolean,
  silent: (speaker: string) => boolean,
  hidden: (speaker: string) => boolean,
): Line[] {
  const cues: Line[] = given
    .filter((line) => line.start_ms < untilMs && line.end_ms > fromMs)
    .filter((line) => trim(line.text) !== "" && !silent(line.speaker))
    .map((line) => ({ ...line, start_ms: Math.max(line.start_ms, fromMs), end_ms: Math.min(line.end_ms, untilMs) }));
  cues.sort((a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms);
  readable(cues, together, fromMs, (speaker) => hidden(speaker));
  const nextStart: (number | null)[] = new Array(cues.length).fill(null);
  for (let i = cues.length - 1; i >= 0; i--) {
    const cue = cues[i]!;
    const next = cues[i + 1];
    nextStart[i] = next !== undefined && next.start_ms > cue.start_ms ? next.start_ms : (nextStart[i + 1] ?? null);
  }
  let shownUntil = 0.0;
  const speakerUntil = new Map<string, number>();
  let out: Line[] = [];
  cues.forEach((cue, i) => {
    if (together) {
      let tied = false;
      for (let j = i + 1; j < cues.length && cues[j]!.start_ms === cue.start_ms; j++) {
        if (cues[j]!.speaker === cue.speaker) tied = true;
      }
      const cut = cues.slice(i + 1).find((next) => next.start_ms > cue.start_ms && (next.speaker === cue.speaker || next.start_ms >= cue.end_ms));
      const cutAt = cut === undefined ? Number.POSITIVE_INFINITY : cut.start_ms;
      let endMs = Math.min(cue.end_ms + (tied ? 0.0 : holdMs), untilMs, cutAt);
      const startMs = Math.max(cue.start_ms, speakerUntil.get(cue.speaker) ?? 0.0);
      // Readable however quick the reply after it: a line held into
      // another speaker's stacks over it (overlap mode's way). Never into
      // the same person's next line, which would then start late.
      const own = cues.slice(i + 1).find((next) => next.speaker === cue.speaker && next.start_ms >= cue.start_ms);
      endMs = Math.max(endMs, Math.min(startMs + MIN_SHOWN_MS, untilMs, own?.start_ms ?? Number.POSITIVE_INFINITY));
      speakerUntil.set(cue.speaker, endMs);
      out.push({ ...cue, start_ms: startMs, end_ms: endMs });
      return;
    }
    const tied = cues[i + 1]?.start_ms === cue.start_ms;
    let endMs = Math.min(cue.end_ms + (tied ? 0.0 : holdMs), untilMs, nextStart[i] ?? Number.POSITIVE_INFINITY);
    const startMs = Math.max(cue.start_ms, shownUntil);
    if (endMs < startMs) endMs = startMs;
    shownUntil = Math.max(shownUntil, endMs);
    out.push({ ...cue, start_ms: startMs, end_ms: endMs });
  });
  out = out.filter((cue) => cue.end_ms > cue.start_ms && !hidden(cue.speaker));
  if (!together) holdReadable(out, untilMs);
  return out;
}

/**
 * The least time a line stays up: under this it flashes past unread (a
 * finished subtitled video had 28 lines, "No.", "Yeah.", up for a single
 * frame, squeezed in before a quick answer).
 */
export const MIN_SHOWN_MS = 400.0;

/**
 * Holds every line at least MIN_SHOWN_MS (not past `untilMs`) where it can
 * without starting the next one late: `readable` has already made room
 * where there is any, and a next line never waits (a subtitle after its
 * words reads as out of sync; 19 of a 29-minute interrogation's lines were).
 */
function holdReadable(cues: Line[], untilMs: number): void {
  cues.forEach((cue, i) => {
    const next = cues[i + 1];
    const least = Math.min(cue.start_ms + MIN_SHOWN_MS, untilMs, next === undefined ? Number.POSITIVE_INFINITY : Math.max(next.start_ms, cue.start_ms));
    cue.end_ms = Math.max(cue.end_ms, least);
  });
}

/** How far before its first word a line may come up, to be read (ms): about six frames. */
export const LEAD_MS = 250.0;
/** A line joined with the same person's next stays this short (characters)… */
const JOINED_CHARS = 70;
/** …and up no longer than this (ms). */
const JOINED_MS = 6000.0;

/**
 * Makes room for every line to be read (MIN_SHOWN_MS) before the line that
 * cuts it short (the same person's next in `together`, anyone's next
 * otherwise) without starting that one late: a line is first joined with the
 * same person's next when they follow on ("No." "I didn't."), else it comes
 * up earlier, at most LEAD_MS before its first word and never into the line
 * before it while that one is still being said or read. What's left is
 * shorter than MIN_SHOWN_MS rather than late. Never joins two people.
 */
export function readable(cues: Line[], together: boolean, fromMs: number, hidden: (speaker: string) => boolean = () => false): void {
  const cutter = (i: number) => {
    const cue = cues[i]!;
    for (let j = i + 1; j < cues.length; j++) {
      const next = cues[j]!;
      // The same person's line starting at the same moment cuts it too
      // (a collapsed "Okay." on their next line's first word).
      if (next.start_ms < cue.start_ms || (next.start_ms === cue.start_ms && next.speaker !== cue.speaker)) continue;
      if (!together || next.speaker === cue.speaker) return j;
    }
    return null;
  };
  let i = 0;
  while (i < cues.length) {
    const cue = cues[i]!;
    const j = cutter(i);
    const next = j === null ? undefined : cues[j];
    if (next === undefined || hidden(cue.speaker) || next.start_ms - cue.start_ms >= MIN_SHOWN_MS) {
      i += 1;
      continue;
    }
    const text = `${cue.text} ${next.text}`;
    if (next.speaker === cue.speaker && charCount(text) <= JOINED_CHARS && Math.max(cue.end_ms, next.end_ms) - cue.start_ms <= JOINED_MS) {
      cue.text = text;
      cue.end_ms = Math.max(cue.end_ms, next.end_ms);
      if (cue.media === next.media && cue.source_end !== undefined && next.source_end !== undefined) cue.source_end = Math.max(cue.source_end, next.source_end);
      cues.splice(j!, 1);
      continue;
    }
    // Up earlier, into the time the line before can spare.
    let earliest = Math.max(cue.start_ms - LEAD_MS, fromMs);
    for (let k = i - 1; k >= 0; k--) {
      const before = cues[k]!;
      if (together && before.speaker !== cue.speaker) continue;
      if (hidden(before.speaker)) continue;
      earliest = Math.max(earliest, before.end_ms, before.start_ms + MIN_SHOWN_MS);
      break;
    }
    const wanted = next.start_ms - MIN_SHOWN_MS;
    if (wanted < cue.start_ms) cue.start_ms = Math.max(Math.min(cue.start_ms, Math.max(wanted, earliest)), 0.0);
    i += 1;
  }
}

/**
 * Whether a role's lines are hidden: the narrator, radio traffic and
 * background talk (a second conversation behind the one followed).
 */
/** A full edit, with narration of its own (cut-ins, a voice-over), not a subtitle video. */
export function fullEdit(project: Project): boolean {
  return (project.script?.blocks ?? []).some((block) => block.kind === "narration") || project.clips.some((clip) => clip.name === "Voice-over");
}

export function hiddenRole(role: string): boolean {
  return role === "narrator" || role === "dispatch" || role === speakers.BACKGROUND;
}

/**
 * Whether a hidden role's lines also cut nothing short: every hidden one
 * but the narrator, since they talk over the conversation rather than
 * instead of it (Repack's silentRadio).
 */
export function silentRole(role: string): boolean {
  return hiddenRole(role) && role !== "narrator";
}

/**
 * A voice's role: the one the transcript gives, else read from its name
 * (only what decides whether it shows: narrator or radio).
 */
export function roleOf(role: string | null | undefined, name: string): string {
  if (role !== null && role !== undefined) return role;
  const words = tokens(name);
  const has = (list: string[]) => words.some((word) => list.includes(word));
  if (has(["narrator"])) return "narrator";
  if (has(["dispatch", "dispatcher", "radio", "scanner"])) return "dispatch";
  return "other";
}

/**
 * Repack's house style at this project's size, in `color`: Montserrat
 * SemiBold 48 on a 75% black box (padding 12 × 8), drop shadow 0.65 at 3 px
 * and 112°, size 6, blur 8, a glow in the text's own colour (0.5, radius
 * 46), as wide as 80% of the frame, bottom middle (y 90%).
 */
export function houseStyle(width: number, height: number, color: Rgba): TextStyle {
  const k = f32(height / 1080.0);
  return {
    font: "Montserrat",
    weight: 600,
    size: round(f32(48.0 * k)),
    color,
    tracking: 0.0,
    line_height: 1.15,
    glow: { enabled: true, color: null, radius: f32(46.0 * k), strength: 0.5 },
    max_width: round(f32(f32(f32(width) * f32(0.8)) - f32(24.0 * k))),
    background: { color: [0, 0, 0, 1], opacity: 0.75, pad_x: f32(12.0 * k), pad_y: f32(8.0 * k), border: 0, border_color: [1, 1, 1, 1] },
    shadow: { color: [0, 0, 0, 1], opacity: 0.65, distance: f32(3.0 * k), angle: 112.0, size: f32(6.0 * k), blur: f32(8.0 * k) },
  };
}

/**
 * Segments covering `[0, duration)`: the gaps between `given` (sorted) as
 * footage, overlaps trimmed, and neighbours of one kind (and note) joined.
 */
export function fillSegments(given: Segment[], duration: number): Segment[] {
  const out: Segment[] = [];
  let at = 0;
  const push = (segment: Segment) => {
    if (segment.end <= segment.start) return;
    const last = out[out.length - 1];
    if (last !== undefined && last.kind === segment.kind && (last.note ?? "") === (segment.note ?? "")) {
      last.end = segment.end;
      return;
    }
    out.push(segment);
  };
  for (const segment of given) {
    const start = Math.max(segment.start, at);
    const end = Math.min(segment.end, duration);
    if (end <= start) continue;
    push({ start: at, end: start, kind: "footage" });
    push({ ...segment, start, end });
    at = end;
  }
  push({ start: at, end: duration, kind: "footage" });
  return out;
}

/**
 * Faster than anyone talks (characters a second, spaces aside): the words'
 * times are wrong. Quick talk reaches ~28 ("Now, you stay right here." in
 * 0.74 s, timed right): at 25 a 29-minute interrogation had 75 lines up
 * over a quarter second before anyone spoke.
 */
const CRAMMED_CPS = 36.0;
/** How long a line needs to be read at least: this many ms a character… */
const READ_MS_PER_CHAR = 60.0;
/** …and never less than this. */
const READ_MS = 800.0;

/**
 * Lines whose words are crammed faster than anyone talks ("Anything in your
 * pocket?" in 0.4 s, after a word stretched over the silence where it was
 * really said) get the time they need to be read: taken from the gap
 * before them, where the words most likely were, else the next line waits
 * (`shown` sequences them).
 */
export function uncram(lines: Line[]): void {
  lines.sort((a, b) => a.start_ms - b.start_ms);
  let before = Number.NEGATIVE_INFINITY;
  for (const line of lines) {
    const count = chars(line.text).filter((c) => !isWhitespace(c)).length;
    const span = line.end_ms - line.start_ms;
    if (count >= 8.0 && span < (count / CRAMMED_CPS) * 1000.0) {
      const needed = Math.max(count * READ_MS_PER_CHAR, READ_MS);
      // Back into the gap only when the word before was stretched over it
      // (the words were said there); else at most LEAD_MS before them, and
      // held longer instead.
      const reach = line.doubtful === true ? Number.POSITIVE_INFINITY : LEAD_MS;
      line.start_ms = Math.max(Math.min(line.start_ms, Math.max(line.end_ms - needed, before, line.start_ms - reach)), 0.0);
      if (line.end_ms - line.start_ms < needed) line.end_ms = line.start_ms + needed;
    }
    before = Math.max(before, line.end_ms);
  }
}

/**
 * The longest anyone takes to say `word` (ms): transcription sometimes
 * stretches a word's end over the silence after it ("right." for 9 s), which
 * would hold its subtitle up and rush the next. About a second for a short
 * word, more for a long one; numbers ("$8,320") are said in many words, so
 * they keep their time.
 */
export function longestMs(word: string): number {
  if (/[0-9]/.test(word)) return Number.POSITIVE_INFINITY;
  const letters = chars(word).filter(isAlphabetic).length;
  return Math.max(120.0 * letters + 500.0, 1000.0);
}

/** Between two subtitles stacked because their people talk at once, in 1080p pixels. */
const STACK_GAP = 12.0;

/**
 * Where a face in a footage clip is on the project's frame (both in %): the
 * clip's picture fitted to the frame, scaled and moved by its transform.
 */
export function onProject(dot: seats.Dot, media: [number, number], transform: Transform, frame: [number, number]): seats.Dot {
  const [fw, fh] = [Math.max(frame[0], 1), Math.max(frame[1], 1)];
  const [mw, mh] = [Math.max(media[0], 1), Math.max(media[1], 1)];
  const fit = Math.min(fw / mw, fh / mh) * f32(transform.scale);
  const x = fw / 2.0 + f32(transform.x) + (dot.x / 100.0 - 0.5) * mw * fit;
  const y = fh / 2.0 + f32(transform.y) + (dot.y / 100.0 - 0.5) * mh * fit;
  return { x: (x / fw) * 100.0, y: (y / fh) * 100.0, h: (dot.h * mh * fit) / fh };
}

/**
 * A footage clip as subtitles look it up: start, end (frames), media,
 * source_in, speed, transform and the media's size.
 */
type Footage = [start: number, end: number, media: string, sourceIn: number, speed: number, transform: Transform, size: [number, number]];

/**
 * About how big a house-style subtitle's box is (project pixels) with its
 * text wrapped at `textWidth`: Montserrat SemiBold averages ~0.58 em.
 */
export function boxSize(text: string, textWidth: number, k: number): [number, number] {
  const size = f32(48.0 * k);
  const width = Math.max(f32(textWidth), size);
  let count = 0.0;
  let widest = 0.0;
  for (const line of linesOf(text)) {
    const natural = f32(f32(charCount(line) * f32(0.58)) * size);
    count = f32(count + Math.max(Math.ceil(f32(natural / width)), 1.0));
    widest = Math.max(widest, Math.min(natural, width));
  }
  return [f32(widest + f32(24.0 * k)), f32(f32(f32(Math.max(count, 1.0) * size) * f32(1.15)) + f32(16.0 * k))];
}

/**
 * A line under its speaker's face, the way Repack lays it out
 * (subtitleLayout): 80 px under the face (more for a big face), at most
 * 40% of the frame wide (less near an edge, never under 28%), beside the
 * face, towards the middle, when under it would leave the frame; none for
 * a face in a bottom corner (those stay bottom middle). Returns the box's
 * centre from the frame's centre, the text's wrap width and the box's size.
 */
export function underFace(
  dot: seats.Dot,
  text: string,
  width: number,
  height: number,
  k: number,
): [x: number, y: number, textWidth: number, boxWidth: number, boxHeight: number] | null {
  const [x, y] = [f32(dot.x), f32(dot.y)];
  if (y >= 60.0 && (x <= 33.0 || x >= 67.0)) return null;
  const [fw, fh] = [f32(width), f32(height)];
  const share = Math.min(80.0, Math.max(28.0, Math.min(40.0, f32(2.0 * Math.min(x, f32(100.0 - x))))));
  const textWidth = f32(f32(f32(fw * share) / 100.0) - f32(24.0 * k));
  const [w, h] = boxSize(text, textWidth, k);
  const [faceX, faceY] = [f32(f32(fw * x) / 100.0), f32(f32(fh * y) / 100.0)];
  const gap = Math.max(f32(80.0 * k), f32(f32(f32(f32(0.9) * fh) * f32(dot.h)) / 100.0));
  const beside = f32(f32(faceY + gap) + h) > f32(fh - f32(50.0 * k));
  const clamp = (value: number, low: number, high: number) => Math.min(Math.max(value, low), high);
  const cy = clamp(beside ? faceY : f32(f32(faceY + gap) + f32(h / 2.0)), f32(h / 2.0), Math.max(f32(fh - f32(h / 2.0)), f32(h / 2.0)));
  const cx = clamp(
    beside
      ? faceX > f32(fw / 2.0)
        ? f32(f32(faceX - f32(110.0 * k)) - f32(w / 2.0))
        : f32(f32(faceX + f32(110.0 * k)) + f32(w / 2.0))
      : faceX,
    f32(w / 2.0),
    Math.max(f32(fw - f32(w / 2.0)), f32(w / 2.0)),
  );
  return [f32(cx - f32(fw / 2.0)), f32(cy - f32(fh / 2.0)), textWidth, w, h];
}

/** One voice in the footage, for the summary and the subtitles' colour. */
export interface Voice {
  name: string;
  role: string;
  color: string;
}

/** A BTreeMap<String, _>'s keys in order. */
function sortedKeys<T>(map: Map<string, T>): string[] {
  return [...map.keys()].sort(compareKeys);
}

/**
 * The narrator only speaks in narration: a "narrator" line inside a footage
 * segment is someone in the room whose voice diarisation lumped in with the
 * narrator's (an interrogator's 475 words were hidden that way). Such lines
 * go to the shown voice sharing a name with it ("JT Palmer (Narrator)" →
 * "Palmer (Undersheriff)"), else to the same voice shown, as "Other".
 */
export function narratorsInFootage(project: Project, voices: Map<string, Voice>, lines: Line[]): void {
  const fps = fpsOf(project);
  const footage = (project.segments ?? [])
    .filter((segment) => segment.kind === "footage")
    .map((segment) => [(segment.start / fps) * 1000.0, (segment.end / fps) * 1000.0] as [number, number]);
  if (footage.length === 0) return;
  const generic = ["the", "officer", "detective", "deputy", "sergeant", "narrator", "police", "speaker", "unknown"];
  const names = (name: string) => person(name)[0].filter((word) => byteLength(word) > 1 && !generic.includes(word));
  for (const line of lines) {
    const voice = voices.get(line.speaker);
    if (voice === undefined) continue;
    if (voice.role !== "narrator") continue;
    // Mostly inside the footage: a narration line that only touches a
    // footage stretch's edge (its last frame) stays the narrator's, hidden.
    const inside = footage.reduce((sum, [start, end]) => sum + Math.max(0.0, Math.min(end, line.end_ms) - Math.max(start, line.start_ms)), 0.0);
    if (inside * 2.0 < Math.max(line.end_ms - line.start_ms, 1.0)) continue;
    const words = names(voice.name);
    const mediaId = line.speaker.split("/")[0] ?? "";
    const matched = sortedKeys(voices).find((key) => {
      const other = voices.get(key)!;
      return key.startsWith(`${mediaId}/`) && !hiddenRole(other.role) && names(other.name).some((word) => words.includes(word));
    });
    let key: string;
    if (matched !== undefined) {
      key = matched;
    } else {
      key = `${line.speaker}#footage`;
      if (!voices.has(key)) voices.set(key, { name: "Other", role: "other", color: voice.color });
    }
    line.speaker = key;
  }
}

/**
 * A speaker's name as compared: its words (lower case) and the role in its
 * brackets, "Romania Hunter (Mother)" → (["romania", "hunter"], "mother").
 */
function person(name: string): [string[], string] {
  const at = name.indexOf("(");
  if (at < 0) return [tokens(name), ""];
  return [tokens(name.slice(0, at)), trim(name.slice(at + 1).replace(/\)+$/, "")).toLowerCase()];
}

/**
 * Whether two speaker names are one person: the same name, or (with the
 * same role in brackets) one name the start of the other ("Romania
 * (Mother)" and "Romania Hunter (Mother)"). Bare labels ("Deputy 2",
 * "Deputy 3") only match exactly.
 */
export function samePerson(a: string, b: string): boolean {
  const [[aWords, aRole], [bWords, bRole]] = [person(a), person(b)];
  if (aWords.length === 0 || bWords.length === 0) return false;
  const equal = (x: string[], y: string[]) => x.length === y.length && x.every((word, index) => word === y[index]);
  if (equal(aWords, bWords) && aRole === bRole) return true;
  const shorter = Math.min(aWords.length, bWords.length);
  return aRole !== "" && aRole === bRole && equal(aWords.slice(0, shorter), bWords.slice(0, shorter));
}

/**
 * One person, one colour: the watcher can name several of the
 * transcript's voices as the same person, each with its own colour (a boy
 * in three colours). Merges them into the voice with the most lines (its
 * colour), under the fullest name.
 */
export function samePersonSameColour(voices: Map<string, Voice>, lines: Line[]): void {
  const counts = new Map<string, number>();
  for (const line of lines) counts.set(line.speaker, (counts.get(line.speaker) ?? 0) + 1);
  const keys = sortedKeys(voices).sort((a, b) => (counts.get(b) ?? 0) - (counts.get(a) ?? 0));
  const into = new Map<string, string>();
  keys.forEach((key, index) => {
    if (into.has(key)) return;
    const name = voices.get(key)?.name;
    if (name === undefined) return;
    for (const other of keys.slice(index + 1)) {
      if (into.has(other)) continue;
      const voice = voices.get(other);
      if (voice !== undefined && samePerson(name, voice.name)) into.set(other, key);
    }
  });
  for (const [merged, kept] of into) {
    const gone = voices.get(merged);
    if (gone === undefined) continue;
    voices.delete(merged);
    const voice = voices.get(kept);
    if (voice !== undefined && byteLength(gone.name) > byteLength(voice.name)) voice.name = gone.name;
  }
  for (const line of lines) {
    const kept = into.get(line.speaker);
    if (kept !== undefined) line.speaker = kept;
  }
}

/** `(source_ms) → timeline ms` for an audio clip. */
function onTimelineOf(clip: Clip & { type: "audio" }, fps: number): (sourceMs: number) => number {
  return (sourceMs) => (clip.start / fps + (sourceMs / 1000.0 - clip.source_in) / clip.speed) * 1000.0;
}

/** The stretch of an audio clip's source (seconds) seen between frames `from` and `to`. */
function visible(clip: Clip & { type: "audio" }, from: number, to: number, fps: number): [number, number] {
  return [
    clip.source_in + ((Math.max(from, clip.start) - clip.start) / fps) * clip.speed,
    clip.source_in + ((Math.min(to, clipEnd(clip)) - clip.start) / fps) * clip.speed,
  ];
}

/**
 * Subtitles and mutes the Repack way for everything said in the footage
 * between `from` and `to`: replaces subtitles made before in that span (by
 * this or add_subtitles) and the mutes on the footage's sound there.
 */
export async function repackSubtitles(app: App, projectId: string, options: SubtitleOptions): Promise<unknown> {
  const live = app.store.get(projectId);
  if (live === null) throw new Error("no such project");
  const run = beginRun(projectId);
  const project = live.project;
  const fps = fpsOf(project);
  const { from, to, neglect, hold_ms: holdMs, overlap, faces, moving } = options;
  if (to <= from) throw new Error("the span is empty");
  const sound = footageSound(project, from, to).sort((a, b) => a.start - b.start);
  const transcripts = new Map<string, Transcript>();
  const voices = new Map<string, Voice>();
  const lines: Line[] = [];
  const mutes: ClipMutes = new Map();
  const muted: unknown[] = [];
  const heard: { clip: Clip & { type: "audio" }; media: Media; transcript: Transcript; words: TimedWord[]; visibleFrom: number; visibleTo: number }[] = [];
  // Words kept unmuted (mute_house_words' keep): left heard, and left readable on screen.
  const spared: Kept[] = [];
  for (const clip of sound) {
    if (clip.type !== "audio") continue;
    const played = mediaOf(project, clip.media);
    if (played === undefined) continue;
    // Cleaned sound is its footage's (music_removed.ts): its words, faces and speakers are the video's.
    const media = soundSource(project, played);
    if (!transcripts.has(media.id)) transcripts.set(media.id, await transcriptOf(app, media, project));
    const transcript = transcripts.get(media.id)!;
    const [visibleFrom, visibleTo] = visible(clip, from, to, fps);
    heard.push({ clip, media, transcript, words: timedWords(transcript.words, visibleFrom, visibleTo), visibleFrom, visibleTo });
  }
  // Words that spilled across a change of speaker go back to who said them
  // (Repack's turns): every clip's at once (turns.ts asks AT_ONCE at a time),
  // each its own copy of the words; one after another, an interrogation
  // compilation's excerpts were one model call each in a row.
  await Promise.all(heard.map(({ words, transcript }) => fixTurns(words, (voice) => get(transcript.speakers, voice) ?? voice, project.name, join(app.store.cacheDir(), "turns"), post)));
  for (const { clip, media, transcript, words, visibleFrom, visibleTo } of heard) {
    const onTimeline = onTimelineOf(clip, fps);
    // A word kept unmuted (mute_house_words' keep) stays heard and unstarred here too.
    const notMuted = notMutedAt(media);
    const every = suggestions(words, neglect, visibleFrom * 1000.0, visibleTo * 1000.0);
    const found = every.filter((suggestion) => {
      if (!keptUnmuted(notMuted, suggestion)) return true;
      spared.push({ term: suggestion.term, at_ms: onTimeline(suggestion.at_ms), timeline_ms: [onTimeline(suggestion.start_ms), onTimeline(suggestion.end_ms)] });
      return false;
    });
    for (const cue of segment(words)) {
      const inCue = (suggestion: Suggestion) => cue.words[0] <= suggestion.word && suggestion.word < cue.words[1];
      const mine = found.filter(inCue);
      // A kept word stays written out though the same word is starred elsewhere in the line: spared by which of its kind it is.
      const all = every.filter(inCue);
      const keptHere = all.filter((suggestion) => !mine.includes(suggestion)).map((kept) => ({ term: kept.term, nth: all.filter((one) => one.term === kept.term && one.word < kept.word).length }));
      const voice = cue.speaker ?? "unknown";
      const key = `${media.id}/${voice}`;
      if (!voices.has(key)) {
        const name = get(transcript.speakers, voice) ?? voice;
        voices.set(key, {
          role: roleOf(get(transcript.roles, voice), name),
          color: get(transcript.colors, voice) ?? "#ffffff",
          name,
        });
      }
      // A cue of only a transcriber's mark ("...") says nothing: no subtitle.
      if (!chars(cue.text).some(isAlphanumeric)) continue;
      const line: Line = {
        start_ms: onTimeline(cue.start_ms),
        end_ms: onTimeline(cue.end_ms),
        text: star(cue.text, mine, keptHere),
        speaker: key,
        media: media.id,
        source_start: cue.start_ms / 1000.0,
        source_end: cue.end_ms / 1000.0,
      };
      if (words[cue.words[0] - 1]?.stretched === true) line.doubtful = true;
      lines.push(line);
    }
    let entry = mutes.get(clip.id);
    if (entry === undefined) mutes.set(clip.id, (entry = [visibleFrom, visibleTo, []]));
    for (const suggestion of found) {
      entry[2].push({ from: suggestion.start_ms / 1000.0, to: suggestion.end_ms / 1000.0 });
      muted.push({
        term: suggestion.term,
        time: round(onTimeline(suggestion.at_ms) / 10.0) / 100.0,
        clip: clip.id,
      });
    }
  }
  narratorsInFootage(project, voices, lines);
  samePersonSameColour(voices, lines);
  uncram(lines);
  const role = (key: string) => voices.get(key)?.role ?? "other";
  // A full edit (its own narration) shows a source's narrator heard in its
  // footage, under their own label; a subtitle video leaves the narrator out,
  // as Repack does. (The user, Oct 28: "include the narrator's subs, but we
  // still do proper attribution".)
  const edited = fullEdit(project);
  const shownLines = shown(
    lines,
    holdMs,
    (from / fps) * 1000.0,
    (to / fps) * 1000.0,
    overlap,
    (key) => silentRole(role(key)),
    (key) => hiddenRole(role(key)) && !(edited && role(key) === "narrator"),
  );
  const { width, height } = project.settings;
  const frame = (ms: number) => toI64(round((ms / 1000.0) * fps));
  // Where each speaker sits, per file, for lines under their face: a few
  // files at once (each is a frame scan and model calls; one after another,
  // an interrogation compilation's 70 excerpts took ~40 minutes).
  const seated = new Map<string, { seen(): number; dot(name: string, at: number): seats.Dot | null }>();
  if (faces) {
    await seats.atOnce([...transcripts], SEAT_FILES_AT_ONCE, async ([mediaId, transcript]) => {
      const media = mediaOf(project, mediaId);
      if (media === undefined) return;
      try {
        if (moving === true) {
          // A moving camera: the faces frame by frame, only over this span's stretches of the file.
          const spans = sound
            .filter((clip) => clip.type === "audio" && soundSourceId(project, clip.media) === mediaId)
            .map((clip) => visible(clip as Clip & { type: "audio" }, from, to, fps))
            .filter(([s, e]) => e > s);
          // The camera's wearer is never seen: one person on camera is enough.
          const found = await movingSeats(media.path, [media.width, media.height], transcript, spans);
          if (found.seen() >= 1) seated.set(mediaId, found);
          return;
        }
        // Lines go by faces only where two or more speakers are on camera:
        // with one (the person questioned facing it, the detectives behind
        // it) their lines jumped up beside the face while everyone else's
        // sat at the bottom; then every line is bottom middle.
        const found = await seats.seats(media.path, transcript);
        if (found.seen() >= 2) seated.set(mediaId, found);
      } catch (error) {
        diag.warn("subtitles", `no face positions for ${media.name}: ${diag.messageOf(error)}; bottom middle`);
      }
    });
  }
  if (!latestRun(projectId, run)) return SUPERSEDED;
  // Words kept unmuted anywhere in the video stay readable wherever the starring below reaches, not only in this span.
  const keptEverywhere = (await houseWords(app, project, 0, Number.MAX_SAFE_INTEGER, neglect, [], { cachedOnly: true })).kept;
  // Per voice: lines in footage with seats that sat under the face, and that didn't.
  const seatedLines = new Map<string, [under: number, bottom: number]>();
  const [after, [placed, skipped, outside, texts, leftOutByHand, heldByHand, correctedByHand, linesChanged]] = await app.store.update(projectId, "agent", (edited) => {
    seatedLines.clear();
    // Stacked lines (overlap) go on tracks of their own under the
    // subtitles' track, made as needed; a re-run removes them by name.
    const tracks: string[] = [];
    const stacked = edited.tracks
      .filter((track) => track.kind === "video" && track.subtitles !== true)
      .filter((track) => {
        const mine = edited.clips.filter((clip) => clip.track === track.id);
        return mine.length > 0 && mine.every((clip) => (clip.name ?? "").startsWith(NAME));
      })
      .map((track) => track.id)
      .reverse();
    // The person's own fixes to the subtitles a re-run replaces: lines they deleted stay out, holds they lengthened stay long.
    const fixes = handFixes(app, projectId, edited);
    let handLeftOut = 0;
    let handHeld = 0;
    let handCorrected = 0;
    const deletedByHand = (line: Line, start: number, end: number) => fixes.deleted(line.text, start, end);
    const beforeLines = textLineSnapshots(edited, 0, Number.MAX_SAFE_INTEGER);
    // Styling asked for on a subtitle (a font, weight, box or shadow) wins over the rebuild's default over the
    // same moment (#157). The new line keeps its own speaker colour, width and placement; these are the look.
    const styled = edited.clips.flatMap((clip) =>
      clip.type === "text" && (clip.name ?? "").startsWith(NAME) && clip.start < to && clipEnd(clip) > from
        ? [{ start: clip.start, end: clipEnd(clip), style: structuredClone(clip.style) }]
        : [],
    );
    edited.clips = edited.clips.filter(
      (clip) => !((clip.name ?? "").startsWith(NAME) && clip.start < to && clipEnd(clip) > from),
    );
    writeMutes(edited, mutes);
    tracks.push(subtitlesTrack(edited));
    tracks.push(...stacked);
    const baseY = subtitleRow([width, height]);
    const k = f32(height / 1080.0);
    // The footage the seats were found in, to find where a line is in it.
    const footage: Footage[] = [];
    for (const clip of edited.clips) {
      if (clip.type !== "video" || !seated.has(clip.media)) continue;
      const found = mediaOf(edited, clip.media);
      if (found === undefined) continue;
      footage.push([clip.start, clipEnd(clip), clip.media, clip.source_in, clip.speed, clip.transform, [found.width, found.height]]);
    }
    // Lines up now: when each ends (frames), its centre (x, y) and box size.
    let open: [until: number, x: number, w: number, y: number, h: number][] = [];
    let placedCount = 0;
    let skippedCount = 0;
    // Only inside footage segments: a line across a segment's edge shows
    // only inside it (narration and already-subtitled stretches get none).
    const pieces: [Line, number, number][] = [];
    for (const line of shownLines) {
      const [start, end] = [Math.max(frame(line.start_ms), from), Math.min(frame(line.end_ms), to)];
      for (const [s, e] of subtitledSpans(edited, start, end)) pieces.push([line, s, e]);
    }
    const counted = new Set<Line>(pieces.map(([line]) => line));
    const outsideCount = shownLines.length - counted.size;
    for (const [index, [givenLine, start, said]] of pieces.entries()) {
      if (said <= start) {
        skippedCount += 1;
        continue;
      }
      let line = givenLine;
      const corrected = fixes.corrected(line.text, start, said, line.media, line.source_start, line.source_end);
      if (corrected !== null && corrected !== line.text) {
        line = { ...line, text: corrected };
        pieces[index]![0] = line;
        handCorrected += 1;
      }
      if (deletedByHand(line, start, said)) {
        handLeftOut += 1;
        continue;
      }
      // Held as long as the person made it, never into the next line shown.
      const next = pieces.slice(index + 1).find(([other, from, to]) => from > start && !deletedByHand(other, from, to))?.[1] ?? Number.MAX_SAFE_INTEGER;
      const end = fixes.heldTo(line.text, start, said, Math.min(next, to));
      if (end > said) handHeld += 1;
      const free = (track: string) =>
        !edited.clips.some((clip) => clip.track === track && clip.start < end && start < clipEnd(clip));
      let track = tracks.find(free);
      if (track === undefined) {
        if (!overlap) {
          skippedCount += 1;
          continue;
        }
        track = addTrack(edited, "video");
        tracks.push(track);
      }
      const voice = voices.get(line.speaker);
      // Under the speaker's face when they're seen there (where the
      // line starts), else bottom middle.
      let face: seats.Dot | null = null;
      if (voice !== undefined) {
        const clip = footage.find(([s, e]) => s <= start && start < e);
        if (clip !== undefined) {
          const [clipStart, , mediaId, sourceIn, speed, transform, size] = clip;
          const at = sourceIn + ((start - clipStart) / fps) * speed;
          const dot = seated.get(mediaId)?.dot(voice.name, at) ?? null;
          if (dot !== null) face = onProject(dot, size, transform, [width, height]);
        }
      }
      const inSeated = footage.some(([s, e]) => s <= start && start < e);
      if (inSeated) {
        const tally = seatedLines.get(line.speaker) ?? [0, 0];
        tally[face === null ? 1 : 0] += 1;
        seatedLines.set(line.speaker, tally);
      }
      const laid = (face === null ? null : underFace(face, line.text, width, height, k)) ?? (() => {
        const wrap = f32(f32(f32(width) * f32(0.8)) - f32(24.0 * k));
        const [w, h] = boxSize(line.text, wrap, k);
        return [0.0, baseY, wrap, w, h] as [number, number, number, number, number];
      })();
      const [x, , textWidth, boxWidth, boxHeight] = laid;
      let y = laid[1];
      // Stacked: a line whose box would cover one already up goes
      // above it (below when there's no room above).
      open = open.filter(([until]) => until > start);
      for (let pass = 0, passes = open.length; pass <= passes; pass++) {
        const over = open.find(
          ([, otherX, otherWidth, otherY, otherHeight]) =>
            Math.abs(f32(x - otherX)) < f32(f32(boxWidth + otherWidth) / 2.0) &&
            Math.abs(f32(y - otherY)) < f32(f32(f32(boxHeight + otherHeight) / 2.0) + f32(f32(STACK_GAP * k) / 2.0)),
        );
        if (over === undefined) break;
        const [, , , overY, overHeight] = over;
        const above = f32(f32(f32(overY - f32(overHeight / 2.0)) - f32(STACK_GAP * k)) - f32(boxHeight / 2.0));
        y =
          f32(above - f32(boxHeight / 2.0)) >= f32(-f32(height) / 2.0)
            ? above
            : f32(f32(f32(overY + f32(overHeight / 2.0)) + f32(STACK_GAP * k)) + f32(boxHeight / 2.0));
      }
      open.push([end, x, boxWidth, y, boxHeight]);
      const color: Rgba = (voice === undefined ? null : hex(voice.color)) ?? [1, 1, 1, 1];
      const who = voice?.name ?? "Speaker";
      const id = freshId(edited, "c");
      const lineStyle = { ...houseStyle(width, height, color), max_width: round(textWidth) };
      const asked = styled
        .map((one) => [Math.min(one.end, end) - Math.max(one.start, start), one] as const)
        .filter(([overlap]) => overlap > 0)
        .sort((a, b) => b[0] - a[0])[0]?.[1];
      if (asked !== undefined) {
        lineStyle.font = asked.style.font;
        lineStyle.weight = asked.style.weight;
        lineStyle.tracking = asked.style.tracking;
        lineStyle.line_height = asked.style.line_height;
        lineStyle.glow = structuredClone(asked.style.glow);
        if (asked.style.background === undefined) delete lineStyle.background;
        else lineStyle.background = structuredClone(asked.style.background);
        if (asked.style.shadow === undefined) delete lineStyle.shadow;
        else lineStyle.shadow = structuredClone(asked.style.shadow);
      }
      edited.clips.push({
        id,
        track,
        start,
        duration: end - start,
        color: "cyan",
        name: `${NAME} · ${who}`,
        fade_in: 0,
        fade_out: 0,
        type: "text",
        text: line.text,
        style: lineStyle,
        transform: { x, y, scale: 1, rotation: 0 },
        animation: { preset: "none", duration: 12, stagger: 1.5 },
        opacity: 1,
      });
      placedCount += 1;
    }
    // Every other text on screen too (captions, callouts, charges), all of the video.
    const starredTexts = starOnScreen(edited, 0, Number.POSITIVE_INFINITY, neglect, starredWords(edited), [...spared, ...keptEverywhere]);
    // One colour per person, ΔE 28 apart, the same rule as add_subtitles';
    // each person and their lines named by id (`project.people`).
    seams.people.oneColourPerPerson(edited);
    return [placedCount, skippedCount, outsideCount, starredTexts, handLeftOut, handHeld, handCorrected, changedTextLines(beforeLines, textLineSnapshots(edited, 0, Number.MAX_SAFE_INTEGER), NAME)] as const;
  });
  // The colours as given (a voice's person's).
  for (const voice of voices.values()) {
    const name = trim(voice.name).toLowerCase();
    const person = (after.project.people ?? []).find((one) => one.names?.some((own) => trim(own).toLowerCase() === name));
    if (person !== undefined) voice.color = person.color;
  }
  const counts = new Map<string, number>();
  for (const line of shownLines) counts.set(line.speaker, (counts.get(line.speaker) ?? 0) + 1);
  const listedSpeakers = sortedKeys(voices).map((key) => {
    const voice = voices.get(key)!;
    return {
      voice: key,
      name: voice.name,
      role: voice.role,
      color: voice.color,
      lines: counts.get(key) ?? 0,
      shown: !hiddenRole(voice.role),
      // On camera with others placed under their faces, this one's lines
      // sat bottom middle: no seat under this name (a person named twice,
      // Killer Couple's "Sergeant" and "Mike (Sergeant)"), or off camera.
      ...(() => {
        const [under, bottom] = seatedLines.get(key) ?? [0, 0];
        return bottom > 0 && bottom >= under ? { not_under_face: bottom } : {};
      })(),
    };
  });
  return {
    rev: after.rev,
    subtitles: placed,
    skipped,
    outside_segments: outside,
    texts_starred: texts,
    ...(leftOutByHand > 0 ? { deleted_by_hand_left_out: leftOutByHand } : {}),
    ...(heldByHand > 0 ? { holds_lengthened_by_hand_kept: heldByHand } : {}),
    ...(correctedByHand > 0 ? { text_corrections_kept: correctedByHand } : {}),
    ...(linesChanged !== null ? { lines_changed: linesChanged } : {}),
    speakers: listedSpeakers,
    mutes: muted,
  };
}

/** A line's words as a re-run knows them again: each word's first letter and length (a starred word is the same word). */
function wordsKey(text: string): string {
  return text.toLowerCase().split(/\s+/u).map((word) => word.replace(/[^\p{L}\p{N}*]/gu, "")).filter(Boolean).map((word) => `${word[0]}${word.length}`).join(" ");
}

/** Whether a subtitle the person fixed is the one at `start`–`end`: overlapping it by half the shorter of the two. */
function sameMoment(one: { start: number; end: number }, start: number, end: number): boolean {
  return Math.min(one.end, end) - Math.max(one.start, start) >= 0.5 * Math.min(one.end - one.start, end - start);
}

/** What a subtitle run keeps of the person's fixes to the subtitles it replaces (`handFixes`). */
export interface HandFixes {
  /** Whether the person deleted the line `text` at `start`–`end` (and hasn't put it back). */
  deleted(text: string, start: number, end: number): boolean;
  /** Where the line `text` shown from `start` to `said` ends: as long as the person held it, never past `limit`. */
  heldTo(text: string, start: number, said: number, limit: number): number;
  /**
   * The person's corrected words for this line, when they fixed one. Corrections are matched first against the
   * audio (`media` and source seconds), so re-transcribing or rebuilding the timeline re-applies them to the same
   * speech even when its timeline frames move; the words and timeline span are the fallback for older records.
   */
  corrected(text: string, start: number, end: number, media?: string, sourceStart?: number, sourceEnd?: number): string | null;
}

/**
 * The person's fixes to the subtitles (repack_subtitles' and add_subtitles', one name), from the changes kept
 * (`changes.byHand`): the lines they deleted (and haven't put back), and the ones they lengthened, as their net
 * change (the newest after against the oldest before). Either run over the same stretch keeps them.
 */
export function handFixes(app: App, projectId: string, project: Project): HandFixes {
  const { deleted, lengthened, corrected } = handFixSpans(app, projectId, project);
  return {
    deleted: (text, start, end) => {
      const words = wordsKey(text);
      return deleted.some((one) => one.words === words && sameMoment(one, start, end));
    },
    heldTo: (text, start, said, limit) => {
      const words = wordsKey(text);
      const held = lengthened.find((one) => one.words === words && sameMoment(one, start, said));
      return held !== undefined && held.end > said ? Math.max(said, Math.min(held.end, limit)) : said;
    },
    corrected: (text, start, end, media, sourceStart, sourceEnd) => {
      if (media !== undefined && sourceStart !== undefined && sourceEnd !== undefined) {
        const byAudio = corrected.find((one) => one.media === media && sameSource(one, sourceStart, sourceEnd));
        if (byAudio !== undefined) return byAudio.corrected;
      }
      const words = wordsKey(text);
      const byWords = corrected.find((one) => one.words === words && sameMoment(one, start, end));
      if (byWords !== undefined) return byWords.corrected;
      // Re-transcription may change the words the correction was keyed on, but timeline frames alone never prove
      // this is the same speech: after a re-cut they can belong to different words. Without the audio or the same
      // words at the same moment, the correction stays unused rather than putting the person's text over other speech.
      return null;
    },
  };
}

type HandFixSpan = { words: string; start: number; end: number };
type CorrectionSpan = HandFixSpan & { corrected: string; media?: string; source_start?: number; source_end?: number };
type KeptHandFixes = { deleted: HandFixSpan[]; lengthened: HandFixSpan[]; corrected: CorrectionSpan[] };

const isOurSubtitle = (clip: Clip): boolean => clip.type === "text" && (clip.name ?? "").startsWith(NAME);
const subtitleTextOf = (clip: Clip): string => (clip.type === "text" ? clip.text : "");

function subtitleFixesFile(home: string, projectId: string): string {
  return join(home, "projects", "subtitle-fixes", `${projectId}.json`);
}

function readKeptFixes(home: string, projectId: string): KeptHandFixes {
  try {
    const raw = JSON.parse(fs.readFileSync(subtitleFixesFile(home, projectId), "utf8")) as Partial<KeptHandFixes>;
    const ok = (list: unknown): HandFixSpan[] =>
      Array.isArray(list)
        ? list.filter((one): one is HandFixSpan => typeof one === "object" && one !== null && typeof (one as HandFixSpan).words === "string" && typeof (one as HandFixSpan).start === "number" && typeof (one as HandFixSpan).end === "number")
        : [];
    const corrections = Array.isArray(raw.corrected)
      ? raw.corrected.filter((one): one is CorrectionSpan =>
          typeof one === "object" && one !== null && typeof (one as CorrectionSpan).words === "string" && typeof (one as CorrectionSpan).start === "number" && typeof (one as CorrectionSpan).end === "number" && typeof (one as CorrectionSpan).corrected === "string",
        )
      : [];
    return { deleted: ok(raw.deleted), lengthened: ok(raw.lengthened), corrected: corrections };
  } catch {
    return { deleted: [], lengthened: [], corrected: [] };
  }
}

function writeKeptFixes(home: string, projectId: string, kept: KeptHandFixes): void {
  try {
    const target = subtitleFixesFile(home, projectId);
    fs.mkdirSync(join(home, "projects", "subtitle-fixes"), { recursive: true });
    writeAtomic(target, JSON.stringify(kept));
  } catch {
    // Home directory removed or read-only (tests): keep running.
  }
}

function upsertDeleted(list: HandFixSpan[], span: HandFixSpan): boolean {
  if (list.some((one) => one.words === span.words && sameMoment(one, span.start, span.end))) return false;
  list.push(span);
  return true;
}

function upsertLengthened(list: HandFixSpan[], span: HandFixSpan): boolean {
  const existing = list.find((one) => one.words === span.words && sameMoment(one, span.start, span.end));
  if (existing !== undefined) {
    if (span.end > existing.end) {
      existing.end = span.end;
      return true;
    }
    return false;
  }
  list.push(span);
  return true;
}

/** Whether two source-time ranges overlap by half the shorter one. */
function sameSource(a: Pick<CorrectionSpan, "source_start" | "source_end">, start: number, end: number): boolean {
  if (a.source_start === undefined || a.source_end === undefined) return false;
  return Math.min(a.source_end, end) - Math.max(a.source_start, start) >= 0.5 * Math.min(a.source_end - a.source_start, end - start);
}

function upsertCorrection(list: CorrectionSpan[], span: CorrectionSpan): boolean {
  const existing = list.find((one) => one.words === span.words && sameMoment(one, span.start, span.end));
  if (existing !== undefined) {
    // The audio identity is the correction's anchor. Never re-read it from the project's current clips: after a
    // re-cut, different footage can sit at these old timeline frames, and re-reading it there would move the
    // person's words onto that other speech. Fill it only where an older record didn't have it yet.
    const audio = {
      media: existing.media ?? span.media,
      source_start: existing.source_start ?? span.source_start,
      source_end: existing.source_end ?? span.source_end,
    };
    const next = { ...span, ...audio };
    const changed = JSON.stringify(existing) !== JSON.stringify(next);
    Object.assign(existing, next);
    return changed;
  }
  list.push(span);
  return true;
}

/** The footage audio under a subtitle span, as the media id and source seconds the correction belongs to. */
function audioSourceOf(project: Project, start: number, end: number): Omit<CorrectionSpan, "words" | "corrected" | "start" | "end"> {
  const fps = fpsOf(project);
  let best: [number, Clip] | null = null;
  for (const clip of footageSound(project, start, end)) {
    const overlap = Math.min(clipEnd(clip), end) - Math.max(clip.start, start);
    if (overlap > 0 && (best === null || overlap > best[0])) best = [overlap, clip];
  }
  const clip = best?.[1];
  if (clip === undefined || clip.type !== "audio") return {};
  const source = (frame: number) => clip.source_in + ((frame - clip.start) / fps) * clip.speed;
  return { media: soundSourceId(project, clip.media), source_start: round(source(start) * 1000) / 1000, source_end: round(source(end) * 1000) / 1000 };
}

/** Records a person's subtitle deletion, re-addition, or hold change into the durable sidecar immediately. */
function notePersonSubtitleChange(app: App, projectId: string, before: Project, after: Project): void {
  const prev = new Map(before.clips.filter(isOurSubtitle).map((clip) => [clip.id, clip]));
  const next = new Map(after.clips.filter(isOurSubtitle).map((clip) => [clip.id, clip]));
  let touched = false;
  for (const [id, oldClip] of prev) {
    const newClip = next.get(id);
    if (newClip === undefined || clipEnd(newClip) !== clipEnd(oldClip) || newClip.start !== oldClip.start || subtitleTextOf(newClip) !== subtitleTextOf(oldClip)) {
      touched = true;
      break;
    }
  }
  if (!touched) {
    for (const id of next.keys()) {
      if (!prev.has(id)) {
        touched = true;
        break;
      }
    }
  }
  if (!touched) return;
  const kept = readKeptFixes(app.store.home, projectId);
  let dirty = false;
  for (const [id, oldClip] of prev) {
    const newClip = next.get(id);
    const oldWords = wordsKey(subtitleTextOf(oldClip));
    const oldSpan: HandFixSpan = { words: oldWords, start: oldClip.start, end: clipEnd(oldClip) };
    if (newClip === undefined) {
      if (upsertDeleted(kept.deleted, oldSpan)) dirty = true;
      const beforeLen = kept.lengthened.length;
      kept.lengthened = kept.lengthened.filter((one) => !(one.words === oldWords && sameMoment(one, oldSpan.start, oldSpan.end)));
      if (kept.lengthened.length !== beforeLen) dirty = true;
    } else {
      const beforeText = subtitleTextOf(oldClip);
      const afterText = subtitleTextOf(newClip);
      if (afterText !== beforeText) {
        const newWords = wordsKey(afterText);
        // Corrected back to what the transcript said: no correction to keep. Otherwise the correction is stored
        // against the footage audio and its source-time range, not only the timeline frames it happened to be at.
        const beforeLen = kept.corrected.length;
        kept.corrected = kept.corrected.filter((one) => !(one.words === oldWords && sameMoment(one, oldClip.start, clipEnd(oldClip))));
        if (kept.corrected.length !== beforeLen) dirty = true;
        if (newWords !== oldWords && upsertCorrection(kept.corrected, { words: oldWords, start: oldClip.start, end: clipEnd(oldClip), corrected: afterText, ...audioSourceOf(before, oldClip.start, clipEnd(oldClip)) })) dirty = true;
      }
    }
    if (newClip !== undefined && clipEnd(newClip) > clipEnd(oldClip)) {
      if (upsertLengthened(kept.lengthened, { words: wordsKey(subtitleTextOf(newClip)), start: newClip.start, end: clipEnd(newClip) })) dirty = true;
    } else if (newClip !== undefined && clipEnd(newClip) < clipEnd(oldClip)) {
      const words = wordsKey(subtitleTextOf(newClip));
      const beforeLen = kept.lengthened.length;
      kept.lengthened = kept.lengthened.filter((one) => !(one.words === words && sameMoment(one, newClip.start, clipEnd(oldClip))));
      if (kept.lengthened.length !== beforeLen) dirty = true;
    }
  }
  // A line added back by hand (or undone) clears any earlier recorded deletion of it.
  for (const [id, newClip] of next) {
    if (prev.has(id)) continue;
    const words = wordsKey(subtitleTextOf(newClip));
    const beforeLen = kept.deleted.length;
    kept.deleted = kept.deleted.filter((one) => !(one.words === words && sameMoment(one, newClip.start, clipEnd(newClip))));
    if (kept.deleted.length !== beforeLen) dirty = true;
  }
  if (dirty) writeKeptFixes(app.store.home, projectId, kept);
}

changes.onPersonChange(notePersonSubtitleChange);

function handFixSpans(app: App, projectId: string, project: Project): KeptHandFixes {
  const net = new Map<string, { before: Clip | null; after: Clip | null }>();
  for (const edit of changes.byHand(app, projectId, project, isOurSubtitle)) {
    const id = (edit.after ?? edit.before)!.id;
    const seen = net.get(id);
    // Newest first: the first seen is the newest after; each older one moves the before back.
    if (seen === undefined) net.set(id, { ...edit });
    else seen.before = edit.before;
  }
  const here = project.clips.filter(isOurSubtitle);
  const kept = readKeptFixes(app.store.home, projectId);
  let dirty = false;
  for (const { before, after } of net.values()) {
    if (before === null) continue;
    const words = wordsKey(subtitleTextOf(before));
    const span = { words, start: before.start, end: clipEnd(before) };
    if (after === null) {
      if (upsertDeleted(kept.deleted, span)) dirty = true;
    } else {
      if (subtitleTextOf(after) !== subtitleTextOf(before) && wordsKey(subtitleTextOf(after)) !== words && upsertCorrection(kept.corrected, { ...span, corrected: subtitleTextOf(after), ...audioSourceOf(project, before.start, clipEnd(before)) })) dirty = true;
      if (clipEnd(after) > clipEnd(before) && upsertLengthened(kept.lengthened, { words: wordsKey(subtitleTextOf(after)), start: after.start, end: clipEnd(after) })) dirty = true;
    }
  }
  // Lines put back since (their undo, or typed again) are no longer deleted.
  const beforeDeleted = kept.deleted.length;
  kept.deleted = kept.deleted.filter((span) => !here.some((clip) => wordsKey(subtitleTextOf(clip)) === span.words && sameMoment(span, clip.start, clipEnd(clip))));
  if (kept.deleted.length !== beforeDeleted) dirty = true;
  if (dirty) writeKeptFixes(app.store.home, projectId, kept);
  return kept;
}

/**
 * The footage's own sound in the span: audio clips of video files (not
 * music or sound effects) on tracks that are heard.
 */
/**
 * The rest of the video's subtitles stay at the bottom middle, never moved
 * to a face or a corner: the user, Oct 21, "they must be locked to the bottom
 * middle", whether interrogation or bodycam (they had moved to the person
 * speaking). The intro's captions keep their own places.
 */
export function bottomMiddle(project: Project): { x: number; y: number } {
  return { x: 0, y: round(subtitleRow([project.settings.width, project.settings.height])) };
}

/** Subtitles (not captions) in `from`..`to` off the bottom middle, by id. */
export function movedSubtitles(project: Project, from = 0, to = Number.MAX_SAFE_INTEGER): string[] {
  const { x, y } = bottomMiddle(project);
  return project.clips
    .filter((clip) => clip.type === "text" && (clip.name ?? "").startsWith("Subtitle") && clip.start < to && clip.start + clip.duration > from)
    .filter((clip) => {
      const text = clip as Extract<Clip, { type: "text" }>;
      return Math.abs(text.transform.x - x) > 1 || Math.abs(text.transform.y - y) > 1 || (text.keyframes?.x?.length ?? 0) > 0 || (text.keyframes?.y?.length ?? 0) > 0;
    })
    .map((clip) => clip.id);
}

/** Puts every subtitle in `from`..`to` back at the bottom middle; how many moved. */
export function lockSubtitles(project: Project, from = 0, to = Number.MAX_SAFE_INTEGER): number {
  const moved = new Set(movedSubtitles(project, from, to));
  const { x, y } = bottomMiddle(project);
  for (const clip of project.clips) {
    if (!moved.has(clip.id) || clip.type !== "text") continue;
    clip.transform = { ...clip.transform, x, y };
    if (clip.keyframes) {
      delete clip.keyframes.x;
      delete clip.keyframes.y;
    }
  }
  return moved.size;
}

export function footageSound(project: Project, from: number, to: number): Clip[] {
  // A reused finished video of ours has its own mutes already.
  const reused = reusedMedia(project);
  return project.clips.filter((clip) => {
    const track = trackOf(project, clip.track);
    if (track === undefined || track.kind !== "audio" || track.muted) return false;
    if (!(clip.start < to && clipEnd(clip) > from) || clip.type !== "audio") return false;
    const played = mediaOf(project, clip.media);
    if (played === undefined) return false;
    // Sound with its music removed is still the footage's (music_removed.ts): judged by its source.
    const media = soundSource(project, played);
    if (reused.has(clip.media) || reused.has(media.id)) return false;
    return media.kind === "video" && media.has_audio;
  });
}

/**
 * Each project's latest subtitle run (repack_subtitles, add_subtitles): a run
 * saves only while it's the latest, so one whose caller gave up waiting (an
 * agent's tool call timed out) and that finishes after a newer run never
 * writes its older subtitles over the newer ones.
 */
const runs = new Map<string, number>();
let nextRun = 0;

/** Starts a subtitle run of project `id`: its number, for `latestRun`. */
export function beginRun(id: string): number {
  nextRun += 1;
  runs.set(id, nextRun);
  return nextRun;
}

/** Whether run `run` of project `id` is still its latest. */
export function latestRun(id: string, run: number): boolean {
  return runs.get(id) === run;
}

/** What a run a newer one overtook answers. */
export const SUPERSEDED = { saved: false, note: "a newer subtitle run started while this one was working; it saved nothing (the newer run's subtitles stand)" };

/** How many files' seats are worked out at once by repack_subtitles. */
const SEAT_FILES_AT_ONCE = 3;

/** Writes `mutes` onto their audio clips: each clip's mutes inside the stretch looked at are replaced, the rest kept. */
export function writeMutes(project: Project, mutes: ClipMutes): void {
  // A reused finished video's own mutes are burned into its sound: ours never go on it.
  const reused = reusedMedia(project);
  for (const clip of project.clips) {
    if (clip.type === "audio" && reused.has(clip.media) && (clip.mutes ?? []).length > 0) clip.mutes = [];
    const entry = mutes.get(clip.id);
    if (entry === undefined || clip.type !== "audio") continue;
    const [visibleFrom, visibleTo, fresh] = entry;
    const kept: Mute[] = (clip.mutes ?? []).filter((mute) => mute.to <= visibleFrom || mute.from >= visibleTo);
    kept.push(...fresh.map((mute) => ({ ...mute })));
    kept.sort((a, b) => a.from - b.from);
    clip.mutes = kept;
  }
}

/**
 * A clip's transcript words between `from` and `to` (source seconds), each
 * ending when it could have been said (`longestMs`).
 */
export function timedWords(words: Word[], from: number, to: number): TimedWord[] {
  return words
    // Every word heard in the range counts, one crossing either edge included: dropping it parts the words on
    // screen from the sound and shifts the words after it. Its own times stay the transcript's.
    .filter((word) => word.end > from && word.start < to)
    .map((word) => {
      const longest = word.start * 1000.0 + longestMs(word.text);
      const timed: TimedWord = {
        text: trim(word.text),
        start_ms: word.start * 1000.0,
        end_ms: Math.min(word.end * 1000.0, longest),
        speaker: word.speaker ?? null,
      };
      if (word.end * 1000.0 > longest) timed.stretched = true;
      return timed;
    })
    .filter((word) => word.text !== "");
}

/**
 * The mute for a house word (source seconds): the whole word in the footage;
 * in the narration all but its first sound, so it's heard as meant.
 */
export function muteOf(suggestion: Suggestion, words: TimedWord[], voiceOver: boolean): Mute {
  let fromMs = suggestion.start_ms;
  if (voiceOver) {
    const word = words[suggestion.word];
    const said = word === undefined ? 0.0 : word.end_ms - word.start_ms;
    fromMs = Math.max(fromMs, suggestion.at_ms + Math.min(VOICEOVER_ONSET_MS, said * VOICEOVER_ONSET_SHARE));
  }
  return { from: round(fromMs) / 1000.0, to: suggestion.end_ms / 1000.0 };
}

/** How `houseWords` hears: Edit's own pass after an Edit V2 turn (house_words_pass.ts) reads only transcripts already made, and hears speech recordings too. */
export interface HouseOptions {
  /** Only transcripts already in the cache: a file not heard yet is skipped, never transcribed or waited on. */
  cachedOnly?: boolean;
  /** Which sound files besides footage and voice-overs are speech to mute (a 911 call): their whole word, as footage's. */
  recordings?: (media: Media) => boolean;
}

/** Sound files' clips heard in the span that `speech` says are speech: not footage's own sound, nor a voice-over. */
function recordedSound(project: Project, from: number, to: number, speech: (media: Media) => boolean): Clip[] {
  return project.clips.filter((clip) => {
    const track = trackOf(project, clip.track);
    if (track === undefined || track.kind !== "audio" || track.muted) return false;
    if (clip.type !== "audio" || !(clip.start < to && clipEnd(clip) > from)) return false;
    const media = mediaOf(project, clip.media);
    return media !== undefined && media.kind === "audio" && speech(media);
  });
}

/**
 * Finds the house words (and the neglect list's when `neglect`) said in the
 * footage and the voice-overs between `from` and `to` (timeline frames), and
 * the mutes for them. Only the footage's go in `found` (they star subtitles).
 */
export async function houseWords(
  app: App,
  project: Project,
  from: number,
  to: number,
  neglect: boolean,
  extra: readonly string[] = [],
  options: HouseOptions = {},
): Promise<HouseWords> {
  extra = [...mutedWords(project), ...extra];
  const fps = fpsOf(project);
  const sound: [Clip, boolean][] = [
    ...footageSound(project, from, to).map((clip) => [clip, false] as [Clip, boolean]),
    ...seams.voiceover.voiceoverSound(project, from, to).map((clip) => [clip, true] as [Clip, boolean]),
  ];
  if (options.recordings !== undefined) {
    const taken = new Set(sound.map(([clip]) => clip.id));
    sound.push(...recordedSound(project, from, to, options.recordings).filter((clip) => !taken.has(clip.id)).map((clip) => [clip, false] as [Clip, boolean]));
  }
  sound.sort((a, b) => a[0].start - b[0].start);
  const transcripts = new Map<string, Transcript | null>();
  const out: HouseWords = { mutes: new Map(), found: [], listed: [], kept: [] };
  for (const [clip, voiceOver] of sound) {
    if (clip.type !== "audio") continue;
    const played = mediaOf(project, clip.media);
    if (played === undefined) continue;
    // Cleaned sound is its footage's: the words, and the ones kept unmuted, are the source's.
    const media = soundSource(project, played);
    if (!transcripts.has(media.id)) transcripts.set(media.id, options.cachedOnly === true ? cachedTranscript(app, media) : await transcriptOf(app, media, project));
    const transcript = transcripts.get(media.id)!;
    const [visibleFrom, visibleTo] = visible(clip, from, to, fps);
    // Not heard yet (cachedOnly): left as it is, never waited on. A word kept unmuted there is still known by its marker.
    if (transcript === null) {
      const onTimeline = onTimelineOf(clip, fps);
      for (const marker of media.markers ?? []) {
        if (marker.name !== NOT_MUTED || marker.note === undefined || marker.time < visibleFrom || marker.time > visibleTo) continue;
        const at = marker.time * 1000.0;
        out.kept.push({ term: marker.note, at_ms: onTimeline(at), timeline_ms: [onTimeline(at - 250.0), onTimeline(at + 250.0)] });
      }
      continue;
    }
    const words = timedWords(transcript.words, visibleFrom, visibleTo);
    const onTimeline = onTimelineOf(clip, fps);
    let entry = out.mutes.get(clip.id);
    if (entry === undefined) out.mutes.set(clip.id, (entry = [visibleFrom, visibleTo, []]));
    const notMuted = notMutedAt(media);
    for (const suggestion of suggestions(words, neglect, visibleFrom * 1000.0, visibleTo * 1000.0, extra)) {
      if (keptUnmuted(notMuted, suggestion)) {
        out.kept.push({
          term: suggestion.term,
          at_ms: onTimeline(suggestion.at_ms),
          timeline_ms: [onTimeline(suggestion.start_ms), onTimeline(suggestion.end_ms)],
        });
        continue;
      }
      entry[2].push(muteOf(suggestion, words, voiceOver));
      const listed: Record<string, unknown> = {
        term: suggestion.term,
        time: round(onTimeline(suggestion.at_ms) / 10.0) / 100.0,
        clip: clip.id,
      };
      if (voiceOver) {
        listed.voice_over = true;
        out.listed.push(listed);
        continue;
      }
      out.listed.push(listed);
      out.found.push({
        clip: clip.id,
        timeline_ms: [onTimeline(suggestion.at_ms), onTimeline(suggestion.end_ms)],
        suggestion,
      });
    }
  }
  return out;
}

/**
 * The words of `found` said while a subtitle from `start` to `end`
 * (timeline frames) is up, give or take half a second.
 */
function saidDuring(found: Found[], start: number, end: number, fps: number): Suggestion[] {
  const [fromMs, toMs] = [(start / fps) * 1000.0 - 500.0, (end / fps) * 1000.0 + 500.0];
  return found.filter((one) => one.timeline_ms[0] < toMs && one.timeline_ms[1] > fromMs).map((one) => one.suggestion);
}

/**
 * Mutes the house words in the footage's sound and the voice-overs between
 * `from` and `to` (timeline frames) and stars them out in the subtitles already there,
 * moving nothing: for subtitles finished by hand. Replaces the mutes made
 * before in that span.
 */
export async function muteHouseWords(
  app: App,
  projectId: string,
  from: number,
  to: number,
  neglect: boolean,
  extra: readonly string[] = [],
  keep: readonly number[] = [],
): Promise<unknown> {
  if (to <= from) throw new Error("the span is empty");
  const live = app.store.get(projectId);
  if (live === null) throw new Error("no such project");
  const starExtras = [...starredWords(live.project), ...extra];
  extra = [...mutedWords(live.project), ...extra];
  const fps = fpsOf(live.project);
  let house = await houseWords(app, live.project, from, to, neglect, extra);
  // Words to leave unmuted where they're said: a "not muted" marker on the
  // media at the word, so every later run (add_subtitles too) leaves it.
  const marks: [mediaId: string, seconds: number, term: string][] = [];
  for (const seconds of keep) {
    let best: [number, Record<string, unknown>] | null = null;
    for (const listed of house.listed as Record<string, unknown>[]) {
      const off = Math.abs(Number(listed.time) - seconds);
      if (off <= 1.0 && (best === null || off < best[0])) best = [off, listed];
    }
    if (best === null) throw new Error(`no house word is muted near ${fixed(seconds, 2)}s`);
    const clip = live.project.clips.find((one) => one.id === best[1].clip);
    if (clip === undefined || clip.type !== "audio") continue;
    const source = clip.source_in + ((Number(best[1].time) * fps - clip.start) / fps) * clip.speed;
    marks.push([soundSourceId(live.project, clip.media), round(source * 1000.0) / 1000.0, String(best[1].term)]);
  }
  const marked = marks.length > 0 ? await app.store.update(projectId, "agent", (project) => {
    for (const [mediaId, seconds, term] of marks) {
      const media = mediaOf(project, mediaId);
      if (media === undefined) continue;
      media.markers = [...(media.markers ?? []), { time: seconds, name: NOT_MUTED, note: term }].sort((a, b) => a.time - b.time);
    }
  }) : null;
  if (marked !== null) house = await houseWords(app, marked[0].project, from, to, neglect, extra);
  const [after, [starredCount, onScreen, linesChanged]] = await app.store.update(projectId, "agent", (project) => {
    const beforeLines = textLineSnapshots(project, from, to);
    writeMutes(project, house.mutes);
    const count = starSubtitles(project, house.found, from, to, fps);
    const starred = starOnScreen(project, from, to, neglect, starExtras, house.kept);
    return [count, starred, changedTextLines(beforeLines, textLineSnapshots(project, from, to))] as const;
  });
  const summary: Record<string, unknown> = { rev: after.rev, subtitles_starred: starredCount, texts_starred: onScreen, mutes: house.listed };
  if (linesChanged !== null) summary.lines_changed = linesChanged;
  if (house.kept.length > 0) {
    summary.not_muted = house.kept.map((one) => ({ term: one.term, time: round(one.at_ms / 10.0) / 100.0 }));
  }
  return summary;
}

/**
 * Stars out `found` in the subtitles between `from` and `to` (timeline
 * frames) that are up while each is said; how many changed. Words keep
 * their places, so per-word timing (`word_times`) still fits.
 */
export function starSubtitles(project: Project, found: Found[], from: number, to: number, fps: number): number {
  let changed = 0;
  for (const clip of project.clips) {
    if (!(clip.name ?? "").startsWith(NAME) || clip.start >= to || clipEnd(clip) <= from) continue;
    const mine = saidDuring(found, clip.start, clipEnd(clip), fps);
    if (clip.type !== "text") continue;
    const starredText = star(clip.text, mine);
    if (starredText !== clip.text) {
      clip.text = starredText;
      changed += 1;
    }
  }
  return changed;
}

/**
 * `text` with the starred house words in it (and the neglect list's when
 * `neglect`) starred out, whatever is said: for any text on screen. Words
 * keep their places and lengths, so word timings still fit.
 */
export function starText(text: string, neglect: boolean, extra: readonly string[] = [], spared: readonly string[] = []): string {
  const words: TimedWord[] = splitWhitespace(text).map((word, index) => ({
    text: word,
    start_ms: index * 100.0,
    end_ms: index * 100.0 + 50.0,
    speaker: null,
  }));
  const found = suggestions(words, neglect, -Number.MAX_VALUE, Number.MAX_VALUE, extra);
  return star(text, found.filter((suggestion) => !spared.includes(suggestion.term)));
}

/** Letters and digits only, lower-cased: how a title and a text on screen are compared. */
const bare = (text: string): string => text.toLowerCase().replace(/[^\p{L}\p{N}]+/gu, "");

/**
 * Whether `text` is the video's own title (`title`, the project's name) as a
 * title card shows it: all of it, or most of it (a card can leave a word off).
 * Never starred: the title is what the video is called on YouTube, not
 * something said in it (Dec 5, #101: czs45's card read "COPS WENT BERSERK ON
 * A****** PARENTS"). A line of a subtitle that only shares a few words with
 * the title is starred as ever.
 */
export function isVideoTitle(title: string, text: string): boolean {
  const [whole, shown] = [bare(title), bare(text)];
  if (whole.length < 12 || shown.length === 0) return false;
  return shown.includes(whole) || (whole.includes(shown) && shown.length >= whole.length * 0.7);
}

/**
 * Stars out the house words in every text clip on screen between `from`
 * and `to` (timeline frames): subtitles, speaker captions, callouts,
 * quotes, charges, labels; never the video's own title (`isVideoTitle`).
 * How many changed.
 */
export function starOnScreen(
  project: Project,
  from: number,
  to: number,
  neglect: boolean,
  extra: readonly string[] = [],
  kept: readonly Kept[] = [],
): number {
  const fps = fpsOf(project);
  let changed = 0;
  for (const clip of project.clips) {
    if (clip.start >= to || clipEnd(clip) <= from || clip.type !== "text" || isVideoTitle(project.name, clip.text)) continue;
    // A word kept unmuted where it's said stays readable on screen then too.
    const [fromMs, toMs] = [(clip.start / fps) * 1000.0 - 500.0, (clipEnd(clip) / fps) * 1000.0 + 500.0];
    const spared = kept.filter((one) => one.timeline_ms[0] < toMs && one.timeline_ms[1] > fromMs).map((one) => one.term);
    const starredText = starText(clip.text, neglect, extra, spared);
    if (starredText !== clip.text) {
      clip.text = starredText;
      changed += 1;
    }
  }
  return changed;
}
