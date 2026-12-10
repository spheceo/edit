// `edit chat`, `edit lessons` and `edit channel`: what a project's agent was told and what its channel is taught, read
// from a shell without opening anything (#42, Dec 2: checking that "everything I told the agents on the 1986 project
// has been taught" took a headless agent ~25 tool calls, curl and Python, and opening the project to read its chat
// started its renders and kept its lock, #43). The server's side is teaching_read.ts; these only read, so none starts
// an Edit (cli.ts `startsServer`):
//
//   chat <id|link> [--user] [--teaching] [--since 7d] [--last | -n N]
//                         its agent's conversation, from the cloud's copy when the project isn't here (never opened,
//                         never locked): the person's and the agent's words, the tool calls between counted; --user the
//                         person's alone; --teaching every remember, save_to_library, draft_teaching, teach_drafted and
//                         put-away call (those inside a batch too), with what it answered and the person's words kept;
//                         --last the agent's latest message alone, whole; -n the last N messages (#97: every check of
//                         how a turn ended dumped the whole history)
//   lessons <channel|project> [<name>]
//                         the channel's lessons (lane, version, last change and who, the channel's own or its group's),
//                         effects and sounds (put-away ones too) and, for a project, its pending teaching draft with
//                         what the agent asked of each and what the person said next; a name prints that lesson whole
//   lessons check <project> [--since 7d]
//                         the person's instructions in its chat, its review notes with what was done for each, and
//                         the changes made outside the chat (#105), against what its channel's edit style is taught:
//                         missing, clashing, awaiting a decision, taught (one model call, the server's)
//   lessons check --channel <name|key> | lessons check <channel>
//                         the channel's lessons checked by themselves: references to effects and sounds missing
//                         from the library it can use (#174), no project or model call needed
//   lessons add "<lesson>" --channel <name|key> [--name <slug>] [--note "…"] [--reason "…"] [--for group|channel]
//                         a lesson kept in the channel's edit style without JSON or a project (#188); unnamed,
//                         its first few words become its name
//   channels                 every channel: key, name, handle, group, state
//   channel <name|key>    its settings as its page has them: narration, style, group, watermark, board, lanes, add-ons
//   remember <project> <name> "<lesson>" | --old "<words>" --new "<words>"  --reason "<their words>" [--dry-run]
//                         a lesson kept in the project's channel's edit style, or one's words changed: the edit agent's
//                         remember (#105, Dec 6: teaching a review round from a shell took finding the tool with
//                         `edit tool --list | grep`); --dry-run keeps nothing and says what it would read, its length
//                         and any clash (#106). The one command here that changes anything.
//
// On a terminal each row is a line cut to its width; piped, lines are whole. `--json` gives the server's answer.

import { createHash } from "node:crypto";
import * as fs from "node:fs";
import { resolve } from "node:path";

import { HOUSE_LOOK, LOOK_RANGE, type WatermarkLook } from "@edit/types/watermark";

import { ago, api, apiBytes, checkFlags, clip, flags, resolveProject, table, target, wantHelp, width } from "./cli_client.ts";
import { duration } from "./cli_wait.ts";
import { join, parent } from "./paths.ts";

type Flags = ReturnType<typeof flags>;

const CHAT_USAGE = "usage: edit chat <project|link> [--user] [--teaching] [--since 7d] [--last | -n N] [--json]";
const LESSONS_USAGE = `usage: edit lessons <channel|project> [<name>] [--json]
       edit lessons check <project> [--since 7d] [--json]
       edit lessons check --channel <name|key> [--json]
       edit lessons add "<lesson>" --channel <name|key> [--name <slug>] [--note "…"] [--reason "…"] [--for group|channel] [--json]`;
const CHANNELS_USAGE = "usage: edit channels [--json]";
const CHANNEL_USAGE = `usage: edit channel <name|key> [--open] [--json]
       edit channel <name|key> watermark <file> [--opacity 0.02..1] [--size 0.03..0.5] [--speed 0..0.5] [--still|--moving] [--reset-look] [--preview] [--project <id>] [--at <time>] [-o <file>] [--open] [--json]
       edit channel <name|key> watermark preview [--file <path>] [--project <id>] [--at <time>] [--opacity …] [--size …] [--speed …] [--still|--moving] [-o <file>] [--max-size <px>] [--open] [--json]
       edit channel <name|key> watermark --opacity <n> [--size <n>] [--speed <n>] [--still|--moving] [--reset-look] [--preview] [--open] [--json]
       edit channel <name|key> watermark clear [--json]`;
const REMEMBER_USAGE = `usage: edit remember <project> <name> "<lesson>" --reason "<what the person said>" [--note "<when to read it>"] [--for group|channel] [--settled "<their answer>"] [--dry-run] [--json]
       edit remember <project> <name> --old "<its words now>" --new "<what they become>" --reason "…" [--dry-run] [--json]`;

/** `edit chat|lessons|channel …` (`args` with the command's name first). */
export async function run(args: string[]): Promise<void> {
  const [command, ...rest] = args;
  const given = flags(rest);
  if (wantHelp(given)) {
    console.log(command === "chat" ? CHAT_USAGE : command === "lessons" ? LESSONS_USAGE : command === "remember" ? REMEMBER_USAGE : CHANNEL_USAGE);
    return;
  }
  if (command === "remember") {
    checkFlags(given, ["reason", "note", "for", "settled", "old", "new", "dry-run"], REMEMBER_USAGE);
    return remember(given);
  }
  if (command === "chat") {
    checkFlags(given, ["user", "teaching", "since", "last", "n"], CHAT_USAGE);
    return chat(given);
  }
  if (command === "channels") {
    checkFlags(given, [], CHANNELS_USAGE);
    return listChannels(given);
  }
  if (command === "lessons") {
    if (given.rest[0] === "check") {
      checkFlags(given, ["since", "channel"], LESSONS_USAGE);
      return check(given);
    }
    if (given.rest[0] === "add") {
      checkFlags(given, ["channel", "name", "note", "reason", "for"], LESSONS_USAGE);
      return addLesson(given);
    }
    checkFlags(given, [], LESSONS_USAGE);
    return lessons(given);
  }
  if (given.rest[1] === "watermark") {
    checkFlags(given, ["opacity", "size", "speed", "still", "moving", "reset-look", "preview", "file", "project", "at", "o", "out", "max-size", "open"], CHANNEL_USAGE);
    return channelWatermark(given);
  }
  checkFlags(given, ["open"], CHANNEL_USAGE);
  return channel(given);
}

