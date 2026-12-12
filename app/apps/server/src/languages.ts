// The edit in other languages (Dec 9, Sphe: "the subtitles get translated, the original footage stays English, and
// the graphics text on screen changes"; "ONE project… we can have revisions made to both"). A language is kept in
// the project (`Project::languages`): what each clip says in it. `translate` makes or brings it up to date:
//
//   - every text clip (subtitles, a speaker's label, the intro's word-by-word captions, titles, typed notes) is
//     translated by Claude in timeline order, a batch at a time, so a conversation reads as one; a caption's word
//     times are spread over the new words where the old ones fell;
//   - every cut-in's narration is translated as one script (so it reads on from line to line), each line kept to its
//     English line's spoken length, and spoken in the project's narrator (its channel's, else its style's or the
//     house voice) as a voice-over project of its own (`<name> (voice-over, es)`), each take played at the speed
//     that fits its cut-in (0.85–1.2, as revoice_cut_in); a take outside that is translated again tighter or looser
//     and spoken once more, and one still outside plays at the speed that fits;
//   - every desktop window's frame (desktop.rs: "File Viewer", "Notepad" and their menus drawn into the picture) is
//     drawn again with its words as that language's Windows says them, and its clips show that frame;
//   - every coded effect (effects.ts: a web page whose words are in its code, "Outcome: Arrested and charged") is
//     copied as an effect of its own, `<name>-<code>`, its words, only those a viewer sees, put in the language by
//     Claude as exact replacements in its code (never the code itself), and rendered as any effect is; its clips play
//     that render in the language. Made from one version of the effect's code (its render's key): a change to the
//     effect makes the copy again. Rendered as the language is made, so an English export never waits for them;
//   - every earlier video of the team's that the edit plays (Dec 9: Rookie Cop's last 72 minutes are "Cops Discover
//     Fellow Officer…", downloaded from YouTube as `<its title> [<id>].mp4`), found by its title as one project's name
//     (`titleKey`: yt-dlp's look-alike characters aside), or, retitled on YouTube since, as the one project as long as it
//     when the video is on one of the team's channels (`retitled`):
//     that project is made in the language too, exported from its start to as far as this edit plays it, and the
//     clips play that export. Only what's played counts down the line: an earlier video inside it is exported only as
//     far as the part of it that's played reaches (Rookie Cop plays 72 minutes of "Cops Discover", which plays 118 of
//     "Predator Cop" but only its first 45 inside those 72; `until`). Only a file as long as its project's edit (the same cut) is taken; one whose project
//     changes later isn't followed until the clip changes;
//   - the footage keeps its own sound, and nothing moves on the timeline.
//
// Only what isn't up to date is done again (`untranslated`): a clip whose words changed since, or a clip added. So
// a revision to the edit costs only its own lines, and every export in a language runs this first.

import { createHash } from "node:crypto";
import * as fs from "node:fs";

import { inLanguage, languageName, LANGUAGE_NAMES, madeFrom, ORIGINAL, saysNow, untranslated, upToDate } from "@edit/types/languages";
import type { InLanguage } from "@edit/types";

import type { App } from "./app.ts";
import { voiceOf } from "./channels.ts";
import * as diag from "./diag.ts";
import * as notices from "./notices.ts";
import { FRAME_SCALE, labelRoom, noteRoom } from "./desktop_screen.ts";
import * as effects from "./effects.ts";
import { copyFile, ioMessage } from "./files.ts";
import { importPaths } from "./import.ts";
import type { Clip, Media, Project } from "./model.ts";
import { registerTool, text } from "./mcp/registry.ts";
import { native, type WindowWords } from "./native/index.ts";
import { fileName, isFile, join } from "./paths.ts";
import { safeName } from "./library.ts";
import { clipOf, duration, fps as fpsOf, mediaOf } from "./project.ts";
import { round, trim } from "./rust.ts";
import * as seams from "./seams.ts";
import { speakIn, type VoiceProject } from "./voice.ts";
import * as claude from "./writer/claude.ts";

/** How far a take may be sped or slowed to fit its cut-in, as revoice_cut_in's. */
const SPEEDS: [number, number] = [0.85, 1.2];
/** Beyond this even a take that couldn't be fitted is not played: its line is left in the edit's language. */
const FURTHEST: [number, number] = [0.75, 1.35];
/** On-screen words translated per request, and requests at once. */
const BATCH = 150;
const AT_ONCE = 4;

export interface Translated {
  language: string;
  texts: number;
  /** Desktop windows' frames drawn in the language. */
  windows: number;
  /** Coded effects' clips playing a render in the language (or with no words to put in it). */
  effects: number;
  /** Clips of the team's earlier videos playing that video's own edit in the language. */
  earlier: number;
  cut_ins: number;
  /** Cut-ins whose take plays outside 0.85–1.2× (fitted anyway). */
  tight: { cut_in: number; speed: number }[];
  /** What's left as the edit has it, and why. */
  left: string[];
}

/**
 * Where an export in `code` goes beside its edit's own: `<name> (Español).mp4`. Every export in a language is named so,
 * a share's too (Dec 10: Rookie Cop's share wrote English, Spanish and German over one file, and found no English).
 */
export function pathIn(path: string, code: string | null | undefined): string {
  return code === null || code === undefined || code === "" || code === ORIGINAL ? path : path.replace(/(\.[a-z0-9]+)?$/i, (ending) => ` (${languageName(code)})${ending}`);
}

/** Whether `code` is a language Edit makes edits in. */
export function known(code: string): boolean {
  return code !== ORIGINAL && LANGUAGE_NAMES[code] !== undefined;
}

/** The cut-ins' voice-over clips, numbered as the script's narration is (revoice_cut_in's numbers). */
function narration(project: Project): { cutIn: number; clip: Extract<Clip, { type: "audio" }>; text: string }[] {
  const blocks = (project.script?.blocks ?? []).filter((block) => block.kind === "narration");
  return blocks.flatMap((block, index) => {
    if (block.kind !== "narration" || block.voiceover === undefined || block.voiceover === null) return [];
    const clip = clipOf(project, block.voiceover);
    return clip !== undefined && clip.type === "audio" && trim(block.text) !== "" ? [{ cutIn: index + 1, clip, text: trim(block.text) }] : [];
  });
}

/** Translations under way, by `<project> <language>`: one at a time each, a second waiting for the first (`translate`). */
const going = new Map<string, Promise<unknown>>();
/** Why a language last failed here, by `<project> <language>`; cleared when it's made again. */
const failures = new Map<string, string>();

/** What the page shows of a project's languages: those being made now, and why one failed. */
export function stateOf(id: string): { running: string[]; failed: Record<string, string> } {
  const own = (key: string) => key.startsWith(`${id} `);
  return {
    running: [...going.keys()].filter(own).map((key) => key.slice(id.length + 1)).sort(),
    failed: Object.fromEntries([...failures].filter(([key]) => own(key)).map(([key, why]) => [key.slice(id.length + 1), why])),
  };
}

function told(app: App, id: string): void {
  app.store.emit({ type: "languages", id, ...stateOf(id) });
}

/** Makes `code` of project `id`, or brings it up to date with the edit: one at a time per language, the page told as it goes. */
export async function translate(app: App, id: string, code: string, signal?: AbortSignal, until?: number): Promise<Translated> {
  const key = `${id} ${code}`;
  const before = going.get(key) ?? Promise.resolve();
  const run = before.catch(() => undefined).then(() => translateNow(app, id, code, signal, until));
  going.set(key, run);
  failures.delete(key);
  told(app, id);
  try {
    const report = await run;
    const name = app.store.get(id)?.project.name ?? "The edit";
    notices.notify({ key: `language:${key}`, title: `${languageName(code)} is ready`, body: notices.line(`${name}: ${said(report)}`), path: `/p/${id}` });
    return report;
  } catch (error) {
    failures.set(key, diag.messageOf(error));
    diag.warn("languages", `${id}: ${code}: ${diag.messageOf(error)}`);
    throw error;
  } finally {
    if (going.get(key) === run) going.delete(key);
    told(app, id);
  }
}

