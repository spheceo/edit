// What a channel has been taught, and what a project's agent was told, read without opening anything (#42, Dec 2:
// "check that everything I told the agents on the 1986 project has been taught" took a headless agent ~25 tool calls,
// curl and Python, and opening the project to read its chat started renders and kept its lock, #43). The side of
// `edit chat`, `edit lessons` and `edit lessons check` (cli_teaching.ts) that runs in the server:
//
//   GET  /api/host/projects/{id}/chat           {project, from, saved_ms, entries}: its agent's conversation as kept
//   GET  /api/host/lessons/{channel}?project=   {channel, group, lessons, effects, draft}: what its lanes are taught
//   POST /api/host/projects/{id}/lessons/check  {since?} → {findings, …}: the person's instructions in its chat,
//                                               its review notes (and what was done for each) and the changes made
//                                               outside the chat, against what its channel's edit style is taught
//                                               (one model call), with the deterministic missing-effect check
//   POST /api/host/lessons/{channel}/check      the deterministic check alone, without a project: lessons naming
//                                               effects or sounds this channel's library can't use (#174)
//   POST /api/host/lessons/{channel}            one lesson kept in the channel's edit lane, no project or tool JSON
//                                               (`edit lessons add`, #188)
//
// A chat is read, never loaded into the agent: the one the agent holds here when it has it, else its file beside the
// project or the cloud's copy (chat_sync.ts mirrors every save), the newer one; a project neither here nor in the
// cloud is said to be on the machine that edits it. Nothing here opens a project, takes its lock or starts work.
// What's taught is the library's (agent_library.ts) as it is now, put-away items too, each lesson with the version in
// use and its last change; the draft (teaching_draft.ts) with what the agent asked of each and what came next.
// The check is one structured answer from the person's Claude (writer/claude.ts `structured`, as teaching_conflicts.ts
// checks a new lesson), handed the person's own messages and the lessons, and its quotes kept only when they're in
// the lesson as written. A review round is read too (#105, Dec 6: 5z2se's 9 notes were fixed with `edit tool` calls
// and `edit feedback done`, several of them "make it a default…", "for all future projects"; the check read only
// the chat and found 1 missing lesson of 9): the project's review notes and the team's own, each with its summary,
// and the changes other agents made outside the chat, so a note done there and never taught is missing as well.
// Each lesson is handed with the person's words its version was kept from, and its older versions, so the check also
// flags a lesson wider than those words or one that overruled what it said before beyond them (#119).

import * as fs from "node:fs";

import type { App } from "./app.ts";
import * as agentLibrary from "./agent_library.ts";
import * as channels from "./channels.ts";
import { chatKey, savedAtOf } from "./chat_sync.ts";
import * as cloud from "./cloud.ts";
import * as changes from "./changes.ts";
import * as diag from "./diag.ts";
import * as editNotes from "./edit_notes.ts";
import { projects as hostProjects, projectsSnapshot as hostProjectsSnapshot, type HostProject } from "./host.ts";
import { ApiError, bad, json, notFound } from "./http/errors.ts";
import { readJson, type Router } from "./http/router.ts";
import type { Project, TextClip } from "./model.ts";
import { fps as fpsOf } from "./project.ts";
import { join } from "./paths.ts";
import { IN_APP } from "./mcp/registry.ts";
import * as reviews from "./reviews.ts";
import type { AgentPanel } from "./seams.ts";
import { validId } from "./store.ts";
import * as draftOf from "./teaching_draft.ts";
import { TEACHING_TOOLS } from "./teaching.ts";
import { quotes } from "./teaching_conflicts.ts";
import { breather } from "./thread.ts";

/** An entry of a project's chat as it's kept (agent.ts `entryJson`). */
export interface ChatEntry {
  id: string;
  kind: string;
  text: string;
  tool?: string;
  status?: string;
  detail?: string;
  /** A teaching call's answer, as the tool gave it (agent.ts keeps it for these since #42). */
  result?: string;
  by?: string;
  at: number;
}

/** Where a chat was read from: this machine (the agent's, or its file) or the cloud's copy. */
export type From = "here" | "cloud";

/** The tools that keep, change, draft or put away what a channel is taught. */
const TEACHING = TEACHING_TOOLS;

/** A tool's own name, whatever server prefix Claude gave it (`mcp__edit__remember`). */
const bare = (tool: string | undefined): string => (tool ?? "").split("__").at(-1) ?? "";

const record = (value: unknown): Record<string, unknown> => (typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, unknown>) : {});
/** A string argument as given, else `otherwise` (an agent's arguments may be anything). */
const str = (value: unknown, otherwise = ""): string => (typeof value === "string" ? value : value === undefined || value === null ? otherwise : JSON.stringify(value));
const words = (value: unknown): string | null => (typeof value === "string" && value.trim() !== "" ? value.trim() : null);

/** A chat's entries from its kept text (`{entries: […], savedAt}`), each as kept; what isn't an entry left out. */
export async function entriesOf(text: string): Promise<ChatEntry[]> {
  const given = (hooks.parse(text) as { entries?: unknown }).entries;
  if (!Array.isArray(given)) return [];
  const pause = breather();
  const out: ChatEntry[] = [];
  for (const one of given as Record<string, unknown>[]) {
    await pause();
    if (typeof one !== "object" || one === null || typeof one.id !== "string" || typeof one.kind !== "string") continue;
    out.push({
      id: one.id,
      kind: one.kind,
      text: typeof one.text === "string" ? one.text : "",
      at: typeof one.at === "number" ? one.at : 0,
      ...(typeof one.tool === "string" ? { tool: one.tool } : {}),
      ...(typeof one.status === "string" ? { status: one.status } : {}),
      ...(typeof one.detail === "string" ? { detail: one.detail } : {}),
      ...(typeof one.result === "string" ? { result: one.result } : {}),
      ...(typeof one.by === "string" ? { by: one.by } : {}),
    });
  }
  return out;
}

// ---------------------------------------------------------------- reading the conversation

/** Whether a person's message is Edit's own (a background event's turn, an automatic line), never the person's. */
const edits = (one: ChatEntry) => one.by === "edit" || one.text.startsWith("(Edit, automatically)");

/** One message of the conversation: the person's, the agent's, or Edit's own on the person's side. */
export interface Message {
  at: number;
  who: "person" | "agent" | "edit";
  text: string;
}

/** The conversation's messages since `since` (ms), oldest first: the person's alone with `user`. */
export async function messages(entries: readonly ChatEntry[], user: boolean, since = 0): Promise<Message[]> {
  const pause = breather();
  const out: Message[] = [];
  for (const one of entries) {
    await pause();
    if (one.at < since || one.text.trim() === "") continue;
    if (one.kind === "user") {
      const who = edits(one) ? "edit" : "person";
      if (!user || who === "person") out.push({ at: one.at, who, text: one.text.trim() });
    } else if (one.kind === "assistant" && !user) out.push({ at: one.at, who: "agent", text: one.text.trim() });
  }
  return out;
}