/** `--since 7d` as the time it means (ms), 0 when not given. */
function sinceOf(given: Flags): number {
  const text = given.get("since");
  if (text === undefined) return 0;
  const back = duration(text);
  if (back === null) throw new Error(`--since ${text}: say it as 7d, 36h or 90m`);
  return Date.now() - back;
}

/** "11-26 14:03", in this machine's time. */
export function when(ms: number): string {
  const at = new Date(ms);
  const two = (value: number) => String(value).padStart(2, "0");
  return `${two(at.getMonth() + 1)}-${two(at.getDate())} ${two(at.getHours())}:${two(at.getMinutes())}`;
}

const print = (given: Flags, value: unknown, words: () => string) => console.log(given.json ? JSON.stringify(value, null, 2) : words());

// ---------------------------------------------------------------- edit chat

interface Said {
  at: number;
  who: "person" | "agent" | "edit";
  text: string;
  tools?: number;
}

export interface Call {
  at: number;
  tool: string;
  status: string;
  name: string;
  what: string;
  quote: string | null;
  result: string | null;
  in_batch: boolean;
}

interface ChatAnswer {
  project: { id: string; short: string; name: string; channel: string | null };
  from: "here" | "cloud";
  saved_ms: number | null;
  messages?: Said[];
  calls?: Call[];
}

const WHO = { person: "Person", agent: "Agent", edit: "Edit" } as const;

/**
 * The messages `--last` and `-n` keep (#97): the agent's latest message alone, or the last `n`; all of them without
 * either.
 */
export function lastOf<T extends { who: string }>(messages: readonly T[], last: boolean, n: number | null): T[] {
  if (last) {
    const latest = messages.findLast((one) => one.who === "agent");
    return latest === undefined ? [] : [latest];
  }
  return n === null ? [...messages] : messages.slice(Math.max(0, messages.length - n));
}

/** The conversation, a message a paragraph: on a terminal the agent's answers cut to a line, the person's whole. */
export function talkText(messages: readonly Said[], room = width()): string {
  return messages
    .map((one) => {
      const tools = one.tools !== undefined && one.tools > 0 ? `  (${one.tools} tool call${one.tools === 1 ? "" : "s"})\n` : "";
      const head = `${when(one.at)}  ${WHO[one.who]}: `;
      const text = one.who === "agent" && room !== Number.POSITIVE_INFINITY ? clip(one.text.replace(/\s*\n\s*/gu, " "), Math.max(20, room - head.length)) : one.text;
      return `${tools}${head}${text}`;
    })
    .join("\n");
}

/** What a teaching call answered, in a few words: its status, and the first line of its answer. */
const answered = (call: Call): string => {
  const first = (call.result ?? "").split("\n").find((line) => line.trim() !== "") ?? "";
  return `${call.status}${call.in_batch ? " (batch)" : ""}${first === "" ? "" : `: ${first.trim()}`}`;
};

/** The teaching calls, one a line: when, the tool, what of, what it answered, what it did, the person's words. */
export function callsText(calls: readonly Call[], room = width()): string {
  if (calls.length === 0) return "No teaching calls";
  const rows = calls.map((call) => ({ when: when(call.at), tool: call.tool, of: call.name, answer: answered(call), what: call.what, quote: call.quote === null ? "" : `"${call.quote}"` }));
  return table(rows, ["when", "tool", "of", "answer", "what", "quote"], ["quote", "what", "answer", "of"], room);
}

async function chat(given: Flags): Promise<void> {
  const [query] = given.rest;
  if (query === undefined) throw new Error(CHAT_USAGE);
  const last = given.has("last");
  const count = given.get("n");
  if (count !== undefined && !/^[1-9]\d*$/u.test(count)) throw new Error("-n is how many of the last messages: a number");
  if (last && (count !== undefined || given.has("user"))) throw new Error("--last is the agent's latest message: it goes without -n and --user");
  const found = await resolveProject(query);
  const since = sinceOf(given);
  const views = [...(given.has("user") ? ["user"] : []), ...(given.has("teaching") ? ["teaching"] : [])];
  const view = views.length === 0 ? "talk" : views.join(",");
  const asked = await api<ChatAnswer>("GET", `/api/host/projects/${encodeURIComponent(found.id)}/chat?view=${view}${since > 0 ? `&since=${since}` : ""}`);
  const answer = asked.messages === undefined ? asked : { ...asked, messages: lastOf(asked.messages, last, count === undefined ? null : Number(count)) };
  print(given, answer, () => {
    const from = answer.from === "cloud" ? "the cloud's copy (not on this machine)" : "this machine";
    const lines = [`${answer.project.name} · ${answer.project.short} · its agent's chat from ${from}${answer.saved_ms === null ? "" : `, saved ${ago(answer.saved_ms)} ago`}`];
    if (answer.messages !== undefined) {
      const person = answer.messages.filter((one) => one.who === "person").length;
      // --last is read whole, wherever it's printed: it's the answer being checked.
      if (last) lines.push("", answer.messages.length === 0 ? "No message from its agent" : talkText(answer.messages, Number.POSITIVE_INFINITY));
      else lines.push(answer.messages.length === 0 ? "No messages" : `${person} from the person${view === "talk" ? `, ${answer.messages.length - person} others` : ""}${count === undefined ? "" : ` (the last ${answer.messages.length})`}`, "", talkText(answer.messages));
    }
    if (answer.calls !== undefined) {
      if (answer.messages !== undefined) lines.push("");
      lines.push(`Teaching calls (${answer.calls.length}):`, callsText(answer.calls));
    }
    return lines.join("\n");
  });
}

