// Script mode's questions to Claude: the user's own Claude Code through
// Anthropic's Agent SDK, as Edit's agent reaches it (claude.ts `baseOptions`:
// nothing of their setup, their plan pays). One structured answer, an answer
// that may read a folder's files (case files, frames) or search the web
// (spelling research), or a turn on Script mode's own tools (build.ts serves
// them over MCP). Writer ran a sidecar process for this; Edit's server holds
// the SDK itself.

import { AsyncLocalStorage } from "node:async_hooks";

import type * as Sdk from "@anthropic-ai/claude-agent-sdk";

import { nameOf } from "@edit/types/models";

import { baseOptions, findClaude, FULL_COMPACT_WINDOW, sdk } from "../claude.ts";
import * as claudeUsage from "../claude_usage.ts";
import * as diag from "../diag.ts";
import { claudeTurn } from "../memory.ts";
import { join } from "../paths.ts";
import * as planLimit from "../plan_limit.ts";
import * as live from "./live.ts";
import * as modelChoice from "../model_choice.ts";
import { THIS_MACHINE } from "../machine.ts";

/** The model every build and check that reads the whole script uses: Opus 5.5, pinned (revisions are `REVISION`). */
export const OPUS = "claude-opus-5-5";
export const SONNET = "claude-sonnet-5-5";
/** How hard the script's chat thinks, its builds and revisions alike: the person's pick in the model menu (model_choice.ts). */
export const effort = (): NonNullable<Question["effort"]> => modelChoice.current().effort;

/**
 * Who carries out a revision of a built script, its fresh-eyes pass included:
 * the person's pick in the model menu (Opus 5.5 or Sonnet 5.5) at their
 * thinking level; the build is always Opus's. Read once per revision, so its
 * repair turns stay on the session's model. `label` names it for the usage log.
 */
export function revision(): { model: string; effort: NonNullable<Question["effort"]>; label: string } {
  const { revision: model, effort } = modelChoice.current();
  return { model, effort, label: `Claude ${nameOf(model).split(" ")[0]!.toLowerCase()}` };
}

/** A failure, and whether asking again a minute later could help. */
export class Trouble extends Error {
  constructor(
    message: string,
    readonly again = false,
    /** The plan is used up (plan_limit.ts): asking again waits for its reset. */
    readonly limit = false,
  ) {
    super(message);
  }
}

/**
 * Claude Code compacts near 180k tokens (claude.ts `baseOptions`), but a long case's transcript alone can be more:
 * a case is taken whole however long (Sphe, Nov 18), and at 26 h of talk the build's prompt is ~320k tokens, so the
 * first compaction would summarise away the words the script is written from. A question whose prompt nears that compacts
 * only once its prompt and room to work past it are used: about 3.5 characters a token, 150k for the work, at most
 * the model's whole window (claude.ts FULL_COMPACT_WINDOW; Claude Code clamps it to the model's own).
 */
export function compactAbove(question: Pick<Question, "prompt" | "system">): { env?: Record<string, string | undefined> } {
  const tokens = Math.ceil((question.prompt.length + question.system.length) / 3.5);
  // Under ~120k tokens a prompt leaves the work its room below 180k: those questions (every case of a few hours) keep it.
  if (tokens < 120_000) return {};
  const window = Math.min(FULL_COMPACT_WINDOW, tokens + 150_000);
  return { env: { ...baseOptions("", "").env, CLAUDE_CODE_AUTO_COMPACT_WINDOW: String(window) } };
}

export interface Question {
  model: string;
  system: string;
  prompt: string;
  /** A structured answer in this shape. */
  schema?: Record<string, unknown>;
  /** Carry on an earlier session (a repair turn). */
  resume?: string;
  /** Let Claude read files in this folder, and nothing else. */
  read?: string;
  /** Let Claude search the web (WebSearch, WebFetch). */
  web?: boolean;
  /** Script mode's tools for this question, served over MCP at this address. */
  tools?: string;
  maxTurns?: number;
  effort?: "low" | "medium" | "high" | "xhigh" | "max";
  timeoutMs?: number;
  /** For the log: "Claude opus", "Claude opus (repair turn)". */
  label: string;
  signal?: AbortSignal;
  /**
   * Told while the question waits for the plan's reset (`waitingLine`), then
   * `null` once it's asked: the run shows it as its stage. Unset, the one
   * `sayingWaits` set around the run is told.
   */
  waiting?: Waiting;
}

