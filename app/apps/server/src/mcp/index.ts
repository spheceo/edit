// MCP (streamable HTTP, JSON responses) so Codex / Claude Code can edit.
// Every mutation goes through the store, so the open UI updates live.
//
// This is the protocol half: JSON-RPC dispatch, the tool list, and
// the preamble every tool call shares (which project it works on). The tools
// themselves are registered by their packages (`registry.ts`).

import { agentCalls } from "../store.ts";
import * as agentLibrary from "../agent_library.ts";
import * as reviewGuard from "../review_guard.ts";
import type { App } from "../app.ts";
import * as accounts from "../accounts.ts";
import * as diag from "../diag.ts";
import * as outages from "../outages.ts";
import * as trace from "../trace.ts";
import { extensionOf, keepPicture, pruneToolPictures, TOOL_PICTURES } from "../chat_pictures.ts";
import * as otherProjects from "../other_projects.ts";
import * as jobs from "../jobs.ts";
import * as channelUses from "../channel_uses.ts";
import { workedOn } from "../opened.ts";
import { join } from "../paths.ts";
import { withSuccessors } from "../project.ts";
import { isBug, crashed } from "../guard.ts";
import { empty, json, text as plain } from "../http/errors.ts";
import { readJson, type RouteContext } from "../http/router.ts";
import { stableStringify } from "../stable.ts";
import { VERSION } from "../version.ts";
import { INSTRUCTIONS } from "./instructions.ts";
import { allTools, callers, handlerFor, IN_APP, Refused, registerTool, text, TOOLS, toolsFor, withheld, type Caller, type Content } from "./registry.ts";

export { INSTRUCTIONS } from "./instructions.ts";
export { toolReference } from "./reference.ts";
export { allTools, image, ADDON_TOOLS, IN_APP, registerTool, text, TOOLS, toolsFor, withheld, type Caller, type Content, type ToolCall, type ToolHandler } from "./registry.ts";
export { stableStringify } from "../stable.ts";

/** Who agent edits come from (clients skip their own echo by it). */
export const ORIGIN = "agent";

const PROTOCOLS = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const PROMPTS = [
  {
    name: "edit_project",
    description:
      "Load the full project brief: channel edit style, active add-ons, memories, skills, open notes, effects_dir path, and operating instructions.",
    arguments: [
      {
        name: "project_id",
        description: "Target project ID (defaults to the project open in the UI or the scoped ?project=).",
        required: false,
      },
      {
        name: "include_skills",
        description: "Set to \"true\" to inline the full text of every channel skill instead of summaries only.",
        required: false,
      },
    ],
  },
] as const;

export function rejectGet(): Response {
  return plain("POST JSON-RPC to /mcp", 405);
}

/**
 * Who's on a connection: Edit's own agent (its turns connect with
 * `?by=edit`, agent.ts) or another MCP client, named by its `initialize`
 * (Dec 1, #28: an outside client's edits and Edit's agent's both read "you" in
 * edit_history). `session`: the one its `initialize` just began, said back in
 * the `Mcp-Session-Id` header so the client's later calls carry it.
 */
export interface Who {
  caller: Caller;
  session: string | null;
}

/** The clients by their session (`Mcp-Session-Id`), the newest SESSIONS_KEPT; one not known (a restart since) is just "mcp". */
const sessions = new Map<string, string>();
const SESSIONS_KEPT = 500;

/** The client's own name from `initialize` (clientInfo.name), short and plain; "mcp" when it gave none. Never "edit", which is Edit's agent. */
export function clientName(params: Record<string, unknown>): string {
  const info = params.clientInfo;
  const given = typeof info === "object" && info !== null && typeof (info as { name?: unknown }).name === "string" ? (info as { name: string }).name : "";
  const name = given.replace(/[^\w .@/-]/gu, "").trim().slice(0, 60);
  return name === "" ? "mcp" : name === IN_APP.key ? `${name} (mcp)` : name;
}

/** Who's calling on this request: `?by=edit` is Edit's own agent; anything else an outside client, by its session. */
export function whoOf(by: string | null, session: string | null): Who {
  if (by === IN_APP.key) return { caller: IN_APP, session: null };
  return { caller: { inApp: false, key: (session === null ? undefined : sessions.get(session)) ?? "mcp" }, session: null };
}

