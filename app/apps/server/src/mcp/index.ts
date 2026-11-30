// MCP (streamable HTTP, JSON responses) so Codex / Claude Code can edit.
// Every mutation goes through the store, so the open UI updates live.
//
// This is the protocol half: JSON-RPC dispatch, the tool list, and
// the preamble every tool call shares (which project it works on). The tools
// themselves are registered by their packages (`registry.ts`).

import { agentCalls } from "../store.ts";
import * as reviewGuard from "../review_guard.ts";
import type { App } from "../app.ts";
import * as diag from "../diag.ts";
import { extensionOf, keepPicture, pruneToolPictures, TOOL_PICTURES } from "../chat_pictures.ts";
import * as otherProjects from "../other_projects.ts";
import { join } from "../paths.ts";
import { isBug, crashed } from "../guard.ts";
import { empty, json, text as plain } from "../http/errors.ts";
import { readJson, type RouteContext } from "../http/router.ts";
import { stableStringify } from "../stable.ts";
import { VERSION } from "../version.ts";
import { INSTRUCTIONS } from "./instructions.ts";
import { handlerFor, registerTool, text, TOOLS, toolsFor, withheld, type Content } from "./registry.ts";

export { INSTRUCTIONS } from "./instructions.ts";
export { toolReference } from "./reference.ts";
export { image, ADDON_TOOLS, registerTool, text, TOOLS, toolsFor, withheld, type Content, type ToolCall, type ToolHandler } from "./registry.ts";
export { stableStringify } from "../stable.ts";

/** Who agent edits come from (clients skip their own echo by it). */
export const ORIGIN = "agent";

const PROTOCOLS = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

export function rejectGet(): Response {
  return plain("POST JSON-RPC to /mcp", 405);
}

/** `POST /mcp`: one message or a batch; `?project=<id>` pins every tool call to one project. */
export async function handle(context: RouteContext<App>): Promise<Response> {
  const scope = context.query.get("project");
  const body = await readJson<unknown>(context);
  if (Array.isArray(body)) {
    const out: unknown[] = [];
    for (const message of body) {
      const reply = await dispatch(context.app, message, scope, context.request.signal);
      if (reply !== null) out.push(reply);
    }
    return out.length === 0 ? empty(202) : json(out);
  }
  const reply = await dispatch(context.app, body, scope, context.request.signal);
  return reply === null ? empty(202) : json(reply);
}

/** The answer to one JSON-RPC message; null for a notification (no id). */
export async function dispatch(app: App, message: unknown, scope: string | null, signal?: AbortSignal): Promise<unknown> {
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
        capabilities: { tools: { listChanged: false } },
        serverInfo: { name: "edit", version: VERSION },
        instructions: INSTRUCTIONS,
      };
      break;
    }
    case "ping":
      result = {};
      break;
    case "tools/list": {
      // A channel's V2 project: V2's list and its add-ons' tools, as cached now (registry.ts toolsFor).
      const project = scope === null ? null : (app.store.get(scope)?.project ?? null);
      result = { tools: toolsFor(project) };
      break;
    }
    case "tools/call": {
      const tool = typeof given.name === "string" ? given.name : "";
      const args =
        given.arguments !== undefined && given.arguments !== null ? (given.arguments as Record<string, unknown>) : {};
      try {
        const content = await diag.timeAsync("agent", `tool ${tool}`, () => call(app, tool, args, scope, signal));
        result = { content, isError: false };
      } catch (error) {
        const said = isBug(error) ? crashed(`tool ${tool}`, error) : diag.messageOf(error);
        result = { content: [{ type: "text", text: said }], isError: true };
      }
      break;
    }
    default:
      return { jsonrpc: "2.0", id, error: { code: -32601, message: `unknown method ${name}` } };
  }
  return { jsonrpc: "2.0", id, result };
}

/** Tools a scoped connection may point at another project: they only read it. */
const READ_ELSEWHERE = ["get_edit_context", "get_project"];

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
      `this chat works on project ${scope} only: ${tool} can't touch ${named} (get_edit_context and get_project can read it)`,
    );
  }
  if (scope !== null) return scope;
  return named;
}

/** Runs tool `name`: the shared preamble (which project), then its package's handler. */
export async function call(
  app: App,
  name: string,
  args: Record<string, unknown>,
  scope: string | null,
  signal?: AbortSignal,
): Promise<Content[]> {
  const registered = handlerFor(name);
  // A long tool's run is shared by every call asking the same (`once`): one caller going doesn't stop it for the rest.
  const ends = LONG.has(name) || signal === undefined ? {} : { signal };
  const asked = typeof args.project_id === "string" ? args.project_id : null;
  // A turn driven by review notes edits its own video only (review_guard.ts).
  const refused = reviewGuard.refusal(scope, name, asked !== null && asked !== "" ? asked : null, args);
  if (refused !== null) {
    app.store.emit({ type: "review-refused", project: scope, tool: name, message: `The agent was stopped from using ${name} while fixing review notes (notes come from people with the review link): ${scope}` });
    throw new Error(refused);
  }
  if (registered?.noProject === true) return registered.handler({ app, args, projectId: "", scope, ...ends });
  const projectId = app.store.resolve(targetProject(scope, asked, name));
  if (registered === undefined) {
    if (TOOLS.some((tool) => tool.name === name)) throw new Error(`${name} is not available`);
    throw new Error(`unknown tool ${name}`);
  }
  const live = app.store.get(projectId);
  // A tool only an add-on gives, on a channel's project without it (registry.ts withheld; Nov 21).
  const notGiven = live === null ? null : withheld(live.project, name);
  if (notGiven !== null) throw new Error(notGiven);
  // The agent's own edits, checked against what it read (store.ts agentCalls); not what it leaves running after.
  const asAgent = async (): Promise<Content[]> => {
    const state = { active: true, tool: name };
    try {
      return withPictureFiles(join(app.store.cacheDir(), TOOL_PICTURES), projectId, await agentCalls.run(state, () => registered.handler({ app, args, projectId, scope, ...ends })));
    } finally {
      state.active = false;
    }
  };
  if (!LONG.has(name)) return asAgent();
  return once(`${projectId}|${name}|${stableStringify({ ...args, project_id: null })}`, name, asAgent);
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
const LONG = new Set(["caption_speakers", "mute_house_words", "add_subtitles", "repack_subtitles", "import_broll", "import_link", "share_for_review"]);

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
    return [{ type: "text", text: `${name} is still working in the background (${seconds} s so far): call ${name} again with the same arguments in a minute or two; it answers with this run's result and never runs it twice${meanwhile}` }];
  } finally {
    if (timer !== null) clearTimeout(timer);
    own.waiting -= 1;
  }
}

// list_projects answers before any project is resolved (it works with none).
registerTool("list_projects", ({ app }) => text(JSON.stringify(app.store.visible(), null, 2)), { noProject: true });
// Another project the person points at (other_projects.ts): read only, never this one.
registerTool("other_projects", ({ app, args, projectId }) => text(otherProjects.answer(app.store, args, projectId, "edit")));