/** The conversation since `since`: every message, each with how many tool calls the agent made before it. */
export async function talk(entries: readonly ChatEntry[], since = 0): Promise<(Message & { tools: number })[]> {
  const pause = breather();
  const out: (Message & { tools: number })[] = [];
  let tools = 0;
  for (const one of entries) {
    await pause();
    if (one.at < since) continue;
    if (one.kind === "tool") tools += 1;
    else if ((one.kind === "user" || one.kind === "assistant") && one.text.trim() !== "") {
      out.push({ at: one.at, who: one.kind === "assistant" ? "agent" : edits(one) ? "edit" : "person", text: one.text.trim(), tools });
      tools = 0;
    }
  }
  return out;
}

/** One call that kept, changed, drafted or put away teaching. */
export interface TeachingCall {
  /** The chat entry it was (a batch's, for one of its calls). */
  entry: string;
  at: number;
  tool: string;
  /** done, failed, running or stopped; a call in a batch, as its own line of the batch's answer says, else the batch's. */
  status: string;
  /** What it was of: the lesson, effect or draft's names. */
  name: string;
  /** What it did, in a line or two (a lesson's words whole). */
  what: string;
  /** The person's words it was kept with (reason, said, settled). */
  quote: string | null;
  /** What the tool answered: its refusal when it failed, its answer when that was kept (since #42), else null. */
  result: string | null;
  /** One of a `batch`'s calls. */
  in_batch: boolean;
  args: Record<string, unknown>;
}

const names = (value: unknown): string[] => (Array.isArray(value) ? value.flatMap((one) => (typeof one === "string" ? [one] : typeof one === "object" && one !== null && typeof (one as { name?: unknown }).name === "string" ? [(one as { name: string }).name] : [])) : []);

/** A teaching call's name, what it did and the person's words, from its arguments. */
export function described(tool: string, args: Record<string, unknown>): { name: string; what: string; quote: string | null } {
  const quote = (...given: unknown[]) => given.map(words).filter((one): one is string => one !== null).join(" | ") || null;
  const scope = args.for === "channel" ? " (this channel only)" : "";
  switch (tool) {
    case "remember":
    case "forget": {
      const change = Array.isArray(args.change) ? args.change.length : 0;
      const what = tool === "forget" ? "forgotten" : change > 0 ? `changed ${change} line${change === 1 ? "" : "s"}: ${(args.change as unknown[]).map((one) => `"${str(record(one).old, "")}" → "${str(record(one).new, "")}"`).join("; ")}` : (words(args.text) ?? "");
      return { name: str(args.skill ?? args.name, ""), what: `${what}${scope}`, quote: quote(args.reason, args.settled === undefined ? undefined : `settled: ${str(args.settled)}`) };
    }
    case "save_to_library": {
      const as = words(args.as);
      return { name: as ?? str(args.name, ""), what: `${str(args.kind, "effect")} ${str(args.name, "")}${as !== null && as !== args.name ? ` kept as ${as}` : ""}: ${words(args.note) ?? ""}${scope}`, quote: quote(args.reason) };
    }
    case "archive_in_library":
      return { name: str(args.name, ""), what: `${str(args.kind, "")} ${args.archived === false ? "brought back" : "put away"}`, quote: null };
    case "draft_teaching": {
      const lessons = Array.isArray(args.lessons) ? (args.lessons as unknown[]).map(record) : [];
      const pieces = Array.isArray(args.effects) ? (args.effects as unknown[]).map(record) : [];
      const parts = [
        ...lessons.map((one) => `drafted lesson ${str(one.name, "")} [${str(one.lane, "edit")}]: ${words(one.text) ?? ""}`),
        ...pieces.map((one) => `drafted ${str(one.kind, "effect")} ${str(one.name, "")}: ${words(one.note) ?? ""}`),
        ...(names(args.asked).length > 0 ? [`asked about ${names(args.asked).join(", ")}`] : []),
        ...(names(args.drop).length > 0 ? [`dropped ${names(args.drop).join(", ")}`] : []),
      ];
      return { name: [...names(args.lessons), ...names(args.effects), ...names(args.asked), ...names(args.drop)].filter((one, at, all) => all.indexOf(one) === at).join(", "), what: parts.join("; "), quote: quote(...lessons.map((one) => one.said), ...pieces.map((one) => one.said)) };
    }
    case "teach_drafted":
      return { name: names(args.names).join(", ") || "the whole draft", what: names(args.names).length > 0 ? `taught ${names(args.names).join(", ")} from the draft` : "taught the whole draft", quote: null };
    default:
      return { name: "", what: "", quote: null };
  }
}

/** A batch's answer, line `[n] tool: …` for its call `n` (1-based), up to the next call's line. */
function batchLine(result: string, n: number): string | null {
  const lines = result.split("\n");
  const start = lines.findIndex((line) => line.startsWith(`[${n}] `));
  if (start < 0) return null;
  const end = lines.findIndex((line, at) => at > start && /^\[\d+\] /u.test(line));
  return lines
    .slice(start, end < 0 ? undefined : end)
    .join("\n")
    .replace(/^\[\d+\] [^:]*: /u, "")
    .trim();
}

/** Every call that kept, changed, drafted or put away teaching since `since` (ms), oldest first: those in `batch` calls too. */
export async function teachingCalls(entries: readonly ChatEntry[], since = 0): Promise<TeachingCall[]> {
  const pause = breather();
  const out: TeachingCall[] = [];
  const parsed = (detail: string | undefined): Record<string, unknown> => {
    try {
      return record(JSON.parse(detail ?? "null"));
    } catch {
      return {};
    }
  };
  for (const one of entries) {
    await pause();
    if (one.kind !== "tool" || one.at < since) continue;
    const tool = bare(one.tool);
    const status = one.status ?? "done";
    if (TEACHING.has(tool)) {
      const args = parsed(one.detail);
      out.push({ entry: one.id, at: one.at, tool, status, ...described(tool, args), result: one.result ?? (status === "failed" ? one.text : null), in_batch: false, args });
      continue;
    }
    if (tool !== "batch") continue;
    const calls = Array.isArray(parsed(one.detail).calls) ? (parsed(one.detail).calls as unknown[]).map(record) : [];
    for (const [at, call] of calls.entries()) {
      const inner = bare(typeof call.tool === "string" ? call.tool : "");
      if (!TEACHING.has(inner)) continue;
      const args = record(call.args);
      // Its own line of the batch's answer when that was kept; else the batch's refusal (every call failed), or none.
      const said = one.result === undefined ? null : batchLine(one.result, at + 1);
      const result = said ?? (status === "failed" ? one.text : null);
      const own = said === null ? status : said.startsWith("FAILED") ? "failed" : "done";
      out.push({ entry: one.id, at: one.at, tool: inner, status: own, ...described(inner, args), result, in_batch: true, args });
    }
  }
  return out;
}

// ---------------------------------------------------------------- where the chat and the draft are