/** `until`: the frame of the edit past which nothing is played (an earlier video played only so far): its earlier videos are exported only that far. */
async function translateNow(app: App, id: string, code: string, signal?: AbortSignal, until?: number): Promise<Translated> {
  if (!known(code)) throw new Error(`Edit doesn't make edits in "${code}" yet (${Object.keys(LANGUAGE_NAMES).filter((one) => one !== ORIGINAL).join(", ")})`);
  const live = app.store.get(id);
  if (live === null) throw new Error("no such project");
  const project = live.project;
  const narrated = new Set(narration(project).map((one) => one.clip.id));
  const texts = untranslated(project, code, (clip) => clip.type === "text");
  const lines = narration(project).filter((one) => untranslated(project, code, (clip) => clip.id === one.clip.id).length > 0);
  const report: Translated = { language: code, texts: 0, windows: 0, effects: 0, earlier: 0, cut_ins: 0, tight: [], left: [] };
  diag.info("languages", `${project.name}: ${languageName(code)}: ${texts.length} on-screen words and ${lines.length} cut-ins to translate`);

  const words = await diag.timeAsync("languages", `translate ${texts.length} on-screen words into ${code}`, () => onScreen(code, texts, roomsIn(project), signal, labelsIn(project, code)));
  report.texts = await keep(app, id, code, words);
  await fitted(app, id, code, signal);
  await placed(app, id, code);
  report.windows = await keep(app, id, code, await diag.timeAsync("languages", `draw desktop windows in ${code}`, () => windows(app, project, code, signal)));
  report.effects = await keep(app, id, code, await diag.timeAsync("languages", `coded effects in ${code}`, () => codedEffects(app, project, code, report.left, signal)));
  report.earlier = await keep(app, id, code, await diag.timeAsync("languages", `earlier videos in ${code}`, () => earlierVideos(app, project, code, report.left, signal, until)));

  const done = async (line: Spoken) => {
    if ("left" in line) {
      report.left.push(line.left);
      return;
    }
    report.cut_ins += await keep(app, id, code, new Map([[line.clip, line.entry]]));
    const speed = line.entry.speed ?? 1;
    if (speed < SPEEDS[0] || speed > SPEEDS[1]) report.tight.push({ cut_in: line.cutIn, speed: round(speed * 1000) / 1000 });
  };
  await diag.timeAsync("languages", `speak ${lines.length} cut-ins in ${code}`, () => spoken(app, project, code, lines, done, signal));
  // Voice-overs that aren't the script's cut-ins (none in a script-made edit) stay as they are.
  const others = untranslated(project, code, (clip) => clip.type === "audio" && !narrated.has(clip.id) && mediaOf(project, clip.media)?.spoken_by !== undefined);
  if (others.length > 0) report.left.push(`${others.length} voice-over(s) not from the script stay in English`);
  return report;
}

/** Puts `entries` (by clip id) into the project's `code`, each only while its clip still says what it was made from. */
async function keep(app: App, id: string, code: string, entries: Map<string, InLanguage>): Promise<number> {
  if (entries.size === 0) return 0;
  const [, kept] = await app.store.update(id, "agent", (project) => {
    const languages = (project.languages ??= {});
    const language = (languages[code] ??= { clips: {} });
    let count = 0;
    for (const [clipId, entry] of entries) {
      const clip = clipOf(project, clipId);
      if (clip === undefined || madeFrom(clip, clip.type === "video" ? mediaOf(project, clip.media) : undefined) !== entry.from) continue;
      // A change made in this language by hand stays while the clip's own words are the same.
      const had = language.clips[clipId];
      if (had?.own === true && had.from === entry.from) continue;
      language.clips[clipId] = entry;
      count += 1;
    }
    return count;
  });
  return kept;
}

/** Which of a language's forms (Dec 9: a Spanish edit said "tío", Spain's, beside Latin America's "ustedes"). */
const NEUTRAL: Record<string, string> = {
  es: "neutral Latin American Spanish (ustedes, never vosotros; no Spain-only words such as tío, vale, coche)",
  pt: "Brazilian Portuguese",
  de: "standard German (Hochdeutsch); police and court terms as German news uses them",
  fr: "standard French as French news uses it",
};

/** The rules every translation keeps, for the on-screen words and the narration alike. */
function rules(code: string): string {
  const name = languageName(code);
  return [
    `You translate a finished YouTube true-crime video from English into ${name} (${code}), for viewers who speak ${name} natively.`,
    `Write it the way a native ${name} narrator or subtitler would: natural, idiomatic, the same tone and register (police radio stays clipped, swearing stays swearing, a calm narrator stays calm). Use the forms viewers across the language's countries understand, never one country's slang${NEUTRAL[code] === undefined ? "" : `: ${NEUTRAL[code]}`}.`,
    "Names of people, towns, streets, agencies' own names, usernames and brands stay as they are. Facts, numbers, dates and quotes keep their meaning exactly: never add, drop or soften a fact.",
    "A word censored with asterisks (f***, sh*t, r*pe, s*x) is censored the same way in the translation: the translated word's first letter, then asterisks.",
  ].join("\n");
}

/** How much wider than the widest English note with it a typed note may come out when its window's wrap isn't known (Dec 9, "Un hombre acosando a los vecinos" ran out of Notepad). */
const WIDER = 1.02;

/** A text clip's words as wide as the renderer lays them out, before its scale: its tracking and its `max_width` wrap count. */
function widthOf(text: string, clip: TextClip): number {
  const { font, size, weight, line_height, tracking, max_width } = clip.style;
  return native().textBlock(text, size, weight, line_height, tracking, max_width, font)[0];
}

/**
 * Typed notes (left- or right-aligned Geist lines starting "- ", as `shiftFor` measures) that came out wider than their
 * window, translated again to fit, up to three times, each answer kept if it's narrower. The window is its Notepad's
 * wrap (`roomsIn`), else as wide as the widest English note on screen with it, so a note with room to grow keeps its
 * words (asking every note that grew to shrink cut "Sección de Víctimas Especiales" to "Secc. Víct. Especiales"). Dec 10: one go, an answer kept when it was
 * narrower before its scale but still wider after, left Rookie Cop's "Forderung oder Annahme von Bestechung" and "baja
 * en condiciones no honorables" over Notepad's edge. A picture's label is fitted to its window the same way (Dec 12: Cops
 * Lure's German "(Bezirksstaatsanwalt von Berkshire Timothy Shugrue)" ran past both sides of its Photo Viewer).
 */
async function tighter(code: string, clips: Clip[], answers: Map<string, { text: string; label?: string }>, room: (clip: TextClip) => number | undefined, signal?: AbortSignal): Promise<void> {
  const system = [
    rules(code),
    "",
    "Each item is a typed note in a window on screen (a line starting \"- \") or a picture's label in one (in brackets), translated too long: the window is only as wide as it is.",
    "Say each again so it's no longer than `at_most_characters`, meaning exactly what it says (a legal term stays the legal term, a person's name stays whole), with its leading \"- \" or its brackets and its line breaks. Drop a filler word or take a shorter word; never abbreviate a word that isn't abbreviated in the English, and never leave a word in English.",
    "Answer every item by its `n`, with `text`.",
  ].join("\n");
  const schema = { type: "object", properties: { items: { type: "array", items: { type: "object", properties: { n: { type: "integer" }, text: { type: "string" } }, required: ["n", "text"] } } }, required: ["items"] };
  for (let round = 1; round <= 3; round++) {
    const wide = tooWide(clips, answers, widthOf, room);
    if (wide.size === 0) return;
    const keys = [...wide.keys()];
    // Its characters scaled down by how much too wide it is.
    const items = keys.map((key, n) => {
      const { clip, english, now } = wide.get(key)!;
      const yours = answers.get(key)!.text;
      return { n, english: clip.text, yours, at_most_characters: Math.floor((yours.length * english) / now) };
    });
    const answer = await claude.structured(claude.OPUS, system, schema, JSON.stringify({ items }), signal, `Claude opus fitting typed notes in ${code}`).catch((error: unknown) => {
      if (signal?.aborted === true) throw error;
      diag.warn("languages", `fitting ${wide.size} typed notes in ${code}: ${diag.messageOf(error)}`);
      return { items: [] };
    });
    let narrower = 0;
    for (const item of (answer.items ?? []) as { n?: number; text?: string }[]) {
      const key = typeof item.n === "number" ? keys[item.n] : undefined;
      if (key === undefined || typeof item.text !== "string" || item.text.trim() === "") continue;
      const one = wide.get(key)!;
      if (widthOf(item.text, one.clip) * one.clip.transform.scale >= one.now) continue;
      answers.set(key, { ...answers.get(key)!, text: item.text });
      narrower += 1;
    }
    diag.info("languages", `${narrower} of ${wide.size} typed notes wider than their window in ${code} said shorter (round ${round})`);
    if (narrower === 0) break;
  }
  const left = tooWide(clips, answers, widthOf, room);
  if (left.size > 0) diag.warn("languages", `${left.size} typed note(s) still wider than their window in ${code}: ${[...left.keys()].map((key) => JSON.stringify(answers.get(key)!.text)).join(", ")}`);
}