/** `POST /mcp`: one message or a batch; `?project=<id>` pins every tool call to one project, `?by=edit` is Edit's own agent. */
export async function handle(context: RouteContext<App>): Promise<Response> {
  const scope = context.query.get("project");
  const who = whoOf(context.query.get("by"), context.request.headers.get("mcp-session-id"));
  const body = await readJson<unknown>(context);
  const headers = (): Record<string, string> | undefined => (who.session === null ? undefined : { "mcp-session-id": who.session });
  if (Array.isArray(body)) {
    const out: unknown[] = [];
    for (const message of body) {
      const reply = await dispatch(context.app, message, scope, context.request.signal, who);
      if (reply !== null) out.push(reply);
    }
    return out.length === 0 ? empty(202) : json(out, 200, headers());
  }
  const reply = await dispatch(context.app, body, scope, context.request.signal, who);
  return reply === null ? empty(202) : json(reply, 200, headers());
}

/**
 * The answer to one JSON-RPC message; null for a notification (no id).
 * `who`: the connection's caller; not given (a test), a scoped call is Edit's
 * own agent's and an unscoped one an outside client's.
 */
export async function dispatch(app: App, message: unknown, scope: string | null, signal?: AbortSignal, who: Who = { caller: scope === null ? { inApp: false, key: "mcp" } : IN_APP, session: null }): Promise<unknown> {
  if (typeof message !== "object" || message === null || !("id" in message)) return null;
  const { id, method, params } = message as { id: unknown; method?: unknown; params?: unknown };
  const name = typeof method === "string" ? method : "";
  const given = (typeof params === "object" && params !== null ? params : {}) as Record<string, unknown>;
  let result: unknown;
  switch (name) {
    case "initialize": {
      const requested = typeof given.protocolVersion === "string" ? given.protocolVersion : "2025-06-18";
      const version = PROTOCOLS.includes(requested) ? requested : PROTOCOLS[1];
      result = {
        protocolVersion: version,
        capabilities: { tools: { listChanged: false }, prompts: { listChanged: false } },
        serverInfo: { name: "edit", version: VERSION },
        instructions: INSTRUCTIONS,
      };
      // An outside client's session, so its calls say who made them (edit_history, a note's fix).
      if (!who.caller.inApp) {
        const session = crypto.randomUUID();
        sessions.set(session, clientName(given));
        while (sessions.size > SESSIONS_KEPT) sessions.delete(sessions.keys().next().value!);
        who.session = session;
        who.caller = { inApp: false, key: sessions.get(session)! };
      }
      break;
    }
    case "ping":
      result = {};
      break;
    case "tools/list": {
      // Scoped (?project=<id>): that project's enabled add-ons only. Unscoped (/mcp): every declared tool so
      // external clients can work across channels without reconnecting; `withheld` still guards each call.
      result = { tools: scope === null ? allTools() : toolsFor(app.store.get(scope)?.project ?? null) };
      break;
    }
    case "prompts/list": {
      result = { prompts: PROMPTS };
      break;
    }
    case "prompts/get": {
      const promptName = typeof given.name === "string" ? given.name : "";
      if (promptName !== "edit_project") {
        return { jsonrpc: "2.0", id, error: { code: -32602, message: `unknown prompt ${promptName}` } };
      }
      const promptArgs = (typeof given.arguments === "object" && given.arguments !== null ? given.arguments : {}) as Record<string, unknown>;
      const asked = typeof promptArgs.project_id === "string" ? promptArgs.project_id : null;
      const includeSkills = promptArgs.include_skills === true || promptArgs.include_skills === "true";
      try {
        const named = targetProject(scope, asked, "get_project_brief");
        if (named !== null && named !== "" && app.store.get(named) === null) await bringHere(app, named);
        const projectId = app.store.resolve(named);
        const { buildProjectBrief, formatProjectBrief } = await import("../edit_tools.ts");
        const brief = await buildProjectBrief(app, projectId, includeSkills);
        result = {
          description: `Edit project brief for ${brief.project.name}`,
          messages: [{ role: "user", content: { type: "text", text: formatProjectBrief(brief) } }],
        };
      } catch (error) {
        return { jsonrpc: "2.0", id, error: { code: -32602, message: diag.messageOf(error) } };
      }
      break;
    }
    case "tools/call": {
      const tool = typeof given.name === "string" ? given.name : "";
      const args =
        given.arguments !== undefined && given.arguments !== null ? (given.arguments as Record<string, unknown>) : {};
      try {
        const content = await timedTool(scope, who.caller.inApp, tool, () => diag.timeAsync("agent", `tool ${tool}`, () => call(app, tool, args, scope, signal, who.caller)));
        result = { content: withAgentRunning(app, tool, args, scope, who.caller, content), isError: false };
      } catch (error) {
        const said = isBug(error) ? crashed(`tool ${tool}`, error) : diag.messageOf(error);
        const content: Content[] = error instanceof Refused ? error.content : [{ type: "text", text: said }];
        result = { content: withAgentRunning(app, tool, args, scope, who.caller, content), isError: true };
      }
      break;
    }
    default:
      return { jsonrpc: "2.0", id, error: { code: -32601, message: `unknown method ${name}` } };
  }
  return { jsonrpc: "2.0", id, result };
}

