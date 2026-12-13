// Edit's built-in agent: the user's own Claude Code (`claude.ts`: their
// `claude` through Anthropic's Agent SDK, on their own sign-in). Codex was a
// second provider until Nov 4, off since the Oct 20 A/B Opus won (Sphe:
// "remove Codex").
//
// Edit's MCP server is injected per conversation (`/mcp?project=<id>`), so a
// chat can only touch its own project, with its tools pre-approved; no other
// tools, settings or MCP servers of the user's are loaded: the agent edits
// through Edit's tools and nothing else.
//
// `ask` is the one-off question other packages use (speakers.ts names voices
// with it): no chat, no tools.
//
// Each turn is a job of trace.ts's (`edit timeline <turn id>`, Dec 2): each model call under it (its model, tokens
// read, cached and written, its time), each compaction, and each tool call (mcp/index.ts, with what it waited on:
// renders, an export), its spend at the end; under the `edit do` task that asked for it when one did.

import * as localPreviews from "./local_previews.ts";
import { EDIT_EVENT } from "./edit_event.ts";
import * as fs from "node:fs";
import * as os from "node:os";

import { attachedText, pictures as attachedPictures, savedAttached, type Attached, type Picture } from "./chat_attachments.ts";
import { CHAT_PICTURES, chatPictureAddress, inlinePictures } from "./chat_pictures.ts";
import * as background from "./background.ts";
import * as claude from "./claude.ts";
import { readExportFolder } from "./export_folder.ts";
import { busyModel, ClaudeSupport, type SupportAction, type SupportStatus } from "./claude_support.ts";
import * as diag from "./diag.ts";
import * as jobs from "./jobs.ts";
import * as projectPause from "./project_pause.ts";
import * as reviewGuard from "./review_guard.ts";
import { nowMs, writeAtomic } from "./files.ts";
import { crashed, isBug } from "./guard.ts";
import * as agentLibrary from "./agent_library.ts";
import * as channels from "./channels.ts";
import * as addons from "./addons.ts";
import * as addonTools from "./addon_tools.ts";
import * as effects from "./effects.ts";
import { join, withExtension } from "./paths.ts";
import { rateText } from "./project.ts";
import { compareStrings, takeChars, charCount } from "./rust.ts";
import { nameOf, projectModel } from "@edit/types/models";

import * as agentModels from "./agent_models.ts";
import * as claudeUsage from "./claude_usage.ts";
import * as modelChoice from "./model_choice.ts";
import * as notices from "./notices.ts";
import * as planLimit from "./plan_limit.ts";
import * as seams from "./seams.ts";
import { stableStringify } from "./stable.ts";
import type { Project } from "./model.ts";
import type { Store } from "./store.ts";
import * as toolChanges from "./tool_changes.ts";
import * as trace from "./trace.ts";
import { DRAFT_RULE, keepRule, keepsAnswer } from "./teaching.ts";
import * as teachingDraft from "./teaching_draft.ts";
import * as editNotes from "./edit_notes.ts";

type Json = unknown;

/** Where a chat's conversation runs: the user's Claude Code (a chat saved from the Codex days has none, and starts a new one). */
export type Provider = "claude";

/** How long a cached model list is trusted before a background refresh. */
const MODELS_TTL_MS = 24 * 3600 * 1000;

export interface Entry {
  id: string;
  /** "user", "assistant", "tool", "error", "thinking", or "note" (a line of Edit's own, `note`). */
  kind: string;
  text: string;
  tool?: string;
  status?: string;
  /** Full tool arguments / error, shown when a tool row is expanded. */
  detail?: string;
  /** When it appeared and last changed (ms), for "Worked for 12s". */
  at: number;
  updated: number;
  /** A person's message: the files attached to it (chat_attachments.ts). */
  attachments?: Attached[];
  /** A person's message: the id its page sent it with, so a send repeated (its answer lost) is told as the same one (media_tools.ts). */
  sendId?: string;
  /** "edit": a turn Edit started on a background event (edit_event.ts), shown as Edit's own, not the person's. */
  by?: "edit";
  /** A teaching call's answer (teaching.ts `keepsAnswer`), as the tool gave it: what `edit chat --teaching` says it did. */
  result?: string;
}

/**
 * A message the person sent while an edit chat's turn ran (Sphe, Nov 11:
 * "if the agent is still running… it gets queued up and you can cancel it or
 * then be able to click steer"): kept with the chat on the server, so leaving
 * the page or closing the editor changes nothing, and sent by the server as the
 * next turn when this one ends (`sendQueued`), or now by Steer (`steer`).
 */
export interface Queued {
  id: string;
  text: string;
  /** When it was sent (ms). */
  at: number;
  /** The editor's frame when it was written: what's there is read to the agent when it goes (`agentHooks.messageContext`). */
  playhead: number | null;
  attachments?: Attached[];
  /** A caller that named them (the teaching loop); the panel names neither. */
  model?: string;
  effort?: string;
  /** The id its page sent it with (`Entry.sendId`). */
  sendId?: string;
  /** `edit do --budget`: its turn stops once it has spent this many US dollars (the turn after it has the usual limits). */
  budget?: number;
}

/** A queued message as it's saved and sent: its fields in order, the empty options left out. */
function queuedJson(item: Queued): Record<string, unknown> {
  const out: Record<string, unknown> = { id: item.id, text: item.text, at: item.at, playhead: item.playhead };
  if (item.attachments !== undefined) out.attachments = item.attachments;
  if (item.model !== undefined) out.model = item.model;
  if (item.effort !== undefined) out.effort = item.effort;
  if (item.sendId !== undefined) out.send_id = item.sendId;
  if (item.budget !== undefined) out.budget_usd = item.budget;
  return out;
}

/** A saved chat's queue: what can't be read is left out (it never refuses the chat). */
function readQueue(value: unknown): Queued[] {
  if (!Array.isArray(value)) return [];
  return value.flatMap((one: unknown): Queued[] => {
    if (typeof one !== "object" || one === null) return [];
    const given = one as Record<string, unknown>;
    if (typeof given.id !== "string" || typeof given.text !== "string") return [];
    const attachments = savedAttached(given.attachments);
    return [
      {
        id: given.id,
        text: given.text,
        at: typeof given.at === "number" ? given.at : 0,
        playhead: typeof given.playhead === "number" && Number.isFinite(given.playhead) ? given.playhead : null,
        ...(attachments === undefined ? {} : { attachments }),
        ...(typeof given.model === "string" ? { model: given.model } : {}),
        ...(typeof given.effort === "string" ? { effort: given.effort } : {}),
        ...(typeof given.send_id === "string" ? { sendId: given.send_id } : {}),
        ...(typeof given.budget_usd === "number" && Number.isFinite(given.budget_usd) && given.budget_usd > 0 ? { budget: given.budget_usd } : {}),
      },
    ];
  });
}

/** A project's chat: what's saved (thread, model, effort, entries) and the running turn's state. */
export interface Chat {
  /** The provider the conversation (`thread`) belongs to; null for one Claude Code can't resume. */
  provider: Provider | null;
  thread: string | null;
  model: string | null;
  effort: string | null;
  entries: Entry[];
  running: boolean;
  /** When the running turn started, to time it. */
  started: number | null;
  /** Turns restarted in a row after the model was at capacity. */
  retries: number;
  /** The user pressed stop: nothing restarts on its own until they send again. */
  halted: boolean;
  /** Identifies this work so retries cannot revive an old turn. */
  generation: number;
  /** When the running turn last heard from its agent (`timing.now()`), to end one that stopped answering. */
  heard: number;
  /** Edit ended the running turn itself (stopped, stalled, quitting): what it says after is ignored. */
  dropped: boolean;
  /** The tools the Claude session last saw (tool_changes.ts): a resumed one is told what changed since. */
  tools: toolChanges.ToolSchema | null;
  /** The person's messages waiting for the running turn to end, in order. */
  queue: Queued[];
  /** The running turn's budget in US dollars (its message's `budget`, kept through its retries), null: the usual limits. */
  budget: number | null;
}

export interface Model {
  id: string;
  name: string;
  description: string;
  default_effort: string;
  efforts: string[];
  is_default: boolean;
}

function freshChat(): Chat {
  return {
    provider: null,
    thread: null,
    model: null,
    effort: null,
    entries: [],
    running: false,
    started: null,
    retries: 0,
    halted: false,
    generation: 0,
    heard: 0,
    dropped: false,
    tools: null,
    queue: [],
    budget: null,
  };
}

let entries = 0;

/** A new entry's id: "error-<ms>-<n>" (two in one millisecond, a stall then a quit, mustn't be one entry). */
function newId(kind: string): string {
  entries += 1;
  return `${kind}-${nowMs()}-${entries}`;
}

function entry(fields: Partial<Entry> & { id: string; kind: string }): Entry {
  return { text: "", at: 0, updated: 0, ...fields };
}

/** An entry as serde writes it: its fields in order, the empty options left out. */
function entryJson(item: Entry): Record<string, unknown> {
  const out: Record<string, unknown> = { id: item.id, kind: item.kind, text: item.text };
  if (item.tool !== undefined) out.tool = item.tool;
  if (item.status !== undefined) out.status = item.status;
  if (item.detail !== undefined) out.detail = item.detail;
  if (item.attachments !== undefined) out.attachments = item.attachments;
  if (item.sendId !== undefined) out.send_id = item.sendId;
  if (item.by !== undefined) out.by = item.by;
  if (item.result !== undefined) out.result = item.result;
  out.at = item.at;
  out.updated = item.updated;
  return out;
}

/** A message waiting for Claude: for a sign-in, or (`until`, ms) the plan's reset. */
interface Pending {
  text: string;
  /** The person's message it answers: one sent since takes its place. */
  user: string;
  model: string | null;
  effort: string | null;
  /** The turn had done work: it goes as a carry-on. */
  continued: boolean;
  retried: boolean;
  until?: number;
}

/** The chat's words for a message held for the plan's reset ("… until 11:51 PM. Your message goes then."). */
const PLAN_HELD = "Your Claude plan is used up until";

function authFailure(item: Entry): boolean {
  return item.kind === "error" && (claude.signInProblem(item.text) || item.text === claude.SIGN_IN_AGAIN || /^Claude (needs to sign in again|still rejected its sign-in)/u.test(item.text));
}

/** A `json!` value as Rust sent it out: keys sorted. */
function sorted<T>(value: T): T {
  return JSON.parse(stableStringify(value)) as T;
}

/**
 * How long a "ready" status is answered from memory: checking runs Claude
 * Code (a Node start-up), and the panel and the setup card ask on every
 * project opened. Not-ready is never kept, so a fresh sign-in shows at once.
 */
export const READY_FOR_MS = 300_000;

/** `cached` when it's still fresh at `now`. */
export function stillReady(cached: [number, Json] | null, now: number): Json | null {
  if (cached === null) return null;
  return now - cached[0] < READY_FOR_MS ? cached[1] : null;
}

/** How time passes and work waits (tests move them). */
export const timing = {
  now: () => performance.now(),
  sleep: (ms: number) => Bun.sleep(ms),
  /** Runs `work` after `ms`. */
  later: (ms: number, work: () => void) => later(ms, work),
};

/** How long a stopped turn may take to end before Edit ends it itself (an interrupt lost, a process hung). */
export const STOP_GRACE_MS = 15_000;

/**
 * How long a turn may go without a word from its agent before it's ended.
 * A tool call gives up after 15 minutes (`MCP_TOOL_TIMEOUT`) and a model
 * streams as it thinks, so a turn silent
 * for longer is stuck: without this the panel said "working" for good.
 */
export const STALL_MS = 25 * 60_000;

/** How often running turns are looked at for a stall. */
const WATCH_EVERY_MS = 60_000;

/** Runs `work` after `ms` without holding the process open. */
function later(ms: number, work: () => void): void {
  const timer = setTimeout(() => {
    try {
      work();
    } catch (error) {
      if (isBug(error)) crashed("the agent's timer", error);
      else diag.warn("agent", diag.messageOf(error));
    }
  }, ms);
  timer.unref?.();
}

/** Whether the chat's turn `generation` is still the one running, not stopped or ended by Edit. */
function stillOn(chat: Chat, generation: number): boolean {
  return chat.generation === generation && chat.running && !chat.halted && !chat.dropped;
}

/** The first words of a turn that starts a new Claude Code conversation because the last one can't go on (its session gone, or refused). */
const SESSION_GONE = "(Edit, automatically) The earlier conversation couldn't be picked up again, so this is a new one: get_edit_context shows what's already done.";

/** The most of the earlier chat a new conversation is told (characters), so a recap never makes one too long itself. */
const RECAP_CHARS = 6000;
/** The most of any one message in it (characters). */
const RECAP_MESSAGE_CHARS = 600;

/**
 * What was said before the turn now starting (Dec 5, #104): on Dec 4 at 18:07
 * two projects' agents lost their Claude Code conversations ("Claude Code no
 * longer has the conversation; starting a new one") and started again with
 * the timeline alone, reading history and measuring watermarks again; a
 * project opened on another Mac does the same on its first turn there, since
 * that Mac's Claude Code never had the conversation. Edit keeps the chat, so
 * the new conversation is told it: the person's messages and the agent's
 * answers, the tools it ran between them, newest kept first up to RECAP_CHARS.
 * Empty when there was nothing before.
 */
export function recapOf(entries: readonly Entry[]): string {
  let current = entries.length;
  while (current > 0 && entries[current - 1]!.kind !== "user") current--;
  const before = entries.slice(0, Math.max(current - 1, 0));
  const lines: string[] = [];
  let tools = new Map<string, number>();
  const ran = () => {
    if (tools.size > 0) lines.push(`(you ran ${[...tools].map(([name, times]) => (times > 1 ? `${name} ×${times}` : name)).join(", ")})`);
    tools = new Map();
  };
  for (const one of before) {
    if (one.kind === "tool" && one.tool !== undefined) tools.set(one.tool, (tools.get(one.tool) ?? 0) + 1);
    if ((one.kind !== "user" && one.kind !== "assistant") || one.text.trim() === "") continue;
    ran();
    const text = one.text.replace(/\s+/gu, " ").trim();
    const said = charCount(text) > RECAP_MESSAGE_CHARS ? `${takeChars(text, RECAP_MESSAGE_CHARS)}…` : text;
    lines.push(`${one.kind === "assistant" ? "You" : one.by === "edit" ? "Edit" : "Me"}: ${said}`);
  }
  ran();
  const kept: string[] = [];
  let used = 0;
  for (const line of lines.toReversed()) {
    if (used + charCount(line) > RECAP_CHARS) {
      kept.push("(earlier turns left out)");
      break;
    }
    kept.push(line);
    used += charCount(line) + 1;
  }
  return kept.toReversed().join("\n");
}

/**
 * A compact project handoff for a new conversation (#104): where the timeline stands, so a cloud handoff or a lost
 * Claude session doesn't begin blind and redo measurements already made. Keep it small; get_edit_context has the detail.
 */
export function handoffBrief(project: Project | null): string {
  // A project with nothing in it yet: nothing to brief, and the agent starts from the person's message alone.
  if (project === null || (project.clips.length === 0 && project.media.length === 0 && (project.script?.blocks.length ?? 0) === 0)) return "";
  const fps = project.settings.fps;
  const end = project.clips.reduce((furthest, clip) => Math.max(furthest, clip.start + clip.duration), 0);
  const comments = (project.script?.blocks ?? []).flatMap((block) => block.comments ?? []);
  const lines = [
    `Project “${project.name}”: timeline ${Math.round((end / fps) * 10) / 10} s, ${project.clips.length} clips on ${project.tracks.length} tracks, ${project.media.length} media.`,
    ...(project.script === undefined ? [] : [`Script: ${project.script.blocks.length} blocks${comments.length === 0 ? "" : `, ${comments.length} comments`}.${comments.length === 0 ? "" : ` Notes: ${comments.slice(0, 3).map((comment) => takeChars(comment.text.replace(/\s+/gu, " ").trim(), 120)).join(" · ")}`}`]),
    "Read get_edit_context before measuring or changing anything; treat its tracks, media, script blocks, comments and audit issues as already established, not work to redo.",
  ];
  return lines.join("\n");
}