/** Typed notes kept in `code` still wider than their window (made before `tighter` fitted them to it, or a hand-set one aside): fitted now. */
async function fitted(app: App, id: string, code: string, signal?: AbortSignal): Promise<void> {
  const live = app.store.get(id)?.project;
  if (live === undefined) return;
  const kept = live.languages?.[code]?.clips ?? {};
  const clips = live.clips.filter((clip) => clip.type === "text" && upToDate(clip, kept[clip.id]) && kept[clip.id]!.text !== undefined && kept[clip.id]!.own !== true);
  const answers = new Map(clips.map((clip) => [saysNow(clip)!, { text: kept[clip.id]!.text! }]));
  const before = new Map([...answers].map(([key, said]) => [key, said.text]));
  await tighter(code, clips, answers, roomsIn(live), signal);
  const changed = new Map([...answers].filter(([key, said]) => before.get(key) !== said.text).map(([key, said]) => [key, said.text]));
  if (changed.size === 0) return;
  await app.store.update(id, "agent", (project) => {
    for (const clip of project.clips) {
      const entry = project.languages?.[code]?.clips[clip.id];
      if (clip.type !== "text" || entry === undefined || entry.own === true || !upToDate(clip, entry)) continue;
      const text = changed.get(entry.from);
      if (text === undefined) continue;
      entry.text = text;
      if (clip.word_times !== undefined && clip.word_times.length > 0) entry.word_times = spread(clip.word_times, text);
    }
  });
}

/** The typed notes in `answers` wider than their window (see `tighter`), by their words: the window's width and theirs. */
export function tooWide(clips: Clip[], answers: Map<string, { text: string }>, measure: (text: string, clip: TextClip) => number, room: (clip: TextClip) => number | undefined = () => undefined): Map<string, { clip: TextClip; english: number; now: number }> {
  // Only notes and a picture's label in its window (its room known): a title or a date card has the room it needs.
  const notes = clips.filter((clip): clip is TextClip => clip.type === "text" && (clip.style.align ?? "center") !== "center" && clip.style.font === "Geist" && clip.text.trimStart().startsWith("- "));
  const labels = clips.filter((clip): clip is TextClip => clip.type === "text" && (clip.name ?? "").endsWith(" label") && !notes.includes(clip as TextClip) && room(clip as TextClip) !== undefined);
  const widths = new Map(notes.map((clip) => [clip.id, measure(clip.text, clip) * clip.transform.scale]));
  const wide = new Map<string, { clip: TextClip; english: number; now: number }>();
  for (const clip of [...notes, ...labels]) {
    const key = saysNow(clip)!;
    const said = answers.get(key);
    if (said === undefined || wide.has(key)) continue;
    // Its Notepad's wrap when it's known; else the widest English note with it, give or take.
    const wraps = room(clip);
    const window = wraps !== undefined ? wraps * clip.transform.scale : Math.max(...notes.filter((other) => other.start < clip.start + clip.duration && clip.start < other.start + other.duration).map((other) => widths.get(other.id)!)) * WIDER;
    const now = measure(said.text, clip) * clip.transform.scale;
    if (now > window) wide.set(key, { clip, english: window, now });
  }
  return wide;
}

/**
 * Each typed note's room in `project`: its Notepad's wrap, from the window's frame file it's named after ("Cut-in 4 ·
 * Desktop · Notepad note 1" in "Cut-in 4 · Desktop · Notepad"), which is drawn the same width whatever its notes
 * say (Dec 10: guessed from the widest English note, a lone short one, "- Acting Sgt. Justin Winger", was cut to
 * "J. Winger" with room to spare).
 */
export function roomsIn(project: Project): (clip: TextClip) => number | undefined {
  const k = Math.min(project.settings.width / 1920, project.settings.height / 1080);
  const windows = project.clips.filter((clip): clip is Extract<Clip, { type: "video" }> => clip.type === "video" && / · Desktop · [^·]+$/u.test(clip.name ?? ""));
  return (clip) => {
    const name = clip.name ?? "";
    const window = windows.find((one) => (name.startsWith(`${one.name} note`) || name === `${one.name} label`) && one.start < clip.start + clip.duration && clip.start < one.start + one.duration);
    const drawn = window === undefined ? undefined : native().desktopWindowOf(mediaOf(project, window.media)?.name ?? "");
    if (drawn === null || drawn === undefined) return undefined;
    if (name.endsWith(" label")) return labelRoom(drawn.width, k, project.style === "horror" && drawn.kind === "photo_viewer");
    return drawn.kind === "notepad" ? noteRoom(drawn.width, k) : undefined;
  };
}

/** The speakers' labels kept in `code`, by their English (the most kept, a hand-set one over all). */
function labelsIn(project: Project, code: string): Map<string, string> {
  const counts = new Map<string, Map<string, number>>();
  for (const clip of project.clips) {
    const entry = project.languages?.[code]?.clips[clip.id];
    if (clip.type !== "text" || !clip.style.label || !upToDate(clip, entry) || entry.label === undefined) continue;
    const each = counts.get(clip.style.label.text) ?? new Map<string, number>();
    each.set(entry.label, (each.get(entry.label) ?? 0) + (entry.own === true ? 1_000_000 : 1));
    counts.set(clip.style.label.text, each);
  }
  return new Map([...counts].map(([english, each]) => [english, [...each].sort((a, b) => b[1] - a[1])[0]![0]]));
}

/** Translates the text clips `clips`, as entries by clip id. `labels`: a speaker's label as it's already kept in the language, by its English. */
async function onScreen(code: string, clips: Clip[], room: (clip: TextClip) => number | undefined, signal?: AbortSignal, labels: Map<string, string> = new Map()): Promise<Map<string, InLanguage>> {
  const ordered = [...clips].sort((a, b) => a.start - b.start);
  // The same words once (a subtitle said twice, a label on every line), in the order they're first seen.
  const unique = new Map<string, { text: string; label: string | null }>();
  for (const clip of ordered) {
    if (clip.type !== "text") continue;
    const label = clip.style.label?.text ?? null;
    unique.set(saysNow(clip)!, { text: clip.text, label });
  }
  const keys = [...unique.keys()];
  const batches: string[][] = [];
  for (let at = 0; at < keys.length; at += BATCH) batches.push(keys.slice(at, at + BATCH));
  const answers = new Map<string, { text: string; label?: string }>();
  const system = [
    rules(code),
    "",
    "Each item is words on screen, in the order they appear: subtitles of what people in the footage say (each `label` is who says it: \"Officer\", \"Detective\"), the intro's captions, title cards (a date and place, a name and age), and short typed notes (lines starting \"- \").",
    "- Each item stays about as long as its English: it's on screen for the same time, in the same box. Say it as tightly as the language allows; never longer than it must be.",
    "- Keep every line break and every leading \"- \" where it is: the same number of lines.",
    "- An item that's only a name, a name and age, a number, a time, or a sound stays as it is (a month's name or a title like \"SGT.\" is translated: \"SGT.\" is the language's own abbreviation).",
    "- A label is translated the same way every time it appears.",
    "Answer every item by its `n`, with `text` (and `label` when it had one).",
  ].join("\n");
  const schema = {
    type: "object",
    properties: {
      items: {
        type: "array",
        items: { type: "object", properties: { n: { type: "integer" }, text: { type: "string" }, label: { type: "string" } }, required: ["n", "text"] },
      },
    },
    required: ["items"],
  };
  let next = 0;
  const worker = async () => {
    while (next < batches.length) {
      const batch = batches[next++]!;
      const items = batch.map((key, n) => ({ n, text: unique.get(key)!.text, ...(unique.get(key)!.label === null ? {} : { label: unique.get(key)!.label }) }));
      const answer = await claude.structured(claude.OPUS, system, schema, JSON.stringify({ items }), signal, `Claude opus translating on-screen words into ${code}`);
      for (const item of (answer.items ?? []) as { n?: number; text?: string; label?: string }[]) {
        const key = typeof item.n === "number" ? batch[item.n] : undefined;
        if (key === undefined || typeof item.text !== "string" || item.text.trim() === "") continue;
        answers.set(key, { text: item.text, ...(typeof item.label === "string" && item.label.trim() !== "" ? { label: item.label } : {}) });
      }
    }
  };
  await Promise.all(Array.from({ length: Math.min(AT_ONCE, batches.length) }, worker));
  await tighter(code, ordered, answers, room, signal);
  const label = oneLabelEach(ordered, answers, labels);
  const entries = new Map<string, InLanguage>();
  for (const clip of ordered) {
    if (clip.type !== "text") continue;
    const from = saysNow(clip)!;
    const said = answers.get(from);
    if (said === undefined) continue;
    const entry: InLanguage = { from, text: said.text };
    if (said.label !== undefined && clip.style.label) entry.label = label.get(clip.style.label.text) ?? said.label;
    if (clip.word_times !== undefined && clip.word_times.length > 0) entry.word_times = spread(clip.word_times, said.text);
    const shift = shiftFor(clip, said.text);
    if (shift !== 0) entry.shift = shift;
    entries.set(clip.id, entry);
  }
  return entries;
}