/**
 * A tool call in the timings (trace.ts): a stage of Edit's own agent's turn on the project when one runs (what it waits
 * on, renders or an export, under it: turn_status.ts `whileWaiting`), else a job of its own (an outside client's,
 * `edit tool`). Its line in the log is diag's, as before.
 */
async function timedTool<T>(scope: string | null, inApp: boolean, tool: string, work: () => Promise<T>): Promise<T> {
  const turn = scope !== null && inApp ? trace.find("turn", scope) : null;
  if (turn !== null) return turn.step(`tool: ${tool}`, work, { silent: true });
  const job = trace.job("tool", tool, { ...(scope === null ? {} : { subject: scope }), silent: true, parent: null });
  try {
    const result = await trace.within(job, work);
    job.end();
    return result;
  } catch (error) {
    job.fail(error);
    throw error;
  }
}

/**
 * Edit's own agent's turn on `project` while one runs: since when (ISO) and
 * what started it, its first words (Dec 1, #28: an outside client planned on
 * a revision while Edit's agent edited the same project under it, and nothing
 * said so). Null when none runs.
 */
export function agentRunning(app: App, project: string): { since: string; why: string } | null {
  type Seen = { running?: boolean; entries?: readonly { kind?: string; text?: string; at?: number; by?: string }[] };
  const panel = app.agents as unknown as { turn?(project: string): Seen; chat(project: string): unknown };
  let turn: Seen;
  try {
    turn = panel.turn !== undefined ? panel.turn(project) : (panel.chat(project) as Seen);
  } catch {
    return null;
  }
  if (turn?.running !== true) return null;
  const asked = [...(turn.entries ?? [])].reverse().find((entry) => entry.kind === "user");
  const words = (asked?.text ?? "").replace(/\s+/gu, " ").trim();
  const said = words.length > 160 ? `${words.slice(0, 159)}…` : words;
  return {
    since: new Date(typeof asked?.at === "number" && asked.at > 0 ? asked.at : Date.now()).toISOString(),
    why: asked === undefined ? "a turn of Edit's agent" : `${asked.by === "edit" || said.startsWith("(Edit") ? "Edit started it" : "the person asked"}: ${said}`,
  };
}


/** Job-starting tools the agent may not restart in the same turn after a person cancelled them (#134). */
function personCancelledJob(projectId: string, tool: string): string | null {
  const kind = CANCELLABLE_BY_TOOL[tool];
  const key = kind === undefined ? null : jobs.keyOf(kind, projectId);
  return key !== null && jobs.personCancelled(key) ? key : null;
}

/** The job each job-starting tool starts: a person's cancel of that job holds the tool until they speak again (#134). */
const CANCELLABLE_BY_TOOL: Record<string, jobs.Kind> = {
  clean_footage: "clean",
  export: "export",
  share_for_review: "share",
};

/** Tools that say `agent_running` in their own answer (get_edit_context's and get_project_brief's JSON); every other tool's answer gets it as a last line. */
const SAYS_RUNNING = new Set(["get_edit_context", "get_project_brief"]);