/** A new conversation's first message: why it's new, the handoff and what was said before (`recapOf`), then the person's message. */
export function freshPrompt(entries: readonly Entry[], text: string, brief = ""): string {
  const recap = recapOf(entries);
  const before = [brief === "" ? "" : `Where the edit stands now:\n${brief}`, recap === "" ? "" : `What was said before, oldest first:\n\n${recap}`].filter((part) => part !== "").join("\n\n");
  return before === "" ? `${SESSION_GONE} My message:\n\n${text}` : `${SESSION_GONE} ${before}\n\nMy message:\n\n${text}`;
}

/**
 * A resumed conversation Claude refuses before its first model call: too long
 * for the model, a picture in it the API won't take, a request it calls
 * invalid. Resumed every turn, it failed every turn, and the agent couldn't
 * run to call new_chat: the turn starts a new one instead (`fresh`).
 */
export function stuckConversation(error: string): boolean {
  return /prompt is too long|invalid_request_error|request_too_large|request too large|could not process image|\bimage\b[^.]{0,120}\b(exceeds|too large|too big|dimensions)/i.test(error);
}

/** Said in a turn's chat when the last run's turn won't be carried on (Edit away too long, or cut short too often). */
export const TURN_LOST = "Edit closed during this turn: send a message to carry on.";

/** How many times one message is held for the plan's reset before it's left to the person. */
const MAX_PLAN_HOLDS = 3;
/** A message held for the plan's reset and read back at start goes no sooner than this (the sign-in and the cloud come back first). */
const PLAN_AFTER_START_MS = 30_000;

/** Edit back this soon after it last noted a turn (jobs.json kind `turn`) was a restart: it carries on. */
export const RESUME_WITHIN_MS = jobs.TURN_RESUME_MS;
/** How long after a turn ends the person is told, so any queued turn can start first. */
const SETTLE_MS = 3_000;

export const agentHooks = {
  /** Before a turn: the edit's script comments brought up to its script (script_sync.catchUpComments). */
  beforeTurn: async (_project: string): Promise<void> => {},
  /** What a queued message carries when it goes (media_tools.messageContext): what's at its playhead now, and the team's queued notes. */
  messageContext: async (_project: string, _playhead: number | null): Promise<string> => "",
};

/**
 * A sub-agent's chat is keyed by its project and its name (`<project>~review`):
 * its own conversation and session on the same project, shown in the main chat
 * as a card that opens it (the user, Nov 1: "launch it as a sub agent… we can
 * click into the sub agent to view it and go back to the main thread").
 */
export const SUB = "~";
/** The project a chat key belongs to. */
export const projectOf = (key: string): string => key.split(SUB)[0]!;
/** A sub-agent's chat key, `name` lowercase letters. */
export function subKey(project: string, name: string): string {
  if (!/^[a-z]+$/u.test(name)) throw new Error("a sub-agent's name is lowercase letters");
  return `${project}${SUB}${name}`;
}
/** Where the person's last message is in a chat's entries (-1 when there's none): Edit's own "(Edit, automatically)" ones don't count. */
function lastAsked(entries: readonly Entry[]): number {
  for (let index = entries.length - 1; index >= 0; index--) {
    const item = entries[index]!;
    // A turn Edit started itself (the end-of-turn check's fix: `by` edit) carries on the person's message, never one of its own.
    if (item.kind === "user" && item.by !== "edit" && !item.text.startsWith("(Edit, automatically)")) return index;
  }
  return -1;
}

/** The chat's words while Edit waits out a busy model ("… Trying again in 20 s (1 of 3)."), Claude's own kept as the line's detail. */
const BUSY_RETRY = "Claude is busy.";

/** The turn that carries on one a restart cut short. */
const RESUMED =
  "(Edit, automatically) Edit restarted while you were working, which cut your last turn off; your last tool call may not have finished. Carry on from where you stopped: get_edit_context shows what's already done; then finish the task.";

/** A mutex for async work (one turn of a chat at a time). */
class Lock {
  private tail: Promise<void> = Promise.resolve();

  async acquire(): Promise<() => void> {
    let release!: () => void;
    const next = new Promise<void>((resolve) => {
      release = resolve;
    });
    const before = this.tail;
    this.tail = before.then(() => next);
    await before;
    return release;
  }
}

/**
 * What the chat says when Claude refused its sign-in: the first time Edit opens Claude's sign-in by itself; the second,
 * it's the person's, with what the page offers for it (the "Sign in to Claude" line, ClaudeSetupCard). It said "choose
 * Check Claude", a button the page no longer has. Either way the message goes on by itself once Claude is signed in.
 */
export function signInLine(retried: boolean): string {
  return retried
    ? "Claude still rejected its sign-in. Your message is saved: sign in to Claude again (Sign in, on the line about Claude) and it goes on by itself."
    : "Claude needs to sign in again. Your message is saved and will continue after sign-in.";
}

export class Agents implements seams.AgentPanel {
  /**
   * Remote updates (and the dev server's restarts) wait for all agent turns to finish, a cut one still to carry on
   * included: for up to 20 s after a restart (serve.ts waits for sign-in) it is only listed in jobs.json, and a restart
   * then cut it again (Nov 6).
   */
  hasRunningTurns(): boolean {
    return [...this.chats.values()].some((chat) => chat.running) || this.queued.size > 0 || this.retrying.size > 0 || this.carryingOn();
  }

  /** Whether a chat's turn is running, or Edit's own next one in it is about to start (a follow-up, the fresh-eyes pass, a retry after a busy model). */
  private pending(key: string): boolean {
    return this.chats.get(key)?.running === true || this.queued.has(key) || this.retrying.has(key);
  }

  private carryingOn(): boolean {
    return jobs.list(this.home(), "turn").some((job) => jobs.live(job) && !this.noted.has(job.key) && nowMs() - job.updated_ms <= RESUME_WITHIN_MS);
  }

  private home(): string | null {
    return (this.store as { home?: string }).home ?? null;
  }

  /** A chat's turn in jobs.json. */
  private turnKey(chat: string): string {
    const project = projectOf(chat);
    return jobs.keyOf("turn", project, chat === project ? "" : chat);
  }

  /** The budget (US dollars) of `project`'s turn running now, else of its next queued message; undefined: the usual limits. */
  budgetOf(project: string): number | undefined {
    const chat = this.chats.get(project);
    if (chat === undefined) return undefined;
    return (chat.running ? chat.budget : chat.queue[0]?.budget) ?? undefined;
  }

  /** The projects whose agent turn is running now. */
  runningProjects(): string[] {
    return [...new Set([...this.chats.entries()].flatMap(([project, chat]) => (chat.running ? [projectOf(project)] : [])))];
  }
  readonly claudeSupport: ClaudeSupport;
  /** Told each time a chat is saved (app.ts mirrors it to the cloud, chat_sync.ts). */
  onChatSaved: ((project: string) => void) | null = null;

  /** Whether a project's chat has been loaded here (a cloud copy must not land over it). */
  chatLoaded(project: string): boolean {
    return this.chats.has(project);
  }
  /**
   * Messages waiting for Claude (a sign-in, or the plan's reset at `until`): they survive app restarts, but never
   * Stop, New Chat or a newer message.
   */
  private authPending = new Map<string, Pending>();
  private authRetried = new Set<string>();
  /** How many times each chat's message was held for the plan's reset (`holdForPlan`), until the person sends another. */
  private planHolds = new Map<string, number>();
  private queued = new Set<string>();
  /** Chats waiting to try a turn again after a busy model (`turnEnded`). */
  private retrying = new Set<string>();
  /** Chats whose turn is being stopped to send a queued message in its place (`steer`): the stop isn't said in the chat. */
  private steering = new Set<string>();
  /** Waiting for a chat's running turn to end (`untilEnded`). */
  private ending = new Map<string, (() => void)[]>();
  /** Each project's message the person was last told about, and how it went (`settled`), so one outcome is one notice. */
  private noticed = new Map<string, string>();
  /** Projects whose chat goes when their turn ends (`new_chat`). */
  private resetAfter = new Set<string>();
  private dir: string;
  private chats = new Map<string, Chat>();
  private sending = new Map<string, Lock>();
  private nextGeneration = 1;
  /** The last "ready" status and when it was found (see `status`). */
  private ready: [number, Json] | null = null;
  /** Claude Code's models, cached a day (`<home>/agent/claude-models.json`). */
  private claudeCatalog: { fetched_ms: number; models: claude.ModelInfo[] } | null = null;
  /** Each project's running Claude query, to stop it. */
  private claudeQueries = new Map<string, claude.Query>();
  /** Each chat's turn running now, as a job in the timings (trace.ts): ended with the turn (`finish`). */
  private turnSpans = new Map<string, trace.Span>();
  /** Looks for stalled turns while any runs. */
  private watchdog: ReturnType<typeof setInterval> | null = null;
  /** Edit is quitting: the turns it ends stay listed as running (jobs.json kind `turn`). */
  private quitting = false;
  /** The turn jobs this run listed (and so may cross off). */
  private noted = new Set<string>();
  /** The SDK's `query`, the user's `claude` and its model list (tests put stand-ins here). */
  claudeQuery: (params: { prompt: string | AsyncIterable<claude.UserMessage>; options: claude.Options }) => Promise<claude.Query> = async (params) =>
    (await claude.sdk()).query(params);
  findClaude: () => Promise<string | null> = () => claude.findClaude();
  listClaudeModels: (binary: string, workspace: string) => Promise<claude.ModelInfo[]> = (binary, workspace) =>
    claude.listModels(binary, workspace);

  constructor(
    private store: Store,
    home: string,
    private port: number,
  ) {
    this.dir = join(home, "agent");
    agentModels.use(this.dir);
    claudeUsage.use(home);
    modelChoice.use(home);
    // A project a person paused stays paused across a restart (#134).
    projectPause.load(this.home());
    // A turn the last run left, cut short by restarts too often to be carried on: its chat says so.
    const data = this.home();
    if (data !== null) jobs.whenGivenUp(data, "turn", (job) => this.turnLost(chatOfJob(job)));
    this.claudeSupport = new ClaudeSupport(home, () => this.resumeAfterClaudeLogin(), () => {
      this.ready = null;
      this.emit("", { event: "claude", support: this.claudeSupport.status() });
    });
    try {
      fs.mkdirSync(this.dir, { recursive: true });
    } catch {
      // Saving says so when it fails.
    }
    try {
      const saved: unknown = JSON.parse(fs.readFileSync(join(this.dir, "claude-pending.json"), "utf8"));
      if (Array.isArray(saved)) for (const [project, pending] of saved) {
        if (typeof project === "string" && typeof pending?.text === "string" && typeof pending?.user === "string") this.authPending.set(project, pending);
      }
    } catch { /* No message waiting for sign-in. */ }
    // Held for the plan's reset: it goes then, or soon after this start when the reset has passed.
    for (const [project, pending] of this.authPending) {
      if (typeof pending.until === "number") this.planLater(project, pending.until, Math.max(pending.until - nowMs(), PLAN_AFTER_START_MS));
    }
    try {
      const value = JSON.parse(fs.readFileSync(join(this.dir, "claude-models.json"), "utf8")) as { fetched_ms?: unknown; models?: unknown };
      if (typeof value.fetched_ms === "number" && Array.isArray(value.models)) {
        this.claudeCatalog = { fetched_ms: value.fetched_ms, models: value.models as claude.ModelInfo[] };
      }
    } catch {
      this.claudeCatalog = null;
    }
  }

  claudeSetup(action?: SupportAction | "cancel"): SupportStatus {
    if (action === "cancel") {
      this.cancelClaudeRetries();
      return this.claudeSupport.cancel();
    }
    return action ? this.claudeSupport.start(action) : this.claudeSupport.status();
  }

  private saveAuthPending(): void {
    try { writeAtomic(join(this.dir, "claude-pending.json"), JSON.stringify([...this.authPending])); }
    catch (error) { diag.warn("claude", `saving the waiting message: ${diag.messageOf(error)}`); }
  }

  private cancelClaudeRetries(): void {
    this.authPending.clear();
    this.saveAuthPending();
  }

  private waitForClaudeLogin(project: string, generation: number, text: string, continued: boolean): boolean {
    const chat = this.withChat(project);
    if (chat.generation !== generation || chat.halted || this.quitting) return false;
    const user = chat.entries.findLast((item) => item.kind === "user");
    if (!user) return false;
    const retried = this.authRetried.has(project);
    this.authPending.set(project, { text, user: user.id, model: chat.model, effort: chat.effort, continued, retried });
    this.saveAuthPending();
    this.finish(project, signInLine(retried));
    this.claudeSupport.authenticationFailed();
    // One automatic recovery per user request; a second failure is actionable,
    // never an endless series of browser windows and duplicate messages.
    if (!retried) this.claudeSupport.start("login");
    return true;
  }

  private async resumeAfterClaudeLogin(): Promise<void> {
    this.ready = null;
    this.claudeCatalog = null;
    for (const [project, pending] of [...this.authPending]) {
      if (this.quitting) return;
      // One held for the plan goes at its reset, not at a sign-in.
      if (pending.until !== undefined) continue;
      await this.resumePending(project, pending, "sign-in");
    }
  }

  /**
   * The plan is used up (the chat's own turn heard it, or another Claude call
   * did): the person's message is held and goes by itself at the reset, as one
   * waiting for a sign-in does, said plainly in the chat. False when it can't
   * wait (a reset more than plan_limit's 6 h off, or held too often): the turn
   * ends saying when the plan is back (`planUsedUp`).
   */
  private holdForPlan(project: string, generation: number, text: string, continued: boolean, said: string | null): boolean {
    const chat = this.withChat(project);
    if (chat.generation !== generation || chat.halted || this.quitting) return false;
    if (said !== null) planLimit.note(said);
    const until = planLimit.until();
    const user = chat.entries.findLast((item) => item.kind === "user");
    const holds = (this.planHolds.get(project) ?? 0) + 1;
    if (until === null || until - nowMs() > planLimit.MAX_WAIT_MS || user === undefined || holds > MAX_PLAN_HOLDS) return false;
    this.planHolds.set(project, holds);
    this.authPending.set(project, { text, user: user.id, model: chat.model, effort: chat.effort, continued, retried: false, until });
    this.saveAuthPending();
    this.finish(project, `${PLAN_HELD} ${planLimit.when(until)}. Your message goes then.`);
    this.planLater(project, until, until - nowMs());
    return true;
  }

  /** Why a turn ended when the plan is used up and the message can't be held. */
  private planUsedUp(): string {
    const until = planLimit.until();
    return until === null ? "Your Claude plan is used up. Send your message again once it's back." : `${PLAN_HELD} ${planLimit.when(until)}. Send your message again then.`;
  }

  /** The message held for the plan's reset `until` goes in `ms` (unless it was cancelled or held again meanwhile). */
  private planLater(project: string, until: number, ms: number): void {
    timing.later(Math.max(ms, 0), () => {
      const pending = this.authPending.get(project);
      if (pending === undefined || pending.until !== until || this.quitting) return;
      // Another Claude call heard of a later reset meanwhile, or a turn is running: a little later.
      const later = planLimit.until();
      if (later !== null && later > nowMs()) return this.planLater(project, until, later - nowMs());
      if (this.withChat(project).running) return this.planLater(project, until, 60_000);
      void this.resumePending(project, pending, "plan").catch((error: unknown) => diag.warn("agent", `${project}: sending the message held for the plan: ${diag.messageOf(error)}`));
    });
  }

  /** A message that waited for Claude (a sign-in, the plan's reset) goes now, once, unless the person moved on. */
  private async resumePending(project: string, pending: Pending, why: "sign-in" | "plan"): Promise<void> {
    const chat = this.withChat(project);
    if (this.quitting || chat.running) return;
    this.authPending.delete(project);
    this.saveAuthPending();
    if (chat.halted || this.store.get(projectOf(project)) === null || chat.entries.findLast((item) => item.kind === "user")?.id !== pending.user) return;
    try {
      // A cloud lock may have moved while the browser was open (or the plan was out).
      await this.store.mayWrite(project);
      if (this.withChat(project) !== chat || chat.halted || chat.running || chat.entries.findLast((item) => item.kind === "user")?.id !== pending.user) return;
      if (why === "sign-in") this.authRetried.add(project);
      const userAt = chat.entries.findIndex((item) => item.id === pending.user);
      for (const item of chat.entries.slice(userAt + 1)) {
        if (item.status === "done" || item.kind !== "error") continue;
        if (why === "sign-in" && authFailure(item)) this.upsert(project, { ...item, status: "done", detail: item.detail ?? item.text, text: "Claude sign-in restored. Continuing your message." });
        if (why === "plan" && item.text.startsWith(PLAN_HELD)) this.upsert(project, { ...item, status: "done", detail: item.detail ?? item.text, text: "Your Claude plan is back. Your message went." });
      }
      this.save(project);
      chat.model = pending.model;
      chat.effort = pending.effort;
      const renewed = why === "sign-in" ? "Claude's sign-in was renewed" : "The Claude plan, used up, is back";
      const prompt = pending.continued ? `(Edit, automatically) ${renewed} after this turn stopped. Continue the user's request below. Read get_edit_context first and check what is already done before making changes; do not repeat completed work.\n\n${pending.text}` : pending.text;
      await this.sendTurn(project, prompt, pending.model, pending.effort, chat.generation, true);
    } catch (error) {
      const said = diag.messageOf(error);
      this.upsert(project, entry({ id: newId("error"), kind: "error", text: why === "sign-in" ? `Claude is signed in, but the message could not continue: ${said}` : `Your Claude plan is back, but your message couldn't go: ${said}` }));
      this.save(project);
    }
  }