/** Hears a question's wait for the Claude plan: the line to show, then null when it's over. */
export type Waiting = (line: string | null) => void | Promise<void>;

const waitsTold = new AsyncLocalStorage<Waiting>();

/**
 * Runs `work` with `say` told of every wait for the Claude plan's reset in it
 * (a Script build's stage: its questions are made deep inside build.ts).
 */
export const sayingWaits = <T>(say: Waiting, work: () => Promise<T>): Promise<T> => waitsTold.run(say, work);

/**
 * For an extra an import can do without (who says each line, a case folder's PDFs): its questions never wait for the
 * Claude plan's reset. The moment one would (the plan used up, or used up as it asks), `signal` is aborted and `held`
 * says until when, so the import goes on without the rest and says why. Nov 20: `ask` waited up to six hours, and
 * `askPatiently` twice, while the import sat on "Reading who says each line: 3 of 12" with its row running.
 */
export function passingOverLimit(given?: AbortSignal): { signal: AbortSignal; held: () => number | null; run: <T>(work: () => Promise<T>) => Promise<T>; end: () => void } {
  const stop = new AbortController();
  const onAbort = () => stop.abort();
  given?.addEventListener("abort", onAbort, { once: true });
  let until: number | null = null;
  const hold = () => {
    until ??= planLimit.until() ?? Date.now();
    stop.abort();
  };
  if (planLimit.until() !== null) hold();
  return {
    signal: stop.signal,
    // A limit past what `ask` waits for (six hours) is refused at once, never told: still the plan's.
    held: () => until ?? planLimit.until(),
    run: (work) => sayingWaits((line) => void (line !== null && hold()), work),
    end: () => given?.removeEventListener("abort", onAbort),
  };
}

/** "Waiting for your Claude plan (back at 11:51 PM)": the stage while the plan's limit is waited out. */
export function waitingLine(until: number, now: number = Date.now()): string {
  const time = new Date(until).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  const day = new Date(until).toDateString() === new Date(now).toDateString() ? "" : `${new Date(until).toLocaleDateString([], { weekday: "short" })} `;
  return `Waiting for your Claude plan (back at ${day}${time})`;
}

/** What a question came back with. */
export interface Answer {
  structured: Record<string, unknown> | null;
  text: string | null;
  session: string | null;
  costUsd: number;
  /** The result, as `whyStopped` reads it. */
  result: Record<string, unknown>;
  replies: number;
  biggestReply: number;
}

/** A reply that stopped at the model's output limit before it was complete. */
export const CUT_OFF = "Claude's reply was cut off at its output limit before the plan was complete. Nothing was saved. Build again; if it keeps happening, the script may be too long to write in one go.";

/** Why a reply stopped, for the log and for a refusal. */
export function whyStopped(result: Record<string, unknown>): string {
  const field = (key: string) => (typeof result[key] === "string" ? (result[key] as string) : "?");
  const usage = (result.usage ?? {}) as { output_tokens?: number };
  const stop = typeof result.stop_reason === "string" ? result.stop_reason : typeof result.terminal_reason === "string" ? result.terminal_reason : "?";
  return `subtype ${field("subtype")}, stop ${stop}, ${typeof result.num_turns === "number" ? result.num_turns : 0} turns, ${usage.output_tokens ?? 0} output tokens`;
}

/** What a result means when it carries no answer: cut off, out of turns, refused. */
export function stoppedShort(result: Record<string, unknown>): Trouble | null {
  if (result.stop_reason === "max_tokens") return new Trouble(CUT_OFF);
  if (result.subtype === "error_max_turns") return new Trouble("Claude used all its turns before the plan was finished. Build again; nothing was changed.");
  if (result.stop_reason === "refusal") return new Trouble("Claude declined to write this. Nothing was changed.");
  return null;
}

const clipped = (text: string, max: number) => [...text.trim()].slice(0, max).join("");