/** An outside client's answer, with Edit's agent's turn on the project when one runs (`agentRunning`); Edit's agent's own answers as they are. */
function withAgentRunning(app: App, tool: string, args: Record<string, unknown>, scope: string | null, caller: Caller, content: Content[]): Content[] {
  if (caller.inApp || SAYS_RUNNING.has(tool) || handlerFor(tool)?.noProject === true) return content;
  let project: string;
  try {
    project = app.store.resolve(targetProject(scope, typeof args.project_id === "string" ? args.project_id : null, tool));
  } catch {
    return content;
  }
  const running = agentRunning(app, project);
  if (running === null) return content;
  return [...content, { type: "text", text: stableStringify({ agent_running: { ...running, note: "Edit's own agent is working on this project now: the edit can change under you. Read get_edit_context again before planning on a revision; agent_running is gone from it once the turn ends." } }) }];
}

/** Tools a scoped connection may point at another project: they only read it. */
const READ_ELSEWHERE = ["get_edit_context", "get_project", "look_at_effect"];

/**
 * The project a call works on. A scoped connection (an Edit chat) edits only
 * its own project but may read another (a reference edit to match) with
 * READ_ELSEWHERE; anything else naming another project is refused. It used to
 * answer from its own project without a word, so an agent asked to read the
 * reference edit read the edit it was fixing and took it for the reference.
 */
export function targetProject(scope: string | null, asked: string | null, tool: string): string | null {
  const named = asked !== null && asked !== "" ? asked : null;
  if (scope !== null && named !== null && named !== scope) {
    if (READ_ELSEWHERE.includes(tool)) return named;
    throw new Error(
      `this chat works on project ${scope} only: ${tool} can't touch ${named} (get_edit_context, get_project and look_at_effect can read it)`,
    );
  }
  if (scope !== null) return scope;
  return named;
}

/**
 * A cloud project a call names that isn't on this machine yet, brought here first as opening it does (its body now,
 * its footage behind it), never its lock: the first change made here takes that, as in the editor. Dec 4, #89:
 * `edit sheet zegcy 0 3300` on a cloud project never opened here answered only "No project", and the agent's
 * get_edit_context and read_skill failed eight times with "no project p1796389727581-8121"; opening it in the web
 * page was the only way to bring it here. An id the cloud doesn't have either is left to `resolve` to say.
 */
async function bringHere(app: App, id: string): Promise<void> {
  try {
    await (await import("../seams.ts")).cloudProjects.fetch(app, id);
  } catch (error) {
    const said = diag.messageOf(error);
    if (said === "no such project") return;
    throw new Error(`project ${id} is in the cloud but couldn't be brought to this machine: ${said} (edit take ${id} tries again)`, { cause: error });
  }
}

