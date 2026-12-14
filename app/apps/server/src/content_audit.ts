// What a graphic says about the real people in this video, and whether it is
// this video's graphic at all. The audit's picture checks can say that a card
// is crooked or off-frame; these checks read the words and settings instead:
// a verdict never accuses the victim, and a graphic copied from another case
// never keeps that case's people or places. Effect pages are read as source
// (their visible strings and named settings), ordinary text clips as text;
// explicit victim/place declarations are evidence enough on their own, while a
// free title-case phrase counts only when the names cached from this channel's
// other edits positively know it as a person or place there. Everything is
// matched against this project's cast, script, research names and transcribed
// speech, never against a list of names guessed at here.

import * as fs from "node:fs";

import type { App } from "./app.ts";
import * as cloudProjects from "./cloud_projects.ts";
import { shownWords } from "./house_words_pass.ts";
import type { Clip, Project } from "./model.ts";
import * as names from "./names.ts";
import { join } from "./paths.ts";
import { mediaOf, trackOf } from "./project.ts";
import { breather } from "./thread.ts";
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
      // Only the verdict's own sentence: a victim named after its full stop ("Guilty. Jane Doe's family wept.") isn't the one called guilty.
      const nearby = [line, ...lines.slice(index + 1, index + 3)].join("\n").split(/(?<=[\p{Ll}\d]{2})[.!?](?:\s|$)/u)[0] ?? line;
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

/** The text an effect shows or declares: the strings its code may show, its HTML's text, and the visible text of markup built in a template literal. */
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
  // Person/place settings are declarations even when their key isn't itself shown; keep key and value together
  // so explicitCandidates can tell `victim = "Name"` from an ordinary string that happens to hold a name.
  for (const match of source.matchAll(ROLE_KEY)) push(match[0] ?? "");
  for (const piece of shownWords(source)) push(piece);
  // shownWords reads one-line literals; a graphic's markup is often one multi-line template literal.
  // Only markup-shaped templates count here, so configuration text in an ordinary multi-line string doesn't.
  for (const match of source.matchAll(/`([^`]*<[A-Za-z][^`]*)`/gsu)) {
    const markup = match[1] ?? "";
    for (const piece of markup.replace(/<script\b[^>]*>[^]*?<\/script>/giu, " ").replace(/<style\b[^>]*>[^]*?<\/style>/giu, " ").split(/<[^>]+>/gu)) push(piece);
  }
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

/** Names in an explicit person/place setting or labelled line. */
function explicitCandidates(text: string): string[] {
  const out: string[] = [];
  const add = (raw: string) => {
    const candidate = cleanCandidate(raw);
    if (candidate.length < 2 || comparable(candidate).trim() === "" || NOT_PEOPLE.has(comparable(candidate).trim())) return;
    if (!out.some((one) => comparable(one) === comparable(candidate))) out.push(candidate);
  };
  for (const match of text.matchAll(ROLE_KEY)) add(match[2] ?? "");
  for (const match of text.matchAll(LABELLED)) add(match[1] ?? "");
  return out;
}

/** Capitalized multi-word proper names with no role or label saying what they are. */
function freeProperCandidates(text: string): string[] {
  const out: string[] = [];
  for (const match of text.matchAll(PROPER)) {
    const candidate = cleanCandidate(match[0] ?? "");
    const key = comparable(candidate).trim();
    if (candidate.length < 2 || key === "" || NOT_PEOPLE.has(key)) continue;
    if (candidate.split(/\s+/u).length < 2) continue;
    if (!out.some((one) => comparable(one) === comparable(candidate))) out.push(candidate);
  }
  return out;
}

/** Person/place-looking names a graphic declares or shows (explicit and free together; kept for tests and callers that need extraction alone). */
export function properCandidates(text: string): string[] {
  const out = explicitCandidates(text);
  for (const candidate of freeProperCandidates(text)) if (!out.some((one) => comparable(one) === comparable(candidate))) out.push(candidate);
  return out;
}

/** How long another channel edit's names are trusted before they are read again. */
const FOREIGN_NAMES_MS = 15 * 60 * 1000;
/** As channel_uses reads: the channel's newest other edits. */
const FOREIGN_NAME_PROJECTS = 15;

interface ForeignNames {
  at: number;
  names: Set<string>;
  loading: Promise<void> | null;
}

const foreignNames = new Map<string, ForeignNames>();

/** The cache key a name is kept under: its comparable form without the edge spaces. */
function nameKey(text: string): string {
  return comparable(text).trim();
}

function addPerson(namesOut: Set<string>, raw: string): void {
  const name = cleanName(raw);
  const key = nameKey(name);
  if (name.length >= 2 && key !== "") namesOut.add(key);
}