/** What a Claude Code failure means, said plainly. Nothing is saved to a script until a plan passes, so each leaves it as it was. */
export function explain(said: string, status: number | null = null): Trouble {
  const lower = said.toLowerCase();
  const quoted = clipped(said, 240);
  if (lower.includes("failed to start") || lower.includes("enoent")) return new Trouble(`Install Claude Code on ${THIS_MACHINE} (the claude command), then build again.`);
  if (lower.includes("not logged in") || lower.includes("/login") || lower.includes("invalid api key") || lower.includes("authentication") || status === 401) {
    return new Trouble(`Claude Code on ${THIS_MACHINE} is signed out. Run claude in a terminal and sign in, then build again.`);
  }
  if (planLimit.isLimit(said)) return new Trouble(`Your Claude plan's usage limit is reached: "${quoted}" Build again once it resets.`, false, true);
  // A reply cut off at its output limit: what a whole plan in one answer can run into.
  if (lower.includes("max_tokens") || lower.includes("output token") || lower.includes("output limit") || lower.includes("maximum output")) return new Trouble(CUT_OFF);
  if (lower.includes("error_max_turns") || lower.includes("maximum number of turns") || lower.includes("max turns")) return new Trouble("Claude used all its turns before the plan was finished. Build again; nothing was changed.");
  if (lower.includes("prompt is too long") || lower.includes("context length") || lower.includes("too many tokens")) return new Trouble("This transcript is too long for one build.");
  if (lower.includes("took too long")) return new Trouble("Claude worked for over 40 minutes and was stopped. Build again; nothing was changed.");
  if (lower.includes("overloaded") || lower.includes("rate limit") || status === 429 || (status !== null && status >= 500 && status <= 599)) {
    return new Trouble(`Anthropic is busy or overloaded right now ("${quoted}"). Try again in a few minutes.`, true);
  }
  if (lower.includes("could not resolve") || lower.includes("network") || lower.includes("econnreset") || lower.includes("fetch failed") || lower.includes("enotfound") || lower.includes("can't reach the api")) return new Trouble("Claude Code couldn't reach Anthropic. Check the connection, then build again.", true);
  return new Trouble(`Claude stopped: "${quoted}" Nothing was changed.`);
}

/** Where questions run: an empty folder, since Claude reads its own folder without asking. */
const workspace = (): string => join(process.env.HOME ?? "/tmp", ".edit", "writer", "claude");

/** One question through the Agent SDK, once there's room for another Claude Code (memory.ts `claudeTurn`: three at once while the Mac is short of memory). */
export async function ask(question: Question): Promise<Answer> {
  // The plan used up: wait for its reset rather than asking into it, saying so where the run shows its stage
  // (Ideas, Thumbnails and Script builds waited silently, up to two resets, Nov 16 audit).
  const until = planLimit.until();
  const say = question.waiting ?? waitsTold.getStore();
  const tell = async (line: string | null) => {
    try {
      await say?.(line);
    } catch (error) {
      diag.warn("writer", `${question.label}: saying it waits for the Claude plan: ${diag.messageOf(error)}`);
    }
  };
  const waits = until !== null && until - Date.now() <= planLimit.MAX_WAIT_MS;
  if (waits) await tell(waitingLine(until));
  try {
    await planLimit.room(question.signal).catch((error: unknown) => {
      throw new Trouble(question.signal?.aborted ? "Stopped by you. Completed work is saved." : diag.messageOf(error));
    });
  } finally {
    if (waits) await tell(null);
  }
  const release = await claudeTurn(question.label, question.signal).catch(() => {
    throw new Trouble("Stopped by you. Completed work is saved.");
  });
  try {
    return await askNow(question);
  } finally {
    release();
  }
}

