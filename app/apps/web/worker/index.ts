// edit.spheceo.com serves Edit's Vite build. The selected computer is part of each request,
// so two tabs can work on different machines. Only the session object chooses the tunnel.
// Forward bytes, ranges and WebSocket upgrades directly, without staging media in R2.

import { account, json, MACHINE, SESSION_SECONDS, type Service } from "./session";

export { BrowserSession } from "./session";

export interface Env {
  ASSETS: Service;
  RELAY: Service;
  SESSIONS: { idFromName(name: string): unknown; idFromString(id: string): unknown; get(id: unknown): Service };
  SIGN_IN: { limit(options: { key: string }): Promise<{ success: boolean }> };
}

const COOKIE = "__Host-edit_web";
const PREVIEWS = "/api/device-effects/";
const SCENE = /^(\/api\/effects\/[0-9a-f]{32}\/[a-zA-Z0-9_-]{1,64}\/[a-z0-9][a-z0-9-]{0,39}\/)scene\.html$/u;
const ASK = ["accept", "content-type", "content-length", "range", "if-range", "if-none-match", "if-modified-since"];
const REPLY = ["content-type", "content-length", "content-disposition", "content-range", "content-encoding", "content-security-policy", "accept-ranges", "etag", "last-modified", "retry-after"];

// Where a computer's own answers send the browser instead of streaming the bytes themselves: a signed R2 link for an
// export only the cloud has (routes/exports.rs) and YouTube's thumbnails (routes/ideas.rs). The same list as devices.rs.
function elsewhere(answer: Response) {
  const location = answer.headers.get("location");
  if (answer.status !== 302 || location === null || !URL.canParse(location)) return null;
  const { protocol, hostname, port, username } = new URL(location);
  const known = hostname === "i.ytimg.com" || hostname.endsWith(".r2.cloudflarestorage.com");
  return protocol === "https:" && port === "" && username === "" && known ? location : null;
}

function pick(headers: Headers, names: string[]) {
  const result = new Headers();
  for (const key of names) {
    const value = headers.get(key);
    if (value !== null) result.set(key, value);
  }
  return result;
}

function withCookie(response: Response, id: string) {
  const headers = new Headers(response.headers);
  headers.set("set-cookie", COOKIE + "=" + id + "; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=" + (id ? SESSION_SECONDS : 0));
  return new Response(response.body, { status: response.status, headers });
}

/** What the session object is asked for a request, with the address it came from. */
function inside(request: Request, route: string, init: RequestInit = {}) {
  return new Request("https://session/" + route, { ...init, headers: pick(request.headers, ["cf-connecting-ip"]) });
}

const read = (request: Request) => request.method === "GET" || request.method === "HEAD";
const missing = () => json({ error: "No such Edit request." }, 404);
const offline = () => json({ error: "The tunnel isn’t answering. Check that Edit is running on this computer." }, 502);

function routeOf(path: string) {
  const match = /^\/api\/devices\/([^/]+)(\/(?:api|fonts|v1\/3dtiles)\/.+)$/u.exec(path);
  if (!match || !MACHINE.test(match[1])) return null;
  const [, machine, route] = match;
  if (/^\/api\/(?:account|devices|device-effects|window|host\/(?:mode|stop|open))(?:\/|$)/u.test(route)) return null;
  return { machine, route };
}

async function forward(request: Request, url: URL, session: Service, objectId: string, send: typeof fetch) {
  const target = routeOf(url.pathname);
  if (!target) return missing();
  const upgrade = request.headers.get("upgrade")?.toLowerCase() === "websocket";
  if (upgrade && target.route !== "/api/ws") return missing();
  const folder = request.method === "GET" && SCENE.exec(target.route)?.[1];
  const result = await session.fetch(inside(request, "target?machine=" + target.machine + (folder ? "&folder=" + encodeURIComponent(folder) : "")));
  if (!result.ok) return result;
  const { hostname, access, ticket } = await result.json();
  if (folder) {
    // Only the initial navigation has the browser cookie. The object id routes subrequests
    // back to this session without revealing the cookie, the computer's effect key or a token.
    const location = PREVIEWS + objectId + "/" + ticket + "/scene.html" + url.search;
    return new Response(null, { status: 307, headers: { location, "cache-control": "private, no-store", "referrer-policy": "no-referrer" } });
  }
  return tunnel(request, url, { ...target, hostname, access }, send);
}