/** Runs tool `name`: the shared preamble (which project), then its package's handler. */
export async function call(
  app: App,
  name: string,
  args: Record<string, unknown>,
  scope: string | null,
  signal?: AbortSignal,
  caller: Caller = IN_APP,
  // The enclosing stage owns the timeout and saves the pictures once.
  withinStage = false,
): Promise<Content[]> {
  const registered = handlerFor(name);
  // A long tool's run is shared by every call asking the same (`once`): one caller going doesn't stop it for the rest.
  const ends = LONG.has(name) || signal === undefined ? {} : { signal };
  const asked = typeof args.project_id === "string" ? args.project_id : null;
  // A turn driven by review notes edits its own video only (review_guard.ts).
  const target = asked !== null && asked !== "" ? asked : null;
  const sameChannelRead =
    scope !== null && target !== null && target !== scope && READ_ELSEWHERE.includes(name) && reviewGuard.inReviewTurn(scope)
      ? await channelUses.sameChannel(app, scope, target)
      : false;
  const refused = reviewGuard.refusal(scope, name, target, args, sameChannelRead);
  if (refused !== null) {
    app.store.emit({ type: "review-refused", project: scope, tool: name, message: `The agent was stopped from using ${name} while fixing review notes (notes come from people with the review link): ${scope}` });
    throw new Error(refused);
  }
  if (registered?.noProject === true) return registered.handler({ app, args, projectId: "", scope, caller, ...ends });
  const named = targetProject(scope, asked, name);
  if (named !== null && named !== "" && app.store.get(named) === null) await bringHere(app, named);
  const projectId = app.store.resolve(named);
  if (registered === undefined) {
    if (TOOLS.some((tool) => tool.name === name)) throw new Error(`${name} is not available`);
    throw new Error(`unknown tool ${name}`);
  }
  const live = app.store.get(projectId);
  // Worked on here now: its effects' renders go ahead of idle projects' (opened.ts `workedOnLately`).
  if (live !== null) workedOn(projectId);
  // A tool only an add-on gives, on a channel's project without it (registry.ts withheld; Nov 21).
  const notGiven = live === null ? null : withheld(live.project, name);
  if (notGiven !== null) throw new Error(notGiven);
  // An id of media since replaced (a clean that landed by itself mid-round, #110): the media that took its place, said.
  const { value: given, swapped } = live === null ? { value: args, swapped: [] as [string, string][] } : withSuccessors(live.project, args);
  const swapNote = swapped.map(([old, now]) => `${old} was replaced by ${now}; used ${now}`).join("; ");
  // The agent's own edits, checked against what it read (store.ts agentCalls); not what it leaves running after.
  const asAgent = async (): Promise<Content[]> => {
    const cancelledJob = caller.inApp ? personCancelledJob(projectId, name) : null;
    if (cancelledJob !== null) throw new Error("a person cancelled this job; ask before starting it again");
    const state = { active: true, tool: name };
    try {
      // What's kept in the library from here notes this project (#42), when it's a project here.
      const run = () => callers.run(caller, () => agentCalls.run(state, () => registered.handler({ app, args: given, projectId, scope, caller, ...ends })));
      const kept = live === null ? run() : agentLibrary.keptFrom.run({ id: projectId, name: live.project.name }, run);
      const content = withinStage ? await kept : withPictureFiles(join(app.store.cacheDir(), TOOL_PICTURES), projectId, await kept);
      return swapNote === "" ? content : [...content, { type: "text", text: `(${swapNote})` }];
    } catch (error) {
      if (swapNote === "" || isBug(error) || !(error instanceof Error)) throw error;
      error.message = `${error.message} (${swapNote})`;
      throw error;
    } finally {
      state.active = false;
    }
  };
  if (withinStage || !LONG.has(name)) return asAgent();
  return once(`${projectId}|${name}|${stableStringify({ ...given, project_id: null })}`, name, asAgent);
}

/**
 * Each picture a tool shows the agent, kept as a file and named under it, so
 * the agent can show it to the person in its answer (chat_pictures.ts).
 */
function withPictureFiles(root: string, projectId: string, content: Content[]): Content[] {
  if (!content.some((one) => one.type === "image")) return content;
  const folder = join(root, projectId);
  try {
    pruneToolPictures(root);
  } catch (error) {
    diag.warn("agent", `the tools' pictures: ${diag.messageOf(error)}`);
  }
  return content.flatMap((one): Content[] => {
    if (one.type !== "image") return [one];
    try {
      return [one, { type: "text", text: `(file: ${keepPicture(folder, Buffer.from(one.data, "base64"), extensionOf(one.mimeType))})` }];
    } catch (error) {
      diag.warn("agent", `a picture for the chat: ${diag.messageOf(error)}`);
      return [one];
    }
  });
}

/**
 * Tools that can outlast an agent's wait for one call (~5 min): asked again
 * after the client gave up, they ran twice over each other (Helpful Wife got
 * a second set of 26 captions; the comp's mute_house_words never answered and
 * was retried). So one with the same project and arguments runs once: a
 * repeat joins the run in progress, a run past `answerAfterMs` answers that
 * it's still working, and the result waits for the next call to collect it.
 */
const LONG = new Set(["build_edit_stage", "caption_speakers", "mute_house_words", "transcribe", "add_subtitles", "repack_subtitles", "import_broll", "import_link", "share_for_review"]);

/** What the agent does while a pasted link comes in (links.ts): the person hears how it's going, in a line each time. */
const linkMeanwhile =
  'It downloads whole, then is transcribed whole: as long as it takes. Tell the person in one short line that it\'s downloading, then wait {for: ["link"], at_most: 60} and each time tell them in one short line how far it is (the wait says: the stage, the size and the share done); go on with anything else they asked meanwhile. Once the wait says done, call import_link again with the same url for its media id and words, then place it as they asked';