// ---------------------------------------------------------------- edit lessons

export interface Lesson {
  lane: string;
  name: string;
  scope: "channel" | "group";
  kind: "memory" | "part";
  note: string | null;
  version: number;
  latest: number;
  archived: boolean;
  shadowed: boolean;
  changed_ms: number;
  changed_by: string | null;
  changed_in?: { id: string; name: string } | null;
  reason: string | null;
  text: string | null;
  dormant?: boolean;
  obsolete_tools?: string[];
}

export interface Piece {
  lane: string;
  kind: "effect" | "sound";
  name: string;
  scope: "channel" | "group";
  category: string | null;
  note: string | null;
  brief: string | null;
  version: number;
  latest: number;
  archived: boolean;
  shadowed: boolean;
  changed_ms: number;
  changed_by: string | null;
  changed_in?: { id: string; name: string } | null;
}

export interface DraftItem {
  type: "lesson" | "effect";
  name: string;
  lane?: string;
  kind?: string;
  text?: string;
  note?: string;
  said: string;
  at: number;
  asked?: boolean;
  question: { at: number; text: string; answer: string | null } | null;
}

export interface Taught {
  channel: { key: string; title: string; handle: string | null };
  group: { key: string; channels: { key: string; title: string }[] } | null;
  lessons: Lesson[];
  effects: Piece[];
  draft: { saved_ms: number; items: DraftItem[] } | null;
}

interface ChannelRow {
  key: string;
  title: string;
  handle: string | null;
  label?: string;
  archived: boolean;
  group?: string | null;
}

/** The channel `query` names: its key, title, handle or label, exactly; else one whose name starts with it or has it (3+ letters). */
export function matchChannel(query: string, list: readonly ChannelRow[]): ChannelRow[] {
  const want = query.trim().toLowerCase().replace(/^@/u, "");
  const names = (one: ChannelRow) => [one.key, one.title, one.handle ?? "", one.label ?? ""].map((name) => name.toLowerCase().replace(/^@/u, "")).filter((name) => name !== "");
  const exact = list.filter((one) => names(one).includes(want));
  if (exact.length > 0 || want.length < 3) return exact;
  const starts = list.filter((one) => names(one).some((name) => name.startsWith(want)));
  return starts.length > 0 ? starts : list.filter((one) => names(one).some((name) => name.includes(want)));
}

async function channels(): Promise<ChannelRow[]> {
  return (await api<{ channels: ChannelRow[] }>("GET", "/api/channels")).channels;
}

/** The one channel `query` names, or an Error listing the ones it could be. */
async function oneChannel(query: string, list?: ChannelRow[]): Promise<ChannelRow | null> {
  const found = matchChannel(query, list ?? (await channels()));
  if (found.length <= 1) return found[0] ?? null;
  throw new Error(`"${query}" could be ${found.length} channels:\n${table(found.map((one) => ({ key: one.key, name: one.title })), ["key", "name"])}`);
}

/** A channel named, else a project's channel (its pending draft asked with it). */
async function channelOrProject(query: string): Promise<{ channel: string; project: { id: string; shortId: string; name: string } | null }> {
  const list = await channels();
  const exact = matchChannel(query, list).filter((one) => [one.key, one.title, one.handle ?? "", one.label ?? ""].some((name) => name.toLowerCase().replace(/^@/u, "") === query.trim().toLowerCase().replace(/^@/u, "")));
  if (exact.length === 1) return { channel: exact[0]!.key, project: null };
  const project = await resolveProject(query).catch(() => null);
  if (project !== null) {
    const { projects } = await api<{ projects: { id: string; channel: string | null }[] }>("GET", "/api/host/projects");
    const channel = projects.find((one) => one.id === project.id)?.channel ?? null;
    if (channel === null) throw new Error(`${project.name} (${project.shortId}) isn't a channel's project: nothing is taught to it but Edit's own workings`);
    return { channel, project };
  }
  const found = await oneChannel(query, list);
  if (found === null) throw new Error(`no channel or project matches "${query}" (edit projects lists projects)`);
  return { channel: found.key, project: null };
}

const version = (one: { version: number; latest: number }) => `v${one.version}${one.latest !== one.version ? ` of ${one.latest}` : ""}`;
const state = (one: { archived: boolean; shadowed: boolean; dormant?: boolean; obsolete_tools?: string[] }) =>
  one.archived
    ? "put away"
    : one.dormant
      ? "dormant (obsolete removal)"
      : one.obsolete_tools !== undefined && one.obsolete_tools.length > 0
        ? `obsolete tools: ${one.obsolete_tools.join(", ")}`
        : one.shadowed
          ? "overridden"
          : "";
const changed = (one: { changed_ms: number; changed_by: string | null }) => `${ago(one.changed_ms)}${one.changed_by === null ? "" : ` ${one.changed_by}`}`;