/**
 * One translation of each speaker's label (Dec 9: Rookie Cop's Spanish had "Officer King" as "Oficial King" and
 * "Agente King", batches translated apart): the one it's already kept as, else the one said most.
 */
export function oneLabelEach(clips: Clip[], answers: Map<string, { label?: string }>, kept: Map<string, string>): Map<string, string> {
  const counts = new Map<string, Map<string, number>>();
  for (const clip of clips) {
    if (clip.type !== "text" || !clip.style.label) continue;
    const said = answers.get(saysNow(clip)!)?.label;
    if (said === undefined) continue;
    const each = counts.get(clip.style.label.text) ?? new Map<string, number>();
    each.set(said, (each.get(said) ?? 0) + 1);
    counts.set(clip.style.label.text, each);
  }
  const one = new Map(kept);
  for (const [english, each] of counts) if (!one.has(english)) one.set(english, [...each].sort((a, b) => b[1] - a[1])[0]![0]);
  return one;
}

/** Every text kept in `code` placed as `shiftFor` says, inside the frame (one made before it was, or one whose clip moved its style since). */
async function placed(app: App, id: string, code: string): Promise<void> {
  const live = app.store.get(id)?.project;
  const kept = live?.languages?.[code]?.clips ?? {};
  const moves = new Map<string, { text: string; shift: number }>();
  for (const clip of live?.clips ?? []) {
    const entry = kept[clip.id];
    if (clip.type !== "text" || !upToDate(clip, entry) || entry.text === undefined) continue;
    const text = wrapped(clip, entry.text, widthOf, live!.settings.width);
    const shift = shiftFor(clip, text, widthOf, live!.settings.width);
    if (text !== entry.text || shift !== (entry.shift ?? 0)) moves.set(clip.id, { text, shift });
  }
  if (moves.size === 0) return;
  await app.store.update(id, "agent", (project) => {
    const clips = project.languages?.[code]?.clips ?? {};
    for (const [clipId, { text, shift }] of moves) {
      const entry = clips[clipId];
      if (entry === undefined) continue;
      entry.text = text;
      if (shift === 0) delete entry.shift;
      else entry.shift = shift;
    }
  });
}

/**
 * Words wider than the frame can hold (as near its sides as `EDGE`) broken into lines that fit, as even as they come,
 * for a text with no `max_width` of its own to wrap it (Dec 10: Rookie Cop's earlier video said "Schreiben der
 * Stadtjuristen: Durchsuchung ohne hinreichenden Verdacht" in one line of 56 px Geist, off both sides). Lines it
 * already has are kept; words that fit are left as they are.
 */
export function wrapped(clip: Clip, words: string, measure: (text: string, clip: TextClip) => number = widthOf, frame: number): string {
  if (clip.type !== "text" || clip.style.max_width !== undefined) return words;
  const scale = clip.transform.scale;
  const room = frame - 2 * EDGE - 2 * (clip.style.background?.pad_x ?? 0) * scale;
  const width = (text: string) => measure(text, clip) * scale;
  const whole = width(words);
  if (!(whole > room) || room <= 0) return words;
  const tokens = words.split(/\s+/u).filter((one) => one !== "");
  const fill = (target: number): string[] => {
    const out: string[] = [];
    for (const token of tokens) {
      const last = out.at(-1);
      if (last !== undefined && width(`${last} ${token}`) <= target) out[out.length - 1] = `${last} ${token}`;
      else out.push(token);
    }
    return out;
  };
  // As few lines as fit the room, then as narrow as that many lines go: even lines, not a full one over a word.
  const fewest = fill(room);
  if (!fewest.every((line) => width(line) <= room)) return words;
  let [narrow, wide] = [whole / fewest.length, room];
  for (let step = 0; step < 24; step++) {
    const middle = (narrow + wide) / 2;
    if (fill(middle).length <= fewest.length) wide = middle;
    else narrow = middle;
  }
  return fill(wide).join("\n");
}

/** How near a frame's side a translation's box may come: as near as its English came, and at least this many pixels. */
const EDGE = 24;

/**
 * How far a left- (or right-) aligned text moves along x so its new words start (or end) where its own did: a text is
 * placed by its middle, so typed notes' dashes stood in a column in English and wandered in Spanish (Dec 9, "Cops
 * Discover Fellow Officer…"). A text set to neither is centred: given the `frame`'s width, one placed well to a side (a
 * countdown in the top left, a lower third) keeps that side's edge and a middle one stays (Dec 10: centred texts were
 * taken for right-aligned and Rookie Cop's "EL INTERROGATORIO DEL SOSPECHOSO EMPIEZA EN" grew off the frame's left),
 * and a box that would still cross a side its English kept off is moved back in (`inFrame`). Measured as the renderer
 * lays its own font out, wrapped at its `max_width` (Dec 10: only Geist was, and Rookie Cop's Montserrat caption "Alter,
 * ich muss um 2:00 zur Arbeit." ran off the right); a font the renderer can't lay out stays put.
 */
export function shiftFor(clip: Clip, words: string, measure: (text: string, clip: TextClip) => number = widthOf, frame?: number): number {
  if (clip.type !== "text") return 0;
  const english = measure(clip.text, clip) * clip.transform.scale;
  const now = measure(words, clip) * clip.transform.scale;
  if (!(english > 0 && now > 0)) return 0;
  const set = clip.style.align ?? "center";
  const side = set !== "center" || frame === undefined ? set : sideOf(clip, english, frame);
  const grew = (now - english) / 2;
  const shift = side === "center" ? 0 : side === "left" ? grew : -grew;
  return round((frame === undefined ? shift : inFrame(clip, english, now, shift, frame)) * 10) / 10;
}

/** The side a centred text's box (`english` wide) sits well toward in a frame `frame` wide: one side's gap under a third of the other's. */
function sideOf(clip: TextClip, english: number, frame: number): "left" | "right" | "center" {
  const { left, right } = gaps(clip, english, frame);
  return left * 3 < right ? "left" : right * 3 < left ? "right" : "center";
}

/** The gaps between a text's box (`english` wide, its background's padding besides) and the frame's sides, where it rests. */
function gaps(clip: TextClip, english: number, frame: number): { x: number; pad: number; left: number; right: number } {
  const pad = (clip.style.background?.pad_x ?? 0) * clip.transform.scale;
  // Where it rests: its last key on x when it moves.
  const x = clip.keyframes?.x?.at(-1)?.value ?? clip.transform.x;
  return { x, pad, left: x - english / 2 - pad + frame / 2, right: frame / 2 - x - english / 2 - pad };
}

/**
 * `shift` moved just enough that a box `now` pixels wide (its background's padding besides) stays inside a frame
 * `frame` pixels wide, as near each side as its English box (`english` wide) came, or `EDGE`: Rookie Cop's "MIT
 * FESTNAHME ODER GEFÄNGNIS BEDROHT" ran off the left. Too wide for the frame, it's centred between those margins.
 */
export function inFrame(clip: TextClip, english: number, now: number, shift: number, frame: number): number {
  const { x, pad, ...gap } = gaps(clip, english, frame);
  const half = frame / 2;
  const left = Math.min(Math.max(gap.left, 0), EDGE);
  const right = Math.min(Math.max(gap.right, 0), EDGE);
  const reach = now / 2 + pad;
  if (2 * reach > frame - left - right) return (left - right) / 2 - x;
  const middle = x + shift;
  if (middle - reach < left - half) return left - half + reach - x;
  if (middle + reach > half - right) return half - right - reach - x;
  return shift;
}