async function askNow(question: Question): Promise<Answer> {
  const binary = await findClaude();
  if (binary === null) throw new Trouble(`Install Claude Code on ${THIS_MACHINE} (the claude command), then build again.`);
  const { query } = await sdk();
  const abort = new AbortController();
  const stop = () => abort.abort();
  question.signal?.addEventListener("abort", stop, { once: true });
  const dir = workspace();
  await Bun.write(join(dir, ".keep"), "");
  const readDir = question.read?.replace(/\/+$/, "");
  const allowed = [...(readDir ? [`Read(/${readDir}/**)`] : []), ...(question.tools ? ["mcp__writer"] : []), ...(question.web ? ["WebSearch", "WebFetch"] : [])];
  const options: Sdk.Options = {
    ...baseOptions(binary, dir),
    ...compactAbove(question),
    model: question.model,
    systemPrompt: question.system,
    tools: [...(readDir ? ["Read"] : []), ...(question.web ? ["WebSearch", "WebFetch"] : [])],
    allowedTools: allowed,
    // Nothing prompts: what isn't allowed is refused.
    permissionMode: "dontAsk",
    mcpServers: question.tools ? { writer: { type: "http", url: question.tools } } : {},
    ...(readDir ? { additionalDirectories: [readDir] } : {}),
    ...(question.schema ? { outputFormat: { type: "json_schema", schema: question.schema } } : {}),
    ...(question.resume ? { resume: question.resume } : {}),
    ...(question.maxTurns ? { maxTurns: question.maxTurns } : {}),
    ...(question.effort ? { effort: question.effort } : {}),
    // Reasoning and tool calls as they happen, for the chat's live trace. The finished assistant message still follows.
    ...(question.tools ? { includePartialMessages: true } : {}),
    // And a check of every Read's path, whatever the rules allow.
    canUseTool: async (tool, input) => {
      if (tool === "Read") {
        const path = typeof input.file_path === "string" ? input.file_path : "";
        const inside = readDir !== undefined && path.startsWith(`${readDir}/`) && !path.includes("/../");
        return inside ? { behavior: "allow", updatedInput: input } : { behavior: "deny", message: "Only the files in this question's folder can be read." };
      }
      return tool.startsWith("mcp__") || (question.web === true && (tool === "WebSearch" || tool === "WebFetch")) ? { behavior: "allow", updatedInput: input } : { behavior: "deny", message: "That tool isn't available here." };
    },
    abortController: abort,
  };
  const began = Date.now();
  diag.info("writer", `${question.label}: asked (${Math.round(question.prompt.length / 1024)} KB of prompt)`);
  const answer: Answer = { structured: null, text: null, session: null, costUsd: 0, result: {}, replies: 0, biggestReply: 0 };
  const stops: string[] = [];
  let finished: Record<string, unknown> | null = null;
  let late = false;
  const timer = setTimeout(() => {
    late = true;
    abort.abort();
  }, question.timeoutMs ?? 40 * 60_000);
  const run = query({ prompt: question.prompt, options });
  try {
    for await (const message of run) {
      if (message.type === "stream_event" && question.tools) {
        noteStream(message as { parent_tool_use_id?: unknown; event?: unknown });
      } else if (message.type === "system" && question.tools && message.subtype === "thinking_tokens") {
        // A redacted reasoning block streams token counts and no text. The chat still shows Thinking.
        live.thinkingBegan();
      } else if (message.type === "assistant") {
        const reply = message.message as { stop_reason?: string | null; usage?: { output_tokens?: number }; content?: unknown };
        // The chat's live turn (live.ts): its reasoning, its words, and each tool as it starts.
        if (question.tools && Array.isArray(reply.content)) recordReply(reply.content);
        answer.replies++;
        answer.biggestReply = Math.max(answer.biggestReply, reply.usage?.output_tokens ?? 0);
        if (reply.stop_reason === "max_tokens" || reply.stop_reason === "refusal") stops.push(reply.stop_reason);
      } else if (message.type === "user" && question.tools) {
        // Each tool's answer settles its row: done or refused, and what it said of itself.
        const content = (message.message as { content?: unknown }).content;
        if (Array.isArray(content))
          for (const block of content as { type?: string; tool_use_id?: string; is_error?: boolean; content?: unknown }[]) {
            if (block.type !== "tool_result" || typeof block.tool_use_id !== "string") continue;
            const text = typeof block.content === "string" ? block.content : Array.isArray(block.content) ? (block.content as { text?: unknown }[]).map((part) => (typeof part.text === "string" ? part.text : "")).join("\n") : "";
            const detail = live.detailOf(text);
            live.tool({ id: block.tool_use_id, label: "", state: block.is_error === true ? "error" : "done", ...(detail ? { detail } : {}) });
          }
      } else if (message.type === "result") finished = message as unknown as Record<string, unknown>;
    }
  } catch (error) {
    if (question.signal?.aborted) throw new Trouble("Stopped by you. Completed work is saved.");
    if (late) throw new Trouble("Claude worked for over 40 minutes and was stopped. Build again; nothing was changed.");
    diag.error("writer", `${question.label}: failed after ${seconds(began)}: ${clipped(diag.messageOf(error), 300)}`);
    throw noted(explain(diag.messageOf(error)), diag.messageOf(error));
  } finally {
    clearTimeout(timer);
    question.signal?.removeEventListener("abort", stop);
    run.close();
  }
  if (finished === null) {
    if (question.signal?.aborted) throw new Trouble("Stopped by you. Completed work is saved.");
    throw explain("Claude Code ended without an answer");
  }
  const result = finished as Record<string, unknown>;
  const usage = (result.usage ?? {}) as { output_tokens?: number; input_tokens?: number; cache_read_input_tokens?: number; cache_creation_input_tokens?: number };
  // What it read, and how much of that came from Claude's cache: a call paying whole for what another just sent shows here.
  const read = (usage.input_tokens ?? 0) + (usage.cache_read_input_tokens ?? 0) + (usage.cache_creation_input_tokens ?? 0);
  const reading = `read ${read} tokens (${usage.cache_read_input_tokens ?? 0} from the cache, ${usage.cache_creation_input_tokens ?? 0} written to it)`;
  answer.result = { subtype: result.subtype, stop_reason: result.stop_reason, terminal_reason: result.terminal_reason, num_turns: result.num_turns, usage: { output_tokens: usage.output_tokens ?? 0 }, is_error: result.is_error };
  const ran = typeof result.duration_ms === "number" ? result.duration_ms : 0;
  const why = `${whyStopped(answer.result)}; ${reading}; ${answer.replies} replies, the biggest ${answer.biggestReply} output tokens${stops.length ? `, stopped short: ${stops.join(", ")}` : ""}`;
  if (result.subtype !== "success" || result.is_error === true) {
    const errors = Array.isArray(result.errors) ? result.errors.filter((one): one is string => typeof one === "string").join("; ") : "";
    const said = typeof result.result === "string" && result.result !== "" ? result.result : errors;
    diag.error("writer", `${question.label}: stopped after ${seconds(began)} (${why}): ${clipped(said, 300)}`);
    // A call cut short spent the plan all the same.
    if (typeof result.total_cost_usd === "number" && result.total_cost_usd > 0) claudeUsage.record(`${question.label} (failed)`, result.total_cost_usd, Date.now(), ran, sessionOf(result));
    throw stoppedShort(answer.result) ?? noted(explain(said, typeof result.api_error_status === "number" ? result.api_error_status : null), said);
  }
  answer.session = sessionOf(result);
  // Its session's total so far, less what a resumed session had spent before.
  answer.costUsd = claudeUsage.record(question.label, typeof result.total_cost_usd === "number" ? result.total_cost_usd : 0, Date.now(), ran, answer.session);
  answer.text = typeof result.result === "string" ? result.result : null;
  answer.structured = typeof result.structured_output === "object" && result.structured_output !== null ? (result.structured_output as Record<string, unknown>) : null;
  diag.info("writer", `${question.label}: answered in ${seconds(began)} ($${answer.costUsd.toFixed(2)} at API prices; ${why})`);
  return answer;
}