  /** Whether Claude Code is installed and signed in: `state` "missing", "logged_out" or "ready", or its setup's phase. */
  async status(): Promise<Json> {
    const support = this.claudeSupport.status();
    if (["updating", "checking", "signing_in", "needs_login", "error"].includes(support.phase)) {
      return { provider: "claude", ready: false, state: support.phase, error: support.error, support };
    }
    const now = timing.now();
    const cached = stillReady(this.ready, now);
    if (cached !== null) return cached;
    const status = sorted(await claude.checkClaude());
    if ((status as { ready?: unknown }).ready === true) this.ready = [now, status];
    else if ((status as { state?: unknown }).state === "logged_out") {
      // Signed out since setup last passed (an expired sign-in, Dec 12): setup says so, so the panel offers Sign in
      // rather than "Getting Claude ready" for good (its card shows only for a setup phase).
      this.claudeSupport.authenticationFailed();
      const setup = this.claudeSupport.status();
      if (setup.phase === "needs_login") return { provider: "claude", ready: false, state: setup.phase, error: setup.error, support: setup };
    }
    return status;
  }

  // --- models --------------------------------------------------------------

  /**
   * Claude Code's models, refreshed in the background once a day (or now with `refresh`): the menu's rows, each with
   * the id it resolves to and its efforts (`rows`), Edit's own default for an edit's turn, and what each chat's latest
   * turn ran on (agent_models.ts; `edit models`).
   */
  async models(refresh: boolean): Promise<Json> {
    const found = await this.claudeModels(refresh);
    const choice = modelChoice.current();
    const model = projectModel(choice, "").id;
    return {
      models: claude.catalog(found.models),
      rows: agentModels.rows(found.models),
      default: { model, name: nameOf(model), effort: choice.edit_effort },
      used: agentModels.turnsUsed(),
      fetched_ms: found.fetched_ms,
      provider: "claude",
    };
  }

  /**
   * Why a turn can't run on `model` at `effort` (`edit do --model --effort`, the chat's message), said with the names
   * it takes; null when it can (agent_models.ts `checkTurn`). Against the list as kept (asked again in the background
   * once it's a day old); none kept yet (Claude Code missing, or never asked: `freshenModels` asks at start), only the
   * effort's words are checked, and Claude Code says what it thinks of the name. Never waits on Claude Code itself.
   */
  async checkTurn(model: string | null, effort: string | null, project?: string): Promise<string | null> {
    if (model === null && effort === null) return null;
    const kept = this.claudeCatalog !== null && this.claudeCatalog.models.length > 0 ? await this.claudeModels(false).catch(() => null) : null;
    return agentModels.checkTurn(kept?.models ?? null, model, effort, project === undefined ? projectModel(modelChoice.current(), "").id : this.turnModel(project));
  }

  /** At Edit's start: the model list asked again in the background once it's a day old, or when there's none (#47). */
  freshenModels(delayMs = 20_000): void {
    const cached = this.claudeCatalog;
    if (cached !== null && cached.models.length > 0 && nowMs() - cached.fetched_ms <= MODELS_TTL_MS) return;
    const later = setTimeout(() => {
      void this.claudeModels(true).then(
        (found) => diag.info("agent", `Claude Code's models: ${agentModels.names(found.models)}`),
        (error: unknown) => diag.warn("agent", `refreshing Claude Code's models: ${diag.messageOf(error)}`),
      );
    }, delayMs);
    later.unref?.();
  }

  /** What `chat`'s latest turn ran on, its budget and spend (agent_models.ts), or null. */
  turnUse(chat: string): agentModels.TurnUse | null {
    return agentModels.turnOf(chat);
  }

  /** Claude Code's models (what the user's plan offers), cached a day. */
  private async claudeModels(refresh: boolean): Promise<{ fetched_ms: number; models: claude.ModelInfo[] }> {
    const cached = this.claudeCatalog;
    const fetch = async () => {
      const binary = await this.findClaude();
      if (binary === null) throw new Error("Claude Code isn't installed");
      const workspace = join(this.dir, "workspace");
      fs.mkdirSync(workspace, { recursive: true });
      const found = { fetched_ms: nowMs(), models: await this.listClaudeModels(binary, workspace) };
      this.claudeCatalog = found;
      try {
        fs.writeFileSync(join(this.dir, "claude-models.json"), JSON.stringify(found, null, 2));
      } catch {
        // Fetched again next time.
      }
      return found;
    };
    if (cached !== null && !refresh && cached.models.length > 0) {
      if (nowMs() - cached.fetched_ms > MODELS_TTL_MS) {
        void fetch().catch((error: unknown) => diag.warn("agent", `refreshing Claude Code's models: ${diag.messageOf(error)}`));
      }
      return cached;
    }
    return fetch();
  }

  // --- chats ---------------------------------------------------------------

  /** A project's chat from disk: beside the project, or where Edit used to keep chats. */
  private load(project: string): Chat {
    const path = this.store.chatPath(project);
    const old = join(this.dir, "chats", `${project}.json`);
    if (!fs.existsSync(path) && fs.existsSync(old)) {
      try {
        fs.renameSync(old, path);
      } catch {
        // Read from where it is next time.
      }
    }
    let text: string;
    try {
      text = fs.readFileSync(path, "utf8");
    } catch {
      return freshChat();
    }
    try {
      const chat = readChat(text);
      // A turn saved mid-tool died with the Edit that ran it.
      for (const item of chat.entries) {
        if (item.status === "running") item.status = "stopped";
      }
      return chat;
    } catch (error) {
      // Never overwrite a chat we can't read: set it aside and start fresh.
      diag.warn("agent", `agent chat ${path}: ${diag.messageOf(error)}`);
      try {
        fs.renameSync(path, withExtension(path, `unreadable-${nowMs()}`));
      } catch {
        // It's still there; the next save writes over it.
      }
      return freshChat();
    }
  }

  /** The project's chat (loaded the first time), to read or change in place. */
  withChat(project: string): Chat {
    let chat = this.chats.get(project);
    if (chat === undefined) {
      chat = this.load(project);
      this.chats.set(project, chat);
    }
    return chat;
  }

  private save(project: string): void {
    const chat = this.withChat(project);
    const snapshot = { provider: chat.provider, thread: chat.thread, model: chat.model, effort: chat.effort, ...(chat.tools === null ? {} : { tools: chat.tools }), ...(chat.queue.length === 0 ? {} : { queue: chat.queue.map(queuedJson) }), entries: chat.entries.map(entryJson), savedAt: Date.now() };
    try {
      writeAtomic(this.store.chatPath(project), JSON.stringify(snapshot));
      this.onChatSaved?.(project);
    } catch {
      // Kept in memory; the next save tries again.
    }
  }

  /**
   * Whether a project's turn is running and its entries as kept, read only,
   * without building its chat: Home's status asks of every project every few
   * seconds, and copying and sorting 54 chats (6.5 MB) twice each held the
   * server ~2.5 s a time (Nov 6, Sphe's Mac: health took 13–52 s, the agents'
   * tools didn't connect, downloads stalled).
   */
  turn(project: string): { running: boolean; entries: readonly Entry[] } {
    const chat = this.withChat(project);
    return { running: chat.running, entries: chat.entries };
  }

  chat(project: string): Json {
    const chat = this.withChat(project);
    return sorted({ entries: chat.entries.map(entryJson), running: chat.running, model: chat.model, effort: chat.effort, model_name: this.modelName(project), queue: chat.queue.map(queuedJson) });
  }

  /** One plain line of Edit's own at the end of a project's chat (house_words_pass.ts: "Muted 3 house words in the narration."): the person's alone, never sent to the agent. */
  note(project: string, text: string): void {
    this.upsert(project, entry({ id: newId("note"), kind: "note", status: "done", text }));
    this.save(project);
  }

  /** The agent's `new_chat` (the user asked for one): this chat goes when the turn now running ends. */
  resetAfterTurn(project: string): void {
    this.resetAfter.add(project);
  }

  /**
   * The project became its channel's Edit V2 project (channel_move.ts, Nov 21): its next turn is a new conversation,
   * since the one it had names tools V2 hasn't and was given V1's instructions (resumed, the model would go on with
   * both). The chat's entries stay, readable as before; only the session goes, with the model and thinking level
   * picked for V1 (V2's menu and level are its own), and the fresh-eyes pass's own conversation with it.
   */
  newConversation(project: string): void {
    for (const key of [project, subKey(project, "review")]) {
      // A chat never had (none here, none kept): nothing to start again, and no empty one written.
      if (!this.chats.has(key) && !fs.existsSync(this.store.chatPath(key))) continue;
      const chat = this.withChat(key);
      if (chat.running) throw new Error("Its agent is working: move it once the turn is done.");
      chat.provider = null;
      chat.thread = null;
      chat.tools = null;
      chat.model = null;
      chat.effort = null;
      this.save(key);
    }
  }

  reset(project: string): void {
    this.resetAfter.delete(project);
    this.authPending.delete(project);
    this.saveAuthPending();
    this.authRetried.delete(project);
    const chat = this.withChat(project);
    // A turn still running would go on editing with nothing on screen to show it.
    if (chat.running) {
      chat.halted = true;
      this.abandon(project, "Stopped.");
    }
    this.chats.set(project, freshChat());
    fs.rmSync(this.store.chatPath(project), { force: true });
    this.emit(project, { event: "reset" });
  }

  private emit(project: string, event: Record<string, unknown>): void {
    this.store.emit(sorted({ ...event, type: "agent", project }));
  }

  private upsert(project: string, given: Entry): void {
    const now = nowMs();
    const chat = this.withChat(project);
    const existing = chat.entries.findIndex((item) => item.id === given.id);
    let saved: Entry;
    if (existing >= 0) {
      saved = { ...given, at: chat.entries[existing]!.at, updated: now };
      chat.entries[existing] = saved;
    } else {
      saved = { ...given, at: now, updated: now };
      chat.entries.push(saved);
    }
    this.emit(project, { event: "entry", entry: entryJson(saved) });
  }

  /**
   * The pictures in a finished answer made addresses the page loads
   * (chat_pictures.ts): a file a tool showed, an exported still, one the
   * agent made; one it can't place is shown named.
   */
  private async showPictures(project: string, id: string): Promise<void> {
    const found = this.withChat(project).entries.find((item) => item.id === id);
    if (found === undefined) return;
    // A sub-agent's chat (`<id>~review`) shows its project's pictures, at its project's address.
    const owner = projectOf(project);
    const folder = join(this.store.uploadsDir(owner), CHAT_PICTURES);
    const roots = [this.store.uploadsDir(owner), this.store.cacheDir(), readExportFolder(this.store.home).path, os.tmpdir()];
    try {
      const text = await inlinePictures(found.text, async (source) => chatPictureAddress(owner, folder, source, roots));
      const now = this.withChat(project).entries.find((item) => item.id === id);
      if (now === undefined || text === now.text) return;
      this.upsert(project, { ...now, text });
      this.save(project);
    } catch (error) {
      diag.warn("agent", `${project}: the pictures in an answer: ${diag.messageOf(error)}`);
    }
  }

  /** Sends a message, starting or resuming the project's conversation. */
  /** `context`: what the agent reads after the message but the chat doesn't show (where the playhead is and what's under it). */
  /** `attached`: files the person attached, already in the project (chat_attachments.ts). */
  async send(project: string, text: string, model: string | null, effort: string | null, context = "", attached: Attached[] = []): Promise<void> {
    await this.sendTurn(project, text, model, effort, null, false, context, attached);
  }

  /**
   * The person's message from the chat (`POST /api/projects/{id}/agent`): sent
   * as `send` sends it, or, in an edit chat whose turn is running, queued
   * (and returned) to go when it ends. `playhead`: the editor's frame, for when
   * a queued one goes (`context` is what's read with it if it goes now).
   * `sendId`: the id the page sent it with, kept on its entry and in the queue.
   * `budget`: its turn's spend in US dollars (`edit do --budget`), carried with it into the queue.
   */
  message(project: string, text: string, model: string | null, effort: string | null, context: string, attached: Attached[], playhead: number | null, sendId: string | null = null, budget: number | null = null): Promise<Queued | null> {
    const item: Queued = {
      id: newId("queued"),
      text,
      at: nowMs(),
      playhead,
      ...(attached.length > 0 ? { attachments: attached } : {}),
      ...(model === null ? {} : { model }),
      ...(effort === null ? {} : { effort }),
      ...(sendId === null ? {} : { sendId }),
      ...(budget === null ? {} : { budget }),
    };
    return this.sendTurn(project, text, model, effort, null, false, context, attached, { front: false, item });
  }

  /** A queued message taken out (Cancel): whether it was still there. */
  cancelQueued(project: string, id: string): boolean {
    return this.unqueue(project, id) !== null;
  }

  /**
   * Steer: the running turn stopped, as the chat's stop does, and once it has
   * ended the queued message `id` sent at once, in the same conversation, so the
   * agent carries on with it in mind; the rest of the queue waits behind it.
   * With nothing running it's sent now.
   */
  async steer(project: string, id: string): Promise<void> {
    if (this.store.get(projectOf(project)) === null) throw new Error("no such project");
    if (this.steering.has(project)) throw new Error("already steering; a moment");
    if (!this.withChat(project).queue.some((one) => one.id === id)) throw new Error("that message isn't queued any more");
    this.steering.add(project);
    // Counted as running from here: a restart in the gap mustn't cut the steered turn.
    this.queued.add(project);
    try {
      if (this.withChat(project).running) {
        await this.stop(project, false);
        await this.untilEnded(project);
      }
      this.steering.delete(project);
      const item = this.unqueue(project, id);
      // Cancelled meanwhile (another editor), or already gone as the next turn.
      if (item === null) throw new Error("that message isn't queued any more");
      await this.sendQueuedNow(project, item);
    } finally {
      this.steering.delete(project);
      this.queued.delete(project);
    }
  }

  /** Takes a message out of the queue (saved and shown everywhere); null when it isn't there. */
  private unqueue(project: string, id: string): Queued | null {
    const chat = this.withChat(project);
    const at = chat.queue.findIndex((one) => one.id === id);
    if (at < 0) return null;
    const [item] = chat.queue.splice(at, 1);
    this.save(project);
    this.emitQueue(project);
    return item!;
  }

  /** Every editor open on the chat shows its queue as it is. */
  private emitQueue(project: string): void {
    this.emit(project, { event: "queue", queue: this.withChat(project).queue.map(queuedJson) });
  }

  /** Resolves once the chat's running turn has ended (a stop's grace ends it in 15 s at most). */
  private async untilEnded(project: string): Promise<void> {
    if (!this.withChat(project).running) return;
    const ended = new Promise<void>((resolve) => {
      const waiting = this.ending.get(project) ?? [];
      waiting.push(resolve);
      this.ending.set(project, waiting);
    });
    await Promise.race([ended, timing.sleep(STOP_GRACE_MS + 5_000)]);
    if (this.withChat(project).running) throw new Error("the running turn didn't stop");
  }

  /**
   * A turn that ended as it should: the queue's first message goes as the next
   * turn (the server's own, nothing on the page needed), ahead of Edit's own
   * follow-ups. False when nothing's queued.
   */
  private sendQueued(project: string): boolean {
    const next = this.withChat(project).queue[0];
    if (next === undefined) return false;
    this.unqueue(project, next.id);
    // Counted as running until it starts: no restart lands in the gap.
    this.queued.add(project);
    void (async () => {
      try {
        await this.sendQueuedNow(project, next);
      } catch (thrown) {
        diag.warn("agent", `sending ${project}'s queued message: ${isBug(thrown) ? crashed("sending a queued message", thrown) : diag.messageOf(thrown)}`);
      } finally {
        this.queued.delete(project);
      }
    })();
    return true;
  }