async function preview(request: Request, url: URL, env: Env, send: typeof fetch) {
  const origin = request.headers.get("origin");
  if (request.method !== "GET" || request.headers.has("upgrade") ||
      (origin !== null && origin !== "null" && origin !== url.origin)) return missing();
  const [id, ticket, ...parts] = url.pathname.slice(PREVIEWS.length).split("/");
  if (!/^[0-9a-f]{64}$/u.test(id) || !/^[0-9a-f-]{36}$/u.test(ticket) || !parts.length || parts.length > 8 ||
      parts.some((part) => !part || /\\|%(?:2f|5c|00)/iu.test(part) || /^\.{1,2}$/u.test(part.replace(/%2e/giu, ".")))) return missing();
  let session: Service;
  try {
    session = env.SESSIONS.get(env.SESSIONS.idFromString(id));
  } catch {
    return missing();
  }
  const result = await session.fetch(inside(request, "effect?ticket=" + ticket));
  if (!result.ok) return missing();
  const { hostname, access, machine, folder } = await result.json();
  const own = url.origin + PREVIEWS + id + "/" + ticket + "/";
  return tunnel(request, url, { hostname, access, machine, route: folder + parts.join("/") }, send, own);
}

// Match effects/serve.rs with just this browser-facing address, even if the tunnel
// names the machine or a loopback origin in its own response.
function effectPolicy(own: string) {
  return [
    "sandbox allow-scripts", "default-src 'none'", "script-src 'unsafe-inline' 'unsafe-eval' " + own,
    "style-src 'unsafe-inline' " + own, "img-src " + own + " data: blob:", "font-src " + own + " data:",
    "media-src " + own + " data: blob:", "connect-src " + own, "worker-src " + own + " blob:",
    "frame-src 'none'", "form-action 'none'", "base-uri 'none'", "frame-ancestors 'self'",
  ].join("; ");
}

// A picture's address always gives the same bytes, and Edit says how long it keeps. The browser keeps
// it too (this person's own, dropped when they sign out), or every look at a chat downloads its
// pictures from the computer again. Everything else is asked for each time.
function keeps(request: Request, answer: Response, own?: string) {
  const kept = answer.headers.get("cache-control");
  return !own && request.method === "GET" && answer.status === 200 && answer.headers.get("content-type")?.startsWith("image/") &&
    kept && /^private, max-age=\d+$/u.test(kept) ? kept : null;
}

interface Target { hostname: string; access: string; machine: string; route: string }

async function tunnel(request: Request, url: URL, target: Target, send: typeof fetch, own?: string) {
  const upgrade = request.headers.get("upgrade")?.toLowerCase() === "websocket";
  const headers = pick(request.headers, ASK);
  headers.set("authorization", "Bearer " + target.access);
  headers.set("x-edit-from-afar", "1");
  headers.set("x-edit-device", target.machine);
  if (upgrade) headers.set("upgrade", "websocket");
  const destination = "https://" + target.hostname + target.route + url.search;
  const answer = await send(destination, {
    method: request.method, headers, body: request.body, redirect: "manual", cache: "no-store",
  });
  if (upgrade && answer.status === 101) return answer;
  const location = read(request) && own === undefined ? elsewhere(answer) : null;
  // The browser goes there itself, so neither its session nor the computer's token does.
  if (location !== null) return new Response(null, { status: 302, headers: { location, "cache-control": "private, no-store", "referrer-policy": "no-referrer" } });
  if ((answer.status >= 300 && answer.status < 400 && answer.status !== 304) || answer.status >= 520 ||
      (answer.status >= 500 && answer.headers.get("content-type")?.startsWith("text/html"))) return offline();
  const out = pick(answer.headers, REPLY);
  if (own) {
    if (!out.get("content-security-policy")?.startsWith("sandbox allow-scripts;")) return missing();
    out.set("content-security-policy", effectPolicy(own));
    out.set("referrer-policy", "no-referrer");
    if (answer.headers.get("access-control-allow-origin") === "null") out.set("access-control-allow-origin", "null");
  }
  out.set("cache-control", keeps(request, answer, own) ?? "private, no-store");
  out.set("x-content-type-options", "nosniff");
  if (!out.has("content-security-policy")) out.set("x-frame-options", "DENY");
  return new Response(answer.body, { status: answer.status, headers: out });
}

