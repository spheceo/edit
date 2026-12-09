// The HTTP server : every request is timed
// by its route and logged when it failed (outermost, so it also sees requests
// the host check turned away or that crashed); the host check; a route that
// has a bug answers with a JSON error and the server carries on; `/api/ws`
// streams the store's events; `/fonts/{file}` serves the bundled fonts; and
// everything else is the web UI.

import type { Server, ServerWebSocket } from "bun";

import type { App } from "../app.ts";
import * as diag from "../diag.ts";
import { savedExportFolder } from "../export_folder.ts";
import * as folderAccess from "../folder_access.ts";
import * as thread from "../thread.ts";
import * as trace from "../trace.ts";
import * as mapTiles from "../map_tiles.ts";
import { isBug, panicResponse } from "../guard.ts";
import * as mcp from "../mcp/index.ts";
import * as notices from "../notices.ts";
import * as patches from "@edit/types/patch";
import * as relay from "../relay.ts";
import { staticAsset } from "./assets.ts";
import { compressed } from "./compress.ts";
import { ApiError, notFound, text } from "./errors.ts";
import { admitTailscale, checkApiAccess, checkHost, loopbackSibling, mediaPath, secure, sessionCookieHeader } from "./host.ts";
import { Router, serving, withPosition, type RouteContext } from "./router.ts";
import * as teamFeed from "../team_feed.ts";

interface Socket {
  unsubscribe: (() => void) | null;
  /** Asked for project changes as patches (`/api/ws?patches=1`, patch.ts) rather than whole. */
  patches: boolean;
  /** Events were dropped while it couldn't keep up: it's told to resync once it drains. */
  lagged: boolean;
  /** Where the page is and whether it has focus, for notices (notices.ts). */
  viewer: notices.Viewer | null;
  /** Its beat: `{type: "ping"}` every 20 s, so a page whose socket went quiet without closing (a proxy dropping it) notices and reconnects (lib/store.ts). */
  beat: ReturnType<typeof setInterval> | null;
}

/** The page's heartbeat, saying whether the team's feed is live (team_feed.ts): its polls slow while it is (web lib/team.ts). */
const ping = () => JSON.stringify(teamFeed.live() ? { type: "ping", team: true } : { type: "ping" });

/** The routes every server has; packages add theirs to the same router. */
export function baseRouter(): Router<App> {
  return new Router<App>()
    .get("/api/ws", websocket)
    .get("/fonts/{file}", font)
    .post("/mcp", mcp.handle)
    .get("/mcp", mcp.rejectGet);
}

function websocket(context: RouteContext<App>): Response | undefined {
  const socket: Socket = { unsubscribe: null, lagged: false, patches: context.query.get("patches") === "1", viewer: null, beat: null };
  if (context.upgrade(socket)) return undefined;
  return text("Connection header did not include 'upgrade'", 400);
}

/** Each project event's patch text, made once however many connections take it. */
const patchTexts = new WeakMap<object, string | null>();

/** A project event as a patch against what it was (store.ts `before`), or null to send it whole. */
function patchText(event: Record<string, unknown>): string | null {
  if (event.type !== "project") return null;
  const cached = patchTexts.get(event);
  if (cached !== undefined) return cached;
  const before = (event as { before?: { rev: number; project: Record<string, unknown> } }).before;
  let made: string | null = null;
  if (before !== undefined) {
    try {
      const patch = patches.diff(before.project, event.project as Record<string, unknown>);
      made = JSON.stringify({ type: "project", id: event.id, rev: event.rev, base_rev: before.rev, origin: event.origin, patch });
    } catch (error) {
      diag.warn("store", `a project change as a patch: ${diag.messageOf(error)}`);
    }
  }
  patchTexts.set(event, made);
  return made;
}

function font(context: RouteContext<App>): Response {
  const bytes = context.app.native.bundledFont(context.params.file ?? "");
  if (bytes === null) throw notFound("no such font");
  return new Response(bytes, {
    headers: { "content-type": (context.params.file ?? "").endsWith(".otf") ? "font/otf" : "font/ttf", "cache-control": "public, max-age=31536000, immutable" },
  });
}

/**
 * Media read from the sibling loopback host is cross-origin to the page:
 * say it may be read (its ranges too), or the viewer's fetches are refused
 * even though the bytes arrived. Only Edit's own page on the other loopback
 * name (loopbackSibling), only media bytes and map tiles.
 */