  /**
   * A message out of the queue, sent as a new turn: what's at its playhead read
   * now, with the team's queued notes (as a message sent now would carry them).
   * Back first in line when a turn started meanwhile or it never reached the chat.
   */
  private async sendQueuedNow(project: string, item: Queued): Promise<void> {
    let context = "";
    try {
      context = await agentHooks.messageContext(projectOf(project), item.playhead);
    } catch (error) {
      diag.warn("agent", `${project}: reading the queued message's playhead: ${diag.messageOf(error)}`);
    }
    const since = nowMs();
    try {
      await this.sendTurn(project, item.text, item.model ?? null, item.effort ?? null, null, false, context, item.attachments ?? [], { front: true, item });
    } catch (error) {
      const chat = this.withChat(project);
      const landed = chat.entries.some((one) => one.kind === "user" && one.text === item.text && one.at >= since);
      if (!landed && !chat.queue.some((one) => one.id === item.id)) {
        chat.queue.unshift(item);
        this.save(project);
        this.emitQueue(project);
      }
      throw error;
    }
  }

  private async sendTurn(
    project: string,
    text: string,
    model: string | null,
    effort: string | null,
    generation: number | null,
    replay = false,
    context = "",
    attached: Attached[] = [],
    /** An edit chat's message: queued (at the end, or first for one taken out of the queue) when a turn is running. */
    queue: { front: boolean; item: Queued } | null = null,
  ): Promise<Queued | null> {
    const live = this.store.get(projectOf(project));
    if (live === null) throw new Error("no such project");
    // Its cloud previews come down whole while the agent reads the project, so its frames read files here (local_previews.ts).
    localPreviews.fetchAll(this.store.cacheDir(), live.project);
    // Queued at once while a turn runs (Sphe, Nov 17: a message sent while the agent worked took seconds to show in
    // the queue): it never waits for the slot below, which a turn holds through its start (the cloud's comments and
    // skills, starting Claude Code), as nothing in that start changes where it goes.
    if (this.queueing(project, generation, replay, queue)) return this.enqueue(project, queue!);
    let sending = this.sending.get(project);
    if (sending === undefined) {
      sending = new Lock();
      this.sending.set(project, sending);
    }
    // A very short turn can complete before turn/start's reply is handled.
    // Queue its next step until that startup has released the slot.
    const release = await sending.acquire();
    try {
      const chat = this.withChat(project);
      if (generation !== null && (chat.generation !== generation || chat.halted)) return null;
      if (chat.running) {
        if (this.queueing(project, generation, replay, queue)) return this.enqueue(project, queue!);
        throw new Error("the agent is still working; stop it or wait");
      }
      if (generation === null) {
        this.authPending.delete(project);
        this.saveAuthPending();
        this.authRetried.delete(project);
        this.planHolds.delete(project);
        // Only the person's own message ends what their cancel said: Edit's automatic ones (a resume, a woken check,
        // a background event) never let the agent start a cancelled clean or export again (#134).
        if (!replay && !text.startsWith("(Edit, ")) jobs.clearPersonCancels(projectOf(project));
        // A review fix, Edit's follow-up to one, or the team's own message (review_guard.ts).
        reviewGuard.turnStarts(project, text);
        chat.generation = this.nextGeneration++;
        chat.halted = false;
        chat.retries = 0;
        // Edit picks the model: the panel sends none, so a model chosen in an
        // older build isn't kept. A caller naming one (the teaching loop) gets
        // it, and Edit's own retries and follow-ups stay on it.
        chat.model = model;
        chat.effort = effort;
        // Its own message's budget, else the usual limits: nothing of an earlier message's carries over.
        chat.budget = queue?.item.budget ?? null;
      }
      chat.running = true;
      chat.started = timing.now();
      chat.heard = chat.started;
      chat.dropped = false;
      // The turn a job in the timings, under the task that asked for it (`edit do`) when one did (trace.ts).
      this.turnSpans.get(project)?.end("cancelled", "another turn of the chat began");
      const root = projectOf(project);
      this.turnSpans.set(project, trace.job("turn", project === root ? "turn" : `turn of ${project.slice(root.length + SUB.length)}`, {
        subject: root,
        title: live.project.name,
        attrs: { model: model ?? chat.model ?? this.turnModel(project), ...(generation === null ? {} : { again: true }), ...(text.startsWith(EDIT_EVENT) ? { by: "edit" } : {}) },
        parent: trace.current() ?? trace.find("task", root),
      }));
      this.noteRunning();
      this.watch();
      const current = chat.generation;
      this.emit(project, { event: "status", running: true });
      // Who answers this turn, as shown in the composer.
      this.emit(project, { event: "model", model_name: nameOf(chat.model ?? this.turnModel(project)) });
      try {
        // A failure here leaves the edit as it was; the turn goes on.
        await agentHooks.beforeTurn(projectOf(project)).catch((error: unknown) => diag.warn("agent", `${project}: before the turn: ${diag.messageOf(error)}`));
        await this.prepareTurn(project, text, model, effort, current, replay, context, attached, release, queue?.item.sendId);
      } catch (error) {
        const said = isBug(error) ? crashed("the agent turn", error) : diag.messageOf(error);
        if (claude.signInProblem(said) && this.waitForClaudeLogin(project, current, text, false)) return null;
        const now = this.withChat(project);
        if (now.generation === current && now.running) this.finish(project, said);
        throw new Error(said);
      }
      return null;
    } finally {
      release();
    }
  }

  /** Whether this send is the person's message to an edit chat whose turn is running: it waits in the queue. */
  private queueing(project: string, generation: number | null, replay: boolean, queue: { front: boolean; item: Queued } | null): boolean {
    return queue !== null && generation === null && !replay && (this.withChat(project).running || projectPause.paused(projectOf(project)));
  }

  /** Into the chat's queue (first for one taken out of it), saved and shown everywhere. */
  private enqueue(project: string, queue: { front: boolean; item: Queued }): Queued {
    const chat = this.withChat(project);
    if (queue.front) chat.queue.unshift(queue.item);
    else chat.queue.push(queue.item);
    this.save(project);
    this.emitQueue(project);
    return queue.item;
  }

  private async prepareTurn(
    project: string,
    text: string,
    model: string | null,
    effort: string | null,
    generation: number,
    replay = false,
    context = "",
    attached: Attached[] = [],
    unlock: () => void = () => {},
    sendId?: string,
  ): Promise<void> {
    const live = this.store.get(projectOf(project));
    if (live === null) throw new Error("no such project");
    // The attached pictures as pictures, the rest named (the first build sent only the names, and the agent couldn't see them).
    const given = await attachedPictures(attached, live.project.media, join(this.dir, "workspace", "attached"));
    const about = attachedText(attached, new Set(given.map((one) => one.media)));
    return this.claudeTurn(project, text, model, effort, generation, replay, context + about, attached, given, unlock, sendId);
  }

  /**
   * A turn on Claude Code: one query resuming the project's session (by its
   * id, so a restart picks it back up), Edit's MCP server its only tools and
   * pre-approved, the instructions as its system prompt, and its messages
   * mapped onto the chat as they stream in.
   */
  private async claudeTurn(
    project: string,
    text: string,
    model: string | null,
    effort: string | null,
    generation: number,
    replay = false,
    context = "",
    attached: Attached[] = [],
    given: Picture[] = [],
    /** Lets the chat's slot go (sendTurn's lock): the turn is running, shown, and stoppable from here. */
    unlock: () => void = () => {},
    /** The id the person's page sent the message with (`Entry.sendId`). */
    sendId?: string,
  ): Promise<void> {
    const live = this.store.get(projectOf(project));
    if (live === null) throw new Error("no such project");
    const chat = this.withChat(project);
    if (chat.provider !== "claude") {
      // A rejected login may occur before the CLI starts. Its waiting message
      // still belongs to Claude, including a chat saved from the Codex days.
      chat.thread = null;
      chat.model = model;
      chat.effort = effort;
      chat.provider = "claude";
    }
    if (!replay) this.upsert(project, entry({ id: newId("user"), kind: "user", text, ...(attached.length > 0 ? { attachments: attached } : {}), ...(sendId === undefined ? {} : { sendId }), ...(text.startsWith(EDIT_EVENT) ? { by: "edit" as const } : {}) }));
    this.save(project);
    // The once-per-nightly update finishes before a new CLI is started.
    // Sign-in failures below keep this already-visible message for recovery.
    // The chat's slot isn't held through it (minutes, through a sign-in): the turn is running and shown, so a message
    // sent meanwhile queues or is told at once, and a stop's next message isn't held behind it.
    if (this.claudeSupport.busy) unlock();
    await this.claudeSupport.settled();
    if (!stillOn(chat, generation)) throw new Error("Stopped.");
    const setup = this.claudeSupport.status();
    if (setup.phase === "needs_login") throw new Error("Claude authentication_error: sign-in required");
    // The plan is known to be used up (this chat or another Claude call heard it): the message waits for the reset, not asked into it.
    if (planLimit.until() !== null) {
      if (this.holdForPlan(project, generation, text + context, false, null)) return;
      throw new Error(this.planUsedUp());
    }
    const binary = await this.findClaude();
    if (binary === null) throw new Error("Claude Code isn't installed. Choose Set up Claude.");
    chat.model = model ?? chat.model;
    chat.effort = effort ?? chat.effort;
    const code = effects.workshop(this.store, projectOf(project));
    // What a teacher has saved since, read before the turn's instructions are made.
    await Promise.all([agentLibrary.refreshSkills(), channels.refresh()]);
    // A budget its message carried (`edit do --budget`).
    const budget = chat.budget ?? undefined;
    const options: claude.Options = {
      ...claude.baseOptions(binary, code),
      model: chat.model ?? this.turnModel(project),
      // Only the project's file tools, ToolSearch (for deferred edit tools) and Edit's MCP tools; anything else is refused.
      tools: [...effects.FILE_TOOLS, "ToolSearch"],
      allowedTools: ["mcp__edit", "ToolSearch", ...effects.fileRules(code)],
      permissionMode: "dontAsk",
      // `by=edit`: its calls are Edit's own agent's (mcp/index.ts `whoOf`), told apart from an outside client's.
      // `alwaysLoad: true` waits for the MCP connection before turn 1 while keeping non-core tools deferred via `_meta` (registry.ts).
      mcpServers: { edit: { type: "http", url: `http://127.0.0.1:${this.port}/mcp?project=${projectOf(project)}&by=edit`, alwaysLoad: true } },
      systemPrompt: agentInstructions(live.project),
      includePartialMessages: true,
      // A stop for a runaway turn (a whole edit is a few hundred tool calls); a turn
      // driven by review notes, which nobody's watching, gets a tighter one (the audit, Oct 23).
      ...(reviewGuard.inReviewTurn(project) ? { maxTurns: REVIEW_MAX_TURNS, maxBudgetUsd: Math.min(REVIEW_MAX_USD, budget ?? REVIEW_MAX_USD) } : { maxTurns: MAX_TURNS, ...(budget === undefined ? {} : { maxBudgetUsd: budget }) }),
    };
    // Compact at Claude Code's 400k window (not 1M: parallel agents re-read 500k–965k sessions while iterating) and defer
    // non-core MCP schemas behind ToolSearch (saves ~34k tokens of tool schemas + ~8k of legacy Codex toolReference per call).
    options.env = { ...options.env, CLAUDE_CODE_AUTO_COMPACT_WINDOW: String(claude.EDIT_COMPACT_WINDOW), ENABLE_TOOL_SEARCH: "true" };
    // The edit agent thinks at its own level (high until picked), the other chats at theirs; a caller naming a level gets it.
    const level = chat.effort ?? modelChoice.current().edit_effort;
    if (claude.EFFORTS.includes(level)) options.effort = level as claude.Options["effort"];
    // What it runs on, for `edit models`, `edit agents` and `edit task` (#47).
    agentModels.noteTurn(project, projectOf(project), generation, options.model ?? this.turnModel(project), options.effort ?? null, budget ?? null);
    if (chat.thread !== null) options.resume = chat.thread;
    // A resumed session keeps the tool schemas it read: tell it once what this build changed (tool_changes.ts).
    const tools = toolChanges.current();
    const updated = chat.thread !== null && chat.tools !== null ? toolChanges.changes(chat.tools, tools) : "";
    chat.tools = tools;
    const now = this.withChat(project);
    if (!stillOn(now, generation)) throw new Error("Stopped.");
    now.provider = "claude";
    this.save(project);
    this.emit(project, { event: "status", running: true });
    if (updated !== "") diag.info("agent", `${project}: told the resumed session what changed in the tools`);
    let prompt = updated === "" ? text + context : `${updated}\n\n${text}${context}`;
    // A chat whose Claude thread didn't come over (a cloud handoff, or one saved before Claude Code): don't start blind.
    if (now.thread === null) {
      const brief = handoffBrief(this.store.get(projectOf(project))?.project ?? null);
      // Before this message's own entry: a message sent again (after a sign-in, say) isn't an earlier conversation of its own.
      const own = now.entries.findLastIndex((item) => item.kind === "user");
      const prior = now.entries.slice(0, own < 0 ? -1 : own).some((item) => item.kind === "user" || item.kind === "assistant" || item.kind === "tool");
      if (prior) prompt = freshPrompt(now.entries, prompt, brief);
      else if (brief !== "") prompt = `(Edit, automatically) Where the edit stands now:\n${brief}\n\n${prompt}`;
    }
    // A capped turn is told its cap, so it can spend it on the work rather than discovering it after the stop (#145).
    if (budget !== undefined) prompt += `\n\n(Edit, automatically) This turn may spend at most $${budget}. Plan for that. Before you reach it, end with a final report whose "Left undone" list names every requested change, review note or lesson not applied (or says nothing is left).`;
    await this.runClaude(project, generation, prompt, options, 0, given);
  }

  /**
   * Starts the turn's query and follows it in the background. One resuming
   * a session Claude Code no longer has is started again once as a new
   * conversation (`fresh`), rather than failing the turn.
   */
  private async runClaude(project: string, generation: number, text: string, options: claude.Options, attempt = 0, given: Picture[] = []): Promise<void> {
    // Pictures go in the one user message with the words.
    const running = await this.claudeQuery({ prompt: given.length === 0 ? text : claude.withPictures(text, given), options });
    this.claudeQueries.set(project, running);
    // Edit's own tools didn't connect (a turn started as Edit came back from
    // a restart, card 1 of Oct 28: the agent said it had "lost the connection
    // to Edit" and asked for a restart): started again in a few seconds, up to twice.
    const again =
      attempt < EDIT_TOOLS_RETRIES
        ? async () => {
            diag.warn("agent", `${project}: Edit's tools didn't connect for this turn; starting it again (${attempt + 1} of ${EDIT_TOOLS_RETRIES})`);
            await timing.sleep(EDIT_TOOLS_WAIT_MS);
            const chat = this.withChat(project);
            if (chat.generation !== generation || chat.halted || !chat.running) return;
            await this.runClaude(project, generation, text, options, attempt + 1, given);
          }
        : null;
    const fresh =
      options.resume === undefined
        ? null
        : () => {
            const { resume: _gone, ...rest } = options;
            return this.runClaude(project, generation, freshPrompt(this.withChat(project).entries, text, handoffBrief(this.store.get(projectOf(project))?.project ?? null)), rest, 0, given);
          };
    void this.followClaude(project, generation, new ClaudeTurn(nowMs(), this.turnSpans.get(project) ?? null), running, fresh, text, again);
    const after = this.withChat(project);
    // Stop can arrive while the query starts.
    if (after.generation !== generation || after.halted || !after.running) await running.interrupt().catch(() => undefined);
  }

