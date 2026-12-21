// edit.spheceo.com serves Edit's Vite build. The selected computer is part of each request,
// so two tabs can work on different machines. Only the session object chooses the tunnel.
// Forward bytes, ranges and WebSocket upgrades directly, without staging media in R2.

import { account, json, MACHINE, SESSION_SECONDS, type Service } from "./session";

export { BrowserSession } from "./session";

export interface Env {
  ASSETS: Service;
  SESSIONS: { idFromName(name: string): unknown; get(id: unknown): Service };
  SIGN_IN: { limit(options: { key: string }): Promise<{ success: boolean }> };
}

const COOKIE = "__Host-edit_web";
const ASK = ["accept", "content-type", "content-length", "range", "if-range", "if-none-match", "if-modified-since"];
const REPLY = ["content-type", "content-length", "content-disposition", "content-range", "content-encoding", "content-security-policy", "accept-ranges", "etag", "last-modified", "retry-after"];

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

const missing = () => json({ error: "No such Edit request." }, 404);
const offline = () => json({ error: "The tunnel isn’t answering. Check that Edit is running on this computer." }, 502);

function routeOf(path: string) {
  const match = /^\/api\/devices\/([^/]+)(\/(?:api|fonts|v1\/3dtiles)\/.+)$/u.exec(path);
  if (!match || !MACHINE.test(match[1])) return null;
  const [, machine, route] = match;
  if (/^\/api\/(?:account|devices|window|update|host\/(?:mode|stop|open))(?:\/|$)/u.test(route)) return null;
  return { machine, route };
}

async function forward(request: Request, url: URL, session: Service, send: typeof fetch) {
  const target = routeOf(url.pathname);
  if (!target) return missing();
  const upgrade = request.headers.get("upgrade")?.toLowerCase() === "websocket";
  if (upgrade && target.route !== "/api/ws") return missing();
  const result = await session.fetch(new Request("https://session/target?machine=" + target.machine));
  if (!result.ok) return result;
  const { hostname, access } = await result.json();
  const headers = pick(request.headers, ASK);
  headers.set("authorization", "Bearer " + access);
  headers.set("x-edit-from-afar", "1");
  headers.set("x-edit-device", target.machine);
  if (upgrade) headers.set("upgrade", "websocket");
  const destination = "https://" + hostname + target.route + url.search;
  const answer = await send(destination, {
    method: request.method, headers, body: request.body, redirect: "manual", cache: "no-store",
  });
  if (upgrade && answer.status === 101) return answer;
  if ((answer.status >= 300 && answer.status < 400 && answer.status !== 304) || answer.status >= 520 ||
      (answer.status >= 500 && answer.headers.get("content-type")?.startsWith("text/html"))) return offline();
  const out = pick(answer.headers, REPLY);
  out.set("cache-control", "private, no-store");
  out.set("x-content-type-options", "nosniff");
  if (!out.has("content-security-policy")) out.set("x-frame-options", "DENY");
  return new Response(answer.body, { status: answer.status, headers: out });
}

export async function handle(request: Request, env: Env, send: typeof fetch = fetch): Promise<Response> {
  const url = new URL(request.url);
  const path = url.pathname;
  const method = request.method;
  if (!path.startsWith("/api/")) return path === "/api" ? missing() : env.ASSETS.fetch(request);
  const origin = request.headers.get("origin");
  const site = request.headers.get("sec-fetch-site");
  const read = method === "GET" || method === "HEAD";
  if ((!read || request.headers.has("upgrade") || origin !== null) && origin !== url.origin ||
      (site && site !== "same-origin" && site !== "none")) return json({ error: "Open Edit to make this request." }, 403);

  const start = path === "/api/account/device" && method === "POST";
  const logout = path === "/api/account/sign-out" && method === "POST";
  const status = (path === "/api/account" && method === "GET") || (path === "/api/account/check" && method === "POST");
  if (start && !(await env.SIGN_IN.limit({ key: request.headers.get("cf-connecting-ip") ?? "unknown" })).success) {
    return json({ error: "Too many sign-in attempts. Try again in a minute." }, 429);
  }
  const cookie = request.headers.get("cookie")?.split(";").map((item) => item.trim()).find((item) => item.startsWith(COOKIE + "="))?.slice(COOKIE.length + 1);
  const id = start ? crypto.randomUUID() : cookie;
  if (!id || !/^[0-9a-f-]{36}$/u.test(id)) return status || logout ? account() : json({ error: "Sign in to Edit." }, 401);
  const session = env.SESSIONS.get(env.SESSIONS.idFromName(id));
  const ask = (route: string) => session.fetch(new Request("https://session/" + route));
  try {
    if (start) {
      const answer = await ask("start");
      return answer.ok ? withCookie(answer, id) : answer;
    }
    if (logout) return withCookie(await ask("sign-out"), "");
    if (status) return await ask("account");
    if (path === "/api/devices" && method === "GET") return await ask("devices");
    return await forward(request, url, session, send);
  } catch {
    return offline();
  }
}

export default { fetch: (request: Request, env: Env) => handle(request, env) };