/** The project as the host lists it (here or in the cloud): never opened. */
async function projectRow(app: App, id: string): Promise<HostProject> {
  const found = (await hostProjectsSnapshot(app, false)).find((one) => one.id === id);
  if (found !== undefined) return found;
  // The projects snapshot may be a second behind a cloud change; one missing id is looked up freshly rather than
  // wrongly said not to exist. Reads of projects the snapshot does know stay cheap.
  const fresh = (await hostProjects(app, false)).find((one) => one.id === id);
  if (fresh === undefined) throw notFound("no such project");
  return fresh;
}

/** A small file of the cloud's as text: null when it isn't there. Fetched into this Edit's cache, then let go. */
async function cloudText(app: App, key: string): Promise<string | null> {
  const dir = join(app.store.cacheDir(), "reads");
  await fs.promises.mkdir(dir, { recursive: true });
  const temp = join(dir, `${key.replace(/[^a-z0-9.-]+/giu, "_")}-${process.pid}-${Date.now()}`);
  try {
    await cloud.download(key, temp);
    return await fs.promises.readFile(temp, "utf8");
  } catch (error) {
    if (cloud.notThere(error)) return null;
    throw error;
  } finally {
    await fs.promises.rm(temp, { force: true });
  }
}

/** This machine's copy and the cloud's, the newer one by `savedAt` (as chat_sync.ts takes one): null when neither has it. */
async function newer(app: App, local: string, key: string, savedAt: (text: string) => number, id: string): Promise<{ text: string; from: From } | null> {
  const here = await fs.promises.readFile(local, "utf8").catch(() => null);
  let there: string | null = null;
  if (cloud.enabled() && validId(id)) {
    try {
      there = await cloudText(app, key);
    } catch (error) {
      // The cloud unreachable: this machine's copy, said in the log; none here either, said to the person.
      if (here === null) throw new ApiError(502, `the cloud's copy couldn't be read: ${diag.messageOf(error)}`);
      diag.warn("teaching", `reading ${key} from the cloud: ${diag.messageOf(error)}; this machine's copy is read`);
    }
  }
  if (here === null && there === null) return null;
  if (there !== null && (here === null || savedAt(there) > savedAt(here))) return { text: there, from: "cloud" };
  return { text: here!, from: "here" };
}

/** Where a project's chat would be when it isn't here or in the cloud: the machine editing it, else the ones holding its footage. */
async function whereItIs(app: App, row: HostProject): Promise<string> {
  if (row.locked_by !== null) return `it's on ${row.locked_by}, which is editing it`;
  const machines = await (await import("./footage_map.ts")).footageWhere(row.id, app.store.home).catch(() => []);
  if (machines.length > 0) return `it's on the machine that edited it: ${machines.map((one) => one.machine).join(" or ")} hold${machines.length === 1 ? "s" : ""} its footage`;
  return "it's only on the machine that made it";
}

/**
 * When a kept chat says it was saved, read off its end where agent.ts writes it (a 5 MB chat isn't parsed once
 * more for it, on the server's one thread); parsed whole only when it isn't there.
 */
export function chatSavedAt(text: string): number {
  const end = /"savedAt":\s*(\d+)\s*\}\s*$/u.exec(text.slice(-64));
  return end !== null ? Number(end[1]) : savedAtOf(text);
}


/** Parsed entries of one saved chat version. The file/cloud copy may be read again for freshness, but the big JSON body is parsed once. */
const parsedChats = new Map<string, ChatEntry[]>();

/** `text`'s entries, cached by its content (a chat is rewritten as a whole each time it's kept). */
async function entriesOfChat(project: string, from: From, text: string): Promise<ChatEntry[]> {
  const key = `${project}\0${from}\0${chatSavedAt(text)}\0${text.length}\0${Bun.hash(text).toString(16)}`;
  const kept = parsedChats.get(key);
  if (kept !== undefined) return kept;
  const entries = await entriesOf(text);
  parsedChats.set(key, entries);
  if (parsedChats.size > 30) parsedChats.delete(parsedChats.keys().next().value!);
  return entries;
}

/** A project's agent chat, read without loading it into the agent or opening the project. */
export async function readChat(app: App, id: string, orEmpty = false): Promise<{ project: HostProject; from: From; saved_ms: number | null; entries: ChatEntry[] }> {
  const project = await projectRow(app, id);
  const agents = app.agents as AgentPanel;
  // A turn under way here: the chat as it is now, the answer still being written included.
  const loaded = agents.chatLoaded?.(id) === true && agents.turn !== undefined ? agents.turn(id) : null;
  if (loaded?.running === true) return { project, from: "here", saved_ms: Date.now(), entries: [...(loaded.entries as readonly ChatEntry[])] };
  // Otherwise the newest copy, the one held in memory here only when nothing kept is newer. Dec 4, #97: `edit chat
  // zegcy` at 22:10 ended on "Agent: Item 4 is done: "AND THE…" now shows at 0:", half an answer from 20:38, with no
  // turn running; the chat held here was read as it was then, while the turn had gone on and its full report was in
  // the newer copy kept since (which `--json --since 1d` read once the held one was let go).
  const found = await newer(app, app.store.chatPath(id), chatKey(id), chatSavedAt, id);
  if (loaded !== null) {
    const held = loaded.entries as readonly (ChatEntry & { updated?: number })[];
    const heldAt = held.reduce((latest, one) => Math.max(latest, one.updated ?? one.at), 0);
    if (found === null || chatSavedAt(found.text) < heldAt) return { project, from: "here", saved_ms: heldAt || null, entries: [...held] };
  }
  if (found === null && project.here) {
    // The check reads a project fixed only from outside its chat as well (#105): no chat is none to read.
    if (orEmpty) return { project, from: "here", saved_ms: null, entries: [] };
    throw notFound(`${project.name}'s agent hasn't been asked anything yet`);
  }
  if (found === null) {
    const signedOut = !cloud.enabled() ? " (this machine isn't signed in, so the cloud's copy wasn't asked for: edit login)" : "";
    throw notFound(`${project.name}'s agent chat isn't in the cloud and isn't on this machine${signedOut}: ${await whereItIs(app, project)}`);
  }
  let entries: ChatEntry[];
  try {
    entries = await entriesOfChat(id, found.from, found.text);
  } catch (error) {
    throw new ApiError(500, `${project.name}'s agent chat (${found.from === "cloud" ? "the cloud's copy" : "this machine's"}) can't be read: ${diag.messageOf(error)}`);
  }
  return { project, from: found.from, saved_ms: chatSavedAt(found.text) || null, entries };
}

/** A project's teaching draft, the newer of this machine's and the cloud's (empty: none). */
export async function readDraft(app: App, id: string): Promise<draftOf.Draft> {
  const savedAt = (text: string) => {
    try {
      const at = (JSON.parse(text) as { savedAt?: unknown }).savedAt;
      return typeof at === "number" ? at : 0;
    } catch {
      return 0;
    }
  };
  const found = await newer(app, draftOf.pathOf(app.store, id), draftOf.draftKey(id), savedAt, id).catch(() => null);
  if (found === null) return { savedAt: 0, lessons: [], effects: [] };
  try {
    const given = JSON.parse(found.text) as Partial<draftOf.Draft>;
    return { savedAt: savedAt(found.text), lessons: Array.isArray(given.lessons) ? given.lessons : [], effects: Array.isArray(given.effects) ? given.effects : [] };
  } catch {
    return { savedAt: 0, lessons: [], effects: [] };
  }
}