function addProjectNames(namesOut: Set<string>, project: Project): void {
  for (const person of project.people ?? []) {
    addPerson(namesOut, person.name);
    if (person.label !== undefined) addPerson(namesOut, person.label);
    for (const name of person.names ?? []) addPerson(namesOut, name);
  }
}

/** A project's research-name cache, read asynchronously; the same small file `names.known` reads for the current project. */
async function researchNames(app: App, projectId: string): Promise<string[]> {
  try {
    const value = JSON.parse(await fs.promises.readFile(join(app.store.home, "research", projectId, "names.json"), "utf8")) as { names?: unknown };
    return Array.isArray(value.names) ? value.names.filter((name): name is string => typeof name === "string") : [];
  } catch {
    return [];
  }
}

/** A local project file read without opening or locking it in the store. */
async function localProject(app: App, projectId: string): Promise<Project | null> {
  try {
    return JSON.parse(await fs.promises.readFile(join(app.store.home, "projects", `${projectId}.json`), "utf8")) as Project;
  } catch {
    return null;
  }
}

async function buildForeignNames(app: App, self: Project): Promise<Set<string>> {
  const channel = self.channel ?? "";
  const found = new Map<string, number>();
  for (const one of app.store.visible()) {
    if (one.channel === channel && one.id !== self.id && one.dev !== true && one.problem === undefined) found.set(one.id, one.modified_ms);
  }
  const cloud = await cloudProjects.channelProjects(app, channel).catch(() => null);
  for (const one of cloud ?? []) if (one.id !== self.id && !found.has(one.id)) found.set(one.id, one.updatedAt);
  const local = new Set(app.store.visible().map((one) => one.id));
  const namesOut = new Set<string>();
  const breathe = breather();
  for (const [id] of [...found].sort((a, b) => b[1] - a[1]).slice(0, FOREIGN_NAME_PROJECTS)) {
    const other = local.has(id) ? await localProject(app, id) : ((await cloudProjects.cloudBody(id).catch(() => null))?.project ?? null);
    if (other !== null) addProjectNames(namesOut, other);
    for (const name of await researchNames(app, id)) addPerson(namesOut, name);
    await breathe();
  }
  return namesOut;
}

/**
 * Refreshes the per-channel cache of people and research names in the channel's other edits. Reads are asynchronous,
 * one project at a time with a breather, and cached for minutes; the synchronous audit only ever uses the cache.
 */
export async function warmForeignNames(app: App, project: Project): Promise<void> {
  const channel = project.channel ?? "";
  if (channel === "") return;
  const now = Date.now();
  const cached = foreignNames.get(channel);
  if (cached !== undefined && cached.loading !== null) return cached.loading;
  if (cached !== undefined && now - cached.at < FOREIGN_NAMES_MS) return;
  const loading = buildForeignNames(app, project)
    .then((namesOut) => {
      foreignNames.set(channel, { at: Date.now(), names: namesOut, loading: null });
    })
    .catch(() => {
      // A cloud or file failure never turns the audit off or into a crash: the names already cached stand, else no free names are flagged.
      foreignNames.set(channel, { at: Date.now(), names: cached?.names ?? new Set(), loading: null });
    });
  foreignNames.set(channel, { at: cached?.at ?? 0, names: cached?.names ?? new Set(), loading });
  await loading;
}

/** The fresh cache for this project's channel; empty when none has been built yet (free proper names are then never flagged). */
function cachedForeignNames(app: App | null, project: Project): Set<string> {
  if (app === null || project.channel === undefined || project.channel === "") return new Set();
  const cached = foreignNames.get(project.channel);
  if (cached === undefined || Date.now() - cached.at >= FOREIGN_NAMES_MS) return new Set();
  return cached.names;
}

/**
 * Graphic text or settings naming people/places this video never does. Explicit role/place settings and labelled
 * lines are evidence enough on their own. A free capitalized proper name is flagged only when it is exactly one the
 * channel's other edits name (a cast/person name or a cached research name), so ordinary title-case phrases such as
 * "First Degree Murder" or "Life Without Parole" are never treated as people. `foreignNames` is the roster in tests;
 * production reads the per-channel cache `warmForeignNames` builds.
 */