/** What a channel is taught, as tables: lessons, effects and sounds, then the draft. */
export function taughtText(taught: Taught, project: { shortId: string; name: string } | null, room = width()): string {
  const { channel, group } = taught;
  const others = group?.channels.filter((one) => one.key !== channel.key).map((one) => one.title) ?? [];
  const lines = [clip(`${channel.title}${channel.handle ? ` (@${channel.handle})` : ""} · ${channel.key}`, room), clip(group === null ? "In no group: everything here is its own" : `In a group with ${others.join(", ") || "no other channel"} (${group.key}): "group" is taught to all of them, "channel" to this one alone, and wins by name`, room)];
  const active = (items: readonly { archived: boolean }[]) => `${items.filter((one) => !one.archived).length}${items.some((one) => one.archived) ? `, ${items.filter((one) => one.archived).length} put away` : ""}`;
  const lessons = taught.lessons.map((one) => ({ name: one.name, lane: one.lane, from: one.scope, v: version(one), changed: changed(one), state: state(one), says: one.note === null ? (one.text ?? "").replace(/\s+/gu, " ") : `(a part, read when: ${one.note})` }));
  lines.push("", `Lessons (${active(taught.lessons)})`);
  lines.push(lessons.length === 0 ? "None" : table(lessons, ["name", "lane", "from", "v", "changed", "state", "says"], ["says", "changed", "name"], room));
  const pieces = taught.effects.map((one) => ({ name: one.name, kind: one.kind, lane: one.lane, from: one.scope, v: version(one), changed: changed(one), state: state(one), "use when": one.note ?? "" }));
  lines.push("", `Effects and sounds (${active(taught.effects)})`);
  lines.push(pieces.length === 0 ? "None" : table(pieces, ["name", "kind", "lane", "from", "v", "changed", "state", "use when"], ["use when", "changed", "name"], room));
  if (taught.draft !== null && project !== null) {
    const items = taught.draft.items;
    lines.push("", clip(`${project.name}'s teaching draft (${project.shortId})${items.length === 0 ? ": empty" : `, saved ${ago(taught.draft.saved_ms)} ago`}`, room));
    if (items.length > 0) {
      const rows = items.map((one) => ({
        name: one.name,
        what: one.type === "lesson" ? `lesson [${one.lane ?? "edit"}]` : (one.kind ?? "effect"),
        asked: one.question !== null ? `${when(one.question.at)}: ${one.question.text}` : one.asked === true ? "asked" : "not asked",
        answer: one.question === null ? "" : one.question.answer === null ? "none yet" : one.question.answer,
        says: one.type === "lesson" ? (one.text ?? "") : (one.note ?? ""),
      }));
      lines.push(table(rows, ["name", "what", "asked", "answer", "says"], ["says", "asked", "answer", "name"], room));
    }
  }
  return lines.join("\n");
}

/** Where its newest version was kept (#42): " in <project> (<id>)", or nothing (an older build's, or not kept in a chat). */
const keptIn = (one: { changed_in?: { id: string; name: string } | null }) => (one.changed_in ? ` in ${one.changed_in.name} (${one.changed_in.id})` : "");

/** One lesson (or effect) whole: where it's kept, its version and last change, the words it was kept with, its text. */
export function lessonText(lesson: Lesson): string {
  return [
    `${lesson.name} · ${lesson.lane} lane · the ${lesson.scope}'s ${lesson.kind} · ${version(lesson)}${state(lesson) === "" ? "" : ` · ${state(lesson)}`}`,
    `Last changed ${ago(lesson.changed_ms)} ago (${when(lesson.changed_ms)})${lesson.changed_by === null ? "" : ` by ${lesson.changed_by}`}${keptIn(lesson)}`,
    ...(lesson.dormant ? ["Dormant: not loaded into agent turns (references the removed old removal system)."] : []),
    ...(lesson.obsolete_tools !== undefined && lesson.obsolete_tools.length > 0 ? [`Warning: references removed tools (${lesson.obsolete_tools.join(", ")}) — update or put away.`] : []),
    ...(lesson.note !== null ? [`Read when: ${lesson.note}`] : []),
    ...(lesson.reason !== null ? [`Kept with: ${lesson.reason}`] : []),
    "",
    lesson.text ?? "(its words couldn't be read)",
  ].join("\n");
}

function pieceText(piece: Piece): string {
  return [
    `${piece.name} · ${piece.lane} lane · the ${piece.scope}'s ${piece.kind} · ${version(piece)}${state(piece) === "" ? "" : ` · ${state(piece)}`}`,
    `Last changed ${ago(piece.changed_ms)} ago (${when(piece.changed_ms)})${piece.changed_by === null ? "" : ` by ${piece.changed_by}`}${keptIn(piece)}`,
    ...(piece.category !== null ? [`Category: ${piece.category}`] : []),
    ...(piece.note !== null ? [`Use when: ${piece.note}`] : []),
    ...(piece.brief !== null ? [`To change it: ${piece.brief}`] : []),
  ].join("\n");
}

async function lessons(given: Flags): Promise<void> {
  const [query, name] = given.rest;
  if (query === undefined) throw new Error("usage: edit lessons <channel|project> [<name>], or edit lessons check <project>");
  const { channel, project } = await channelOrProject(query);
  const taught = await api<Taught>("GET", `/api/host/lessons/${encodeURIComponent(channel)}${project === null ? "" : `?project=${encodeURIComponent(project.id)}`}`);
  if (name === undefined) return print(given, taught, () => taughtText(taught, project));
  const want = name.toLowerCase();
  const exact = (one: { name: string }) => one.name.toLowerCase() === want;
  let found = { lessons: taught.lessons.filter(exact), effects: taught.effects.filter(exact) };
  if (found.lessons.length + found.effects.length === 0) found = { lessons: taught.lessons.filter((one) => one.name.toLowerCase().startsWith(want)), effects: taught.effects.filter((one) => one.name.toLowerCase().startsWith(want)) };
  const count = found.lessons.length + found.effects.length;
  if (count === 0) throw new Error(`${taught.channel.title} has no lesson, effect or sound "${name}" (edit lessons ${query} lists them)`);
  print(given, found, () => [...found.lessons.map(lessonText), ...found.effects.map(pieceText)].join("\n\n---\n\n"));
}