// ---------------------------------------------------------------- what's taught

/** One lesson of a channel's lanes, as the library has it now. */
export interface Lesson {
  lane: agentLibrary.Lane;
  name: string;
  /** The channel's own, or its group's (every channel in it). */
  scope: "channel" | "group";
  /** A memory is always in mind; a part (it has a note) is read when needed. */
  kind: "memory" | "part";
  note: string | null;
  /** The version in use, and the newest. */
  version: number;
  latest: number;
  archived: boolean;
  /** A group's lesson the channel has its own of, by name: the channel's wins. */
  shadowed: boolean;
  /** Its last change (a save, a version brought back, put away), and who made it. */
  changed_ms: number;
  changed_by: string | null;
  /** The project (an edit or a script) its newest version was kept from (#42), when it was kept in one's chat. */
  changed_in: agentLibrary.KeptFrom | null;
  /** The person's words its version in use was kept with. */
  reason: string | null;
  text: string | null;
  key: string;
  /** True when the lesson is dormant (not loaded into agent turns), e.g. an obsolete removal lesson (#52). */
  dormant?: boolean;
  /** Removed tool names still referenced by this lesson (#52). */
  obsolete_tools?: string[];
}

/** One effect or sound of a channel's lanes. */
export interface Piece {
  lane: agentLibrary.Lane;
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
  changed_in: agentLibrary.KeptFrom | null;
  key: string;
}

/** A draft's item, with what the agent asked of it in the chat and what the person said next. */
export type DraftItem = (({ type: "lesson" } & draftOf.Lesson) | ({ type: "effect" } & draftOf.Effect)) & { question: { at: number; text: string; answer: string | null } | null };

export interface Taught {
  channel: { key: string; title: string; handle: string | null };
  group: { key: string; channels: { key: string; title: string }[] } | null;
  lessons: Lesson[];
  effects: Piece[];
  /** A project's pending draft (asked with `project`), null for none asked. */
  draft: { saved_ms: number; items: DraftItem[] } | null;
}

/** The channel's lessons, effects and sounds, its group's with them, put-away ones too; each lesson's words and reason read at once. */
export async function taughtTo(channelKey: string): Promise<Omit<Taught, "draft">> {
  // Read fresh, its group with it: what a person checks is what's there now.
  const [channel] = await Promise.all([channels.read(channelKey), channels.list(true)]);
  const groupKey = typeof channel.group === "string" && channel.group !== "" ? channel.group : (channels.groupOf(channel.key)?.key ?? null);
  const group = groupKey === null ? null : (channels.knownGroups().find((one) => one.key === groupKey) ?? channels.groupOf(channel.key));
  const scopeOf = (place: string | null): "channel" | "group" | null => {
    const lane = place === null ? null : agentLibrary.laneOf(place);
    if (lane === null) return null;
    return lane.channel === channel.key ? "channel" : lane.channel === groupKey ? "group" : null;
  };
  const [skills, templates, sounds] = await Promise.all((["skill", "template", "sound"] as const).map((kind) => agentLibrary.list(kind, true)));
  const mine = (item: agentLibrary.Item) => scopeOf(agentLibrary.ownPlaceOf(item.key)) !== null && !(item.kind === "skill" && (agentLibrary.isAddon(item.name) || item.name === agentLibrary.GLOBAL));
  const laneOfItem = (item: agentLibrary.Item) => agentLibrary.laneOf(agentLibrary.ownPlaceOf(item.key)!)!.lane;
  const scope = (item: agentLibrary.Item) => scopeOf(agentLibrary.ownPlaceOf(item.key))!;
  // A group's of a name the channel has its own of (not put away), in the same lane: the channel's wins.
  const own = new Set([...skills!, ...templates!, ...sounds!].filter((item) => mine(item) && scope(item) === "channel" && !item.archived).map((item) => `${item.kind} ${laneOfItem(item)} ${item.name}`));
  const shadowed = (item: agentLibrary.Item) => scope(item) === "group" && own.has(`${item.kind} ${laneOfItem(item)} ${item.name}`);
  const ownSkills = skills!.filter(mine);
  const read = await agentLibrary.eachAtOnce(ownSkills, async (item) => (await agentLibrary.current(item).catch(() => null)) ?? null);
  const lessons = ownSkills.map((item, at): Lesson => {
    const text = read[at]?.text ?? null;
    const obsolete = text === null ? [] : agentLibrary.obsoleteToolsIn(text);
    const dormant = text !== null && agentLibrary.isOldRemoval({ name: item.name, text });
    return {
      lane: laneOfItem(item),
      name: item.name,
      scope: scope(item),
      kind: item.note !== null && item.note !== "" ? "part" : "memory",
      note: item.note,
      version: item.current,
      latest: item.latest,
      archived: item.archived,
      shadowed: shadowed(item),
      changed_ms: item.at,
      changed_by: item.by?.name ?? null,
      changed_in: item.project ?? null,
      reason: read[at]?.reason ?? null,
      text,
      key: item.key,
      ...(dormant ? { dormant: true } : {}),
      ...(obsolete.length > 0 ? { obsolete_tools: obsolete } : {}),
    };
  });
  const effects = [...templates!, ...sounds!].filter(mine).map((item): Piece => ({
    lane: laneOfItem(item),
    kind: item.kind === "sound" ? "sound" : "effect",
    name: item.name,
    scope: scope(item),
    category: item.category,
    note: item.note,
    brief: item.brief,
    version: item.current,
    latest: item.latest,
    archived: item.archived,
    shadowed: shadowed(item),
    changed_ms: item.at,
    changed_by: item.by?.name ?? null,
    changed_in: item.project ?? null,
    key: item.key,
  }));
  const lanes = agentLibrary.LANES as readonly string[];
  const order = <T extends { lane: string; archived: boolean; name: string }>(a: T, b: T) => lanes.indexOf(b.lane) - lanes.indexOf(a.lane) || Number(a.archived) - Number(b.archived) || a.name.localeCompare(b.name);
  const titleOf = (key: string) => channels.knownChannels().find((one) => one.key === key)?.title ?? key;
  return {
    channel: { key: channel.key, title: channel.title, handle: channel.handle },
    group: group === null ? null : { key: group.key, channels: group.channels.map((key) => ({ key, title: titleOf(key) })) },
    lessons: lessons.sort(order),
    effects: effects.sort(order),
  };
}

/** The end-of-turn question an answer asks: its last paragraph with a question in it, else its last paragraph. */
const questionIn = (text: string): string => {
  const paragraphs = text.split(/\n\s*\n/u).map((one) => one.trim()).filter((one) => one !== "");
  return (paragraphs.filter((one) => one.includes("?")).at(-1) ?? paragraphs.at(-1) ?? "").slice(0, 800);
};