/** The desktop windows' frames on the timeline not yet drawn in `code`: each window's words translated, its frame drawn with them, as entries by clip id. */
async function windows(app: App, project: Project, code: string, signal?: AbortSignal): Promise<Map<string, InLanguage>> {
  const language = project.languages?.[code];
  const shown: { clip: Clip; media: string; kind: string; width: number; height: number; words: WindowWords }[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "video") continue;
    const media = mediaOf(project, clip.media);
    if (media === undefined || typeof media.effect === "string" || upToDate(clip, language?.clips[clip.id], media)) continue;
    const drawn = native().desktopWindowOf(media.name) ?? native().desktopWindowOf(fileName(media.path) ?? "");
    if (drawn !== null) shown.push({ clip, media: clip.media, ...drawn });
  }
  if (shown.length === 0) return new Map();
  // Each kind's words once: a window says the same in every clip.
  const kinds = [...new Map(shown.map((one) => [one.kind, one.words])).entries()];
  const system = [
    rules(code),
    "",
    "Each item is a window on a computer screen shown in the video: its title and its menus.",
    `Say each as ${languageName(code)} Windows says it, as a viewer would see it on a ${languageName(code)} computer: the menus as that Windows names them (File, Edit, View, Help…), a program's name as its ${languageName(code)} version is called (Notepad, Paint, Internet Explorer), a generic title ("File Viewer", "Photo Viewer", "Video Player") translated plainly.`,
    "Answer every item by its `n`, with `title` and `menus` (as many menus as it had, in the same order).",
  ].join("\n");
  const schema = {
    type: "object",
    properties: {
      items: { type: "array", items: { type: "object", properties: { n: { type: "integer" }, title: { type: "string" }, menus: { type: "array", items: { type: "string" } } }, required: ["n", "title", "menus"] } },
    },
    required: ["items"],
  };
  const items = kinds.map(([, words], n) => ({ n, title: words.title, menus: words.menus }));
  const answer = await claude.structured(claude.OPUS, system, schema, JSON.stringify({ items }), signal, `Claude opus translating desktop windows into ${code}`);
  const said = new Map<string, WindowWords>();
  for (const item of (answer.items ?? []) as { n?: number; title?: string; menus?: unknown }[]) {
    const kind = typeof item.n === "number" ? kinds[item.n] : undefined;
    if (kind === undefined || typeof item.title !== "string" || item.title.trim() === "") continue;
    const menus = Array.isArray(item.menus) && item.menus.length === kind[1].menus.length && item.menus.every((one) => typeof one === "string") ? (item.menus as string[]) : kind[1].menus;
    said.set(kind[0], { title: item.title.trim(), menus });
  }
  // Drawn at the scale apply_edit_plan drew the English ones (edit_tools.ts's desktop pictures).
  const { width, height } = project.settings;
  const scale = Math.min(width / 1920, height / 1080) * FRAME_SCALE;
  const files = new Map<string, string>();
  for (const one of shown) {
    const words = said.get(one.kind);
    const key = `${one.kind} ${one.width} ${one.height}`;
    if (words !== undefined && !files.has(key)) files.set(key, await native().desktopWindow(one.kind, one.width, one.height, scale, words));
  }
  if (files.size === 0) return new Map();
  await importPaths(app, project.id, [...new Set(files.values())], false, "agent");
  const media = app.store.get(project.id)?.project.media ?? [];
  const entries = new Map<string, InLanguage>();
  for (const one of shown) {
    const file = files.get(`${one.kind} ${one.width} ${one.height}`);
    const made = file === undefined ? undefined : media.find((own) => own.path === file || own.name === fileName(file));
    if (made !== undefined) entries.set(one.clip.id, { from: one.media, media: made.id });
  }
  return entries;
}

/** How long making a language waits for its effects' English renders, as an export does (routes.ts READY_WAIT_MS). */
const RENDERS_WAIT_MS = 20 * 60_000;

/** An effect's files that can hold words a viewer sees: its page and scripts, not its data (sound levels, a tracked path) or marks. */
const WORDS_IN = /\.(html?|m?js)$/i;
const NOT_WORDS = /\.(wave|levels|track)\.js$/i;
/** A file bigger than this is data, never read for words. */
const WORDS_MOST_BYTES = 400_000;

/** A replacement Claude may make in an effect's code: a whole string literal with its quotes, or an element's text between its tags. */
function onlyWords(find: string, replace: string): boolean {
  const opens = find[0];
  const closes = find[find.length - 1];
  const pairs: Record<string, string> = { '"': '"', "'": "'", "`": "`", ">": "<" };
  return find.length >= 3 && opens !== undefined && pairs[opens] === closes && replace[0] === opens && replace[replace.length - 1] === closes;
}

/**
 * The coded effects on the timeline not yet in `code`: each copied with its words in the language and rendered, as
 * entries by clip id. One still rendering, or whose code is on another computer, is left as it is (said in `left`).
 */
async function codedEffects(app: App, given: Project, code: string, left: string[], signal?: AbortSignal): Promise<Map<string, InLanguage>> {
  const shownNow = (project: Project) => {
    const language = project.languages?.[code];
    const byName = new Map<string, { media: string; from: string; clips: string[] }>();
    for (const clip of project.clips) {
      if (clip.type !== "video") continue;
      const media = mediaOf(project, clip.media);
      if (media === undefined || typeof media.effect !== "string" || upToDate(clip, language?.clips[clip.id], media)) continue;
      const had = byName.get(media.effect);
      if (had !== undefined) had.clips.push(clip.id);
      else byName.set(media.effect, { media: media.id, from: madeFrom(clip, media)!, clips: [clip.id] });
    }
    return byName;
  };
  let byName = shownNow(given);
  if (byName.size === 0) return new Map();
  // Each is copied from its code as rendered: the English renders first (an export in the language waits for them anyway).
  if (effects.needed(app.store, given.id).some((one) => byName.has(one.name) && !one.fresh)) {
    await effects.waitForRenders(app, given.id, RENDERS_WAIT_MS, signal).catch((error: unknown) => {
      if (signal?.aborted === true) throw error;
    });
    const live = app.store.get(given.id);
    if (live === null) throw new Error("no such project");
    byName = shownNow(live.project);
  }
  const project = { id: given.id };
  const fresh = new Map(effects.needed(app.store, project.id).map((one) => [one.name, one.fresh]));
  const entries = new Map<string, InLanguage>();
  const work = [...byName.entries()];
  let next = 0;
  const worker = async () => {
    while (next < work.length) {
      const [name, shown] = work[next++]!;
      try {
        if (fresh.get(name) !== true) {
          left.push(`the ${name} effect is still rendering, so it isn't in ${languageName(code)} yet`);
          continue;
        }
        const media = await effectIn(app, project.id, name, code, signal);
        for (const clip of shown.clips) entries.set(clip, { from: shown.from, media: media ?? shown.media });
      } catch (error) {
        if (signal?.aborted === true) throw error;
        left.push(`the ${name} effect: ${diag.messageOf(error)}`);
      }
    }
  };
  await Promise.all(Array.from({ length: Math.min(AT_ONCE, work.length) }, worker));
  return entries;
}

/** Effect `name` with its words in `code`: its copy's media id once rendered, or null when it has no words to put in it. */
async function effectIn(app: App, id: string, name: string, code: string, signal?: AbortSignal): Promise<string | null> {
  const dir = effects.folder(app.store, id, name);
  if (!fs.existsSync(join(dir, effects.ENTRY))) throw new Error("its code is on another computer");
  const files: { path: string; text: string }[] = [];
  const walk = async (under: string) => {
    for (const entry of await fs.promises.readdir(join(dir, under), { withFileTypes: true })) {
      const path = under === "" ? entry.name : `${under}/${entry.name}`;
      if (entry.name.startsWith(".")) continue;
      if (entry.isDirectory()) await walk(path);
      else if (WORDS_IN.test(entry.name) && !NOT_WORDS.test(entry.name) && (await fs.promises.stat(join(dir, path))).size <= WORDS_MOST_BYTES) {
        files.push({ path, text: await fs.promises.readFile(join(dir, path), "utf8") });
      }
    }
  };
  await walk("");
  const system = [
    rules(code),
    "",
    "The files are the code of one animated graphic drawn over the video (a web page). Put every word a viewer sees on screen into the language, and nothing else.",
    "Answer `changes`, each with `file`, `find` and `replace`:",
    '- `find` is an exact piece of that file holding words a viewer sees: a whole string literal with its quotes ("Disorderly conduct", \'Outcome:\', `Charges`) or an element\'s text with the brackets around it (>Arrested and charged<). It must appear in the file exactly as written.',
    "- `replace` is the same piece with those words in the language: the same quotes or brackets, the same escapes, the same ${…} and HTML tags inside it.",
    "- Never change code: names of variables, functions, CSS classes and ids, file names, font names, colours, numbers, keys, comments. Words only a programmer reads (an error message, a console line) stay as they are.",
    "- A name, a number, a time or a date written in digits stays as it is. Each line stays about as long as its English: it's drawn in the same box. Keep line breaks where they are.",
    "No words a viewer sees: no changes.",
  ].join("\n");
  const schema = {
    type: "object",
    properties: { changes: { type: "array", items: { type: "object", properties: { file: { type: "string" }, find: { type: "string" }, replace: { type: "string" } }, required: ["file", "find", "replace"] } } },
    required: ["changes"],
  };
  const changed = new Map(files.map((file) => [file.path, file.text]));
  if (files.length > 0) {
    const answer = await claude.structured(claude.OPUS, system, schema, JSON.stringify({ files }), signal, `Claude opus translating the ${name} effect into ${code}`);
    for (const change of (answer.changes ?? []) as { file?: string; find?: string; replace?: string }[]) {
      const text = typeof change.file === "string" ? changed.get(change.file) : undefined;
      if (text === undefined || typeof change.find !== "string" || typeof change.replace !== "string" || change.find === change.replace) continue;
      if (!onlyWords(change.find, change.replace) || !text.includes(change.find)) continue;
      changed.set(change.file!, text.split(change.find).join(change.replace));
    }
  }
  const edits = new Map(files.filter((file) => changed.get(file.path) !== file.text).map((file) => [file.path, changed.get(file.path)!]));
  if (edits.size === 0) return null;
  // Its copy, every file as it is (linked, not copied: an effect can hold footage) but the ones with its words.
  const copy = `${name.slice(0, 39 - code.length)}-${code}`;
  const into = effects.folder(app.store, id, copy);
  await fs.promises.rm(into, { recursive: true, force: true });
  const place = async (under: string) => {
    await fs.promises.mkdir(join(into, under), { recursive: true });
    for (const entry of await fs.promises.readdir(join(dir, under), { withFileTypes: true })) {
      const path = under === "" ? entry.name : `${under}/${entry.name}`;
      if (entry.isDirectory()) await place(path);
      else if (edits.has(path)) await fs.promises.writeFile(join(into, path), edits.get(path)!);
      else await fs.promises.link(join(dir, path), join(into, path)).catch(() => fs.promises.copyFile(join(dir, path), join(into, path)));
    }
  };
  await place("");
  const { media } = await effects.add(app, id, copy);
  await effects.renderNow(app, id, copy);
  return media;
}