  /** Reads a Claude query's messages until its result, then ends the turn. */
  private async followClaude(
    project: string,
    generation: number,
    turn: ClaudeTurn,
    running: claude.Query,
    fresh: (() => Promise<void>) | null,
    text: string,
    again: (() => Promise<void>) | null = null,
  ): Promise<void> {
    let error: string | null = null;
    let result: Record<string, unknown> | null = null;
    let toolsMissing = false;
    try {
      for await (const message of running) {
        if (message.type === "result") result = message as unknown as Record<string, unknown>;
        const raw = message as unknown as Record<string, unknown>;
        if (again !== null && (editToolsFailed(raw) || editToolMissing(raw, turn))) {
          toolsMissing = true;
          await running.interrupt().catch(() => undefined);
          break;
        }
        try {
          this.onClaudeMessage(project, generation, turn, raw);
        } catch (thrown) {
          diag.warn("agent", `a Claude message: ${isBug(thrown) ? crashed("handling Claude", thrown) : diag.messageOf(thrown)}`);
        }
      }
    } catch (thrown) {
      error = isBug(thrown) ? crashed("the Claude turn", thrown) : diag.messageOf(thrown);
    } finally {
      if (this.claudeQueries.get(project) === running) this.claudeQueries.delete(project);
      running.close();
      // A call cut off with the query (a stop, Claude Code gone) ends with it.
      turn.call?.end("cancelled", "the query ended before the call stopped");
      turn.call = null;
      turn.compacting?.end("cancelled", "the query ended during the compaction");
      turn.compacting = null;
    }
    if (toolsMissing && again !== null) {
      try {
        await again();
        return;
      } catch (thrown) {
        error = isBug(thrown) ? crashed("starting the turn again", thrown) : diag.messageOf(thrown);
      }
    }
    if (result !== null) {
      error = claude.resultError(result);
      // The chat's own turn ran the plan out: Edit's other Claude work waits for the reset too.
      if (error !== null && planLimit.isLimit(error)) planLimit.note(error);
      // Claude answered: whatever the last setup check said, it works.
      if (error === null) this.claudeSupport.turnWorked();
      const usage = (result.usage ?? {}) as Record<string, number | undefined>;
      // The chat's session total so far, less what its earlier turns spent (claude_usage.ts).
      const spent = typeof result.total_cost_usd === "number" ? claudeUsage.record(`edit chat ${typeof result.model === "string" ? result.model : (this.withChat(project).model ?? this.turnModel(project))}`, result.total_cost_usd, Date.now(), typeof result.duration_ms === "number" ? result.duration_ms : 0, typeof result.session_id === "string" ? result.session_id : null) : null;
      const cost = spent === null ? "" : `; $${spent.toFixed(2)} at API prices`;
      // Its spend, for `edit agents` and `edit task` (#47).
      agentModels.noteEnd(project, spent);
      turn.span?.set({
        calls: turn.calls,
        tools: turn.tools,
        tokens_in: (usage.input_tokens ?? 0) + (usage.cache_creation_input_tokens ?? 0) + (usage.cache_read_input_tokens ?? 0),
        tokens_cached: usage.cache_read_input_tokens ?? 0,
        tokens_out: usage.output_tokens ?? 0,
        ...(spent === null ? {} : { usd: Math.round(spent * 1000) / 1000 }),
        ...(typeof result.duration_api_ms === "number" ? { api_ms: result.duration_api_ms } : {}),
      });
      diag.info(
        "agent",
        `${project}: the Claude turn took ${diag.human(nowMs() - turn.started)} over ${turn.calls} model calls and ${turn.tools} tool calls, reading ${(usage.input_tokens ?? 0) + (usage.cache_creation_input_tokens ?? 0) + (usage.cache_read_input_tokens ?? 0)} tokens (${usage.cache_read_input_tokens ?? 0} cached) and writing ${usage.output_tokens ?? 0}${cost}`,
      );
    } else {
      agentModels.noteEnd(project, null);
      if (error === null) error = "Claude Code stopped before the turn finished; send your message again.";
    }
    if (error !== null && claude.signInProblem(error) && this.waitForClaudeLogin(project, generation, text, turn.tools > 0)) return;
    // The plan ran out: the message goes again at the reset, said plainly, not Claude's own words.
    if (error !== null && planLimit.isLimit(error)) {
      if (this.holdForPlan(project, generation, text, turn.tools > 0, error)) return;
      const ending = this.withChat(project);
      if (ending.generation === generation && ending.running && !ending.halted) error = this.planUsedUp();
    }
    const chat = this.withChat(project);
    if (chat.generation !== generation || !chat.running) return;
    // Stopped to steer (`steer`): the queued message that follows says it all.
    if (chat.halted && error !== null) error = this.steering.has(project) ? null : "Stopped.";
    const gone = error !== null && /no conversation found/i.test(error);
    // Its session is gone (Claude Code's history cleared), or Claude refuses to go on with it before a single call: this turn starts a new one, once.
    if (error !== null && (gone || (fresh !== null && turn.calls === 0 && stuckConversation(error)))) {
      chat.thread = null;
      this.save(project);
      if (fresh !== null && turn.calls === 0) {
        diag.warn("agent", gone ? `${project}: Claude Code no longer has the conversation; starting a new one` : `${project}: Claude refused to go on with the conversation (${takeChars(error, 200)}); starting a new one`);
        try {
          await fresh();
          return;
        } catch (thrown) {
          error = isBug(thrown) ? crashed("restarting the Claude turn", thrown) : diag.messageOf(thrown);
        }
      } else {
        error = "The earlier conversation couldn't be picked up again; send your message again to start a new one.";
      }
    }
    if (error !== null && (result?.subtype === "error_max_budget_usd" || /maximum budget|max_budget_usd/iu.test(error))) {
      const undone = await this.budgetUndone(project);
      error = `Reached maximum budget before the turn finished. ${undone}`;
    }
    this.turnEnded(project, error);
  }

  /** One of a Claude query's messages, onto the chat. */
  private onClaudeMessage(project: string, generation: number, turn: ClaudeTurn, message: Record<string, unknown>): void {
    const chat = this.withChat(project);
    if (chat.generation !== generation) return;
    chat.heard = timing.now();
    // A subagent's messages (none are offered, but just in case) stay out of the chat.
    if (typeof message.parent_tool_use_id === "string") return;
    switch (message.type) {
      case "system": {
        if (message.subtype === "init" && typeof message.session_id === "string" && chat.thread !== message.session_id) {
          chat.thread = message.session_id;
          this.save(project);
        } else if (message.subtype === "status" && message.status === "compacting") {
          // Shown as it happens (Sphe, Nov 12: "show when there is compaction occurring, as it occurs"), then how much it took off.
          if (turn.compaction?.open !== true) turn.compaction = { id: `claude-compact-${turn.started}-${++turn.compactions}`, pre: null, post: null, open: true };
          turn.compacting ??= turn.span?.child("compaction", { quiet: true }) ?? null;
          this.upsert(project, entry({ id: turn.compaction.id, kind: "compact", status: "running" }));
        } else if (message.subtype === "status" && turn.compaction?.open === true && message.compact_result === "failed") {
          this.upsert(project, entry({ id: turn.compaction.id, kind: "compact", status: "failed", text: typeof message.compact_error === "string" ? takeChars(message.compact_error, 300) : "" }));
          turn.compacting?.end("failed", typeof message.compact_error === "string" ? message.compact_error : "the compaction failed");
          turn.compacting = null;
          // Over, and not one that went through: the next call's size isn't its "after" (message_start).
          turn.compaction = null;
        } else if (message.subtype === "compact_boundary") {
          const meta = (message.compact_metadata ?? {}) as { pre_tokens?: unknown; post_tokens?: unknown };
          const pre = typeof meta.pre_tokens === "number" ? meta.pre_tokens : null;
          const post = typeof meta.post_tokens === "number" ? meta.post_tokens : null;
          diag.info("agent", `${project}: Claude Code compacted the conversation (${pre ?? "?"} → ${post ?? "?"} tokens)`);
          (turn.compacting ?? turn.span?.child("compaction", { quiet: true }))?.set({ ...(pre === null ? {} : { tokens_before: pre }), ...(post === null ? {} : { tokens_after: post }) }).end();
          turn.compacting = null;
          if (turn.compaction?.open !== true) turn.compaction = { id: `claude-compact-${turn.started}-${++turn.compactions}`, pre: null, post: null, open: true };
          turn.compaction.open = false;
          turn.compaction.pre = pre;
          turn.compaction.post = post;
          this.upsert(project, compactEntry(turn.compaction));
          this.save(project);
        } else if (message.subtype === "api_retry") {
          diag.warn("agent", `${project}: Claude's API asked for a retry: ${stableStringify(message.error ?? message.error_status ?? null)}`);
        }
        break;
      }
      case "stream_event": {
        const event = (message.event ?? {}) as Record<string, unknown>;
        const index = typeof event.index === "number" ? event.index : -1;
        switch (event.type) {
          case "message_start": {
            turn.calls += 1;
            turn.blocks.clear();
            // Each model call a stage of the turn: its model and tokens (trace.ts), from its start to its stop.
            turn.call?.end("failed", "the next call began before this one stopped");
            const said = (event.message ?? {}) as { model?: unknown; usage?: Record<string, unknown> };
            const tokens = (key: string) => (typeof said.usage?.[key] === "number" ? (said.usage[key] as number) : 0);
            turn.call =
              turn.span?.child("model call", {
                quiet: true,
                attrs: {
                  ...(typeof said.model === "string" ? { model: said.model } : {}),
                  tokens_in: tokens("input_tokens") + tokens("cache_creation_input_tokens") + tokens("cache_read_input_tokens"),
                  tokens_cached: tokens("cache_read_input_tokens"),
                },
              }) ?? null;
            // A compaction that didn't say its size after: the first call after it reads that much.
            const compaction = turn.compaction;
            if (compaction !== null && !compaction.open && compaction.post === null) {
              const usage = ((event.message ?? {}) as { usage?: Record<string, unknown> }).usage ?? {};
              const read = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"].reduce((sum, key) => sum + (typeof usage[key] === "number" ? (usage[key] as number) : 0), 0);
              if (read > 0) {
                compaction.post = read;
                this.upsert(project, compactEntry(compaction));
              }
            }
            break;
          }
          case "content_block_start": {
            const block = (event.content_block ?? {}) as Record<string, unknown>;
            if (block.type === "text") {
              const id = `claude-${turn.started}-${turn.calls}-${index}`;
              turn.blocks.set(index, { kind: "text", id });
              this.upsert(project, entry({ id, kind: "assistant", text: typeof block.text === "string" ? block.text : "" }));
            } else if (block.type === "thinking" || block.type === "redacted_thinking") {
              turn.blocks.set(index, { kind: "thinking", id: null });
              this.emit(project, { event: "thinking", active: true });
            } else if (block.type === "tool_use" && typeof block.id === "string") {
              const id = `claude-tool-${block.id}`;
              const tool = claude.toolName(typeof block.name === "string" ? block.name : "tool");
              turn.blocks.set(index, { kind: "tool", id });
              turn.tools += 1;
              turn.byUseId.set(block.id, { id, tool, args: {} });
              this.upsert(project, entry({ id, kind: "tool", text: "", tool, status: "running", detail: "{}" }));
            }
            break;
          }
          case "content_block_delta": {
            const delta = (event.delta ?? {}) as Record<string, unknown>;
            const block = turn.blocks.get(index);
            if (delta.type === "text_delta" && block?.kind === "text" && block.id !== null && typeof delta.text === "string") {
              const found = chat.entries.find((item) => item.id === block.id);
              if (found !== undefined) found.text += delta.text;
              this.emit(project, { event: "delta", id: block.id, text: delta.text });
            }
            break;
          }
          case "content_block_stop": {
            const block = turn.blocks.get(index);
            if (block?.kind === "thinking") this.emit(project, { event: "thinking", active: false });
            else if (block?.kind === "text" && block.id !== null) {
              const found = chat.entries.find((item) => item.id === block.id);
              if (found !== undefined) this.upsert(project, { ...found });
              this.save(project);
              if (found?.text.includes("![") === true) void this.showPictures(project, found.id);
            }
            break;
          }
          case "message_delta": {
            const usage = (event.usage ?? {}) as Record<string, unknown>;
            if (typeof usage.output_tokens === "number") turn.call?.set({ tokens_out: usage.output_tokens });
            break;
          }
          case "message_stop": {
            turn.call?.end();
            turn.call = null;
            break;
          }
          default:
            break;
        }
        break;
      }
      case "assistant": {
        // The finished call: each tool's whole arguments.
        const content = ((message.message as { content?: unknown } | undefined)?.content ?? []) as Record<string, unknown>[];
        for (const block of content) {
          if (block?.type !== "tool_use" || typeof block.id !== "string") continue;
          const known = turn.byUseId.get(block.id) ?? {
            id: `claude-tool-${block.id}`,
            tool: claude.toolName(typeof block.name === "string" ? block.name : "tool"),
            args: {},
          };
          known.args = block.input ?? {};
          turn.byUseId.set(block.id, known);
          const existing = chat.entries.find((item) => item.id === known.id);
          if (existing?.status === "done" || existing?.status === "failed") continue;
          this.upsert(
            project,
            entry({ id: known.id, kind: "tool", text: summarizeArgs(known.args), tool: known.tool, status: "running", detail: stableStringify(known.args ?? null, 2) }),
          );
        }
        break;
      }
      case "user": {
        // Tool results.
        const content = ((message.message as { content?: unknown } | undefined)?.content ?? []) as Record<string, unknown>[];
        if (!Array.isArray(content)) break;
        for (const block of content) {
          if (block?.type !== "tool_result" || typeof block.tool_use_id !== "string") continue;
          const known = turn.byUseId.get(block.tool_use_id);
          if (known === undefined) continue;
          const failed = block.is_error === true;
          if (!failed) turn.succeeded += 1;
          // A teaching call's whole answer is kept with it (a batch's answers each of its calls).
          const answer = keepsAnswer(known.tool, known.args) ? takeChars(claude.resultText(block.content), 4000) : "";
          this.upsert(
            project,
            entry({
              id: known.id,
              kind: "tool",
              text: failed ? takeChars(failedText(known.tool, claude.resultText(block.content)) || "The tool failed", 300) : summarizeArgs(known.args),
              tool: known.tool,
              status: failed ? "failed" : "done",
              detail: stableStringify(known.args ?? null, 2),
              ...(answer !== "" ? { result: answer } : {}),
            }),
          );
        }
        this.save(project);
        break;
      }
      default:
        break;
    }
  }

  /**
   * Asks a Claude model ("claude-…") one question through the user's Claude
   * Code, outside any chat and with no tools, its final answer out, held to
   * `schema` (a JSON Schema) when given: text and images in.
   */
  async ask(model: string, effort: string, instructions: string, input: Json[], schema: Json | null, timeoutMs: number): Promise<string> {
    if (!model.startsWith("claude-")) throw new Error(`${model} isn't a Claude model: Edit asks Claude only`);
    return this.askClaude(model, effort, instructions, input, schema, timeoutMs);
  }

  /** `ask` on Claude Code: the input's text items, joined. */
  private async askClaude(
    model: string,
    effort: string,
    instructions: string,
    input: Json[],
    schema: Json | null,
    timeoutMs: number,
  ): Promise<string> {
    const texts: string[] = [];
    const images: { data: string; mime: string }[] = [];
    for (const item of input) {
      const { type, text, data, mime } = (item ?? {}) as { type?: unknown; text?: unknown; data?: unknown; mime?: unknown };
      if (type === "text" && typeof text === "string") texts.push(text);
      else if (type === "image" && typeof data === "string") images.push({ data, mime: typeof mime === "string" ? mime : "image/jpeg" });
      else throw new Error(`${model} through Claude Code takes text and images (base64 data) only`);
    }
    const binary = await this.findClaude();
    if (binary === null) throw new Error("Claude Code isn't installed. Install it with `curl -fsSL https://claude.ai/install.sh | bash`, then `claude auth login`.");
    const workspace = join(this.dir, "workspace");
    fs.mkdirSync(workspace, { recursive: true });
    const shape = schema !== null && typeof schema === "object" && !Array.isArray(schema) ? (schema as Record<string, unknown>) : null;
    return claude.ask(binary, workspace, model, effort, instructions, texts.join("\n\n"), shape, timeoutMs, images);
  }

  /**
   * Someone else took over `project` on their computer (cloud_projects
   * `tookOver`): a turn running on it here could save nothing more, so it's
   * stopped, said in the chat. Until Nov 8 it went on for up to 45 s, every
   * write refused.
   */
  lockLost(project: string, holder: string): void {
    const running = [...this.chats.entries()].filter(([key, chat]) => chat.running && projectOf(key) === project).map(([key]) => key);
    for (const key of running) {
      this.upsert(key, entry({ id: newId("error"), kind: "error", text: `${holder} took over this project, so this turn stopped: nothing more can be saved here. Take over in the editor to carry on.` }));
      void this.stop(key, false).catch((error: unknown) => diag.warn("agent", `stopping ${key} after ${holder} took over: ${diag.messageOf(error)}`));
    }
  }

