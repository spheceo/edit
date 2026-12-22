// MCP over HTTP, both ways clients speak it now, one JSON answer per POST and nothing kept between calls:
//
//  - 2026-07-28: no handshake; each request names its version and method in headers that must agree with its body, and
//    `server/discover` says what's here;
//  - 2024-11-05 to 2025-11-25: `initialize` first. No session id is given, so nothing has to be found again.
//
// Events (io.modelcontextprotocol/events, Beta) by webhook and poll, on either: ChatGPT subscribes over both.

import { EVENTS, EventError, poll, subscribe, unsubscribe } from "./events";
import { INSTRUCTIONS, run, TOOLS } from "./tools";
import type { Ctx } from "./computers";
import { isObject } from "../http";

const MODERN = "2026-07-28";
const LEGACY = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const META = "io.modelcontextprotocol/";
const SERVER = { name: "edit", title: "Edit", version: "1.0.0", websiteUrl: "https://edit.spheceo.com" };
const CAPABILITIES = { tools: {}, events: {}, extensions: { [`${META}events`]: {} } };
/** The largest call taken. */
const MOST = 256 * 1024;

type Id = string | number | null;

function answer(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
}

function fault(status: number, id: Id, code: number, message: string, data?: unknown): Response {
  return answer(status, { jsonrpc: "2.0", id, error: { code, message, ...(data === undefined ? {} : { data }) } });
}

export async function handle(request: Request, ctx: Ctx): Promise<Response> {
  const text = await request.text();
  if (text.length > MOST) return fault(413, null, -32600, "That's too much for one call.");
  let message: unknown;
  try {
    message = JSON.parse(text);
  } catch {
    return fault(400, null, -32700, "Send JSON.");
  }
  if (!isObject(message) || message.jsonrpc !== "2.0" || typeof message.method !== "string") return fault(400, null, -32600, "Send one JSON-RPC request.");
  const id = typeof message.id === "string" || typeof message.id === "number" ? message.id : null;
  if (!("id" in message)) return new Response(null, { status: 202 });
  const { method } = message;
  const params = isObject(message.params) ? message.params : {};
  const meta = isObject(params._meta) ? params._meta : {};

  const named = request.headers.get("mcp-protocol-version");
  const version = meta[`${META}protocolVersion`];
  const modern = named === MODERN || version !== undefined;
  if (modern) {
    const asked = typeof version === "string" ? version : named;
    if (typeof version !== "string") return fault(400, id, -32602, `_meta needs ${META}protocolVersion.`);
    if (named === null || named !== version) return fault(400, id, -32020, "MCP-Protocol-Version doesn't match the request.");
    if (version !== MODERN) return fault(400, id, -32022, "Unsupported protocol version", { supported: [MODERN], requested: asked });
    if (!isObject(meta[`${META}clientCapabilities`])) return fault(400, id, -32602, `_meta needs ${META}clientCapabilities.`);
    if (request.headers.get("mcp-method") !== method) return fault(400, id, -32020, "Mcp-Method doesn't match the request.");
    const wants = method === "tools/call" || method === "events/subscribe" || method === "events/unsubscribe" || method === "events/poll";
    if (wants && plain(request.headers.get("mcp-name")) !== params.name) return fault(400, id, -32020, "Mcp-Name doesn't match the request.");
  } else if (named !== null && !LEGACY.includes(named) && method !== "initialize") {
    return fault(400, id, -32022, "Unsupported protocol version", { supported: [MODERN, ...LEGACY], requested: named });
  }

  const give = (result: Record<string, unknown>) =>
    answer(200, { jsonrpc: "2.0", id, result: modern ? { resultType: "complete", ...result, _meta: { [`${META}serverInfo`]: SERVER, ...(isObject(result._meta) ? result._meta : {}) } } : result });
  const listed = modern ? { ttlMs: 300_000, cacheScope: "private" } : {};
  try {
    switch (method) {
      case "initialize": {
        const asked = typeof params.protocolVersion === "string" ? params.protocolVersion : "";
        return give({ protocolVersion: LEGACY.includes(asked) ? asked : LEGACY[0], capabilities: CAPABILITIES, serverInfo: SERVER, instructions: INSTRUCTIONS });
      }
      case "server/discover":
        return give({ supportedVersions: [MODERN], capabilities: CAPABILITIES, instructions: INSTRUCTIONS, ...listed });
      case "ping":
        return give({});
      case "tools/list":
        return give({ tools: TOOLS, ...listed });
      case "tools/call": {
        const name = typeof params.name === "string" ? params.name : "";
        if (!TOOLS.some((tool) => tool.name === name)) return fault(modern ? 400 : 200, id, -32602, `Edit has no tool called ${name || "that"}.`);
        return give(await run(ctx, name, isObject(params.arguments) ? params.arguments : {}));
      }
      case "events/list":
        return give({ events: EVENTS });
      case "events/poll":
        return give(await poll(ctx, params));
      case "events/subscribe":
        return give(await subscribe(ctx, params));
      case "events/unsubscribe":
        return give(await unsubscribe(ctx, params));
      default:
        return fault(modern ? 404 : 200, id, -32601, `Edit's MCP server doesn't do ${method}.`);
    }
  } catch (error) {
    if (error instanceof EventError) return fault(200, id, error.code, error.message, error.data);
    console.error(JSON.stringify({ route: "mcp", method, failed: error instanceof Error ? error.message : String(error) }));
    return fault(200, id, -32603, "Edit couldn't do that just now. Try again in a moment.");
  }
}

/** A header's value, or what its `=?base64?…?=` form holds. */
function plain(value: string | null): string | null {
  const coded = value === null ? null : /^=\?base64\?(.*)\?=$/u.exec(value);
  if (!coded) return value;
  try {
    return new TextDecoder().decode(Uint8Array.from(atob(coded[1]), (char) => char.charCodeAt(0)));
  } catch {
    return null;
  }
}