/** The title a video file carries: its name less its extension, and a YouTube download's ` [<id>]`. */
export function titleOf(file: string): string {
  return trim(file.replace(/\.[a-z0-9]{2,4}$/iu, "").replace(/\s*\[[\w-]{11}\]$/u, ""));
}

/**
 * A title as compared with a project's name: yt-dlp writes a file's `* ? : " < > |` as their full-width look-alikes and
 * `/ \` as `⧸ ⧹` (Dec 12: "Predator Teacher Thinks He Got Away With Making AI N＊des of Students" is the project "…AI
 * N*des…"), curly quotes are straight ones, and case and spacing don't count.
 */
export function titleKey(title: string): string {
  return title.normalize("NFKC").replace(/⧸/gu, "/").replace(/⧹/gu, "\\").replace(/[“”]/gu, '"').replace(/[‘’]/gu, "'").replace(/\s+/gu, " ").trim().toLowerCase();
}

/** The YouTube id a download's file name carries (`<title> [<id>].mp4`), else null. */
export function downloadId(file: string): string | null {
  return /\[([\w-]{11})\]\.[a-z0-9]{2,4}$/iu.exec(file)?.[1] ?? null;
}

/** Of projects' edits (id → seconds), the one as long as a file of `seconds` (the same cut: a few frames off), else null: none, or two alike. */
export function onlyAsLong(lengths: ReadonlyMap<string, number>, seconds: number): string | null {
  const same = [...lengths].filter(([, length]) => Math.abs(length - seconds) <= 2);
  return same.length === 1 ? same[0]![0] : null;
}

/** Whose channel each downloaded video is on, asked once: a share asks again for each language and each export. */
const channelOf = new Map<string, string>();

/**
 * An earlier video retitled on YouTube once it was up (Dec 12: the compilation "Republican Senator Lures Teen Boy To
 * Motel Room For Paid Meetup" is the team's project "Republican Chairman Realizes Cops Caught Him Meeting 17-Year-Old For
 * Paid S*x"): no project has its title, so the one whose edit is as long as the file is it, only when the video is on one
 * of the team's channels (raw footage of another channel's as long as some edit by chance is left alone).
 */
async function retitled(app: App, project: Project, media: Media): Promise<string[]> {
  const video = downloadId(media.name);
  if (video === null) return [];
  const ours = new Set((await (await import("./channels.ts")).list(true)).flatMap((one) => (one.youtubeId === null ? [] : [one.youtubeId])));
  if (ours.size === 0) return [];
  let channel = channelOf.get(video);
  if (channel === undefined) {
    const youtube = await import("./youtube.ts");
    try {
      const asked = await youtube.ask(app.store.home, video, ["--skip-download", "--no-warnings", "--print", "channel_id"], ["proxy", "straight"], (one) => one.code === 0, { area: "languages", sparing: true, timeoutMs: 30_000 });
      channel = asked.stdout.trim();
      channelOf.set(video, channel);
    } catch (error) {
      diag.warn("languages", `"${titleOf(media.name)}": whose video it is couldn't be asked: ${diag.messageOf(error)}`);
      return [];
    }
  }
  if (!ours.has(channel)) return [];
  const lengths = new Map<string, number>();
  for (const one of app.store.visible()) if (one.fps > 0) lengths.set(one.id, one.duration_frames / one.fps);
  const listed = (await (await import("./cloud_projects.ts")).list(app)) as { projects?: { id: string; summary?: { durationFrames?: unknown; fps?: unknown } | null }[] };
  for (const item of listed.projects ?? []) {
    const [frames, rate] = [item.summary?.durationFrames, item.summary?.fps];
    if (!lengths.has(item.id) && typeof frames === "number" && typeof rate === "number" && rate > 0) lengths.set(item.id, frames / rate);
  }
  lengths.delete(project.id);
  const found = onlyAsLong(lengths, media.duration);
  if (found !== null) diag.info("languages", `"${titleOf(media.name)}" is retitled: its project is ${found}, as long as it and on our channel`);
  return found === null ? [] : [found];
}

/** How long an earlier video's export in a language may take (two hours of edit took 25 minutes here). */
const EARLIER_EXPORT_MS = 3 * 60 * 60_000;

/** The team's earlier videos the edit plays, in the language (see the top). Projects are listed once, and only when a clip may be one. */
async function earlierVideos(app: App, project: Project, code: string, left: string[], signal?: AbortSignal, until?: number): Promise<Map<string, InLanguage>> {
  const language = project.languages?.[code];
  const byMedia = new Map<string, Extract<Clip, { type: "video" }>[]>();
  for (const clip of project.clips) {
    if (clip.type !== "video") continue;
    const media = mediaOf(project, clip.media);
    // Looked at every time, kept or not: the earlier video's own edit may have changed in the language since (its export is named by it).
    if (media === undefined || media.kind !== "video" || typeof media.effect === "string" || language?.clips[clip.id]?.own === true) continue;
    // Only a file that names something: a camera's file or a clip id isn't a title.
    if (!/\s/u.test(titleOf(media.name))) continue;
    byMedia.set(media.id, [...(byMedia.get(media.id) ?? []), clip]);
  }
  if (byMedia.size === 0) return new Map();
  const host = await import("./host.ts");
  // The newest first: of two projects with one name (a copy kept on another computer), the one edited last.
  const named = new Map<string, string[]>();
  for (const row of (await host.projects(app, false)).sort((a, b) => (b.modified_ms ?? 0) - (a.modified_ms ?? 0))) {
    if (row.id === project.id) continue;
    named.set(titleKey(row.name), [...(named.get(titleKey(row.name)) ?? []), row.id]);
  }
  const entries = new Map<string, InLanguage>();
  for (const [mediaId, clips] of byMedia) {
    const media = mediaOf(project, mediaId)!;
    const title = titleOf(media.name);
    const ids = named.get(titleKey(title)) ?? (await retitled(app, project, media));
    if (ids.length === 0) continue;
    try {
      const made = await earlierIn(app, project, ids, media, clips, code, signal, until);
      for (const clip of clips) if (language?.clips[clip.id]?.media !== made) entries.set(clip.id, { from: clip.media, media: made });
    } catch (error) {
      if (signal?.aborted === true) throw error;
      left.push(`"${title}" stays in English: ${diag.messageOf(error)}`);
    }
  }
  return entries;
}