export const longTiming = { answerAfterMs: 4 * 60 * 1000, importAnswerAfterMs: 1500, keepMs: 15 * 60 * 1000 };

type Flight = { promise: Promise<Content[]>; started: number; waiting: number; done: { at: number; content?: Content[]; error?: unknown } | null };

const flights = new Map<string, Flight>();

/** Drops finished flights nobody collected within keepMs (distinct keys otherwise leak for the process's life). */
function sweepFlights(): void {
  const now = Date.now();
  for (const [key, flight] of flights) {
    if (flight.done !== null && now - flight.done.at >= longTiming.keepMs) flights.delete(key);
  }
}

/**
 * What a run still going in the background waits on in the cloud, said with "still working" (Dec 5, #86: a share's
 * upload stalled half an hour behind a sign-in the accounts site couldn't renew, and the agent heard only "still
 * working in the background"): the sign-in, or the relay or R2 being unreachable. Empty when nothing's in the way.
 */
export function cloudWaits(): string {
  const signIn = accounts.renewalTrouble();
  if (signIn?.waits === true) return `; its cloud work is waiting on Edit's sign-in, which can't be renewed now (${signIn.why}; asked again in ${signIn.retry_in_s} s), and goes on by itself once it is`;
  const out = (["relay", "r2"] as const).filter(outages.down).map((one) => (one === "relay" ? "Edit's relay" : "R2"));
  if (out.length > 0) return `; its cloud work is waiting on ${out.join(" and ")}, which can't be reached now, and goes on by itself once it answers`;
  return "";
}

export async function once(key: string, name: string, work: () => Promise<Content[]>): Promise<Content[]> {
  sweepFlights();
  let flight = flights.get(key);
  if (flight?.done !== null && flight?.done !== undefined) {
    // Finished while nobody was waiting: this call collects it.
    flights.delete(key);
    if (Date.now() - flight.done.at < longTiming.keepMs) {
      if (flight.done.error !== undefined) throw flight.done.error;
      return flight.done.content!;
    }
    flight = undefined;
  }
  if (flight === undefined) {
    const made: Flight = { promise: work(), started: Date.now(), waiting: 0, done: null };
    made.promise.then(
      (content) => {
        made.done = { at: Date.now(), content };
        if (made.waiting > 0) flights.delete(key);
      },
      (error: unknown) => {
        made.done = { at: Date.now(), error };
        if (made.waiting > 0) flights.delete(key);
      },
    );
    flights.set(key, made);
    flight = made;
  }
  const own = flight;
  own.waiting += 1;
  let timer: ReturnType<typeof setTimeout> | null = null;
  const late = new Promise<null>((resolve) => {
    timer = setTimeout(() => resolve(null), name === "import_broll" || name === "import_link" ? longTiming.importAnswerAfterMs : longTiming.answerAfterMs);
  });
  try {
    const answer = await Promise.race([own.promise, late]);
    if (answer !== null) return answer;
    const seconds = Math.round((Date.now() - own.started) / 1000);
    const meanwhile = name === "import_link" ? `. ${linkMeanwhile}` : name === "import_broll" ? ". search_broll {queries:[]} lists completed ranges as they arrive; inspect those or existing source footage and compose the current chapter while the rest download (YouTube takes one to four minutes a video), then wait {for: [\"import\"]} rather than giving up on them" : "";
    return [{ type: "text", text: `${name} is still working in the background (${seconds} s so far)${cloudWaits()}: call ${name} again with the same arguments in a minute or two; it answers with this run's result and never runs it twice${meanwhile}` }];
  } finally {
    if (timer !== null) clearTimeout(timer);
    own.waiting -= 1;
  }
}

// list_projects answers before any project is resolved (it works with none).
registerTool("list_projects", ({ app }) => text(JSON.stringify(app.store.visible(), null, 2)), { noProject: true });
// Another project the person points at (other_projects.ts): read only, never this one.
registerTool("other_projects", ({ app, args, projectId }) => {
  const channel = reviewGuard.inReviewTurn(projectId) ? (app.store.get(projectId)?.project.channel ?? null) : undefined;
  return text(otherProjects.answer(app.store, args, projectId, "edit", channel));
});