function withSiblingCors(request: Request, response: Response): void {
  const origin = request.headers.get("origin");
  if (origin === null || !loopbackSibling(origin, request.headers.get("host") ?? "")) return;
  const pathname = new URL(request.url).pathname;
  if (!mediaPath(pathname) && !pathname.startsWith("/v1/3dtiles/")) return;
  try {
    response.headers.set("access-control-allow-origin", origin);
    response.headers.set("access-control-expose-headers", "content-range, content-length, accept-ranges, etag");
    response.headers.set("vary", "Origin");
  } catch {
    // Immutable headers (a passed-on response): left without them.
  }
}

/** A sibling media read's preflight (a ranged fetch asks first): what it may send. */
function siblingPreflight(request: Request): Response | null {
  if (request.method !== "OPTIONS") return null;
  const origin = request.headers.get("origin");
  if (origin === null || request.headers.get("access-control-request-method") === null) return null;
  if (!loopbackSibling(origin, request.headers.get("host") ?? "") || !mediaPath(new URL(request.url).pathname)) return null;
  return new Response(null, {
    status: 204,
    headers: {
      "access-control-allow-origin": origin,
      "access-control-allow-methods": "GET, HEAD, OPTIONS",
      "access-control-allow-headers": request.headers.get("access-control-request-headers") ?? "range",
      "access-control-max-age": "86400",
      vary: "Origin",
    },
  });
}

/**
 * Answers one request (exported for tests: `fetch` without a socket). `door`: it came through this computer's tunnel
 * (tunnel.ts), whose door has checked the person already, so the host and API-token checks, which are for what
 * reaches the loopback port, don't apply; its peer is cloudflared's, never taken for the local CLI.
 */
export async function respond(
  app: App,
  router: Router<App>,
  request: Request,
  server: Server<Socket> | null,
  door = false,
): Promise<Response | undefined> {
  const started = performance.now();
  const url = new URL(request.url);
  const method = request.method;
  const match = router.match(method, url.pathname);
  const route = match.kind === "route" ? match.route.pattern : match.kind === "method" ? match.pattern : "(static)";
  let response: Response | undefined;
  try {
    let refused = door ? null : checkHost(request, app.allowedHosts);
    if (refused !== null && (await admitTailscale(request, app.allowedHosts))) refused = checkHost(request, app.allowedHosts);
    const preflight = refused === null && !door ? siblingPreflight(request) : null;
    if (refused === null && preflight === null && !door) refused = checkApiAccess(request, app.apiToken);
    if (refused !== null) {
      response = refused;
    } else if (preflight !== null) {
      response = preflight;
    } else {
      if (match.kind === "route") {
        // The folders it would read synchronously that macOS may ask about first: waited for here, off the event loop.
        await folderAccess.beforeRoute(match.route.pattern, match.params, {
          projectMedia: (id) => app.store.footageOf(id),
          exportFolder: () => savedExportFolder(app.store.home),
        });
        // Said as it starts: a handler that keeps the server's thread is named by the hold's line (thread.ts).
        thread.note(`${method} ${route}`);
        // A call from our own work carrying its span (farm/run.ts `local`): what the route starts is under it (trace.ts).
        const under = trace.get(request.headers.get(trace.HEADER));
        const answer = await trace.within(under, () => match.route.handler({
          app,
          request,
          peerAddress: door ? null : (server?.requestIP(request)?.address ?? null),
          door,
          url,
          route,
          params: match.params,
          query: url.searchParams,
          bodyLimit: match.route.bodyLimit,
          upgrade: (data) => server?.upgrade(request, { data: data as Socket }) ?? false,
        }));
        response = answer === undefined ? undefined : await compressed(request, answer);
      } else if (match.kind === "method") {
        response = new Response(null, { status: 405, headers: { allow: match.allowed.join(",") } });
      } else if (method === "GET" && url.pathname.startsWith("/v1/3dtiles/")) {
        // The map page's tiles, through the relay with this Edit's sign-in.
        response = await relay.forwardTiles(request, url, mapTiles.folderOf(app.store));
      } else if (method === "GET" || method === "HEAD") {
        response = await compressed(request, staticAsset(url.pathname), url.pathname);
        if (app.apiToken && !door && (response.headers.get("content-type") ?? "").startsWith("text/html")) {
          response.headers.append("set-cookie", sessionCookieHeader(app.apiToken));
        }
      } else {
        response = new Response(null, { status: 405, headers: { allow: "GET,HEAD" } });
      }
      if (response !== undefined) secure(response);
    }
  } catch (error) {
    if (error instanceof ApiError) {
      response = secure(withPosition(error, request).response());
    } else if (isBug(error)) {
      response = panicResponse(error);
    } else {
      // Routes word their own failures; one that slipped through still answers.
      response = secure(Response.json({ error: diag.messageOf(error) }, { status: 500 }));
    }
  }
  if (response === undefined) {
    // Upgraded to a websocket: the handshake is the request.
    diag.record("http", `${method} ${route}`, performance.now() - started, null);
    return undefined;
  }
  if (!door) withSiblingCors(request, response);
  return logged(method, route, url.pathname, performance.now() - started, response);
}