type ReplyBlock = { type?: string; text?: string; thinking?: string; id?: string; name?: string; input?: unknown };

/** One finished assistant message, in block order, onto the live turn. */
function recordReply(content: unknown[]): void {
  const blocks = content as ReplyBlock[];
  const carried = blocks.some((block) => block.type === "thinking" && typeof block.thinking === "string" && block.thinking.trim() !== "");
  // The reply has the reasoning text: drop the stream's copy and place each block where it happened.
  // It doesn't (redacted): keep whatever the stream did send, ahead of this reply's words.
  if (carried) live.dropThinking();
  else live.endThinking();
  for (const block of blocks) {
    if (block.type === "thinking" && typeof block.thinking === "string") live.keepThought(block.thinking);
    else if (block.type === "text" && typeof block.text === "string") live.said(block.text);
    else if (block.type === "tool_use" && typeof block.id === "string") {
      const detail = live.inputDetail(block.input);
      live.tool({ id: block.id, tool: (block.name ?? "").replace(/^mcp__writer__/, ""), label: "", state: "running", ...(detail ? { detail } : {}) });
    }
  }
}

/** A streaming event: reasoning as it is written. Words and tools wait for the finished message, so they are recorded once. */
function noteStream(message: { parent_tool_use_id?: unknown; event?: unknown }): void {
  if (typeof message.parent_tool_use_id === "string") return;
  const event = (message.event ?? {}) as { type?: string; content_block?: { type?: string }; delta?: { type?: string; thinking?: string } };
  if (event.type === "content_block_start") {
    const kind = event.content_block?.type;
    if (kind === "thinking" || kind === "redacted_thinking") live.thinkingBegan();
  } else if (event.type === "content_block_delta" && event.delta?.type === "thinking_delta" && typeof event.delta.thinking === "string") {
    live.thinkingMore(event.delta.thinking);
  }
}