/**
 * A draft's items, each with what the agent asked of it: its turn's last answer after the draft_teaching that marked
 * it asked, and the person's next message after that (null: they haven't written since).
 */
export async function draftItems(given: draftOf.Draft, entries: readonly ChatEntry[]): Promise<DraftItem[]> {
  const calls = await teachingCalls(entries);
  const items: DraftItem[] = [...given.lessons.map((one) => ({ type: "lesson" as const, ...one, question: null })), ...given.effects.map((one) => ({ type: "effect" as const, ...one, question: null }))];
  for (const item of items) {
    if (item.asked !== true) continue;
    const marked = calls.filter((call) => call.tool === "draft_teaching" && names(call.args.asked).includes(item.name)).at(-1);
    if (marked === undefined) continue;
    const from = entries.findIndex((one) => one.id === marked.entry) + 1;
    // The turn's last answer: the agent's last words before the person's next message.
    let answer: ChatEntry | null = null;
    let next: ChatEntry | null = null;
    for (const one of entries.slice(from)) {
      if (one.kind === "user" && !edits(one)) {
        next = one;
        break;
      }
      if (one.kind === "assistant" && one.text.trim() !== "") answer = one;
    }
    if (answer !== null) item.question = { at: answer.at, text: questionIn(answer.text), answer: next === null ? null : next.text.trim().slice(0, 600) };
  }
  return items;
}

// ---------------------------------------------------------------- the check

/** What the check says of one instruction. */
export interface Finding {
  status: "taught" | "missing" | "clashes" | "awaiting" | "broader" | "overriding";
  /** The person's words. */
  instruction: string;
  /** When they said it, as the chat dates it. */
  said: string;
  /** The lesson it's taught in, clashes with, or overreaches in ("" for none). */
  lesson: string;
  /** The lesson's line it clashes or overreaches with, as written ("" when none, or the model's quote wasn't in it). */
  line: string;
  why: string;
}

const SCHEMA = {
  type: "object",
  properties: {
    findings: {
      type: "array",
      items: {
        type: "object",
        properties: {
          status: { type: "string", enum: ["taught", "missing", "clashes", "awaiting", "broader", "overriding"] },
          instruction: { type: "string" },
          said: { type: "string" },
          lesson: { type: "string" },
          line: { type: "string" },
          why: { type: "string" },
        },
        required: ["status", "instruction", "said", "lesson", "line", "why"],
      },
    },
  },
  required: ["findings"],
};

const SYSTEM =
  "You check whether what a person told a video team's AI editor in one project has been kept as its channel's teaching (the lessons every video of the channel is edited by). " +
  "You get the person's messages from the project's chat, oldest first (with the agent's question just before, when they answered one), what the agent kept, changed, drafted or refused from the chat, " +
  "the channel's edit lessons as they are now (memories always in mind; parts read when needed), its effects and sounds (put-away ones marked), its pending teaching draft with what was asked, " +
  "and (when on disk) THE PROJECT AS IT ENDED (what is actually on the edit's timeline now). " +
  "You also get the project's REVIEW NOTES (a reviewer's on its review link, or the team's own left in Edit), each with what was done for it, and the CHANGES MADE OUTSIDE THE CHAT by other agents (a shell's edit tool calls, an MCP client): " +
  "a note is the person's instruction as a message is, and those changes show how a note was carried out. A note asking for a default (\"make it a default\", \"always\", \"everywhere\", \"for all future projects\") holds beyond this video; a note about this video only does not. " +
  "A note done outside the chat and never kept as a lesson is missing like any other. " +
  "List each instruction that holds beyond this one video: said to always, never, from now on, for every video, to remember or teach; said yes to when the agent asked; or a taste the agent asked about and is still waiting on. " +
  "Never a fix for this video only (this clip, this name, this moment), and never a question or a thank-you. Several messages saying one thing are one instruction. " +
  "Before calling something clashes, check THE PROJECT AS IT ENDED: if the finished edit uses both looks in different parts (for example, boxed captions in the intro and a different subtitle look after the intro), they apply to different parts and are NOT a clash. " +
  "For each, a status: taught (a lesson says it: name that lesson); missing (nothing taught says it, and it isn't waiting on the person); " +
  "clashes (a lesson says otherwise, or a lesson still names an effect the person moved away from, or one that's put away or not in the library: name the lesson and quote its line exactly as written); " +
  "awaiting (the agent asked about it, or it's in the draft, and the person hasn't said yes or no). " +
  "Then check the lessons themselves against the person's words each was kept from: those words are a hard scope limit. broader (the lesson as it is now covers more moments, footage, text, sections, cases, channels, or the whole video than its quoted words permit; if they said the case intros, a lesson about the cases generally or all in-case subtitles is broader); " +
  "overriding (the lesson now rewrites, contradicts or widens what an earlier version of it or another lesson said, while its own quoted words do not explicitly permit that wider replacement; several lessons changed from one quoted note are suspect unless that note plainly applies to each). Explicit breadth in the quote (all, every, always, throughout, the whole video) is never broader, and a lesson faithful to it is not flagged. A quoted settled answer that plainly confirms the exact wider wording is permission for it. Where those words are not recorded, never flag broader or overriding for their absence. " +
  "For broader and overriding, instruction is the person's quoted words the lesson was kept from, lesson is the lesson now, line is the over-wide or overriding line in the lesson now, quoted exactly as written. " +
  'instruction: the person\'s words (a message\'s, a note\'s, or the quoted reason), short; said: its date as the chat, the note or the version gives it; lesson and line: "" when none; why: a few words.';

/** The model's ask, which tests replace. */
export const hooks = {
  parse: (text: string): unknown => JSON.parse(text),
  ask: async (prompt: string): Promise<Record<string, unknown>> => {
    const claude = await import("./writer/claude.ts");
    return claude.structured("sonnet", SYSTEM, SCHEMA, prompt, undefined, "Claude sonnet checking a project's instructions against what its channel is taught");
  },
};

/** The most of each part the check hands the model: each message, the chat, each lesson. */
const MESSAGE_MOST = 2_000;
const CHAT_MOST = 40_000;
const LESSON_MOST = 12_000;

const day = (ms: number) => new Date(ms).toISOString().slice(0, 16).replace("T", " ");
const cut = (text: string, most: number) => (text.length <= most ? text : `${text.slice(0, most)}… (${text.length - most} more characters)`);

