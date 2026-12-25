// Edit's MCP server: the assistants a person already talks to (Grok Bot, ChatGPT, Claude, Claude Code: any MCP client)
// doing in Edit what the person can. Its address is https://edit.spheceo.com/mcp (that website's Worker hands these
// paths on; dev's is this relay's own address), and it's the only thing a bot ever talks to:
//
//   POST /mcp                                      the MCP server (protocol.ts), its tools (tools.ts, work.ts)
//   GET  /.well-known/oauth-protected-resource     where to sign in: accounts.spheceo.com, which shows the person who's
//   GET  /.well-known/oauth-protected-resource/mcp asking and what it may do (the accounts repo's src/bots.ts)
//   GET  /files/<computer>/<ticket>/<name>         a clip off a computer, streamed through its tunnel (computers.ts)
//   GET, POST /webhook/<ticket>                    where a webhook's key is handed over unseen by its bot (events.ts)
//   POST /v1/bots/events                           from a computer: something a bot may want to know (events.ts)
//   POST /v1/bots/report                           from `edit report`: a problem, filed on GitHub (reports.ts)
//
// The tools do nothing themselves. They reach the person's own computers down their tunnels with the bot's own token,
// which each computer checks for itself and holds to a short list of routes (the server's bots.rs): what the person
// may not do, their bot may not, and signing out, removing a computer, people's access and deleting are never a bot's (what channels are taught it may
// add to and change, never take away).
// Work is done by Edit's in-app agent, which a bot messages as the person would.

import { allow, burstKey, caller, KeysUnread, uncheckable, type Caller } from "../auth";
import { json } from "../http";
import { file, type Send } from "./computers";
import { takeKey, tellBots, type BotsEnv } from "./events";
import { handle } from "./protocol";
import { reportRoute } from "./reports";

export { BotEvents } from "./events";
export type { BotsEnv } from "./events";

const PROD = "https://edit.spheceo.com/mcp";
const DEV = "https://edit-relay-dev.sphe-g-personal.workers.dev/mcp";

/** What a bot's token is made for: this environment's MCP server. */
export function resourceOf(env: BotsEnv): string {
  return env.TUNNEL_PREFIX === "edit-dev" ? DEV : PROD;
}

export function isBots(path: string): boolean {
  return path === "/mcp" || path === "/mcp/" || path.startsWith("/.well-known/oauth-protected-resource") || path.startsWith("/files/") || path.startsWith("/webhook/") || path.startsWith("/v1/bots/");
}

const CORS = {
  "access-control-allow-origin": "*",
  "access-control-allow-methods": "GET, POST, OPTIONS",
  "access-control-allow-headers": "authorization, content-type, mcp-protocol-version, mcp-session-id, mcp-method, mcp-name, last-event-id",
  "access-control-expose-headers": "www-authenticate, mcp-protocol-version",
};

function open(response: Response): Response {
  const headers = new Headers(response.headers);
  for (const [name, value] of Object.entries(CORS)) headers.set(name, value);
  headers.set("cache-control", "no-store");
  return new Response(response.body, { status: response.status, headers });
}

/** A page's own origin, or an app's on this machine: anything else present is refused (the transport's rule). */
function goodOrigin(origin: string | null): boolean {
  if (origin === null) return true;
  try {
    const url = new URL(origin);
    return url.protocol === "https:" || (url.protocol === "http:" && ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname));
  } catch {
    return false;
  }
}

const workersFetch: Send = (input, init) => fetch(input, init);

export async function bots(request: Request, url: URL, env: BotsEnv, send: Send = workersFetch): Promise<Response> {
  const path = url.pathname;
  if (path.startsWith("/files/")) return file(request, url, env, send);
  if (path.startsWith("/webhook/")) return takeKey(request, url, env);
  if (path.startsWith("/v1/bots/")) {
    const found = await allow(request, env, "use", path.slice("/v1/".length));
    if (found instanceof Response) return found;
    if (found.kind !== "person") return json(401, { error: "Sign in to Edit." });
    if (request.method !== "POST") return json(405, { error: "POST JSON." });
    if (env.CLOUD_BURST !== undefined && !(await env.CLOUD_BURST.limit({ key: `bots:${burstKey(request, found)}` })).success) return json(429, { error: "Too many requests at once; try again in a minute." });
    if (path === "/v1/bots/events") return tellBots(request, env, found.sub);
    if (path === "/v1/bots/report") return reportRoute(request, env, send, found.sub);
    return json(404, { error: "not found" });
  }
  if (request.method === "OPTIONS") return open(new Response(null, { status: 204 }));
  const resource = resourceOf(env);
  if (path.startsWith("/.well-known/")) {
    if (path !== "/.well-known/oauth-protected-resource" && path !== "/.well-known/oauth-protected-resource/mcp") return json(404, { error: "not found" });
    return open(
      json(200, {
        resource,
        resource_name: "Edit",
        authorization_servers: [env.ACCOUNTS_ISSUER ?? "https://accounts.spheceo.com"],
        bearer_methods_supported: ["header"],
        scopes_supported: ["edit"],
      }),
    );
  }
  if (!goodOrigin(request.headers.get("origin"))) return open(json(403, { error: "This origin may not use Edit's MCP server." }));
  // No streams of the server's own and no sessions: GET and DELETE have nothing to answer.
  if (request.method !== "POST") return open(new Response(JSON.stringify({ error: "POST JSON-RPC messages here." }), { status: 405, headers: { "content-type": "application/json", allow: "POST, OPTIONS" } }));
  let found: Caller | null;
  try {
    found = await caller(request, env, resource);
  } catch (error) {
    if (error instanceof KeysUnread) return open(uncheckable());
    throw error;
  }
  if (found === null || found.kind !== "person" || found.bot === undefined) {
    const where = new URL("/.well-known/oauth-protected-resource/mcp", resource).href;
    return open(
      new Response(JSON.stringify({ error: "Connect this bot to Edit first." }), {
        status: 401,
        headers: { "content-type": "application/json", "www-authenticate": `Bearer resource_metadata="${where}", scope="edit"${request.headers.has("authorization") ? ', error="invalid_token"' : ""}` },
      }),
    );
  }
  if (!found.admin && !found.perms.includes("use")) return open(json(403, { error: "You do not have permission to use Edit. An admin can give it to you at accounts.spheceo.com." }));
  if (env.CLOUD_BURST !== undefined && !(await env.CLOUD_BURST.limit({ key: `bot:${found.sub}` })).success) return open(json(429, { error: "Too many requests at once; try again in a minute." }));
  const token = (request.headers.get("authorization") ?? "").replace(/^Bearer /u, "");
  return open(await handle(request, { env, sub: found.sub, may: { admin: found.admin, perms: found.perms }, bot: found.bot, token, site: new URL(resource).origin, send, now: Date.now }));
}
