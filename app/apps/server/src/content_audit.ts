// What a graphic says about the real people in this video, and whether it is
// this video's graphic at all. The audit's picture checks can say that a card
// is crooked or off-frame; these checks read the words and settings instead:
// a verdict never accuses the victim, and a graphic copied from another case
// never keeps that case's people or places. Effect pages are read as source
// (their visible strings and named settings), ordinary text clips as text;
// people are matched against this project's cast, script, research names and
// transcribed speech, never against a list of names guessed at here.

import type { App } from "./app.ts";
import type { Clip, Project } from "./model.ts";
import * as names from "./names.ts";
import { mediaOf, trackOf } from "./project.ts";
import type { Transcript } from "./transcribe.ts";

type Issue = Record<string, unknown>;
type EffectPage = (effect: string) => string | null;

interface ShownText {
  text: string;
  clip: Clip | null;
  effect: string | null;
  start: number | null;
}

const word = (text: string): string => text.replace(/[\\^$.*+?()[\]{}|]/gu, "\\$&");

/** A name as the footage's cast entry gives one: no "(Mother)", no trailing colon. */
function cleanName(name: string): string {
  return name.replace(/\s*\([^)]*\)\s*/gu, " ").replace(/:+$/u, "").replace(/\s+/gu, " ").trim();
}

/** The victims' names, full and first/last parts too, plus anyone already worded as a count ("murdering Sherri Rasmussen"). */
function victimNames(project: Project, shown: ShownText[]): string[] {
  const out: string[] = [];
  const add = (raw: string) => {
    const name = cleanName(raw);
    if (name.length < 2 || !/\p{L}/u.test(name)) return;
    if (!out.includes(name)) out.push(name);
    const parts = name.split(/\s+/u).filter((part) => part.length > 2 && !/^(van|von|de|del|der|la|le)$/iu.test(part));
    for (const part of parts) if (!out.includes(part)) out.push(part);
  };
  for (const person of project.people ?? []) {
    if (person.role !== "victim") continue;
    add(person.name);
    if (person.label !== undefined) add(person.label);
    for (const name of person.names ?? []) add(name);
  }
  const count = /\b(?:murdering|killing|manslaughter of|abuse of|assaulting|kidnapping)\s+([A-Z][\p{L}'’.-]*(?:\s+[A-Z][\p{L}'’.-]*){0,3})/gu;
  for (const item of shown) {
    for (const match of item.text.matchAll(count)) {
      const name = match[1]?.trim();
      if (name !== undefined && name !== "") add(name);
    }
  }
  return out.sort((a, b) => b.length - a.length);
}

function verdictLine(line: string): boolean {
  return /\b(?:pleaded\s+guilty|pled\s+guilty|guilty|convicted)\b/iu.test(line) && !/\b(?:of|for|to)\b/iu.test(line);
}

/**
 * Lines like "Guilty: <victim>" (or the victim on the next line) accuse the
 * wrong person. Correct charge wording attaches the verdict to the accused
 * and the victim to the count: "Convicted of murdering <name>".
 */
export function chargeWordingIssues(project: Project, effectPage: EffectPage): Issue[] {
  const shown = graphicTexts(project, effectPage);
  const victims = victimNames(project, shown);
  if (victims.length === 0) return [];
  const issues = new Map<string, Issue>();
  for (const item of shown) {
    const lines = item.text.split(/\n+/u).map((line) => line.trim()).filter((line) => line !== "");
    for (const [index, line] of lines.entries()) {
      if (!verdictLine(line)) continue;
      const nearby = [line, ...lines.slice(index + 1, index + 3)].join("\n");
      for (const victim of victims) {
        const bare = new RegExp(`(?:^|[\\s:—–-])${word(victim)}(?:[\\s.,;!?]|$)`, "iu");
        if (!bare.test(nearby)) continue;
        const key = `${item.clip?.id ?? item.effect ?? item.start ?? "graphic"}`;
        if (issues.has(key)) continue;
        const accused = (project.people ?? []).find((person) => person.role === "suspect" || person.role === "defendant");
        const wording = accused === undefined ? "Convicted of murdering <victim>" : `${cleanName(accused.name)} — convicted of murdering ${victim}`;
        issues.set(key, {
          kind: "charge_victim_verdict",
          ...(item.clip === null ? {} : { clip: item.clip.id, start: item.clip.start }),
          ...(item.effect === null ? {} : { effect: item.effect, ...(item.start === null ? {} : { start: item.start }) }),
          victim,
          text: line,
          fix: `word the charge as the accused's verdict and the victim as the count (${wording}); never "Guilty: ${victim}" or "Pleaded guilty: ${victim}", which says the victim is guilty`,
        });
      }
    }
  }
  return [...issues.values()];
}