// Google's answer, through Accounts: a page opened from another site, so it's met before the checks
// on requests to the API. The session takes only the answer to the sign-in this browser began.
async function arrive(request: Request, url: URL, env: Env) {
  const id = cookieOf(request);
  let back = "/";
  if (request.method === "GET" && id) {
    const answer = await env.SESSIONS.get(env.SESSIONS.idFromName(id)).fetch(inside(request, "arrive" + url.search));
    if (answer.ok) back = (await answer.json()).back;
  }
  return new Response(null, { status: 303, headers: { location: back, "cache-control": "private, no-store", "referrer-policy": "no-referrer" } });
}

function cookieOf(request: Request) {
  const id = request.headers.get("cookie")?.split(";").map((item) => item.trim()).find((item) => item.startsWith(COOKIE + "="))?.slice(COOKIE.length + 1);
  return id && /^[0-9a-f-]{36}$/u.test(id) ? id : null;
}

export async function handle(request: Request, env: Env, send: typeof fetch = fetch): Promise<Response> {
  const url = new URL(request.url);
  const path = url.pathname;
  const method = request.method;
  // Edit's MCP server is the relay's (its src/bots/): this is only its address. Nothing of a browser's sign-in goes along.
  if (path === "/mcp" || path === "/mcp/" || path.startsWith("/files/") || path.startsWith("/webhook/") || path.startsWith("/.well-known/oauth-protected-resource")) {
    const headers = new Headers(request.headers);
    headers.delete("cookie");
    return env.RELAY.fetch(new Request(request, { headers })).catch(() => json({ error: "Edit isn't answering just now. Try again in a moment." }, 502));
  }
  if (path === "/auth/callback") return arrive(request, url, env);
  if (!path.startsWith("/api/")) return path === "/api" ? missing() : env.ASSETS.fetch(request);
  if (path.startsWith(PREVIEWS)) return preview(request, url, env, send).catch(offline);
  const origin = request.headers.get("origin");
  const site = request.headers.get("sec-fetch-site");
  if ((!read(request) || request.headers.has("upgrade") || origin !== null) && origin !== url.origin ||
      (site && site !== "same-origin" && site !== "none")) return json({ error: "Open Edit to make this request." }, 403);

  const google = path === "/api/account/sign-in" && method === "POST";
  const start = google || (path === "/api/account/device" && method === "POST");
  const logout = path === "/api/account/sign-out" && method === "POST";
  const status = (path === "/api/account" && method === "GET") || (path === "/api/account/check" && method === "POST");
  if (start && !(await env.SIGN_IN.limit({ key: request.headers.get("cf-connecting-ip") ?? "unknown" })).success) {
    return json({ error: "Too many sign-in attempts. Try again in a minute." }, 429);
  }
  const id = start ? crypto.randomUUID() : cookieOf(request);
  if (!id) return status || logout ? account() : json({ error: "Sign in to Edit." }, 401);
  const objectId = env.SESSIONS.idFromName(id);
  const session = env.SESSIONS.get(objectId);
  const ask = (route: string) => session.fetch(inside(request, route));
  try {
    if (start) {
      const answer = google
        ? await session.fetch(inside(request, "leave", { method: "POST", body: JSON.stringify({ back: (await request.json().catch(() => null))?.back }) }))
        : await ask("start");
      return answer.ok ? withCookie(answer, id) : answer;
    }
    if (logout) {
      const left = withCookie(await ask("sign-out"), "");
      left.headers.set("clear-site-data", '"cache"');
      return left;
    }
    if (status) return await ask("account");
    if (path === "/api/devices" && method === "GET") return await ask("devices");
    if (path === "/api/work" && method === "GET") return await ask("work");
    const forgotten = method === "DELETE" && /^\/api\/devices\/([^/]+)$/u.exec(path)?.[1];
    if (forgotten && MACHINE.test(forgotten)) return await ask("forget?machine=" + forgotten);
    return await forward(request, url, session, String(objectId), send);
  } catch {
    return offline();
  }
}

export default { fetch: (request: Request, env: Env) => handle(request, env) };