/** A used-up plan, noted so every other call waits for its reset. */
function noted(trouble: Trouble, said: string): Trouble {
  if (trouble.limit) planLimit.note(said);
  return trouble;
}

const seconds = (since: number) => `${Math.round((Date.now() - since) / 1000)} s`;

/** Waits before another try (20 s, then 60 s). */
const AGAIN_MS = [20_000, 60_000];

/** A used-up plan is waited out this many times in one question (a 5-hour window, then another). */
const LIMIT_WAITS = 2;

/**
 * Claude busy or overloaded, or the connection to it lost for a moment (a
 * teammate's Wi-Fi dropped DNS for seconds at a time, Oct 30: "Claude Code
 * couldn't reach Anthropic"), gets two more tries before the build fails.
 * The plan used up waits for its reset (plan_limit.ts) and asks again.
 */
export async function askPatiently(question: Question): Promise<Answer> {
  let waits = 0;
  for (let attempt = 0; ; attempt++) {
    try {
      return await ask(question);
    } catch (error) {
      if (error instanceof Trouble && error.limit && waits < LIMIT_WAITS && planLimit.until() !== null) {
        waits++;
        attempt--;
        continue;
      }
      if (!(error instanceof Trouble) || !error.again || attempt >= AGAIN_MS.length) throw error;
      diag.warn("writer", `${question.label}: ${error.message} Trying again in ${AGAIN_MS[attempt]! / 1000} s.`);
      await new Promise<void>((resolve, reject) => {
        const timer = setTimeout(resolve, AGAIN_MS[attempt]);
        question.signal?.addEventListener("abort", () => {
          clearTimeout(timer);
          reject(new Trouble("Stopped by you. Completed work is saved."));
        }, { once: true });
      });
    }
  }
}

/** A structured answer, its JSON read from the answer's text when the SDK didn't give it as structured output. */
export function planOf(answer: Answer): Record<string, unknown> | null {
  if (answer.structured !== null) return answer.structured;
  const found = answer.text === null ? null : extractJson(answer.text);
  return found !== null && typeof found === "object" && !Array.isArray(found) ? (found as Record<string, unknown>) : null;
}

/** One structured answer from a model, tools off: speakers, research, lessons. */
export async function structured(model: string, system: string, schema: Record<string, unknown>, prompt: string, signal?: AbortSignal, label = `Claude ${model}`): Promise<Record<string, unknown>> {
  const answer = await askPatiently({ model, system, prompt, schema, label, ...(signal ? { signal } : {}) });
  const plan = planOf(answer);
  if (plan === null) throw stoppedShort(answer.result) ?? new Trouble("Claude did not answer in the expected shape.");
  return plan;
}

/** JSON in a reply: the whole of it, fenced or not, else its outermost braces. */
export function extractJson(text: string): unknown {
  const trimmed = text
    .trim()
    .replace(/^```(?:json)?/, "")
    .replace(/```$/, "")
    .trim();
  try {
    return JSON.parse(trimmed);
  } catch {
    const start = text.indexOf("{");
    const end = text.lastIndexOf("}");
    if (start < 0 || end <= start) return null;
    try {
      return JSON.parse(text.slice(start, end + 1));
    } catch {
      return null;
    }
  }
}

/** A result's session id (null when it names none). */
const sessionOf = (result: Record<string, unknown>): string | null => (typeof result.session_id === "string" ? result.session_id : null);