interface Finding {
  status: "taught" | "missing" | "clashes" | "awaiting" | "broader" | "overriding";
  instruction: string;
  said: string;
  lesson: string;
  line: string;
  why: string;
}

interface CheckAnswer {
  project: { id: string; short: string; name: string } | null;
  channel: { key: string; title: string };
  from: "here" | "cloud";
  findings: Finding[];
}

const HEADS: Record<Finding["status"], string> = { missing: "Missing", broader: "Broader than the person's words", overriding: "Overriding an older lesson", clashes: "Clashing with what's taught", awaiting: "Awaiting a decision", taught: "Taught" };

/** The check's findings, grouped: missing, over-scoped, overriding, clashing, awaiting, then taught; each a line. */
export function checkText(answer: CheckAnswer, room = width()): string {
  const lines = [clip(answer.project === null ? `${answer.channel.title}'s edit style: its lessons' references to the library` : `${answer.project.name} (${answer.project.short}) against ${answer.channel.title}'s edit style: its chat (read from ${answer.from === "cloud" ? "the cloud" : "this machine"}), review notes and changes made outside the chat`, room)];
  if (answer.findings.length === 0) lines.push("", answer.project === null ? "Every effect and sound named is in the library." : "Nothing said there holds beyond that video.");
  for (const status of ["missing", "broader", "overriding", "clashes", "awaiting", "taught"] as const) {
    const found = answer.findings.filter((one) => one.status === status);
    if (found.length === 0) continue;
    lines.push("", `${HEADS[status]} (${found.length})`);
    const rows = found.map((one) => ({ said: one.said, instruction: `"${one.instruction}"`, lesson: one.lesson, ...(["clashes", "broader", "overriding"].includes(status) ? { "its line": one.line === "" ? "" : `"${one.line}"` } : {}), why: one.why }));
    const columns = ["clashes", "broader", "overriding"].includes(status) ? ["said", "instruction", "lesson", "its line", "why"] : ["said", "instruction", "lesson", "why"];
    lines.push(table(rows, columns, ["why", "its line", "instruction"], room));
  }
  return lines.join("\n");
}

async function check(given: Flags): Promise<void> {
  const [, query] = given.rest;
  const channelGiven = given.get("channel");
  if (query !== undefined && channelGiven !== undefined) throw new Error(`a project or --channel, not both\n${LESSONS_USAGE}`);
  if (channelGiven !== undefined) {
    const channel = await oneChannel(channelGiven);
    if (channel === null) throw new Error(`no channel matches "${channelGiven}"`);
    const answer = await api<CheckAnswer>("POST", `/api/host/lessons/${encodeURIComponent(channel.key)}/check`, {});
    print(given, answer, () => checkText(answer));
    return;
  }
  if (query === undefined) throw new Error(LESSONS_USAGE);
  const target = await channelOrProject(query);
  if (target.project === null) {
    const answer = await api<CheckAnswer>("POST", `/api/host/lessons/${encodeURIComponent(target.channel)}/check`, {});
    print(given, answer, () => checkText(answer));
    return;
  }
  const since = sinceOf(given);
  if (process.stderr.isTTY === true) process.stderr.write(`edit: asking Claude to check ${target.project.name}'s chat and review notes against its channel's teaching (a minute or two)…\n`);
  const answer = await api<CheckAnswer>("POST", `/api/host/projects/${encodeURIComponent(target.project.id)}/lessons/check`, since > 0 ? { since } : {});
  print(given, answer, () => checkText(answer));
}

/** `edit lessons add "<lesson>" --channel X`: the channel's edit lane taught without tool JSON or a project named (#188). */
async function addLesson(given: Flags): Promise<void> {
  const [, ...words] = given.rest;
  const text = words.join(" ").trim();
  const channelGiven = given.get("channel");
  if (text === "" || channelGiven === undefined) throw new Error(LESSONS_USAGE);
  const channel = await oneChannel(channelGiven);
  if (channel === null) throw new Error(`no channel matches "${channelGiven}"`);
  const body = {
    text,
    ...(given.get("name") !== undefined ? { name: given.get("name") } : {}),
    ...(given.get("note") !== undefined ? { note: given.get("note") } : {}),
    ...(given.get("reason") !== undefined ? { reason: given.get("reason") } : {}),
    ...(given.get("for") !== undefined ? { for: given.get("for") } : {}),
  };
  const answer = await api<{ channel: string; name: string; said: string }>("POST", `/api/host/lessons/${encodeURIComponent(channel.key)}`, body);
  print(given, answer, () => answer.said);
}

// ---------------------------------------------------------------- edit remember

/** The remember call `edit remember …` makes (its args, `given` parsed), or why it can't. */
export function rememberArgs(given: Flags): { project: string; args: Record<string, unknown> } {
  const [project, skill, ...words] = given.rest;
  const reason = given.get("reason");
  if (project === undefined || skill === undefined || reason === undefined || reason.trim() === "") throw new Error(REMEMBER_USAGE);
  const old = given.get("old");
  const next = given.get("new");
  if ((old === undefined) !== (next === undefined)) throw new Error(`--old and --new go together\n${REMEMBER_USAGE}`);
  if (old !== undefined && words.length > 0) throw new Error(`a lesson's text or --old/--new, not both\n${REMEMBER_USAGE}`);
  if (old === undefined && words.join(" ").trim() === "") throw new Error(REMEMBER_USAGE);
  const optional = Object.fromEntries((["note", "for", "settled"] as const).flatMap((name) => (given.get(name) === undefined ? [] : [[name, given.get(name)]])));
  return {
    project,
    args: { skill, reason, ...(old === undefined ? { text: words.join(" ") } : { change: [{ old, new: next }] }), ...optional, ...(given.has("dry-run") ? { dry_run: true } : {}) },
  };
}