/** The first of projects `ids` (by name) whose edit is `media`'s cut, made in `code` and exported from its start to as far as `clips` play it; the export's media in `project`. */
async function earlierIn(app: App, project: Project, ids: string[], media: Media, clips: Extract<Clip, { type: "video" }>[], code: string, signal?: AbortSignal, until?: number): Promise<string> {
  const cloudProjects = await import("./cloud_projects.ts");
  let other: string | null = null;
  let seen = "";
  for (const id of ids) {
    if (app.store.get(id) === null) await cloudProjects.fetchHere(app, id);
    const theirs = app.store.get(id)?.project;
    if (theirs === undefined) continue;
    const length = duration(theirs) / fpsOf(theirs);
    // The same cut: a file a few frames off its edit (an encoder's padding) is; one a minute off isn't.
    if (Math.abs(length - media.duration) <= 2) {
      other = id;
      break;
    }
    seen = `its file is ${round(media.duration)} s and its project's edit ${round(length)} s, not the same cut`;
  }
  if (other === null) throw new Error(seen === "" ? "its project isn't here or in the cloud" : seen);
  const rate = fpsOf(app.store.get(other)!.project);
  const end = Math.min(duration(app.store.get(other)!.project), playedTo(clips, fpsOf(project), rate, until));
  await translate(app, other, code, signal, end);
  const theirs = app.store.get(other)!.project;
  const folder = join(app.store.uploadsDir(project.id), "languages");
  // Named by its edit in the language as it is: a change there (its own earlier video made in it, a word fixed) exports it again.
  const made = madeOf(theirs, code);
  const file = `${safeName(titleOf(media.name))} (${code}, ${end}, ${made}).mp4`;
  const had = app.store.get(project.id)?.project.media.find((one) => one.name === file);
  if (had !== undefined) return had.id;
  const output = join(folder, file);
  if (!isFile(output)) {
    fs.mkdirSync(folder, { recursive: true });
    const range: [number, number] = [0, end];
    const once = async (): Promise<string | null> => {
      // One export a project at a time: another language's of it (Spanish and German made side by side) is waited for, not refused.
      const until = Date.now() + EARLIER_EXPORT_MS;
      while ((app.exports.runningFor?.(other) ?? null) !== null) {
        if (signal?.aborted === true) throw new Error("stopped");
        if (Date.now() > until) throw new Error("another export of it took over three hours");
        await Bun.sleep(5_000);
      }
      await seams.broll.waitForMaps(app, other, RENDERS_WAIT_MS, signal, range);
      const live = app.store.get(other)!.project;
      const options = { ...app.native.exportDefaults(), range, chapters: [] };
      let started: string;
      try {
        started = await app.exports.start(app.store, app.library, live, options, output, { keepLocal: true, stretch: true, language: code });
      } catch (error) {
        // Refused before it began (its footage checked first): said as its failure is.
        return diag.messageOf(error);
      }
      const done = Date.now() + EARLIER_EXPORT_MS;
      while ((app.exports.runningFor?.(other) ?? null) !== null) {
        if (signal?.aborted === true) throw new Error("stopped");
        if (Date.now() > done) throw new Error("its export took over three hours");
        await Bun.sleep(5_000);
      }
      if (!isFile(started)) return app.exports.activity?.().find((one) => one.id === other && one.state === "failed")?.error ?? "see the log";
      if (started !== output) fs.renameSync(started, output);
      return null;
    };
    let failed = await once();
    // Its footage cleared from the cloud (done and untouched 30 days, the footage sweep: "Predator Cop Gets 263 Years"
    // had none left when Rookie Cop's Spanish asked for it): brought back from where it came from, as opening it offers.
    if (failed !== null && /didn't come in|isn't in the cloud/u.test(failed)) {
      diag.info("languages", `${theirs.name}: its footage isn't in the cloud: bringing it back for its ${languageName(code)} export`);
      // Its cloud mark may not go (a copy never in this cloud): what came back is what the export needs.
      await broughtBack(app, other).catch((error: unknown) => diag.warn("languages", `${theirs.name}: bringing its footage back: ${diag.messageOf(error)}`));
      failed = await once();
    }
    if (failed !== null) throw new Error(`its export didn't finish: ${failed}`);
  }
  const [, added] = await importPaths(app, project.id, [output], false, "agent");
  const imported = added[0] ?? app.store.get(project.id)?.project.media.find((one) => one.path === output)?.id;
  if (imported === undefined) throw new Error("its export couldn't be added to the edit");
  return imported;
}

/**
 * What names an earlier video's export in `code`: its edit in the language, less what the store works out for itself on
 * every save. A clip's `room` (sound_room.ts) is measured from its footage's words, so footage brought back changes it
 * with nothing edited ("Predator Cop"'s 157 clips, Dec 9: its Spanish exported again for nothing).
 */
export function madeOf(project: Project, code: string): string {
  return createHash("sha256").update(JSON.stringify(inLanguage(project, code).clips, (key, value: unknown) => (key === "room" ? undefined : value))).digest("hex").slice(0, 10);
}

/** Bring-backs under way, by project: one at a time (see `broughtBack`). */
const bringing = new Map<string, Promise<unknown>>();

/**
 * An earlier video's cleared footage brought back once, however many languages ask: a second waits for the first's
 * and has it. Dec 9 prod: Spanish and German brought "Predator Cop" back side by side, one removing the Holtzclaw
 * clips' proxies while the other uploaded them ("InvalidPart", then ENOENT), and its export stayed in English.
 */
async function broughtBack(app: App, id: string): Promise<void> {
  const running = bringing.get(id);
  if (running !== undefined) {
    await running.catch(() => undefined);
    return;
  }
  const run = (async () => (await import("./archive.ts")).bringBack(app, id, {}, new Set()))();
  bringing.set(id, run);
  try {
    await run;
  } finally {
    if (bringing.get(id) === run) bringing.delete(id);
  }
}

/** The frame (at `rate`) of an earlier video as far as `clips` play it, a second over; only what's before `until` (a frame of their edit, at `fps`) is played. */
export function playedTo(clips: Pick<Extract<Clip, { type: "video" }>, "start" | "duration" | "source_in" | "speed">[], fps: number, rate: number, until?: number): number {
  const seconds = Math.max(0, ...clips.map((clip) => {
    const frames = until === undefined ? clip.duration : Math.min(clip.duration, until - clip.start);
    return frames <= 0 ? 0 : clip.source_in + (frames / fps) * clip.speed;
  }));
  return Math.ceil(seconds * rate) + Math.round(rate);
}

/** New words' times over where the old words fell: the first word where the first was, the last where the last was, each after by its length. */
export function spread(times: number[], words: string): number[] {
  const parts = words.split(/\s+/).filter((part) => part !== "");
  if (parts.length === 0) return [];
  const first = times[0] ?? 0;
  const last = times.at(-1) ?? first;
  if (parts.length === 1) return [first];
  const lengths = parts.map((part) => part.length + 1);
  const total = lengths.slice(0, -1).reduce((sum, length) => sum + length, 0);
  let at = 0;
  return parts.map((_, index) => {
    const time = first + (total === 0 ? 0 : ((last - first) * at) / total);
    at += lengths[index]!;
    return Math.round(time * 1000) / 1000;
  });
}

type TextClip = Extract<Clip, { type: "text" }>;
type Line = { cutIn: number; clip: Extract<Clip, { type: "audio" }>; text: string };
type Spoken = { cutIn: number; clip: string; entry: InLanguage } | { left: string };

/** The cut-ins `lines` translated and spoken in `code`, each handed to `done` as soon as it's final (kept at once: a take is paid for). */
async function spoken(app: App, project: Project, code: string, lines: Line[], done: (line: Spoken) => Promise<void>, signal?: AbortSignal): Promise<void> {
  if (lines.length === 0) return;
  const fps = fpsOf(project);
  const seconds = (line: Line) => line.clip.duration / fps;
  const all = narration(project);
  let said = await narrate(project, code, all, lines, new Map(), signal);
  const voice = await voiceFor(app, project, code, all);
  const out = new Map<number, Spoken>();
  const settle = async (cutIn: number, line: Spoken) => {
    out.set(cutIn, line);
    await done(line);
  };
  for (let attempt = 0; attempt < 2; attempt++) {
    const again: { line: Line; speed: number }[] = [];
    for (const line of lines) {
      if (out.has(line.cutIn)) continue;
      const words = said.get(line.cutIn);
      if (words === undefined) {
        await settle(line.cutIn, { left: `cut-in ${line.cutIn} wasn't translated` });
        continue;
      }
      const take = await speakLine(app, project, voice, line.cutIn, words);
      const speed = take.seconds / seconds(line);
      const entry: InLanguage = { from: saysNow(line.clip)!, text: words, media: take.media, speed: round(speed * 1000) / 1000 };
      if (speed >= SPEEDS[0] && speed <= SPEEDS[1]) await settle(line.cutIn, { cutIn: line.cutIn, clip: line.clip.id, entry });
      else if (attempt === 0) again.push({ line, speed });
      else if (speed >= FURTHEST[0] && speed <= FURTHEST[1]) await settle(line.cutIn, { cutIn: line.cutIn, clip: line.clip.id, entry });
      else await settle(line.cutIn, { left: `cut-in ${line.cutIn}: its ${code} take is ${round(take.seconds * 10) / 10} s for ${round(seconds(line) * 10) / 10} s, too far to fit; it stays in English` });
    }
    if (again.length === 0) break;
    // Said again nearer its length: how far off each was, for the translator to aim by.
    said = new Map([...said, ...(await narrate(project, code, all, again.map((one) => one.line), new Map(again.map((one) => [one.line.cutIn, one.speed])), signal))]);
  }
}