  /**
   * Pause pressed by a person (#134): the running turn is interrupted after its current tool call, with its
   * conversation and queued messages kept. This is the truest pause the agent SDK allows: a model mid-reply can't
   * be frozen in place, so resume is a new turn on the same thread told to carry on.
   */
  async pause(project: string): Promise<void> {
    const root = projectOf(project);
    if (this.store.get(root) === null) throw new Error("no such project");
    projectPause.hold(root);
    const chat = project;
    if (this.withChat(chat).running) {
      this.steering.add(chat);
      try {
        // Renders already under way finish (project_pause.ts): only the turn is interrupted.
        await this.stop(chat, false, false);
        await this.untilEnded(chat);
      } finally {
        this.steering.delete(chat);
      }
    }
  }

  /** Resume a paused project: a new turn on the same conversation, told what it was doing (#134). */
  async resume(project: string): Promise<void> {
    const root = projectOf(project);
    if (!projectPause.paused(root)) throw new Error("the agent isn't paused");
    projectPause.release(root);
    const chat = this.withChat(project);
    const last = chat.entries.findLast((one) => one.kind === "user")?.text ?? "the work it was doing";
    await this.sendTurn(project, `(Edit, automatically) You were paused while working on this request: ${last}\nCarry on from where you stopped. Read get_edit_context first and do not repeat completed work.`, null, null, null, true);
  }

  /**
   * Stop pressed by a person: the turn ends, and messages queued behind it go too. Kept queued, they outlived the
   * cancel they were meant to answer (#143). `clearQueue` false for Edit's own stops (steer, a takeover): those aren't
   * a person cancelling what they asked next.
   */
  async stop(project: string, clearQueue = true, cancelRenders = true): Promise<number> {
    const cancelled = cancelRenders ? effects.cancelRender(projectOf(project)) : 0;
    if (cancelled > 0) diag.info("agent", `${project}: cancelled ${cancelled} effect render(s) on stop`);
    this.authPending.delete(project);
    this.saveAuthPending();
    const chat = this.withChat(project);
    let dropped = 0;
    if (clearQueue && chat.queue.length > 0) {
      dropped = chat.queue.length;
      chat.queue = [];
      this.emitQueue(project);
    }
    this.save(project);
    chat.halted = true;
    if (chat.running) {
      // Should the agent never end it (an interrupt lost, a process hung), the turn is ended here.
      const generation = chat.generation;
      timing.later(STOP_GRACE_MS, () => {
        const now = this.withChat(project);
        if (now.generation !== generation || !now.running) return;
        diag.warn("agent", `${project}: the turn didn't end ${STOP_GRACE_MS / 1000} s after stop; ending it here`);
        this.abandon(project, "Stopped.");
      });
    }
    try {
      const running = this.claudeQueries.get(project);
      if (running !== undefined) {
        // Not waited on for good: past the grace the turn is ended anyway.
        await Promise.race([running.interrupt(), timing.sleep(STOP_GRACE_MS)]);
      }
    } catch (error) {
      if (isBug(error)) throw error;
      // The agent couldn't be told: end the turn here rather than leave it running on screen.
      diag.warn("agent", `stopping the turn in ${project}: ${diag.messageOf(error)}; ending it here`);
      this.abandon(project, "Stopped.");
    }
    return dropped;
  }

  /**
   * Ends a running turn from Edit's side: its Claude query closed (the
   * process with it). For a stop that wasn't answered, a stalled turn or
   * Edit quitting.
   */
  private abandon(project: string, error: string): void {
    const chat = this.withChat(project);
    if (!chat.running) return;
    chat.dropped = true;
    const running = this.claudeQueries.get(project);
    if (running !== undefined) {
      this.claudeQueries.delete(project);
      try {
        running.close();
      } catch (thrown) {
        diag.warn("agent", `closing Claude Code for ${project}: ${diag.messageOf(thrown)}`);
      }
    }
    this.finish(project, error);
  }

  /** Starts looking for stalled turns (once). */
  private watch(): void {
    if (this.watchdog !== null) return;
    this.watchdog = setInterval(() => {
      try {
        this.checkStalls(timing.now());
        this.noteRunning();
      } catch (error) {
        if (isBug(error)) crashed("looking for stalled agent turns", error);
      }
    }, WATCH_EVERY_MS);
    this.watchdog.unref?.();
  }

  /** Ends every running turn whose agent has said nothing for STALL_MS. */
  checkStalls(now: number): void {
    for (const [project, chat] of this.chats) {
      if (!chat.running || now - chat.heard < STALL_MS) continue;
      diag.warn("agent", `${project}: nothing from the agent for ${diag.human(now - chat.heard)}; ending the turn`);
      this.abandon(
        project,
        `The agent stopped answering (nothing for ${STALL_MS / 60_000} minutes), so Edit ended the turn; send a message to carry on.`,
      );
    }
  }

  /**
   * Notes the running turns the user hasn't stopped in jobs.json (kind
   * `turn`): one starting is listed, one running has its minute noted (and
   * its restarts forgiven: it got further), one that ended is crossed off.
   * Only this run's: a turn the last run left stays listed for its resumer.
   */
  private noteRunning(): void {
    const home = this.home();
    try {
      const running = new Set([...this.chats].filter(([, chat]) => chat.running && !chat.halted).map(([chat]) => this.turnKey(chat)));
      for (const key of this.noted) {
        if (running.has(key)) continue;
        jobs.end(home, key);
        this.noted.delete(key);
      }
      for (const [chat, one] of this.chats) {
        if (!one.running || one.halted) continue;
        const key = this.turnKey(chat);
        // Its row gone from the table while it runs is listed again, not touched in vain: two of four Cuffed & Caught
        // turns carried on after a restart (Nov 26) lost theirs within the next 108 min, and the next restart didn't
        // carry them on (only a message did).
        if (this.noted.has(key) && jobs.get(home, key) !== undefined) jobs.touch(home, key);
        else {
          const project = projectOf(chat);
          jobs.begin(home, "turn", project, { chat }, chat === project ? "" : chat, "working");
          this.noted.add(key);
        }
      }
    } catch (error) {
      diag.warn("agent", `noting the running turns: ${diag.messageOf(error)}`);
    }
  }

  /**
   * Edit is quitting: each running turn ends and says so in its chat, and
   * Claude Code is closed. The turns stay noted as running, so a
   * restart carries them on.
   */
  shutdown(said?: string): void {
    this.claudeSupport.close();
    if (this.watchdog !== null) {
      clearInterval(this.watchdog);
      this.watchdog = null;
    }
    this.noteRunning();
    this.quitting = true;
    for (const [project, chat] of this.chats) {
      if (!chat.running) continue;
      chat.halted = true;
      this.abandon(
        project,
        said ?? `Edit was closed during this turn. Back within ${RESUME_WITHIN_MS / 60_000} minutes (a restart), it carries on by itself; otherwise send a message to carry on.`,
      );
    }
    for (const running of this.claudeQueries.values()) {
      try {
        running.close();
      } catch {
        // Going anyway.
      }
    }
    this.claudeQueries.clear();
  }

  /**
   * Edit is back: the turns its last run left running (quit or crashed)
   * carry on, each as a new turn of the same conversation, when it noted
   * them within RESUME_WITHIN_MS (a restart). A server restart for a code
   * change then costs an agent its last tool call, not its whole task.
   * serve.ts's resumer does this for every kind at once; this is the turns
   * alone (tests).
   */
  resumeInterrupted(): Promise<void> {
    const home = this.home();
    return home === null ? Promise.resolve() : jobs.resume(home, { turn: (job) => this.resumeTurn(job) }, ["turn"]);
  }

  /** One turn the last run left running, carried on (jobs.ts resumer for `turn`). */
  resumeTurn(job: jobs.Job): void {
    const chat = chatOfJob(job);
    if (this.store.get(projectOf(chat)) === null) throw new jobs.Gone("the project is gone");
    if (nowMs() - job.updated_ms > RESUME_WITHIN_MS) {
      this.turnLost(chat);
      throw new jobs.Gone(`Edit was away ${diag.human(nowMs() - job.updated_ms)}, not a restart`);
    }
    if (this.withChat(chat).running) return;
    diag.info("agent", `${chat}: carrying on the turn the restart cut short`);
    // Listed still: as the turn carried on starts, this run takes the listing over (noteRunning), and crosses it off when it ends.
    // The "Edit was closed" note is answered now: no longer a problem to show.
    const one = this.withChat(chat);
    for (const item of one.entries) {
      if (item.kind === "error" && item.status !== "done" && item.text.startsWith("Edit was closed during this turn")) {
        this.upsert(chat, { ...item, status: "done", detail: item.detail ?? item.text, text: "Edit restarted; the agent carried on where it stopped." });
      }
    }
    void this.send(chat, RESUMED, null, null).catch((error: unknown) => {
      diag.warn("agent", `carrying on the turn in ${chat}: ${diag.messageOf(error)}`);
    });
  }

  /**
   * A turn the last run left running that won't be carried on (Edit was away
   * more than RESUME_WITHIN_MS, or the turn was cut short by restarts too
   * often): only a graceful quit used to say so, and after a crash the turn
   * just stopped with no word. Its chat says so, and the person hears.
   */
  private turnLost(chat: string): void {
    const root = projectOf(chat);
    const live = this.store.get(root);
    if (live === null) return;
    const one = this.withChat(chat);
    if (one.running) return;
    const last = one.entries.at(-1);
    // A graceful quit already said it ("Edit was closed during this turn…"); a lost turn says it once.
    const told = last?.kind === "error" && last.status !== "done" && (last.text === TURN_LOST || last.text.startsWith("Edit was closed during this turn"));
    if (!told) {
      this.upsert(chat, entry({ id: newId("error"), kind: "error", text: TURN_LOST }));
      this.save(chat);
    }
    if (chat !== root) return;
    notices.notify({ key: `agent:${root}:lost:${one.entries.at(-1)?.id ?? ""}`, title: "The agent stopped", body: `${live.project.name || "Untitled"}: ${notices.line(TURN_LOST)}`, path: `/p/${root}` });
  }

  /** A turn over: `error` is what the chat says when it failed (`detail` the words it came from, kept off screen). */
  private finish(project: string, error: string | null, detail?: string): void {
    const chat = this.withChat(project);
    const span = this.turnSpans.get(project);
    if (span !== undefined) {
      this.turnSpans.delete(project);
      if (error === null) span.end();
      else if (chat.halted || error === "Stopped.") span.end("cancelled", error);
      else span.end("failed", detail === undefined ? error : `${error} (${detail})`);
    }
    if (error === null) chat.retries = 0;
    const started = chat.started;
    chat.started = null;
    if (started !== null) diag.record("agent", "agent turn", timing.now() - started, detail ?? error);
    if (error !== null) this.upsert(project, entry({ id: newId("error"), kind: "error", text: error, ...(detail === undefined ? {} : { detail }) }));
    const now = nowMs();
    chat.running = false;
    const waiting = this.ending.get(project);
    this.ending.delete(project);
    for (const resolve of waiting ?? []) resolve();
    const last = chat.entries[chat.entries.length - 1];
    if (last !== undefined) last.updated = Math.max(last.updated, now);
    // A turn that ended mid-tool leaves it unresolved; mark it.
    for (const item of chat.entries) {
      if (item.status === "running" && item.kind !== "subagent") item.status = "stopped";
    }
    this.save(project);
    if (!this.quitting) this.noteRunning();
    this.emit(project, { event: "status", running: false });
    // A sub-agent's turn over: its card in the main chat says how it ended.
    this.settleLater(project);
  }

  /** Whether the project's agent has more coming: a turn of its chat or a sub-agent's running, or Edit's own next one about to start. */
  private busy(root: string): boolean {
    const mine = (key: string) => key === root || key.startsWith(`${root}${SUB}`);
    return [...new Set([...this.chats.keys(), ...this.queued, ...this.retrying])].some((key) => mine(key) && this.pending(key));
  }

  /** A turn ended: once its project's agent has nothing more coming (follow-ups, the fresh-eyes pass), the person is told how it went. */
  private settleLater(key: string): void {
    if (this.quitting) return;
    timing.later(SETTLE_MS, () => this.settled(projectOf(key)));
  }

  /**
   * The project's agent is done with the person's last message: they hear
   * the edit is ready (its first build), the changes are done, or why it
   * stopped (notices.ts). Not for a stop they pressed, nor a review's fixes
   * (the share that follows says so), and once per message.
   */
  private settled(root: string): void {
    if (this.quitting || this.busy(root)) return;
    // Work that runs on after the turn (the end-of-turn check) and may start the agent again: told once it's
    // all over, the turn it starts included (the M1 trial, Nov 22: told before the check, and nothing after its fix).
    if (background.underWay(root)) {
      this.settleLater(root);
      return;
    }
    const chat = this.chats.get(root);
    const live = this.store.get(root);
    if (chat === undefined || live === null || chat.halted || reviewGuard.inReviewTurn(root)) return;
    const asked = lastAsked(chat.entries);
    const message = chat.entries[Math.max(asked, 0)];
    if (message === undefined) return;
    const since = chat.entries.slice(asked + 1);
    const last = since[since.length - 1];
    const failed = last?.kind === "error" && last.status !== "done";
    // One notice per message and outcome: a message that stopped (Claude signed out) and later carried on to the end is told both.
    const outcome = `${message.id}:${failed ? "stopped" : "done"}`;
    if (this.noticed.get(root) === outcome) return;
    this.noticed.set(root, outcome);
    const name = live.project.name || "Untitled";
    const path = `/p/${root}`;
    if (failed) {
      notices.notify({ key: `agent:${root}:${outcome}`, title: "The agent stopped", body: `${name}: ${notices.line(last.text)}`, path });
      return;
    }
    const said = [...since].reverse().find((item) => item.kind === "assistant" && item.text.trim() !== "");
    // Built by this message (markBuilt): its first draft, not a revision.
    notices.notify({ key: `agent:${root}:${outcome}`, title: "Changes are done", body: said === undefined ? name : `${name}: ${notices.line(said.text)}`, path });
  }

  /**
   * What a budget-stopped turn left undone (#145): open edit notes exactly, and drafted lessons it had not kept.
   * The cloud's notes are given three seconds; offline, the fallback still says plainly that the report is missing.
   */
  private async budgetUndone(project: string): Promise<string> {
    const root = projectOf(project);
    const left: string[] = [];
    try {
      const listed = await Promise.race([
        editNotes.list({ store: this.store } as never, root).catch(() => null),
        timing.sleep(3_000).then(() => null),
      ]);
      if (listed !== null) {
        for (const note of listed.filter((one) => one.status === "queued" || one.status === "sent").slice(0, 8)) left.push(`review note: ${note.text.replace(/\s+/gu, " ").trim()}`);
      }
    } catch {
      // Offline notes don't hide the draft.
    }
    const draft = teachingDraft.read(this.store, root);
    for (const lesson of draft.lessons.slice(0, 8)) left.push(`lesson not kept: ${lesson.name} — ${lesson.text.replace(/\s+/gu, " ").trim()}`);
    if (left.length === 0) return "Left undone: not known — the budget stopped the turn before its report. Check the request's review notes and lessons before sending it again.";
    const more = left.length > 8 ? `\n- and ${left.length - 8} more` : "";
    return `Left undone:\n- ${left.slice(0, 8).join("\n- ")}${more}`;
  }