async function remember(given: Flags): Promise<void> {
  const { project, args } = rememberArgs(given);
  const found = await resolveProject(project);
  const { callTool } = await import("./cli_stills.ts");
  const said = (await callTool("remember", { project_id: found.id, ...args }, found.id)).map((part) => part.text ?? "").join("\n").trim();
  print(given, { project: found.id, skill: args.skill, said }, () => said);
}

// ---------------------------------------------------------------- edit channel

interface ChannelPage {
  channel: ChannelRow & {
    youtubeId: string | null;
    subscribers: number | null;
    videos: number | null;
    masked?: boolean;
    narration: { kind: "voice"; id: string; name: string } | { kind: "recorded" } | null;
    style?: string | null;
    compilation: boolean;
    watermark?: string | null;
    watermarkUpload?: { sha256: string; ext: string } | null;
    watermarkLook?: { opacity: number; size: number; speed: number; motion: boolean } | null;
    trello?: { name: string; url: string; lanes: { name: string }[] } | null;
    competitors?: string | null;
    lanes: Record<string, string>;
    forms?: string[];
    scripts?: string[];
    addedBy: { name: string } | null;
  };
  taught: Record<string, { kind: string }[]>;
  group: { key: string; channels: string[]; taught: Record<string, { kind: string }[]> | null } | null;
  /** Add-ons set on the channel: by lane (`{ edit: [...], script: [...] }`, channels.ts `addons.namesOn`) or legacy `string[]`. */
  addons: Record<string, string[]> | string[] | null | undefined;
}

/** Formats a channel page's add-ons whether returned as `{ edit, script }` or an array (#51). */
export function addonsText(addons: ChannelPage["addons"]): string {
  if (addons == null) return "none";
  if (Array.isArray(addons)) return addons.length === 0 ? "none" : addons.join(", ");
  if (typeof addons === "object") {
    const parts = Object.entries(addons)
      .filter(([, list]) => Array.isArray(list) && list.length > 0)
      .map(([lane, list]) => `${lane}: ${list.join(", ")}`);
    return parts.length === 0 ? "none" : parts.join(" · ");
  }
  return "none";
}

/** A lane's teaching counted: "4 lessons, 2 effects", "nothing". */
const counted = (items: readonly { kind: string }[] | undefined): string => {
  const of = (kind: string) => (items ?? []).filter((one) => one.kind === kind).length;
  const parts = [[of("skill"), "lesson"], [of("template"), "effect"], [of("sound"), "sound"]].filter(([n]) => (n as number) > 0).map(([n, word]) => `${n as number} ${word as string}${n === 1 ? "" : "s"}`);
  return parts.join(", ") || "nothing";
};