/** Whether a text clip is a graphic's words rather than speech, a subtitle, a caption or a date. */
function graphicTextClip(project: Project, clip: Clip): boolean {
  if (clip.type !== "text" || trackOf(project, clip.track)?.subtitles === true) return false;
  const name = clip.name ?? "";
  return !/^(Subtitle|Caption|Quote|Countdown|Date)\b/iu.test(name);
}

/** The text an effect carries: its quoted strings and element text, with code noise left out. */
export function stringsInEffect(source: string): string[] {
  const out: string[] = [];
  const push = (raw: string) => {
    const text = raw
      .replace(/\\n/gu, "\n")
      .replace(/\\(["'`\\])/gu, "$1")
      .replace(/<[^>]+>/gu, " ")
      .replace(/[^\S\n]+/gu, " ")
      .replace(/\n{3,}/gu, "\n\n")
      .trim();
    if (text.length < 2 || text.length > 500 || !/\p{L}/u.test(text)) return;
    if (/^(https?:|\/|\.\/|edit-fonts\/|[\w-]+\.(?:js|css|png|jpe?g|webp|mp4|webm|woff2?|ttf|otf)$)/iu.test(text)) return;
    if (!/\s/u.test(text) && !/[A-Z][a-z]+/u.test(text)) return;
    if (!out.includes(text)) out.push(text);
  };
  for (const match of source.matchAll(/(["'`])((?:\\.|(?!\1)[^]){2,500})\1/gisu)) push(match[2] ?? "");
  const withoutCode = source.replace(/<script\b[^>]*>[^]*?<\/script>/giu, " ").replace(/<style\b[^>]*>[^]*?<\/style>/giu, " ");
  for (const match of withoutCode.matchAll(/>([^<>{}]{2,300})</gu)) push(match[1] ?? "");
  return out;
}

/** Every graphic's visible or parameter text: ordinary graphic text clips, and the strings of each coded effect on the timeline. */
export function graphicTexts(project: Project, effectPage: EffectPage): ShownText[] {
  const out: ShownText[] = [];
  for (const clip of project.clips) {
    if (graphicTextClip(project, clip) && clip.type === "text") out.push({ text: clip.text, clip, effect: null, start: clip.start });
  }
  const effects = new Map<string, { effect: string; start: number; clip: Clip }>();
  for (const clip of project.clips) {
    if (clip.type !== "video") continue;
    const media = mediaOf(project, clip.media);
    if (typeof media?.effect !== "string") continue;
    const known = effects.get(media.effect);
    if (known === undefined || clip.start < known.start) effects.set(media.effect, { effect: media.effect, start: clip.start, clip });
  }
  for (const { effect, start, clip } of effects.values()) {
    const source = effectPage(effect);
    if (source === null) continue;
    const text = stringsInEffect(source).join("\n");
    if (text !== "") out.push({ text, clip, effect, start });
  }
  return out;
}

/** Words as compared: lower case, punctuation as spaces, every run one space. */
function comparable(text: string): string {
  return ` ${text.toLowerCase().normalize("NFKD").replace(/[̀-ͯ]/gu, "").replace(/[^\p{L}\p{N}]+/gu, " ").replace(/\s+/gu, " ").trim()} `;
}

/** This video's own names: cast, script, research names/articles and cached transcripts. */
function evidence(project: Project, app: App | null, heard: Map<string, Transcript> | null): string {
  const parts: string[] = [];
  for (const person of project.people ?? []) parts.push(person.name, person.label ?? "", ...(person.names ?? []));
  for (const block of project.script?.blocks ?? []) {
    if (block.kind === "narration") parts.push(block.text);
    parts.push(...(block.notes ?? []), ...(block.comments ?? []).map((comment) => `${comment.on ?? ""} ${comment.text}`));
  }
  for (const transcript of heard?.values() ?? []) {
    parts.push(...Object.values(transcript.speakers ?? {}));
    parts.push(transcript.words.map((one) => one.text).join(" "));
  }
  if (app !== null) {
    parts.push(...names.known(app, project));
    try {
      for (const source of names.sources(app, project)) parts.push(source.text);
    } catch {
      // Research that can't be read here never turns the check off.
    }
  }
  return comparable(parts.join("\n"));
}

/** A candidate present word-for-word in the evidence. */
function present(candidate: string, evidenceText: string): boolean {
  const own = comparable(candidate);
  return own !== "  " && evidenceText.includes(own);
}

const ROLE_KEY = /\b(?:person|victim|victims|suspect|accused|defendant|offender|officer|detective|witness|location|place|city|county|state)\s*[:=]\s*(["'`])([^"'`]{2,90})\1/giu;
const LABELLED = /\b(?:victim|accused|suspect|defendant|offender|location)\s*:\s*([^\n"'<>{}[\],;]{2,90})/giu;
const PROPER = /\b[A-Z][\p{L}'’.-]+(?:[ \t]+(?:of|the|de|del|der|van|von|le|la)[ \t]+)?(?:[ \t]+[A-Z][\p{L}'’.-]+){1,3}\b/gu;

const NOT_PEOPLE = new Set([
  "file viewer", "photo inset", "internet janitor", "youtube video", "google earth", "google maps", "public records", "police department",
  "superior court", "district attorney", "county jail", "breaking news", "channel banner", "end screen", "next video", "watch more",
  "geist mono", "akwe pro", "reenie beanie", "open sans", "crime scene", "viewer discretion", "actual photo", "illustrative image",
].map((one) => comparable(one).trim()));

function cleanCandidate(raw: string): string {
  return raw
    .replace(/\\n/gu, " ")
    .replace(/[,;:.!?]+$/u, "")
    .replace(/\s+(?:was|were|is|are|has|have|had|said|says|pleaded|convicted|guilty)\b.*$/iu, "")
    .replace(/\s+/gu, " ")
    .trim();
}

/** Person/place-looking names a graphic declares or shows. */
export function properCandidates(text: string): string[] {
  const out: string[] = [];
  const add = (raw: string, requireTwoWords: boolean) => {
    const candidate = cleanCandidate(raw);
    const key = comparable(candidate).trim();
    if (candidate.length < 2 || key === "" || NOT_PEOPLE.has(key)) return;
    if (requireTwoWords && candidate.split(/\s+/u).length < 2) return;
    if (!out.some((one) => comparable(one) === comparable(candidate))) out.push(candidate);
  };
  for (const match of text.matchAll(ROLE_KEY)) add(match[2] ?? "", false);
  for (const match of text.matchAll(LABELLED)) add(match[1] ?? "", false);
  for (const match of text.matchAll(PROPER)) add(match[0] ?? "", true);
  return out;
}

/**
 * Graphic text or settings naming people/places this video never does. The
 * signal is deliberately narrow: a role/place setting (`victim = …`,
 * `location: …`), a labelled line, or a capitalized multi-word proper name,
 * absent word-for-word from the cast, script, research names/articles and
 * cached speech. That catches copied case content without flagging ordinary
 * words, font names, or one-word exclamations.
 */
export function foreignGraphicIssues(project: Project, effectPage: EffectPage, app: App | null = null, heard: Map<string, Transcript> | null = null): Issue[] {
  const own = evidence(project, app, heard);
  const issues: Issue[] = [];
  for (const item of graphicTexts(project, effectPage)) {
    const foreign = properCandidates(item.text).filter((candidate) => !present(candidate, own));
    if (foreign.length === 0) continue;
    const shown = foreign.slice(0, 5);
    issues.push({
      kind: "graphic_foreign_names",
      ...(item.clip === null ? {} : { clip: item.clip.id, start: item.clip.start }),
      ...(item.effect === null ? {} : { effect: item.effect, ...(item.start === null ? {} : { start: item.start }) }),
      names: shown,
      ...(foreign.length > shown.length ? { more: foreign.length - shown.length } : {}),
      fix: `this graphic names ${shown.join(", ")}, which this video's cast, script and evidence never name; replace them with this case's people and places or rebuild the graphic, never reuse another project's graphic with its case content still in it`,
    });
  }
  return issues;
}

/** Both content checks, for the audit. */
export function contentIssues(project: Project, effectPage: EffectPage, app: App | null = null, heard: Map<string, Transcript> | null = null): Issue[] {
  return [...chargeWordingIssues(project, effectPage), ...foreignGraphicIssues(project, effectPage, app, heard)];
}