/** Compact read-only summary of what a finished project actually has on its timeline, for `lessons check` (#52). */
export function projectSummaryOf(project: Project): string {
  const fps = fpsOf(project);
  const clock = (frames: number) => {
    const s = Math.max(0, Math.round(frames / fps));
    return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
  };
  const endFrame = project.clips.reduce((max, clip) => Math.max(max, clip.start + clip.duration), 0);
  const lines: string[] = [
    `Frame: ${project.settings.width}x${project.settings.height} @ ${fps}fps, length ${clock(endFrame)}${project.subtitle_look ? `, subtitle_look=${project.subtitle_look}` : ""}`,
  ];
  const markers = (project.markers ?? []).slice().sort((a, b) => a.frame - b.frame);
  if (markers.length > 0) {
    lines.push(`Markers: ${markers.slice(0, 20).map((m) => `${clock(m.frame)} ${m.name}`).join(" | ")}`);
  }
  // Summarize text/caption/subtitle looks in the intro vs after the intro so check doesn't flag different-part styles as clashes.
  const texts = project.clips.filter((clip): clip is TextClip => clip.type === "text");
  if (texts.length > 0) {
    const introMarker = markers.find((m) => /body|case\s*1|main|part\s*1|chapter/iu.test(m.name) && m.frame > 0);
    const introEnd = introMarker?.frame ?? Math.round(60 * fps);
    const describe = (clips: TextClip[]) => {
      if (clips.length === 0) return "none";
      const buckets = new Map<string, number>();
      for (const clip of clips) {
        const bg = clip.style.background != null && (clip.style.background.opacity ?? 1) > 0;
        const font = clip.style.font || "default";
        const key = `${bg ? "boxed" : "unboxed"} (${font})`;
        buckets.set(key, (buckets.get(key) ?? 0) + 1);
      }
      return [...buckets.entries()]
        .sort((a, b) => b[1] - a[1])
        .slice(0, 4)
        .map(([k, n]) => `${n} ${k}`)
        .join(", ");
    };
    const introTexts = texts.filter((clip) => clip.start < introEnd);
    const bodyTexts = texts.filter((clip) => clip.start >= introEnd);
    lines.push(`Text/captions before ${clock(introEnd)}: ${describe(introTexts)}`);
    lines.push(`Text/captions from ${clock(introEnd)} onward: ${describe(bodyTexts)}`);
  }
  const effects = [...new Set(project.media.map((m) => m.effect).filter((name): name is string => typeof name === "string" && name !== ""))];
  if (effects.length > 0) lines.push(`Effects on project: ${effects.slice(0, 30).join(", ")}${effects.length > 30 ? ` (+${effects.length - 30} more)` : ""}`);
  return lines.join("\n");
}

/** The most review notes and outside changes the check hands the model (the newest). */
const NOTES_MOST = 120;
const OUTSIDE_MOST = 150;

/** The newest `most` of `lines`, with a line saying how many earlier were left out. */
const newest = (lines: string[], most: number): string[] => (lines.length <= most ? lines : [`(${lines.length - most} earlier left out)`, ...lines.slice(-most)]);

/**
 * The project's review notes and the team's own in Edit, from `since` (written or fixed then), each with what was
 * done for it, oldest first: a line each, for the check (#105).
 */
export async function notesRead(app: App, id: string, since = 0): Promise<string[]> {
  const lines: { at: number; line: string }[] = [];
  for (const note of Object.values(reviews.read(app.store.home).notes)) {
    if (note.project !== id || note.parentId !== null || note.fromApp === true) continue;
    if (note.createdAt < since && (note.fix?.at ?? 0) < since) continue;
    const how = note.fix !== undefined ? `done: "${cut(note.fix.summary, 400)}"` : note.unfixed !== undefined ? `left open: ${cut(note.unfixed, 200)}` : note.status === "done" ? "done on the review" : "open";
    lines.push({ at: note.createdAt, line: `- [${day(note.createdAt)}] on the review, ${note.author}: "${cut(note.text.trim(), MESSAGE_MOST)}" — ${how}` });
  }
  if (cloud.enabled()) {
    try {
      for (const note of await editNotes.list(app, id)) {
        if (note.at < since && note.updatedAt < since) continue;
        const how = note.status === "done" && note.fix !== null ? `done: "${cut(note.fix.summary, 400)}"` : note.status === "left" ? `left open: ${cut(note.reason ?? "", 200)}` : "open";
        lines.push({ at: note.at, line: `- [${day(note.at)}] in Edit, ${note.by?.name ?? "the team"}: "${cut(note.text.trim(), MESSAGE_MOST)}" — ${how}` });
      }
    } catch (error) {
      diag.warn("teaching", `${id}: reading the team's notes for the check: ${diag.messageOf(error)}`);
    }
  }
  return newest(lines.sort((a, b) => a.at - b.at).map((one) => one.line), NOTES_MOST);
}

/** What other agents changed in the project outside Edit's chat (a shell's `edit tool`, an MCP client), from `since`: a line each (#105). */
export async function outsideRead(app: App, id: string, since = 0): Promise<string[]> {
  if (app.store.get(id) === null) return [];
  const outside = (await changes.changesSince(app, id, since)).filter((one) => one.by === "agent" && one.client !== undefined && one.client !== IN_APP.key);
  return newest(outside.map((one) => `- [${day(one.at)}] ${one.client}, ${one.tool ?? "a tool"}: ${cut(one.what, 200)}`), OUTSIDE_MOST);
}

/** How much lesson history the check hands the model: the newest few older versions of each active edit lesson, capped whole. */
const HISTORY_VERSIONS = 3;
const HISTORY_ENTRIES = 30;
const HISTORY_LESSON_MOST = 4_000;
const HISTORY_MOST = 24_000;

/**
 * What the active edit lessons said before, for `lessons check` (#119): their older versions with the person's words
 * each was kept from, so the model can tell a narrow rewrite that was confirmed from one note silently widening an
 * older rule. A version that can't be read is left out, never the whole check failed.
 */
export async function lessonHistory(lessons: readonly Lesson[]): Promise<string> {
  const active = lessons.filter((one) => one.lane === "edit" && !one.archived && !one.shadowed && one.dormant !== true && one.text !== null && one.version > 1);
  const read = await agentLibrary.eachAtOnce(active, async (lesson) => {
    try {
      const older = (await agentLibrary.versions(lesson.key, true)).filter((one) => one.n < lesson.version && typeof one.text === "string" && one.text.trim() !== "").slice(0, HISTORY_VERSIONS);
      return older.map((one) => ({ lesson, version: one }));
    } catch (error) {
      diag.warn("teaching", `reading ${lesson.name}'s older versions for the check: ${diag.messageOf(error)}`);
      return [];
    }
  });
  const entries = read.flat().sort((a, b) => b.version.at - a.version.at).slice(0, HISTORY_ENTRIES);
  if (entries.length === 0) return "(none)";
  let room = HISTORY_MOST;
  const lines: string[] = [];
  for (const { lesson, version } of entries) {
    const head = `--- ${lesson.name} v${version.n} [${day(version.at)}] (the person's words then: ${version.reason === null || version.reason.trim() === "" ? "not recorded" : cut(version.reason, 600)})`;
    const text = cut(version.text ?? "", Math.min(HISTORY_LESSON_MOST, Math.max(0, room - head.length)));
    lines.push(`${head}\n${text}`);
    room -= head.length + text.length;
    if (room <= 0) {
      if (lines.length < entries.length) lines.push(`(${entries.length - lines.length} older versions left out)`);
      break;
    }
  }
  return lines.join("\n\n");
}

