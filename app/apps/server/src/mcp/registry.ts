// The MCP tools: their declarations (names, descriptions, schemas) are
// tools.json, and each package registers the handlers for its tools here. A
// declared tool nobody has registered answers that it isn't registered.

import { AsyncLocalStorage } from "node:async_hooks";

import * as addons from "../addons.ts";
import type { App } from "../app.ts";
import declared from "./tools.json" with { type: "json" };

/** One piece of a tool's answer (MCP content). */
export type Content =
  | { type: "text"; text: string }
  | { type: "image"; data: string; mimeType: string };

/**
 * Who a tool call came from: Edit's own agent (the turn's connection,
 * agent.ts) or another MCP client, by the name its `initialize` gave
 * (clientInfo.name; "mcp" when it gave none). `key` tells them apart in what's
 * kept (changes.ts, a note's fix): "edit", or the client's name.
 */
export interface Caller {
  inApp: boolean;
  key: string;
}

/** Edit's own agent, as its turns call (and what a call that says nothing of who it is counts as). */
export const IN_APP: Caller = { inApp: true, key: "edit" };

/** Who's making the tool call under way (mcp/index.ts `call`): what its saves are kept as (changes.ts). */
export const callers = new AsyncLocalStorage<Caller>();

export interface ToolCall {
  app: App;
  /** Who called (`IN_APP` when not said). */
  caller?: Caller;
  /** The tool's arguments (`{}` when none were sent). */
  args: Record<string, unknown>;
  /** The project it works on (resolved: explicit, the scope's, the UI's, else the most recent). */
  projectId: string;
  /** `?project=` of the connection, when it's scoped to one project (Edit's own chats). */
  scope: string | null;
  /** Ends when the request that called it goes (the agent stopped, its turn cut off): long work stops with it. */
  signal?: AbortSignal;
}

/**
 * A tool's whole answer that is still a failure: a batch with a call refused in it (#109: an overlap refusal read as
 * one plain line among "updated" ones, the call answered as a success and nobody saw it). It goes back as it is,
 * marked as an error (`isError`, `edit tool`'s exit 1).
 */
export class Refused extends Error {
  constructor(
    message: string,
    readonly content: Content[],
  ) {
    super(message);
    this.name = "Refused";
  }
}

/** A tool's answer, or a thrown Error whose message is the agent's error text. */
export type ToolHandler = (call: ToolCall) => Promise<Content[]> | Content[];

export interface Tool {
  name: string;
  description: string;
  inputSchema: { type: "object"; properties: Record<string, Record<string, unknown>>; required: string[] };
  /** MCP metadata (e.g. `anthropic/alwaysLoad: false` so Claude Code defers rarely-used schemas behind ToolSearch). */
  _meta?: Record<string, unknown>;
}

/**
 * Everyday edit tools kept loaded upfront (~10.5k tokens); the remaining ~113
 * specialized tools (~34k tokens of schemas) stay deferred behind Claude Code's
 * ToolSearch until the turn actually needs them (Dec 7: cut fixed per-call
 * overhead from ~77k tokens without changing the model or reasoning level).
 */
export const CORE_TOOLS: ReadonlySet<string> = new Set([
  "get_project_brief",
  "get_edit_context",
  "apply_edit_plan",
  "batch",
  "render_frame",
  "contact_sheet",
  "look_at_media",
  "look_at_effect",
  "add_effect",
  "read_skill",
  "review_edit",
  "finish_edit",
  "wait",
  "update_clips",
  "update_clip",
]);

/** Every tool as tools/list declares it. */
export const TOOLS: Tool[] = declared as unknown as Tool[];

const GIVEN_BY = new Map<string, addons.Name[]>();
for (const name of addons.NAMES) for (const tool of addons.CATALOGUE[name].tools ?? []) GIVEN_BY.set(tool, [...(GIVEN_BY.get(tool) ?? []), name]);

/** Tools offered only when enabled by a project’s add-ons. */
export const ADDON_TOOLS: readonly string[] = [...GIVEN_BY.keys()];

const withMeta = (tool: Tool): Tool => (CORE_TOOLS.has(tool.name) ? tool : { ...tool, _meta: { ...tool._meta, "anthropic/alwaysLoad": false } });

export function toolsFor(project?: addons.Of | null): Tool[] {
  const given = project?.channel ? new Set([...GIVEN_BY].filter(([, by]) => by.some((name) => addons.has(project, name))).map(([tool]) => tool)) : new Set<string>();
  return TOOLS.filter((tool) => !ADDON_TOOLS.includes(tool.name) || given.has(tool.name)).map(withMeta);
}

/**
 * Every declared tool, including add-on tools: what an unscoped external MCP
 * client sees on `/mcp` so it can work on any channel without reconnecting.
 * Per-project add-on authorization still runs on every `tools/call` via `withheld`.
 */
export function allTools(): Tool[] {
  return TOOLS.map(withMeta);
}

/**
 * Why a channel's V2 project can't call `name`, a tool only an add-on gives
 * (one it doesn't have), or null. Said so the agent can tell the person what
 * to ask for; every other project and tool answers as before (Nov 21).
 */
export function withheld(project: addons.Of | null | undefined, name: string): string | null {
  const by = GIVEN_BY.get(name);
  const channel = project?.channel;
  if (!project || !channel || by === undefined || by.some((one) => addons.has(project, one))) return null;
  const said = by.map((one) => addons.CATALOGUE[one].title).join(" or ");
  const setHere = by.some((one) => addons.itemOf(channel, one)?.on === true);
  return (
    `${name} comes with this channel's ${said} add-on, ` +
    (setHere ? `which is on here for its ${addons.formOf(project) === "long" ? "Shorts" : "long videos"} only: this project is ${addons.formOf(project) === "long" ? "a long one" : "a Short"}.` : `which isn't on here. If the person wants it for every video here, set_addon switches it on (a teacher's to do), and ${name} is yours from your next turn.`)
  );
}

interface Registered {
  handler: ToolHandler;
  /** Called without resolving a project first (`list_projects`). */
  noProject: boolean;
}

const handlers = new Map<string, Registered>();

/** Registers `handler` for tool `name`, which tools.json must declare. */
export function registerTool(name: string, handler: ToolHandler, options: { noProject?: boolean } = {}): void {
  if (!TOOLS.some((tool) => tool.name === name)) throw new Error(`tool ${name} isn't declared in tools.json`);
  if (handlers.has(name)) throw new Error(`tool ${name} is registered twice`);
  handlers.set(name, { handler, noProject: options.noProject === true });
}

/** The handler for `name`, if a package registered one. */
export function handlerFor(name: string): Registered | undefined {
  return handlers.get(name);
}

/** Forgets a registration (tests). */
export function unregisterTool(name: string): void {
  handlers.delete(name);
}

/** The tools declared but not registered yet (what's left to port). */
export function unregistered(): string[] {
  return TOOLS.map((tool) => tool.name).filter((name) => !handlers.has(name));
}

/** A tool's answer as text. */
export function text(value: string): Content[] {
  return [{ type: "text", text: value }];
}

/** A picture and its caption. */
export function image(data: Uint8Array, caption: string, mimeType = "image/png"): Content[] {
  return [
    { type: "image", data: Buffer.from(data).toString("base64"), mimeType },
    { type: "text", text: caption },
  ];
}