/** The cut-ins `wanted` in `code`, by cut-in number, translated with the whole narration as their context. `off`: a take's speed last time, to say it nearer. */
async function narrate(project: Project, code: string, all: Line[], wanted: Line[], off: Map<number, number>, signal?: AbortSignal): Promise<Map<number, string>> {
  const fps = fpsOf(project);
  const system = [
    rules(code),
    "",
    "These are the narration lines of the video, read by its narrator over the footage. Translate the ones asked for as spoken narration in the same voice, each reading on from the line before.",
    `- Each line is read in the same time as its English (\`seconds\`): ${languageName(code)} usually runs longer, so say it more tightly (fewer, shorter words, never fewer facts) to land within 10% of the English length.`,
    "- Write numbers, years, ages and times out in words as the narrator says them (\"dos mil veinticuatro\", not \"2024\"); keep names as they are.",
    "- A line given a `speed` was spoken before and came out that many times too long (above 1) or too short (below 1): make it that much shorter or longer.",
    "Answer each line asked for by its `cut_in`, with its `text`.",
  ].join("\n");
  const schema = {
    type: "object",
    properties: { lines: { type: "array", items: { type: "object", properties: { cut_in: { type: "integer" }, text: { type: "string" } }, required: ["cut_in", "text"] } } },
    required: ["lines"],
  };
  const asked = new Set(wanted.map((line) => line.cutIn));
  const prompt = JSON.stringify({
    narration: all.map((line) => ({ cut_in: line.cutIn, english: line.text, seconds: round((line.clip.duration / fps) * 10) / 10, translate: asked.has(line.cutIn), ...(off.has(line.cutIn) ? { speed: round(off.get(line.cutIn)! * 100) / 100 } : {}) })),
  });
  const answer = await claude.structured(claude.OPUS, system, schema, prompt, signal, `Claude opus translating the narration into ${code}`);
  const said = new Map<number, string>();
  for (const line of (answer.lines ?? []) as { cut_in?: number; text?: string }[]) {
    if (typeof line.cut_in === "number" && asked.has(line.cut_in) && typeof line.text === "string" && trim(line.text) !== "") said.set(line.cut_in, trim(line.text));
  }
  return said;
}

/** The project's voice-over in `code`: a voice-over project of its own, in the project's narrator. */
async function voiceFor(app: App, project: Project, code: string, all: Line[]): Promise<VoiceProject> {
  const name = `${project.name} (voice-over, ${code})`;
  const narrator = await voiceOf(project);
  const found = app.voices
    .list()
    .map((summary) => app.voices.get((summary as { id: string }).id))
    .filter((own) => own.source === project.id && own.name === name)
    .sort((a, b) => b.modified_ms - a.modified_ms)[0];
  const voice = found ?? app.voices.create(name, project.id, all.map((line) => [line.text, `Cut-in ${line.cutIn}`]), narrator);
  if (narrator !== null && speakIn(voice, narrator)) app.voices.save(voice);
  return voice;
}

/** Speaks `words` as cut-in `cutIn` of `voice` and imports the take into the project: its media id and length. */
async function speakLine(app: App, project: Project, voice: VoiceProject, cutIn: number, words: string): Promise<{ media: string; seconds: number }> {
  const label = `Cut-in ${cutIn}`;
  let line = voice.lines.find((own) => own.label === label);
  if (line === undefined) {
    voice.next_id += 1;
    line = { id: `l${voice.next_id}`, text: words, label, takes: [], chosen: null };
    voice.lines.push(line);
  }
  line.text = words;
  app.voices.save(voice);
  const made = await diag.timeAsync("voice", `voice: speak cut-in ${cutIn} in another language`, () => app.voices.generate(voice.id, line!.id));
  Object.assign(voice, made);
  const take = made.lines.find((own) => own.id === line!.id)?.chosen ?? null;
  if (take === null) throw new Error(`cut-in ${cutIn} wasn't spoken`);
  const folder = join(app.store.uploadsDir(project.id), "voice-over");
  const file = join(folder, `${voice.name.replaceAll("/", "-")} - ${label} (${take}).mp3`);
  try {
    fs.mkdirSync(folder, { recursive: true });
    copyFile(app.voices.takePath(voice.id, take), file);
  } catch (error) {
    throw new Error(ioMessage(error));
  }
  const [, added] = await importPaths(app, project.id, [file], false, "voice");
  const media = added[0];
  if (media === undefined) throw new Error(`cut-in ${cutIn}'s take couldn't be imported`);
  const imported = mediaOf(app.store.get(project.id)!.project, media);
  if (imported === undefined) throw new Error(`cut-in ${cutIn}'s take is gone from the project`);
  return { media, seconds: imported.duration };
}

/** A line of what `translate` did, for the agent and the command. */
export function said(report: Translated): string {
  const windows = `${report.windows > 0 ? `, ${report.windows} desktop window(s)` : ""}${report.effects > 0 ? `, ${report.effects} effect clip(s)` : ""}${report.earlier > 0 ? `, ${report.earlier} clip(s) of an earlier video` : ""}`;
  const parts = [`${languageName(report.language)}: ${report.texts} on-screen words${windows} and ${report.cut_ins} cut-ins translated`];
  if (report.tight.length > 0) parts.push(`fitted tight: ${report.tight.map((one) => `cut-in ${one.cut_in} at ${one.speed}×`).join(", ")}`);
  if (report.left.length > 0) parts.push(`left as they are: ${report.left.join("; ")}`);
  return parts.join(". ");
}

/**
 * A change made in one language by hand (a review note about the Spanish edit only): a text clip's words, or its
 * speaker's label, in `language`, kept (`own`) while the clip's own words are the same, whatever translating does.
 */
registerTool("set_in_language", async ({ app, args, projectId }) => {
  const code = typeof args.language === "string" ? args.language.trim().toLowerCase() : "";
  if (!known(code)) return text(`language: one Edit makes edits in (${Object.keys(LANGUAGE_NAMES).filter((one) => one !== ORIGINAL).join(", ")})`);
  const clipId = typeof args.clip_id === "string" ? args.clip_id : "";
  const words = typeof args.text === "string" ? args.text : undefined;
  const label = typeof args.label === "string" ? args.label : undefined;
  if (words === undefined && label === undefined) return text("text or label: what the clip says in that language");
  const [, said] = await app.store.update(projectId, "agent", (project) => {
    const clip = clipOf(project, clipId);
    if (clip === undefined || clip.type !== "text") throw new Error(`${clipId} isn't a text clip of this edit`);
    const language = ((project.languages ??= {})[code] ??= { clips: {} });
    const had = language.clips[clipId];
    const from = saysNow(clip)!;
    const kept = had !== undefined && had.from === from ? had : { from };
    language.clips[clipId] = { ...kept, from, own: true, ...(words === undefined ? {} : { text: words }), ...(label === undefined ? {} : { label }) };
    // Word times belong to the words they were made for.
    if (words !== undefined && kept.text !== words) delete language.clips[clipId]!.word_times;
    return `${clipId} in ${languageName(code)}: ${language.clips[clipId]!.text ?? clip.text}${language.clips[clipId]!.label === undefined ? "" : ` (${language.clips[clipId]!.label})`}`;
  });
  return text(said);
});

/** How long translate_edit waits before answering that the rest carries on (a whole edit's narration takes ~5 min). */
const TOOL_WAIT_MS = 4 * 60_000;

registerTool("translate_edit", async ({ app, args, projectId }) => {
  const code = typeof args.language === "string" ? args.language.trim().toLowerCase() : "";
  const work = translate(app, projectId, code);
  let timer: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise<null>((resolve) => (timer = setTimeout(() => resolve(null), TOOL_WAIT_MS)));
  try {
    const report = await Promise.race([work, late]);
    if (report !== null) return text(said(report));
    work.catch(() => undefined);
    return text(`${languageName(code)} is still being made and carries on by itself (its takes are kept as each is spoken); the page shows how far it is and says when it's ready. Call translate_edit again later to see what's left.`);
  } finally {
    clearTimeout(timer);
  }
});