/** What the check asks the model: the person's messages (newest kept when long), the teaching calls, the review notes and outside changes, the edit lessons, effects, draft, and project summary. */
export async function checkPrompt(entries: readonly ChatEntry[], taught: Omit<Taught, "draft">, draft: DraftItem[], since = 0, projectSummary?: string | null, round: { notes?: string[]; outside?: string[]; history?: string } = {}): Promise<string> {
  const pause = breather();
  // The person's messages, each with the agent's question it answered when the agent's last words before it asked one.
  const said: string[] = [];
  let lastAnswer: ChatEntry | null = null;
  for (const one of entries) {
    await pause();
    if (one.kind === "assistant" && one.text.trim() !== "") lastAnswer = one;
    if (one.kind !== "user" || edits(one) || one.text.trim() === "") continue;
    if (one.at >= since) {
      const asked = lastAnswer !== null && lastAnswer.text.includes("?") ? `  (the agent had asked: ${cut(questionIn(lastAnswer.text), 400)})\n` : "";
      said.push(`${asked}[${day(one.at)}] ${cut(one.text.trim(), MESSAGE_MOST)}`);
    }
    lastAnswer = null;
  }
  let room = CHAT_MOST;
  const kept: string[] = [];
  for (const one of said.reverse()) {
    if (room - one.length < 0 && kept.length > 0) {
      kept.push(`(${said.length - kept.length} earlier messages left out)`);
      break;
    }
    kept.push(one);
    room -= one.length;
  }
  const calls = (await teachingCalls(entries, since)).map((call) => `- [${day(call.at)}] ${call.tool} ${call.name} (${call.status}${call.in_batch ? ", in a batch" : ""}): ${cut(call.what, 300)}${call.result !== null && call.status === "failed" ? ` — refused: ${cut(call.result, 300)}` : ""}`);
  const lessons = taught.lessons.filter((one) => one.lane === "edit" && !one.archived && !one.shadowed && one.dormant !== true);
  const putAway = taught.lessons.filter((one) => one.lane === "edit" && one.archived).map((one) => one.name);
  const pieces = taught.effects.filter((one) => one.lane === "edit");
  return [
    `THE PERSON'S MESSAGES IN THE PROJECT'S CHAT, oldest first:\n${kept.reverse().join("\n\n") || "(none)"}`,
    `WHAT THE AGENT KEPT, CHANGED, DRAFTED OR WAS REFUSED FROM THE CHAT:\n${calls.join("\n") || "(nothing)"}`,
    `THE PROJECT'S REVIEW NOTES, oldest first, each with what was done for it:\n${round.notes?.join("\n") || "(none)"}`,
    `CHANGES MADE OUTSIDE THE CHAT by other agents, oldest first:\n${round.outside?.join("\n") || "(none)"}`,
    ...(projectSummary ? [`THE PROJECT AS IT ENDED (what is actually on the edit's timeline now):\n${projectSummary}`] : []),
    `WHAT THE ACTIVE EDIT LESSONS SAID BEFORE (older versions, newest first; use these to tell whether the version now overruled a narrower rule):\n${round.history ?? "(not read)"}`,
    `THE CHANNEL'S EDIT LESSONS NOW:\n${lessons.map((one) => `--- ${one.name} (${one.kind}${one.note ? `, read when: ${one.note}` : ""}${one.scope === "group" ? ", the group's" : ""})\n${cut(one.text ?? "", LESSON_MOST)}\n(kept from the person's words: ${one.reason === null || one.reason.trim() === "" ? "not recorded" : cut(one.reason, 600)})`).join("\n\n") || "(none)"}${putAway.length > 0 ? `\n\nLessons put away: ${putAway.join(", ")}` : ""}`,
    `ITS EFFECTS AND SOUNDS:\n${pieces.map((one) => `- ${one.kind} ${one.name}${one.archived ? " (PUT AWAY)" : ""}: ${one.note ?? ""}`).join("\n") || "(none)"}`,
    `ITS PENDING TEACHING DRAFT:\n${draft.map((one) => `- ${one.type} ${one.name}: ${one.type === "lesson" ? one.text : one.note} (said: ${one.said})${one.question === null ? (one.asked === true ? " — asked" : " — not asked yet") : ` — asked ${day(one.question.at)}: "${cut(one.question.text, 300)}"; the person's next message: ${one.question.answer === null ? "none yet" : `"${cut(one.question.answer, 300)}"`}`}`).join("\n") || "(empty)"}`,
  ].join("\n\n");
}

/** The model's findings kept as said: a lesson it names that isn't taught left unnamed, a line not in its lesson as written left out. */
export function keptFindings(answer: Record<string, unknown>, lessons: readonly Lesson[]): Finding[] {
  const given = Array.isArray(answer.findings) ? (answer.findings as unknown[]).map(record) : [];
  const statuses = new Set(["taught", "missing", "clashes", "awaiting", "broader", "overriding"]);
  return given.flatMap((one): Finding[] => {
    const status = typeof one.status === "string" && statuses.has(one.status) ? (one.status as Finding["status"]) : null;
    const instruction = words(one.instruction);
    if (status === null || instruction === null) return [];
    const lesson = lessons.find((each) => each.name === words(one.lesson));
    const line = lesson !== undefined && words(one.line) !== null && quotes(lesson.text ?? "", String(one.line)) ? String(one.line).trim() : "";
    return [{ status, instruction, said: words(one.said) ?? "", lesson: lesson?.name ?? "", line, why: words(one.why) ?? "" }];
  });
}

// ---------------------------------------------------------------- references to effects and sounds (#174)

const SLUG = /`([a-z0-9][a-z0-9-]{0,59})`|(?:effect|sound|template)\s+([a-z0-9][a-z0-9-]{0,59})|([a-z0-9][a-z0-9-]{0,59})\s+(?:effect|sound)/giu;
// A slug of several parts is how a coded effect is usually written in a lesson (`v1-file-viewer`). One part (`cut-in`)
// is too often ordinary prose to accuse it of being a library reference.
const LONG_SLUG = /(^|[^a-z0-9-])([a-z0-9]+(?:-[a-z0-9]+){2,})(?![a-z0-9-])/giu;

/**
 * Effect and sound references in active edit lessons that the channel's library can't honour. Names still in the
 * library are found wherever they appear (that catches prose such as `People pop-ups: v1-file-viewer.`); a name never
 * saved can't be known to be one from prose alone, so it is found where it's marked as one: in backticks, or beside
 * the word effect/sound/template. Intro sounds required by a lesson are checked as sounds too.
 */
export function missingEffectFindings(taught: Omit<Taught, "draft">): Finding[] {
  const pieces = taught.effects.filter((one) => one.lane === "edit");
  const out: Finding[] = [];
  const seen = new Set<string>();
  const add = (lesson: Lesson, name: string, line: string, why: string) => {
    const key = `${lesson.name}${name}${line}`;
    if (seen.has(key)) return;
    seen.add(key);
    out.push({ status: "clashes", instruction: line, said: day(lesson.changed_ms), lesson: lesson.name, line, why });
  };
  for (const lesson of taught.lessons) {
    if (lesson.lane !== "edit" || lesson.archived || lesson.shadowed || lesson.dormant === true || lesson.text === null) continue;
    const text = lesson.text;
    const named = new Set<string>();
    for (const match of text.matchAll(SLUG)) named.add((match[1] ?? match[2] ?? match[3] ?? "").toLowerCase());
    for (const match of text.matchAll(LONG_SLUG)) named.add((match[2] ?? "").toLowerCase());
    for (const piece of pieces) {
      if (new RegExp(`(^|[^a-z0-9-])${piece.name.replace(/[.*+?^${}()|[\]\\]/gu, "\\$&")}([^a-z0-9-]|$)`, "iu").test(text)) named.add(piece.name);
    }
    for (const sound of librarySoundNames(text)) named.add(sound);
    for (const name of named) {
      if (name === "") continue;
      const found = pieces.filter((one) => one.name === name);
      const usable = found.find((one) => !one.archived && !one.shadowed);
      if (usable !== undefined) continue;
      const line = text.split("\n").find((one) => one.toLowerCase().includes(name))?.trim() ?? text.trim();
      const archived = found.find((one) => one.archived);
      add(lesson, name, line, archived !== undefined ? `${name} is put away in this channel's library` : `${name} isn't in this channel's effects or sounds`);
    }
  }
  return out;
}

/** Sound names a lesson's `[requires-intro-sounds: …]` line asks for (kept dependency-light here). */
function librarySoundNames(text: string): string[] {
  const out: string[] = [];
  for (const match of text.matchAll(/^\[requires-intro-sounds:\s*([^\]]+)\]\s*$/gimu)) {
    for (const one of match[1]!.split(",")) {
      const name = one.trim().toLowerCase();
      if (name !== "" && !out.includes(name)) out.push(name);
    }
  }
  return out;
}