/** A channel's settings as its page has them, a setting a line. */
export function channelText(page: ChannelPage, names: ReadonlyMap<string, string>, room = width()): string {
  const { channel } = page;
  const narration = channel.narration === null ? "not set up yet" : channel.narration.kind === "voice" ? `${channel.narration.name} (a voice)` : "the editor's own recording";
  const style = channel.style ?? (channel.narration?.kind === "recorded" ? "interrogation" : "bodycam");
  const look = channel.watermarkLook;
  const watermark =
    channel.watermarkUpload != null
      ? `uploaded on its page (${channel.watermarkUpload.ext})`
      : typeof channel.watermark === "string" && channel.watermark !== ""
        ? `from the Watermarks folder in Drive (${channel.watermark})`
        : "none";
  const rows: [string, string][] = [
    ["name", `${channel.title}${channel.handle ? ` (@${channel.handle})` : ""}${channel.archived ? " · put away" : ""}`],
    ["key", channel.key],
    ["youtube", channel.youtubeId === null ? (channel.masked === true ? "seen by its label alone" : "not on YouTube yet") : `https://www.youtube.com/channel/${channel.youtubeId}${channel.subscribers === null ? "" : ` · ${channel.subscribers.toLocaleString("en-US")} subscribers`}${channel.videos === null ? "" : ` · ${channel.videos} videos`}`],
    ["narration", narration],
    ["style", `${style}${channel.style == null ? " (its narration's)" : ""}`],
    ["compilations", channel.compilation ? "yes" : "no"],
    ["group", page.group === null ? "none" : `${page.group.channels.filter((key) => key !== channel.key).map((key) => names.get(key) ?? key).join(", ") || "no other channel"} (${page.group.key})`],
    ["watermark", `${watermark}${watermark === "none" ? "" : look == null ? " · the house look" : ` · opacity ${look.opacity}, size ${look.size}, speed ${look.speed}, ${look.motion ? "moving" : "still"}`}`],
    ["ideas board", channel.trello == null ? "none" : `${channel.trello.name} ${channel.trello.url}${channel.trello.lanes.length > 0 ? ` (to ${channel.trello.lanes.map((one) => one.name).join(", ")})` : ""}`],
    ["competitors", channel.competitors == null || channel.competitors.trim() === "" ? "none" : channel.competitors.trim()],
    ["makes", [...(channel.forms ?? ["long"]).map((one) => (one === "short" ? "Shorts" : "long form")), ...(channel.scripts ?? []).map((one) => `${one} scripts`)].join(", ")],
    ["add-ons", addonsText(page.addons)],
    ...Object.keys(channel.lanes).map((lane): [string, string] => [`${lane} lane`, `${counted(page.taught[lane])}${page.group?.taught == null ? "" : `, the group's ${counted(page.group.taught[lane])}`}${channel.lanes[lane]!.trim() === "" ? "" : ` · ${channel.lanes[lane]!.trim()}`}`]),
    ["added by", channel.addedBy?.name ?? "?"],
  ];
  return table(
    rows.map(([setting, value]) => ({ setting, value })),
    ["setting", "value"],
    ["value"],
    room,
  )
    .split("\n")
    .slice(1)
    .join("\n");
}

/** Every channel, active first: the list `edit channel <name>` chooses from. */
export function channelsTable(list: readonly ChannelRow[], room = width()): string {
  if (list.length === 0) return "No channels yet";
  const rows = list.map((one) => ({
    key: one.key,
    name: one.title,
    handle: one.handle === null ? "" : `@${one.handle}`,
    group: one.group ?? "",
    state: one.archived ? "put away" : "active",
  }));
  rows.sort((a, b) => Number(a.state !== "active") - Number(b.state !== "active") || a.name.localeCompare(b.name));
  return table(rows, ["key", "name", "handle", "group", "state"], ["name", "handle", "group"], room);
}

async function listChannels(given: Flags): Promise<void> {
  const list = await channels();
  print(given, list, () => channelsTable(list));
}

async function channel(given: Flags): Promise<void> {
  const [query] = given.rest;
  if (query === undefined) throw new Error(CHANNEL_USAGE);
  const list = await channels();
  const found = await oneChannel(query, list);
  if (found === null) throw new Error(`no channel matches "${query}"`);
  if (given.has("open")) {
    const { openPage } = await import("./cli.ts");
    await openPage(`/channels/${encodeURIComponent(found.key)}`);
    print(given, { opened: found.key, channel: found.title }, () => `Opened ${found.title} (${found.key})`);
    return;
  }
  const page = await api<ChannelPage>("GET", `/api/channels/${encodeURIComponent(found.key)}`);
  print(given, page, () => channelText(page, new Map(list.map((one) => [one.key, one.title]))));
}

/** Parses optional `--opacity`, `--size`, `--speed`, `--still`, `--moving` look flags into validated overrides. */
export function parseWatermarkLookFlags(given: Flags): Partial<WatermarkLook> {
  const still = given.has("still");
  const moving = given.has("moving");
  if (still && moving) throw new Error("--still and --moving can't both be set");
  const out: Partial<WatermarkLook> = {};
  for (const name of ["opacity", "size", "speed"] as const) {
    const raw = given.get(name);
    if (raw === undefined) continue;
    const value = Number(raw);
    const [low, high] = LOOK_RANGE[name];
    if (!Number.isFinite(value) || value < low || value > high) throw new Error(`--${name} must be between ${low} and ${high}`);
    out[name] = value;
  }
  if (still) out.motion = false;
  else if (moving) out.motion = true;
  return out;
}

/** MIME type of a watermark picture from its magic bytes or filename extension. */
function watermarkMime(filePath: string, bytes: Uint8Array): string {
  if (bytes[0] === 0x89 && bytes[1] === 0x50 && bytes[2] === 0x4e && bytes[3] === 0x47) return "image/png";
  if (bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff) return "image/jpeg";
  if (bytes[0] === 0x52 && bytes[1] === 0x49 && bytes[2] === 0x46 && bytes[3] === 0x46 && bytes[8] === 0x57 && bytes[9] === 0x45) return "image/webp";
  const lower = filePath.toLowerCase();
  if (lower.endsWith(".jpg") || lower.endsWith(".jpeg")) return "image/jpeg";
  if (lower.endsWith(".webp")) return "image/webp";
  return "image/png";
}

function readWatermarkFile(filePath: string): { bytes: Uint8Array; type: string; resolved: string } {
  const resolved = resolve(filePath);
  if (!fs.existsSync(resolved) || fs.statSync(resolved).isDirectory()) throw new Error(`no image file at ${filePath}`);
  const bytes = new Uint8Array(fs.readFileSync(resolved));
  return { bytes, type: watermarkMime(resolved, bytes), resolved };
}

function formatLook(look: WatermarkLook | null | undefined): string {
  const shown = look ?? HOUSE_LOOK;
  return `opacity ${Math.round(shown.opacity * 100)}%, size ${Math.round(shown.size * 100)}%, speed ${shown.speed}, ${shown.motion ? "moving" : "still"}`;
}

async function fetchWatermarkPreview(
  channelKey: string,
  given: Flags,
  lookOverrides: Partial<WatermarkLook>,
  file?: string,
): Promise<{ file: string; bytes: number; frame: number; time: number; project: string | null; projectName: string | null; inStory: boolean | null; look: WatermarkLook }> {
  const params = new URLSearchParams();
  const projectArg = given.get("project");
  if (projectArg !== undefined) {
    const resolved = await resolveProject(projectArg);
    params.set("project", resolved.id);
  }
  const atArg = given.get("at");
  if (atArg !== undefined) {
    const { parseTime } = await import("./cli_stills.ts");
    const parsed = parseTime(atArg);
    if ("frame" in parsed) params.set("frame", String(parsed.frame));
    else params.set("time", String(parsed.time));
  }
  const maxSize = given.get("max-size");
  if (maxSize !== undefined) {
    const n = Number(maxSize);
    if (!Number.isFinite(n) || n < 64) throw new Error("--max-size must be a number of pixels (>= 64)");
    params.set("max_size", String(Math.round(n)));
  }
  if (lookOverrides.opacity !== undefined) params.set("opacity", String(lookOverrides.opacity));
  if (lookOverrides.size !== undefined) params.set("size", String(lookOverrides.size));
  if (lookOverrides.speed !== undefined) params.set("speed", String(lookOverrides.speed));
  if (lookOverrides.motion !== undefined) params.set("motion", String(lookOverrides.motion));
  const query = params.toString();
  const url = `/api/channels/${encodeURIComponent(channelKey)}/watermark/preview${query === "" ? "" : `?${query}`}`;
  const response = file !== undefined ? await apiBytes("POST", url, readWatermarkFile(file)) : await apiBytes("GET", url);
  const out = given.get("o") ?? given.get("out");
  const hash = createHash("sha256").update(response.bytes).digest("hex").slice(0, 12);
  let dest: string;
  if (out !== undefined) {
    const isDir = out.endsWith("/") || (fs.existsSync(out) && fs.statSync(out).isDirectory());
    dest = resolve(isDir ? join(out, `watermark-${channelKey}-${hash}.png`) : out);
    const dir = parent(dest);
    if (dir !== null && dir !== "") fs.mkdirSync(dir, { recursive: true });
  } else {
    const dir = join(target.home, "cache", "tool-pictures", "cli");
    fs.mkdirSync(dir, { recursive: true });
    dest = join(dir, `watermark-${channelKey}-${hash}.png`);
  }
  fs.writeFileSync(dest, response.bytes);
  const lookHeader = response.headers.get("x-edit-watermark-look");
  let look = HOUSE_LOOK;
  if (lookHeader !== null) {
    try {
      look = JSON.parse(lookHeader) as WatermarkLook;
    } catch {
      // Fall back to house look.
    }
  }
  const project = response.headers.get("x-edit-watermark-project");
  const rawName = response.headers.get("x-edit-watermark-project-name");
  const projectName = rawName === null ? null : decodeURIComponent(rawName);
  const inStoryHeader = response.headers.get("x-edit-watermark-in-story");
  return {
    file: dest,
    bytes: response.bytes.length,
    frame: Number(response.headers.get("x-edit-watermark-frame") ?? 0),
    time: Number(response.headers.get("x-edit-watermark-time") ?? 0),
    project,
    projectName,
    inStory: inStoryHeader === null ? null : inStoryHeader === "true",
    look,
  };
}

function previewCaption(channelTitle: string, preview: Awaited<ReturnType<typeof fetchWatermarkPreview>>): string {
  const on = preview.projectName !== null ? `${preview.projectName} at ${preview.time.toFixed(2)}s (frame ${preview.frame})` : `1080p backdrop at ${preview.time.toFixed(2)}s (frame ${preview.frame})`;
  const story = preview.inStory === false ? " · note: this frame is outside Story spans (exports only show watermarks on Story)" : "";
  return `${channelTitle} watermark preview on ${on} · ${formatLook(preview.look)}${story}`;
}

async function channelWatermark(given: Flags): Promise<void> {
  const [query, , sub] = given.rest;
  if (query === undefined) throw new Error(CHANNEL_USAGE);
  const list = await channels();
  const found = await oneChannel(query, list);
  if (found === null) throw new Error(`no channel matches "${query}"`);
  const lookOverrides = parseWatermarkLookFlags(given);
  const resetLook = given.has("reset-look");
  if (resetLook && Object.keys(lookOverrides).length > 0) throw new Error("--reset-look can't be combined with --opacity/--size/--speed/--still/--moving");

  // `edit channel <name> watermark clear`
  if (sub === "clear") {
    const { channel: updated } = await api<{ channel: ChannelPage["channel"] }>("PUT", `/api/channels/${encodeURIComponent(found.key)}`, { watermark: null });
    print(given, { channel: updated }, () => `Cleared ${found.title}'s watermark`);
    return;
  }

  // `edit channel <name> watermark preview [--file <path>] ...`
  if (sub === "preview") {
    const preview = await fetchWatermarkPreview(found.key, given, lookOverrides, given.get("file"));
    if (given.has("open")) {
      const { openPage } = await import("./cli.ts");
      await openPage(`/channels/${encodeURIComponent(found.key)}`);
    }
    print(given, { channel: found.key, ...preview, opened: given.has("open") }, () => `${preview.file}\n${previewCaption(found.title, preview)}${given.has("open") ? `\nOpened ${found.title} in Edit` : ""}`);
    return;
  }

  // Upload `<file>` and/or update watermark look.
  const hasLook = resetLook || Object.keys(lookOverrides).length > 0;
  if (sub === undefined && !hasLook && !given.has("open") && !given.has("preview")) throw new Error(CHANNEL_USAGE);
  let updated: ChannelPage["channel"] | null = null;
  if (sub !== undefined) {
    const upload = readWatermarkFile(sub);
    const { bytes } = await apiBytes("POST", `/api/channels/${encodeURIComponent(found.key)}/watermark`, { bytes: upload.bytes, type: upload.type });
    updated = (JSON.parse(new TextDecoder().decode(bytes)) as { channel: ChannelPage["channel"] }).channel;
  }
  if (hasLook) {
    const base = updated?.watermarkLook ?? (await api<ChannelPage>("GET", `/api/channels/${encodeURIComponent(found.key)}`)).channel.watermarkLook ?? HOUSE_LOOK;
    const nextLook: WatermarkLook | null = resetLook ? null : { ...base, ...lookOverrides };
    updated = (await api<{ channel: ChannelPage["channel"] }>("PUT", `/api/channels/${encodeURIComponent(found.key)}`, { watermarkLook: nextLook })).channel;
  }
  const wantPreview = given.has("preview") || given.get("o") !== undefined || given.get("out") !== undefined;
  const preview = wantPreview ? await fetchWatermarkPreview(found.key, given, {}) : null;
  if (given.has("open")) {
    const { openPage } = await import("./cli.ts");
    await openPage(`/channels/${encodeURIComponent(found.key)}`);
  }
  print(
    given,
    { ...(updated === null ? { channel: found.key } : { channel: updated }), ...(preview === null ? {} : { preview }), ...(given.has("open") ? { opened: true } : {}) },
    () => {
      const lines: string[] = [];
      if (sub !== undefined) lines.push(`Uploaded watermark for ${found.title} (${found.key}) · ${formatLook(updated?.watermarkLook)}`);
      else if (hasLook) lines.push(`Updated ${found.title}'s watermark look · ${formatLook(updated?.watermarkLook)}`);
      if (preview !== null) lines.push(preview.file, previewCaption(found.title, preview));
      if (given.has("open")) lines.push(`Opened ${found.title} in Edit`);
      return lines.join("\n");
    },
  );
}