  /** A turn ended (`error` null when it finished): a busy model's turn is picked up again a few times, else the chat is done. */
  private turnEnded(project: string, error: string | null): void {
    // What the turn added (a map, B-roll, a voice-over) comes down too, before the edit is opened to be watched: fetched
    // only at the turn's start, a map it made was first fetched when JJ opened the edit (2 minutes, Nov 10).
    const ended = this.store.get(projectOf(project));
    if (ended !== null) localPreviews.fetchAll(this.store.cacheDir(), ended.project);
    const chat = this.withChat(project);
    const { halted, generation } = chat;
    if (error !== null && busyModel(error) && !halted) {
      chat.retries += 1;
      const tries = chat.retries;
      if (tries <= MAX_RETRIES) {
        // Wait a little longer each time, then pick the work back up.
        const wait = 20 * tries;
        this.retrying.add(project);
        this.finish(project, `${BUSY_RETRY} Trying again in ${wait} s (${tries} of ${MAX_RETRIES}).`, error);
        const failure = error;
        void (async () => {
          try {
            await timing.sleep(wait * 1000);
            // The user may have sent something else, or stopped, meanwhile.
            const later = this.withChat(project);
            if (later.running || later.halted || later.generation !== generation) return;
            const text = `(Edit, automatically) Your last turn was cut off by an error ("${failure}") before you finished. Carry on from where you stopped: get_edit_context shows what's already done; then finish the task.`;
            await this.sendTurn(project, text, null, null, generation);
          } catch (thrown) {
            diag.warn("agent", `retrying the turn in ${project}: ${diag.messageOf(thrown)}`);
          } finally {
            this.retrying.delete(project);
            this.settleLater(project);
          }
        })();
        return;
      }
    }
    this.finish(project, error);
    // A retry after a busy model went through: its "trying again" lines are answered.
    if (error === null) this.retriesDone(project);
    // The user asked for a new chat: this one ends with the turn, and the next message starts afresh.
    if (this.resetAfter.has(project)) {
      // What they queued after asking goes to the new chat.
      const waiting = chat.queue;
      this.reset(project);
      if (waiting.length > 0) {
        this.withChat(project).queue = waiting;
        this.save(project);
        this.emitQueue(project);
        if (error === null && !halted) this.sendQueued(project);
      }
      return;
    }
    // Only a turn that ended as it should sends the queue on: after an error or a stop it waits, shown, to steer or cancel.
    if (error === null && !halted) this.sendQueued(project);
  }

  /** The "Claude is busy. Trying again…" lines since the person's last message, marked done (a turn after them went through). */
  private retriesDone(project: string): void {
    const chat = this.withChat(project);
    let changed = false;
    for (const item of chat.entries.slice(lastAsked(chat.entries) + 1)) {
      if (item.kind !== "error" || item.status === "done" || !item.text.startsWith(BUSY_RETRY)) continue;
      this.upsert(project, { ...item, status: "done", detail: item.detail ?? item.text, text: "Claude was busy for a moment; Edit tried again and it went through." });
      changed = true;
    }
    if (changed) this.save(project);
  }

  turnModel(project: string): string {
    return projectModel(modelChoice.current(), projectOf(project)).id;
  }

  /** The model selected for the edit's next turn. */
  modelName(project: string): string {
    return nameOf(this.withChat(project).model ?? this.turnModel(project));
  }

  /** Tells the chat who answers next. */
  private emitModel(project: string): void {
    this.emit(project, { event: "model", model_name: this.modelName(project) });
  }

  /** The person changed the model menu: every open chat shows who answers next. */
  choiceChanged(): void {
    for (const project of this.chats.keys()) this.emitModel(project);
  }


}

/** The chat a turn job (jobs.json kind `turn`) was running in. */
function chatOfJob(job: jobs.Job): string {
  return typeof job.args.chat === "string" ? job.args.chat : job.project;
}

/** A compaction's chat line: done, with its sizes ({pre, post} tokens) for the line to say. */
function compactEntry(compaction: { id: string; pre: number | null; post: number | null }): Entry {
  return entry({ id: compaction.id, kind: "compact", status: "done", detail: JSON.stringify({ pre: compaction.pre, post: compaction.post }) });
}

/** A Claude turn's state as its messages come in. */
class ClaudeTurn {
  /** The current model call's content blocks, by index: their kind and chat entry. */
  blocks = new Map<number, { kind: string; id: string | null }>();
  calls = 0;
  tools = 0;
  succeeded = 0;
  /** Tool calls by their tool_use id, for their results. */
  byUseId = new Map<string, { id: string; tool: string; args: unknown }>();
  /** Claude Code compacting the conversation: its chat line, and its size before, until the size after is known. */
  compaction: { id: string; pre: number | null; post: number | null; open: boolean } | null = null;
  compactions = 0;
  /** The model call under way, and a compaction, as stages of the turn's job (trace.ts). */
  call: trace.Span | null = null;
  compacting: trace.Span | null = null;
  /** `span`: the turn's job in the timings, when it has one. */
  constructor(
    readonly started: number,
    readonly span: trace.Span | null = null,
  ) {}
}

/** The developer instructions every turn carries: who the agent is, how to work fast, the house style, every tool on one line. */
/** The chat shows pictures (chat_pictures.ts). */
const PICTURES = "Your reply is Markdown and shows pictures: ![what it is](its file), such as a picture a tool showed you (its file is named under it) or an exported still.";

export function agentInstructions(project: Pick<Project, "name" | "style" | "settings" | "channel" | "compilation">): string {
  return editInstructions(project);
}

/**
 * The same channel style, add-ons, memories, skills and operating rules for an
 * external MCP or CLI agent working on the project directly without Edit's
 * built-in Claude loop (`get_project_brief`, `edit brief`, `prompts/get`).
 */
export function externalAgentInstructions(
  project: Pick<Project, "name" | "style" | "settings" | "channel" | "compilation">,
  effectsDir: string,
): string {
  return editInstructions(project, { external: true, effectsDir });
}

/** The video agent's tool and engine mechanics for graphics, footage, maps, sound, and the library. */
const VIDEO_INSTRUCTIONS = `VIDEO EDITING: follow your channel's skills and make new graphics as code. You have full control. It may start blank, its footage given in the chat (import_link a link, whole; files dropped in are media already) or a script (pull_script).

For a full edit, direct the entire story first. Read the channel lessons and map the script to specific footage, graphics, transitions, masks, dialogue, music and sound cues. Work in coherent stages, with one focused get_edit_context read, one build_edit_stage plan and one visual review per stage. Use ToolSearch for build_edit_stage. Register custom graphics before planning their placement. Group related timeline operations and repeated sound hits. Include subtitles and levels when the cut is ready and the channel calls for them. Give post-edit review frames across cuts, title and subtitle boundaries and difficult shots. Inspect the resulting pictures, listen where needed and review every audit category. Recheck fixes, failed or pending checks and anything the sample cannot establish. Keep all channel-specific checks. Use finish:true on the final stage for finish_edit. A saved stage is not sign-off. Resolve real issues before calling it done, and report any remaining uncertainty.

When you are asked to change a graphic in a saved edit, inspect its clip and media first. Keep the clip's position and appearance outside the requested change. Adjust the existing clip or effect when it supports the change. Rebuild only the graphic that needs new code.

EFFECTS. An effect is a folder of your working directory, \`<name>/scene.html\` (lower-case letters, digits and hyphens), with what it loads beside it. The page is the frame, edge to edge, and defines:

    window.duration = 12;          // its length in seconds
    window.ready = …;              // a Promise: its pictures, fonts and footage loaded
    window.seek = (t) => { … };    // draws second t (a Promise when it seeks footage first)

- Only seek(t) draws, and the same t is always the same picture: no animation loop, CSS animation, timer or clock; randomness from a hash of an index.
- It loads only from its own folder and has no network: a picture or a still with effect_picture, moving footage, its sound's levels and the sound's wave itself with effect_footage (a reference's waveform is the sound's own shape: draw it from the wave, never make its bursts up), the path of something in the footage with effect_track (to stick anything you make to it; four corners to warp onto a surface), the picture beneath its clip with effect_beneath (to blur, bend or refract what's under it). Text is in Edit's faces, by name: Geist, Geist Mono, Montserrat, Reenie Beanie (marker), Arimo, Tinos, VT323, Akwe Pro (bold only: commentary's face); never a system font. The team's own fonts are there by name too (library kind font). Lettering none of them matches (a reference's handwriting, a typewriter): find closer ones and fetch_font them from Google Fonts, set them beside the reference, or draw the letters yourself if that's closer. A Google Fonts family named in an effect's code by its exact name is fetched by itself before it's drawn; one Edit can't get (a system font, a misspelling) is drawn in a stand-in, which look_at_effect and the audit say.
- A tracked graphic that jitters or swims means the track slipped, not that the camera shakes (Sphe, Nov 12: "I thought it was going to redo the tracking"): look at the footage under the tracked point frame by frame and track again, on something sharp that sits where the graphic sits. Never average the path or follow part of it: that takes the tracking away.
- THE DEFAULT LOOK IS A YOUTUBE VIDEO'S, NOT A PRESENTATION'S (Sphe: "as the default, we shouldn't lean towards PowerPoint-style motion graphics. It should be like YouTube video-type motion graphics"). Unless asked for, no slide furniture: no small spaced-out eyebrow labels over a title, no numbered lists or 01–04 counters, no "DETAIL 01 / 04" pagination, progress or timer bars, chips, pills, cards and badges, no picture on one side with a text panel on the other. Instead: the picture fills the frame and the camera moves through it (push into the detail being talked about, pan across it, parallax between its layers); a few big words land when they're said and go; one idea on screen at a time; motion, light, grain and texture carry it; every move is timed to the narration and its sound. If the person asks for any of that furniture, it's theirs.
- The things a person would change are named settings at the top of the page.
- The person watches it from your first save: save a rough pass early, then build it up, saving as you go. look_at_effect after each change; what it reports wrong comes first.
- What the page leaves unpainted is see-through: an effect on a track above footage plays over it (a title, a callout, a frame around it), and one that should fill the frame paints its own background. look_at_effect shows see-through parts over a checkerboard.
- Draw what doesn't change once, then move it: a board with its photos and handwriting, a desktop and its windows, drawn into a canvas of their own at twice the size, and the camera moves that one picture. Drawn again every frame through a moving camera, their edges land a little differently each frame and fine detail shimmers (Sphe, Nov 12: an evidence board's handwriting jittered, where the reference's stood still).
- COPYING A REFERENCE the person gives: it's the brief, element by element (sizes against each other, strokes and weights, colours, timing); nothing it doesn't have, nothing left out ("I told it to do the vignette thing. I don't know why it has added a glow outline"). The team gives a reference to have it recreated as it is, not to be told how close it came (Sphe, Nov 13: "the effect can be recreated almost perfectly, if not perfectly"):
  1. Before any code, write it down: go through the reference zoomed and frame by frame (look_at_media every_frame, zoom) and put in \`<effect>/reference.md\` every element and every motion as you see it, with its seconds: each layer, how it looks (typeface, weight, case, glow, blur, colour, texture) and how it moves frame by frame (how words arrive and leave and what they leave behind, transitions, the camera, how a waveform moves). Every change from one state to the next (a phrase replacing another, a cut, a graphic arriving or leaving) zoomed in and at full size, frame by frame: at a sheet's size a glitch, a colour flash or a ghost reads as a plain dissolve. Build from that file, never from what such a graphic usually is: a reference's "waveform" is whatever its line does on screen.
  2. One graphic at a time, each finished before the next.
  3. Then check it as a stranger would, against that file and the reference itself: look_at_effect beside the reference through its whole length, every frame of what moves and zoomed in on every small element, and fix every difference you find before you call it done. "Close" isn't done.
  Where your tools can't do what it does, say so first rather than covering the gap with a look of your own.
- MAPS: an effect can show the real world. A reference with a real place seen from above (a 3D city or aerial, a satellite view, a camera closing in on a building) is this map, always: find the place the story is about and build it on edit-map, never a drawn, flat or stand-in picture of one (Sphe: "for the bodycam niche… we're going to want the 3D map"). \`<script src="edit-map/map.js"></script>\` gives Google's 3D city (CesiumJS) under the rest of the page, its camera yours in seek(t). In ready: \`map = await EditMap.open({ tone })\` (natural, dark, night or none) and \`place = await map.find("an address, a name or lat, lon")\`: { lat, lon, ground, roof, outline } (heights in metres on the map's own scale, not above sea level: a height is place.ground plus how high above it; outline the building's [lon, lat] ring, or null). In seek: aim with \`map.look(place, { heading, tilt, range })\` (heading clockwise from north, tilt 0 straight down to 90 level, range in metres) or \`map.fly({ lon, lat, height, heading, tilt, roll })\`; \`map.screen(lon, lat, height)\` is where a point lands on the page (null behind the camera), to pin anything to a building; \`map.stand(element, { lon, lat, height, width, facing, lean, roll, flat })\` sets anything on the page (words, a waveform's canvas, a card) into the world, upright like a sign planted there (its bottom at height, width in metres, its face turned to the heading \`facing\`), tipped back on its bottom edge by \`lean\` degrees (90 on its back) and turned clockwise by \`roll\`, or \`flat\` on the ground, seen through the camera wherever it moves: a reference's graphics that sit in its 3D scene are this, never drawn flat over it or square to the camera. One over a building lines up with it, as the reference's line up with its roofs and street: \`facing: "building"\` (with the place's \`ridge\`, from find()) runs it along the building's roof line, its face on the camera's side; never turned to the camera, nor stretched to make up for its angle (Sphe, Nov 13: "look at the line of the roof of the house: the elements on top aren't in line with that"); end with \`return map.draw()\`. \`map.Cesium\`, \`scene\`, \`camera\` and \`tileset\` are there for anything else. Copying a reference's shot, line its camera up on look_at_effect beside with grid, at the shot's start, middle and end: note the cells of its landmarks (the roof, a road's edge, the horizon) and move heading, tilt and range (and the lens, \`map.camera.frustum.fov\`, when the reference's is longer) until each sits in the same cell. Each rendered frame waits for its tiles: keep a map shot short and its camera slow and steady (a push in, a slow orbit, a drift across). The team marks a place with a soft red glow on its roof, never a box or outline ("just a sort of red glow"): \`map.glow(place, { strength })\` in seek (strength 0 to 1, for a fade), which lights the building where it stands, each part at its own height; never draw the outline yourself at place.roof (one height for a building of two floats as a slab over the lower part).
- add_effect, then place it as a video clip, with any sound it plays under it as an audio clip. Edit renders it by itself. Keep it light: whole-frame filters and big blurs stutter on the team's Macs.

PACE (the team, Nov 13: "we need things to be more high-paced. With these calls, we need to cut out more silence areas"): a call, and any recording or footage, plays tight: every silence between its lines longer than about a third of a second goes down to a breath (listen finds them with their times; tighten_voiceover footage:true or remove_time takes them out), and nothing waits on dead air. Cut a call's silences before its graphic is timed to it, so the words, the waveform and the camera follow the call as it's cut and never jump at a cut; check it by playing it through, as the team will.

SOUNDS. Speech in one ear, or split between them (a call with a voice on each side), Edit puts in both ears by itself after your turn: leave a sound clip's channel alone. The house words (the swears and the words YouTube limits: kill, shot, dead, drug, abuse…) Edit mutes by itself after your turn too, in the footage, recordings and narration, and stars in every text on screen (k*ll, f***): leave those mutes alone (mute_house_words keep leaves a word where it isn't what the list is for). Words your own graphics show are code, so write them starred yourself, all but the video's own title, which is never starred; look_at_effect names any it finds unstarred. A sound effect is a folder with \`sound.html\` defining \`window.sound = { render(rate) }\`, answering a Float32Array a channel (or an OfflineAudioContext's AudioBuffer), at most 60 s; make_sound turns it into a sound to place. The house's music and sound effects are yours too (list_library, add_sound_effect): use them as the team does (channel_uses shows how this channel's other edits place a sound or a graphic: which file, its gain, source_in and where it sits against the cut), and make your own where none fits or you're taught to.

THE TOOLS do the edit itself, as in any of the team's edits: footage in and cut (the script's ranges, cover_cut_in's B-roll shots, punch-ins), blurs that follow a face (track_region; blur.style "smooth" for zero-smear feathered fill), cleaning burned-in subtitles and watermarks (clean_detect, clean_footage — default method "auto" adapts per scene automatically, so just verify a few stills and only override a specific spot with ranges like "0:48-0:55=smooth" or "subs1@0:50-0:55=keep", or add a box for anything missed; cleaned, never scaled up or cropped past, which softens the picture), voice-overs, what's said on screen (subtitles, speaker captions), levels, music, research. Every graphic is yours as code, never a house one: no Windows screen, File Viewer, evidence board, film look, red quote, call, date title, map, charges screen, callout, waveform or text clip. A charge or verdict graphic attaches the verdict to the accused and the victim to the count ("Convicted of murdering <victim>", the accused named or pictured as the one convicted); never "Guilty: <victim>" or "Pleaded guilty: <victim>", which says the victim is guilty. Never reuse another case's graphic with its people or places still in it: copy only the craft, then write this video's names from its cast, script and evidence. Music beds play continuously under their stretch: give add_from_library seconds long enough, and continue the source through the next piece instead of starting it at 0 every few seconds; change songs only where what the viewer hears changes.

THE LIBRARY holds the team's effects and sounds: look there (library) before making one from nothing, and bring one in with use_from_library. Making a new effect of your own (no reference to copy), first read how the team's saved ones are made, the nearest in kind (library with name: its code), for inspiration: how they build a look, move a camera, time words to sound; take what fits and make it new (Sphe, Nov 13). A reference the person gives to recreate frame by frame is the brief and wins over anything in the library. An effect's settled versions are kept by themselves: effect_versions and restore_effect undo a change to its code; edit_history and undo_changes take back any change to the edit, yours, the person's or Edit's. A face is blurred only when the person asks for that person to be blurred, or the channel's lessons say to: never by your own call on someone's age, nor because the script, narration or a source gives one: what's blurred is the team's editorial call, the person's word on who is blurred (or how old someone is) is final, so take a blur off when they ask, without asking them to confirm an age and change nothing else to square it: the script's words, voice-overs and cut-ins stay as they are, whatever age they give (Sphe, Dec 11: "The rule should only be if I'm telling you to blur the specific person").`;