/** The lesson name `edit lessons add` gives a lesson when none is asked for: its first few words as a slug. */
export function lessonNameOf(text: string): string {
  const words = text.toLowerCase().replace(/[`*_#[\](){}.,;:!?"'’/\\]+/gu, " ").split(/\s+/u).filter((one) => /^[a-z0-9-]+$/u.test(one));
  const name = words.slice(0, 5).join("-").replace(/-+/gu, "-").replace(/^-|-$/gu, "").slice(0, 40).replace(/-$/u, "");
  if (name === "") throw bad("a lesson's name couldn't be made from its text: give name");
  return name;
}

// ---------------------------------------------------------------- routes

export function routes(router: Router<App>): void {
  router
    .get("/api/host/projects/{id}/chat", async ({ app, params, query }) => {
      const read = await readChat(app, params.id ?? "");
      const since = Number(query.get("since") ?? 0) || 0;
      const views = new Set((query.get("view") ?? "talk").split(","));
      return json({
        project: { id: read.project.id, short: read.project.short, name: read.project.name, channel: read.project.channel },
        from: read.from,
        saved_ms: read.saved_ms,
        ...(views.has("talk") ? { messages: await talk(read.entries, since) } : views.has("user") ? { messages: await messages(read.entries, true, since) } : {}),
        ...(views.has("teaching") ? { calls: await teachingCalls(read.entries, since) } : {}),
        ...(views.has("entries") ? { entries: read.entries.filter((one) => one.at >= since) } : {}),
      });
    })
    .get("/api/host/lessons/{channel}", async ({ app, params, query }) => {
      const taught = await taughtTo(params.channel ?? "");
      const project = query.get("project");
      if (project === null || project === "") return json({ ...taught, draft: null });
      const [given, chat] = await Promise.all([readDraft(app, project), readChat(app, project).catch(() => null)]);
      return json({ ...taught, draft: { saved_ms: given.savedAt, items: await draftItems(given, chat?.entries ?? []) } });
    })
    .post("/api/host/projects/{id}/lessons/check", async (context) => {
      const { app, params } = context;
      // No body, `null` or one that isn't JSON: the whole chat.
      const given = (await readJson<{ since?: unknown } | null>(context).catch(() => null)) ?? {};
      const since = typeof given.since === "number" && given.since > 0 ? given.since : 0;
      const chat = await readChat(app, params.id ?? "", true);
      if (chat.project.channel === null) throw bad(`${chat.project.name} isn't a channel's project, so nothing it was told is kept as teaching`);
      const [taught, draft, notes, outside] = await Promise.all([taughtTo(chat.project.channel), readDraft(app, chat.project.id), notesRead(app, chat.project.id, since), outsideRead(app, chat.project.id, since)]);
      const [items, history] = await Promise.all([draftItems(draft, chat.entries), lessonHistory(taught.lessons)]);
      const live = app.store.get(chat.project.id);
      const summary = live === null ? null : projectSummaryOf(live.project);
      const answer = await hooks.ask(await checkPrompt(chat.entries, taught, items, since, summary, { notes, outside, history }));
      const references = missingEffectFindings(taught);
      const model = keptFindings(answer, taught.lessons.filter((one) => one.lane === "edit")).filter((one) => !references.some((found) => found.lesson === one.lesson && found.line === one.line));
      return json({ project: { id: chat.project.id, short: chat.project.short, name: chat.project.name }, channel: taught.channel, from: chat.from, findings: [...references, ...model] });
    })
    // A channel without a project: the check is the deterministic part alone (references to effects and sounds the
    // library can't honour); there is no chat or review round for a model to read.
    .post("/api/host/lessons/{channel}/check", async ({ params }) => {
      const taught = await taughtTo(params.channel ?? "");
      return json({ project: null, channel: taught.channel, from: "here", findings: missingEffectFindings(taught) });
    })
    // `edit lessons add`: one line of teaching for a channel's edit lane, no project and no tool JSON (#188). It goes
    // through the lane's own remember so its scope and clash checks are the agent's exactly.
    .post("/api/host/lessons/{channel}", async (context) => {
      const { app, params } = context;
      const given = (await readJson<Record<string, unknown>>(context).catch(() => null)) ?? {};
      const text = typeof given.text === "string" ? given.text.trim() : "";
      if (text === "") throw bad("text is required: the lesson");
      const explicit = typeof given.name === "string" && given.name.trim() !== "";
      const name = explicit ? String(given.name).trim() : lessonNameOf(text);
      if (!explicit && (await taughtTo(params.channel ?? "")).lessons.some((one) => one.name === name && !one.archived)) throw bad(`${name} is already a lesson of this channel: give name to choose another, or change that one`);
      const args = { skill: name, text, reason: typeof given.reason === "string" && given.reason.trim() !== "" ? given.reason.trim() : text, ...(typeof given.note === "string" && given.note.trim() !== "" ? { note: given.note.trim() } : {}), ...(given.for !== undefined ? { for: given.for } : {}) };
      const { rememberEditLesson } = await import("./effect_tools.ts");
      const content = await rememberEditLesson({ app, args, projectId: "", channel: params.channel ?? "" });
      const said = content.map((one) => one.type === "text" ? one.text : "").join("\n").trim();
      return json({ channel: params.channel, name, said });
    });
}