/** Times a request (by route) and logs the ones that failed, with why. */
async function logged(method: string, route: string, path: string, ms: number, response: Response): Promise<Response> {
  const name = `${method} ${route}`;
  const status = response.status;
  // axum's Json says "application/json"; Bun's Response.json adds a charset.
  if (response.headers.get("content-type") === "application/json;charset=utf-8") {
    try {
      response.headers.set("content-type", "application/json");
    } catch {
      // immutable headers (a passed-on response): leave them
    }
  }
  // A 503 with Retry-After is "ask again soon" (a pieced proxy's stretch still being made), not a failure.
  if (status < 400 || (status === 503 && response.headers.has("retry-after"))) {
    // The window's long poll for "come to the front" is meant to take its 25 s: not timed.
    if (route !== "/api/window/next") diag.record("http", name, ms, null);
    return response;
  }
  // Errors answer with a small JSON body: read it for the log, then pass it on.
  const body = await response.clone().text();
  let why: string | null = null;
  try {
    const value = JSON.parse(body) as { error?: unknown };
    if (typeof value.error === "string") why = value.error;
  } catch {
    why = null;
  }
  why ??= [...body].slice(0, 300).join("");
  const failure = `${status} ${path}: ${why}`;
  if (status >= 500) {
    diag.record("http", name, ms, failure);
  } else {
    diag.record("http", name, ms, null);
    // A missing thumbnail or frame is routine, and so is Claude Code's GET on an MCP endpoint (its
    // look for a stream, answered 405 as the protocol has it: 44 warnings a day on JJ's Mac, Nov 5);
    // other refusals are worth seeing.
    const routine = method === "GET" && (status === 404 || (status === 405 && path.startsWith("/mcp")));
    if (!routine) diag.warn("http", `${method} ${failure}`);
  }
  return response;
}

/**
 * Starts listening on `hostname:port` (one per address `bind_addresses` gives). With `door`, it's the tunnel's
 * (tunnel.ts): every request is asked of it first, and answered by it (a refusal, its own routes) or let in.
 */
export function listen(app: App, router: Router<App>, hostname: string, port: number, door?: (request: Request) => Promise<Response | null>): Server<Socket> {
  const server = Bun.serve<Socket>({
    hostname,
    port,
    // Uploads stream to disk with their own limits; the routes enforce the rest.
    maxRequestBodySize: Number.MAX_SAFE_INTEGER,
    // Agent tool calls and exports can take minutes without a byte sent.
    idleTimeout: 0,
    fetch:
      door === undefined
        ? (request, server) => respond(app, router, request, server)
        : async (request, server) => (await door(request)) ?? respond(app, router, request, server, true),
    websocket: {
      // Every commit sends the whole project (a couple of MB): compressed, a tenth of that.
      perMessageDeflate: true,
      open(ws: ServerWebSocket<Socket>) {
        ws.data.unsubscribe = app.store.subscribe((event, text) => {
          if (ws.data.lagged) return;
          const sent = (ws.data.patches && patchText(event)) || text();
          if (ws.send(sent) === 0) ws.data.lagged = true;
        });
        ws.data.viewer = notices.connect((text) => void ws.send(text));
        // A page opened while the feed is live hears so at once, and slows its polls from the start.
        if (teamFeed.live()) void ws.send(ping());
        ws.data.beat = setInterval(() => void ws.send(ping()), 20_000);
      },
      drain(ws: ServerWebSocket<Socket>) {
        if (ws.data.lagged && ws.send(JSON.stringify({ type: "resync" })) > 0) ws.data.lagged = false;
      },
      // A page says only where it is and whether it has focus (notices.ts).
      message(ws: ServerWebSocket<Socket>, message: string | Buffer) {
        if (ws.data.viewer !== null) notices.heard(ws.data.viewer, typeof message === "string" ? message : message.toString());
      },
      close(ws: ServerWebSocket<Socket>) {
        if (ws.data.beat !== null) clearInterval(ws.data.beat);
        ws.data.beat = null;
        ws.data.unsubscribe?.();
        ws.data.unsubscribe = null;
        if (ws.data.viewer !== null) notices.disconnect(ws.data.viewer);
        ws.data.viewer = null;
      },
    },
  });
  // The first port asked for is where Edit's own programs are pointed (router.ts `serving`); a test's server on any
  // free port (0) isn't, as it's gone once its test is.
  if (port !== 0) serving.port ??= port;
  return server;
}