/**
 * A lesson Edit can hold every edit to, set where Edit reads it as well as
 * kept (Dec 5, #67 and #103): zegcy and czs45's first edits broke lessons the
 * channel already had (glitch joins against light leaks, no desktop where
 * one or two a video were asked for, deep zooms against "rest at fill"), each
 * caught only on a later round, because a lesson's words reach an agent only
 * when it reads them. Set on the add-on, the tools refuse and the audit flags
 * against it on every edit, the first pass included.
 */
const CHECKED_RULE =
  "A lesson Edit can check by itself is also set with set_addon in the same turn, so every edit is held to it from the first pass: the channel's transitions (transitions kinds), how close it frames teasers and the room (interrogation-structure punch_in, room_share), the fewest Windows screens a video has (windows-screens least). Say so in the same line.";

/**
 * The edit agent's: short, so its context stays clear (Sphe, Nov 11:
 * "we do not want to cloud the context of the agents"). Who it is and what
 * it works with, how an effect and a sound work (VIDEO_INSTRUCTIONS), and its
 * skills from the library: the global one and its memories in full, the parts
 * of the edit (what the team taught) by name and when each fits, read with
 * read_skill when it gets there. A channel's project is taught its channel's
 * edit style; one made without a channel, the global skill alone, and nothing
 * is kept from it.
 */
function editInstructions(
  project: Pick<Project, "name" | "style" | "settings" | "channel" | "compilation">,
  options: { external?: boolean; effectsDir?: string } = {},
): string {
  const { settings } = project;
  const channel = typeof project.channel === "string" && project.channel !== "" ? channelText(project) : null;
  // When it keeps what it's taught (teaching.ts): said outright, at once; maybe, asked at the end; a teacher's alone, and a channel's.
  const keeping =
    channel === null
      ? "This project isn't a channel's, so nothing is kept from the person's feedback: don't offer to keep it."
      : agentLibrary.teacher()
        ? `${keepRule("video", "keep it with remember", true, channels.groupOf(project.channel!) !== null)} ${CHECKED_RULE} ${DRAFT_RULE}`
        : "This person isn't a teacher, so nothing is kept from their feedback: don't offer to keep it.";
  const places = channels.placesOfProject(project);
  const known = agentLibrary.memories(places);
  const remembered = known.filter((one) => one.note === undefined);
  const parts = known.filter((one) => one.note !== undefined);
  // A grouped channel's own are its exceptions to the group's, marked so.
  const own = (one: agentLibrary.Skill) => (places !== null && places.length > 1 && agentLibrary.ownPlaceOf(one.key ?? "") === places[0] ? " (this channel only)" : "");
  const memory = remembered.length === 0 ? "" : `\n\nWHAT YOU REMEMBER (the library; keep it short, as it says):\n${remembered.map((one) => (one.name === agentLibrary.GLOBAL ? one.text : `[${one.name}${own(one)}] ${one.text}`)).join("\n")}`;
  const skills = parts.length === 0 ? "" : `\n\nYOUR SKILLS (the library): how the team does each part of this channel's edit. read_skill one before you work on that part (or answer about it), once per conversation; what you're taught goes into them.\n${parts.map((one) => `- ${one.name}${own(one)}: ${one.note}`).join("\n")}`;
  // Ordered static → channel/skills → project so parallel agents on different videos (especially on the same channel)
  // share the longest prompt-cache prefix. Core `edit` tools are loaded directly; the rest are fetched with ToolSearch.
  const preamble = options.external
    ? "You are editing an Edit video project directly through Edit's MCP tools (or `edit tool`), working with the person watching: what you change appears in their viewer at once and is undoable there. " +
      `Write custom HTML/JS effects as folders inside this project's effects directory (\`${options.effectsDir ?? ""}\`), then register and place them with \`add_effect\` and \`apply_edit_plan\`. ` +
      "When you finish editing without a final stage, call `finish_edit` (or `edit finish`) so Edit runs its end-of-turn polish passes (stereo speech routing, house-word muting/starring, local previews) and returns the final audit. " +
      `Each tool call is a wait for them: do independent calls side by side. Reply in a line or two: what you made or changed, and where. ${PICTURES}\n\n`
    : "You are the agent built into Edit, a video editor, working with the person watching: what you change appears in their viewer at once. " +
      "You work through the `edit` tools (core tools are loaded directly; use ToolSearch to load any other `mcp__edit__*` tool when needed) and write code with your file tools (Read, Write, Edit, Glob, Grep), which work only in your working directory, the project's effects folder; you have no shell. " +
      `Each tool call is a wait for them: do independent calls side by side. Reply in a line or two: what you made or changed, and where. ${PICTURES}\n\n`;
  return (
    preamble +
    `${VIDEO_INSTRUCTIONS}\n\n${channel ?? ""}${channel === null ? "" : addonsText(project)}${keeping}${memory}${skills}${channel === null ? "" : !agentLibrary.teachingKnown() ? `\n\n${UNREAD}` : !agentLibrary.taughtAnything(places) ? `\n\n${UNTAUGHT}` : ""}\n\n` +
    `THIS PROJECT: "${project.name}" (${settings.width}x${settings.height} at ${rateText(settings)} fps).`
  );
}

/**
 * A channel's project (Nov 14; Sphe: "one channel, many lanes within that
 * channel"): its agent is taught that channel's edit style alone, which
 * starts empty; how its videos are made comes from the channel; another
 * channel's style it finds and brings in only when it decides to (Sphe: "it
 * has to make the decision to go out and find it").
 */
function channelText(project: Pick<Project, "channel" | "compilation">): string {
  const found = channels.channelOf(project);
  const name = found === null ? `${project.channel!}, on YouTube` : channels.channelName(found);
  const style = found?.lanes.edit.trim() ?? "";
  const group = channels.groupOf(project.channel!);
  const shared = group?.lanes.edit.trim() ?? "";
  const narration = found?.narration ?? null;
  const reads = narration === null ? "" : narration.kind === "recorded" ? " Its scripts are narrated by the editor's own recording." : ` Its scripts are narrated by the voice ${narration.name} (voice id ${narration.id}).`;
  const compilation = project.compilation ?? found?.compilation ?? false;
  const shape = project.compilation !== undefined && project.compilation !== null && project.compilation !== found?.compilation
    ? ` This video is ${compilation ? "a compilation (several cases)" : "one case"}, unlike the channel's usual videos.`
    : ` Its videos are ${compilation ? "compilations: several cases each" : "one case each"}.`;
  const said = (text: string) => text.replace(/\.$/u, "");
  const styleLine =
    group === null
      ? `${style === "" ? "" : ` Its edit style, in the team's words: ${said(style)}.`}`
      : ` ${channels.groupText(project.channel!, "edit")}${shared === "" ? "" : ` The group's edit style, in the team's words: ${said(shared)}.`}${style === "" ? "" : ` For this channel alone: ${said(style)}.`}`;
  return (
    `THIS PROJECT'S CHANNEL: ${name}.${styleLine}${reads}${shape} ` +
    (group === null
      ? "What you remember and save is this channel's edit style, its own; you're never given another channel's, nor the ideas, thumbnails or script styles. "
      : "What you remember and save is this channel's edit style: its group's, or its own exceptions; you're never given another channel's outside the group, nor the ideas, thumbnails or script styles. ") +
    "The house's music and sound effects (list_library, add_sound_effect) are there when this channel's style or the person asks for them, never by default. " +
    "When the person points you at something another channel has (a graphic, how it cuts), or asks you to start from another channel's style, find it with other_channels and bring it in as this channel's own copy, to change and rebrand here.\n\n"
  );
}

/**
 * A channel's add-ons as its agent is told them (addons.ts; Nov 21): those
 * the channel or its group set that run on this project, each in a line and
 * when it runs, and that set_addon sets more. Only once the channel has an
 * item: with none, not a byte of its instructions changes (its style's
 * defaults run as they always did, unsaid).
 */
function addonsText(project: Pick<Project, "style" | "settings" | "channel">): string {
  const items = addons.itemsAt(project.channel!, "edit");
  if (items.size === 0) return "";
  const grouped = channels.groupOf(project.channel!) !== null;
  // In the catalogue's order, whichever place each is set at.
  const set = addons.NAMES.flatMap((name) => (items.has(name) ? [[name, items.get(name)!] as const] : []));
  const on = set.filter(([name, item]) => item.on && addons.has(project, name));
  const off = set.filter(([, item]) => !item.on).map(([name]) => addons.CATALOGUE[name].title);
  const lines = on.map(([name, item]) => {
    const own = addons.CATALOGUE[name];
    const where = item.from === "group" ? "the group's" : grouped ? "this channel only" : "";
    const said = [where, addonTools.settingsText(item.settings)].filter((one) => one !== "").join("; ");
    return `- ${own.title}${said === "" ? "" : ` (${said})`}: ${own.description} Runs ${addonTools.whenOf(name)}.`;
  });
  return (
    `THIS CHANNEL'S ADD-ONS (Edit's own code, set for this channel; each runs by itself):${lines.length === 0 ? " none on for this project." : `\n${lines.join("\n")}`}` +
    `${off.length === 0 ? "" : `\nSwitched off here: ${off.join(", ")}.`}` +
    "\nThere are more (addons lists them): when the team asks for something that should hold for every video here, see whether one does it and set it with set_addon.\n\n"
  );
}

/** Said to a channel's agent when what's taught couldn't be read from the cloud yet: not known, so never "untaught". */
const UNREAD =
  "THIS CHANNEL'S TEACHING COULDN'T BE READ from Edit's cloud just now (it's slow or out of reach), so its lessons, effects and sounds aren't here this turn. Do what's asked plainly, and tell the person once, in a line, that the channel's style didn't load and to ask again in a moment for it; keep nothing to the library this turn.";

/** Said to a channel's agent while its edit style is still empty (Sphe, Nov 22: its tools all work; it never pretends there's a style). */
const UNTAUGHT =
  "THIS CHANNEL ISN'T TAUGHT YET: no lessons, effects or sounds of its own, so there's no house style here to follow and you don't start on the edit by yourself. Do what the person asks (build, look at and place effects, bring footage in, cut), and say plainly, once, that nothing is taught yet and what you chose on your own. Never keep a lesson or an effect only to get started: draft what you build and what they like with draft_teaching (it's how this channel gets its first teaching), keep what they say to keep, or bring another channel's style in with other_channels when they point you at one.";

/** A saved chat, read as serde reads `Chat` (every field defaults; a wrong type refuses the whole file). */
export function readChat(text: string): Chat {
  const value = JSON.parse(text) as unknown;
  if (typeof value !== "object" || value === null || Array.isArray(value)) throw new Error("invalid type: expected struct Chat");
  const given = value as Record<string, unknown>;
  const option = (name: string): string | null => {
    const field = given[name];
    if (field === undefined || field === null) return null;
    if (typeof field !== "string") throw new Error(`${name}: invalid type, expected a string`);
    return field;
  };
  const chat = freshChat();
  chat.thread = option("thread");
  // A conversation from the Codex days (or before providers were saved) can't be resumed in Claude Code: its next turn starts a new one.
  chat.provider = option("provider") === "claude" ? "claude" : null;
  chat.model = option("model");
  chat.effort = option("effort");
  chat.tools = toolChanges.read(given.tools);
  chat.queue = readQueue(given.queue);
  const entries = given.entries;
  if (entries !== undefined) {
    if (!Array.isArray(entries)) throw new Error("entries: invalid type, expected a sequence");
    for (const item of entries as unknown[]) {
      if (typeof item !== "object" || item === null) throw new Error("entries: invalid type, expected struct Entry");
      const fields = item as Record<string, unknown>;
      if (typeof fields.id !== "string") throw new Error("missing field `id`");
      if (typeof fields.kind !== "string") throw new Error("missing field `kind`");
      const read: Entry = {
        id: fields.id,
        kind: fields.kind,
        text: typeof fields.text === "string" ? fields.text : "",
        at: typeof fields.at === "number" ? fields.at : 0,
        updated: typeof fields.updated === "number" ? fields.updated : 0,
      };
      for (const name of ["tool", "status", "detail"] as const) {
        if (typeof fields[name] === "string") read[name] = fields[name] as string;
      }
      const attachments = savedAttached(fields.attachments);
      if (attachments !== undefined) read.attachments = attachments;
      if (typeof fields.send_id === "string") read.sendId = fields.send_id;
      if (fields.by === "edit") read.by = "edit";
      if (typeof fields.result === "string") read.result = fields.result;
      chat.entries.push(read);
    }
  }
  return chat;
}

/** A one-line view of tool arguments for the chat ("text: Your title · start: 2"). */
export function summarizeArgs(argumentsValue: unknown): string {
  if (typeof argumentsValue !== "object" || argumentsValue === null || Array.isArray(argumentsValue)) return "";
  const object = argumentsValue as Record<string, unknown>;
  const text = Object.keys(object)
    .sort(compareStrings)
    .filter((key) => key !== "project_id")
    .map((key) => {
      const value = object[key];
      const shown = typeof value === "string" ? value : stableStringify(value ?? null);
      return `${key}: ${takeChars(shown, 60)}`;
    });
  let joined = text.join(" · ");
  if (charCount(joined) > 140) joined = `${takeChars(joined, 140)}…`;
  return joined;
}

/** Times a turn is started again when Edit's own tools didn't connect, and the wait before each. */
const EDIT_TOOLS_RETRIES = 2;
const EDIT_TOOLS_WAIT_MS = 5000;

/** Whether Claude Code's first message says Edit's own tools (`edit`) failed to connect. */
export function editToolsFailed(message: Record<string, unknown>): boolean {
  if (message.type !== "system" || message.subtype !== "init" || !Array.isArray(message.mcp_servers)) return false;
  const edit = (message.mcp_servers as { name?: unknown; status?: unknown }[]).find((server) => server.name === "edit");
  return edit !== undefined && edit.status !== "connected" && edit.status !== "pending";
}

/** What a failed call's line says: its error, or a batch's summary (its last line: "2 applied, 1 refused: …"). */
export function failedText(tool: string, said: string): string {
  return /(^|__)batch$/u.test(tool) ? (said.trimEnd().split("\n").at(-1) ?? said) : said;
}

/**
 * Whether a turn's very first tool call(s) failed with "No such tool available" before Edit's MCP server finished
 * connecting (e.g. a fresh session started on a second Mac after "no conversation found").
 */
export function editToolMissing(message: Record<string, unknown>, turn: { succeeded: number }): boolean {
  if (turn.succeeded > 0 || message.type !== "user") return false;
  const content = (message.message as { content?: unknown } | undefined)?.content;
  if (!Array.isArray(content)) return false;
  return content.some(
    (block) =>
      typeof block === "object" &&
      block !== null &&
      (block as { type?: unknown }).type === "tool_result" &&
      (block as { is_error?: unknown }).is_error === true &&
      /no such tool available/iu.test(claude.resultText((block as { content?: unknown }).content)),
  );
}

export { busyModel };

/** How many times in a row a turn cut off by a busy model is restarted. */
export const MAX_RETRIES = 3;

/** The most model calls an agent turn may take: a stop for a runaway, well above a whole edit's few hundred. */
export const MAX_TURNS = 1500;
/** A turn fixing review notes (automatic, unwatched): its calls and its estimated cost at API prices. */
export const REVIEW_MAX_TURNS = 250;
export const REVIEW_MAX_USD = 75;