export function foreignGraphicIssues(
  project: Project,
  effectPage: EffectPage,
  app: App | null = null,
  heard: Map<string, Transcript> | null = null,
  foreignRoster: Iterable<string> | null = null,
): Issue[] {
  const own = evidence(project, app, heard);
  const rosterNames = foreignRoster === null ? [...cachedForeignNames(app, project)] : [...foreignRoster];
  const roster = new Set(rosterNames.map((name) => nameKey(name)));
  const issues: Issue[] = [];
  for (const item of graphicTexts(project, effectPage)) {
    const foreign: string[] = [];
    const add = (candidate: string) => {
      if (!foreign.some((one) => comparable(one) === comparable(candidate))) foreign.push(candidate);
    };
    for (const candidate of explicitCandidates(item.text)) if (!present(candidate, own)) add(candidate);
    for (const candidate of freeProperCandidates(item.text)) {
      if (!roster.has(nameKey(candidate)) || present(candidate, own)) continue;
      add(candidate);
    }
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

/** The type sizes a graphic's code sets in pixels: CSS `font-size: 13px` and script `fontSize = "13px"` / `font = "600 13px …"`. */
export function effectFontSizes(source: string): number[] {
  const sizes: number[] = [];
  for (const match of source.matchAll(/font-size\s*:\s*(\d+(?:\.\d+)?)px/giu)) sizes.push(Number(match[1]));
  for (const match of source.matchAll(/fontSize\s*[:=]\s*["'`]?(\d+(?:\.\d+)?)px/gu)) sizes.push(Number(match[1]));
  for (const match of source.matchAll(/\bfont\s*[:=]\s*["'`](?:[a-z]+\s+|\d{3}\s+)*(\d+(?:\.\d+)?)px/giu)) sizes.push(Number(match[1]));
  return sizes.filter((size) => size > 0);
}

/**
 * A graphic whose code sets type under 20 px at 1080p (its page is drawn at the project's size): the same floor
 * `small_text` holds text clips to, for words drawn inside a graphic (#177: a library case-notes plate's 13 px tag).
 */
export function effectSmallTextIssues(project: Project, effectPage: EffectPage): Issue[] {
  const scale1080 = project.settings.height / 1080;
  const issues: Issue[] = [];
  const seen = new Set<string>();
  for (const clip of [...project.clips].sort((a, b) => a.start - b.start)) {
    if (clip.type !== "video") continue;
    const effect = mediaOf(project, clip.media)?.effect;
    if (typeof effect !== "string" || seen.has(effect)) continue;
    seen.add(effect);
    const source = effectPage(effect);
    if (source === null) continue;
    const sizes = effectFontSizes(source).map((size) => size / scale1080);
    if (sizes.length === 0) continue;
    const smallest = Math.min(...sizes);
    if (smallest >= 20) continue;
    issues.push({
      kind: "effect_small_text",
      clip: clip.id,
      effect,
      start: clip.start,
      size: Math.round(smallest * 10) / 10,
      at_least: 20,
      fix: "this graphic sets type smaller than 20 px at 1080p, unreadable on a phone: make that text at least 20 px in its code (or remove it if it isn't meant to be read)",
    });
  }
  return issues;
}

const ROLE_FIRST = new Set([
  "detective", "officer", "deputy", "sheriff", "sergeant", "lieutenant", "captain", "judge", "prosecutor", "attorney",
  "lawyer", "doctor", "dr", "mr", "ms", "mrs", "chief", "trooper", "agent", "inspector", "coroner", "witness", "victim",
  "suspect", "defendant", "state", "county", "city", "police", "north", "south", "east", "west", "new", "old", "saint",
  "mount", "lake", "fort", "high", "upper", "lower", "united", "national", "federal", "supreme", "district", "circuit",
  "superior", "municipal", "central", "general", "special", "public", "private", "first", "second", "third", "last",
  "final", "next", "other", "every", "another", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday",
  "sunday", "january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november",
  "december", "body", "dash", "security", "surveillance", "evidence", "exhibit", "case", "file", "report", "call",
  "the", "and", "but", "for", "with", "from", "into", "that", "this", "when", "where", "while", "what", "which", "then",
]);

const NOT_SURNAME = new Set([
  "street", "road", "avenue", "boulevard", "drive", "lane", "court", "county", "city", "state", "police", "department",
  "office", "center", "hospital", "school", "college", "university", "church", "park", "bridge", "river", "lake", "beach",
  "island", "mountain", "valley", "house", "home", "room", "hall", "building", "station", "prison", "jail", "system",
  "service", "group", "team", "force", "unit", "squad", "bureau", "agency", "board", "council", "committee", "company",
  "corp", "news", "times", "post", "journal", "press", "media", "channel", "network", "show", "report", "record", "records",
  "footage", "camera", "video", "audio", "phone", "call", "calls", "text", "note", "notes", "file", "files", "case",
  "cases", "trial", "hearing", "charge", "charges", "count", "counts", "verdict", "sentence", "years", "months", "days",
  "hours", "minutes", "seconds", "highway", "interstate",
]);

function firstNameDistance(aRaw: string, bRaw: string): number {
  const a = aRaw.toLowerCase().replace(/[^\p{L}]/gu, "");
  const b = bRaw.toLowerCase().replace(/[^\p{L}]/gu, "");
  if (a === "" || b === "") return 99;
  if (a === b) return 0;
  if (Math.abs(a.length - b.length) > 2) return 99;
  let row = Array.from({ length: b.length + 1 }, (_, i) => i);
  for (let i = 1; i <= a.length; i++) {
    const next = [i];
    for (let j = 1; j <= b.length; j++) {
      next[j] = Math.min(row[j]! + 1, next[j - 1]! + 1, row[j - 1]! + (a[i - 1] === b[j - 1] ? 0 : 1));
    }
    row = next;
  }
  return row[b.length]!;
}

/**
 * Flags a person's name spelled multiple slightly-different ways across captions, graphics, and narration in an edit
 * (including edit-only projects with no Writer script, #138): same surname with distinct first-name spellings within
 * Levenshtein distance ≤ 2 (e.g. "Darrel Burton" vs "Darrell Burton" vs "Daryl Burton").
 */
export function nameSpellingIssues(project: Project, effectPage: EffectPage, heard: Map<string, Transcript> | null = null): Issue[] {
  const texts: string[] = [];
  for (const clip of project.clips) {
    if (clip.type === "text" && clip.text.trim() !== "") texts.push(clip.text);
  }
  for (const shown of graphicTexts(project, effectPage)) {
    if (shown.text.trim() !== "") texts.push(shown.text);
  }
  for (const block of project.script?.blocks ?? []) {
    if (block.kind === "narration" && block.text.trim() !== "") texts.push(block.text);
  }
  const voMedia = new Set<string>();
  for (const c of project.clips) {
    if (c.type !== "audio") continue;
    const name = (c.name ?? "").toLowerCase();
    if (name === "voice-over" || name.startsWith("narration") || name.startsWith("voiceover")) voMedia.add(c.media);
  }
  for (const m of project.media) {
    if (m.kind === "audio" && /voice[- ]?over|narration/iu.test(m.name)) voMedia.add(m.id);
  }
  for (const [mediaId, transcript] of heard?.entries() ?? []) {
    if (!voMedia.has(mediaId)) continue;
    const spoken = transcript.words.map((w) => w.text).join(" ");
    if (spoken.trim() !== "") texts.push(spoken);
  }
  // Collect capitalized two-word person names per lowercase surname.
  const bySurname = new Map<string, Map<string, { first: string; full: string }>>();
  const PAIR = /\b(\p{Lu}[\p{L}'’-]{2,})[ \t]+(\p{Lu}[\p{L}'’-]{3,})\b/gu;
  for (const text of texts) {
    for (const match of text.matchAll(PAIR)) {
      const first = match[1]!;
      const surname = match[2]!;
      const firstKey = first.toLowerCase().replace(/[^\p{L}]/gu, "");
      const surnameKey = surname.toLowerCase().replace(/[^\p{L}]/gu, "");
      if (firstKey.length < 3 || surnameKey.length < 4) continue;
      if (ROLE_FIRST.has(firstKey) || NOT_SURNAME.has(surnameKey)) continue;
      if (NOT_PEOPLE.has(`${firstKey} ${surnameKey}`)) continue;
      let group = bySurname.get(surnameKey);
      if (group === undefined) {
        group = new Map();
        bySurname.set(surnameKey, group);
      }
      if (!group.has(firstKey)) group.set(firstKey, { first, full: `${first} ${surname}` });
    }
  }
  const issues: Issue[] = [];
  for (const [surnameKey, group] of bySurname) {
    const entries = [...group.values()];
    if (entries.length < 2) continue;
    // Cluster spellings whose first names are within 2 edits of each other (avoids flagging two unrelated family members).
    const visited = new Set<number>();
    for (let i = 0; i < entries.length; i++) {
      if (visited.has(i)) continue;
      const cluster = [entries[i]!];
      visited.add(i);
      for (let j = i + 1; j < entries.length; j++) {
        if (visited.has(j)) continue;
        const cand = entries[j]!;
        if (cluster.some((one) => Math.max(one.first.length, cand.first.length) >= 4 && firstNameDistance(one.first, cand.first) <= 2)) {
          cluster.push(cand);
          visited.add(j);
        }
      }
      if (cluster.length >= 2) {
        const spellings = cluster.map((one) => one.full);
        issues.push({
          kind: "name_spelling_variant",
          surname: surnameKey,
          spellings,
          fix: `this person's name appears with multiple spellings (${spellings.join(", ")}): pick one canonical spelling across narration, captions, and graphics, and re-voice any mispronounced narration line`,
        });
      }
    }
  }
  return issues;
}

/** The content checks, for the audit. */
export function contentIssues(project: Project, effectPage: EffectPage, app: App | null = null, heard: Map<string, Transcript> | null = null): Issue[] {
  return [
    ...chargeWordingIssues(project, effectPage),
    ...foreignGraphicIssues(project, effectPage, app, heard),
    ...effectSmallTextIssues(project, effectPage),
    ...nameSpellingIssues(project, effectPage, heard),
  ];
}
