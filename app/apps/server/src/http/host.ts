// Host protects against DNS rebinding; Origin also protects local APIs and
// websockets from a malicious page making requests to an allowed localhost.
// `checkApiAccess` gates internal `/api/*` routes behind a per-run token shared
// only with Edit's own web UI (HttpOnly cookie) and the `edit` CLI (`X-Edit-Token`),
// so direct `curl`/HTTP calls are turned away with guidance to use `edit` or file an issue.

import { timingSafeEqual } from "node:crypto";

import { hostname } from "../app.ts";
import { PLAYBACK_ROUTE } from "../cloud_playback.ts";
import { empty, text } from "./errors.ts";

/** Where `cloud_media.ts` `READER_ROUTE` answers (kept here, as importing that module would pull the cloud into the gate). */
export const READER_PREFIX = "/api/cloud/reader/";

export const API_TOKEN_HEADER = "x-edit-token";
export const SESSION_COOKIE = "edit_session";
export const INTERNAL_API_REFUSAL =
  "Internal Edit API: use the `edit` CLI (`edit --help`). If a command is missing or doesn't work, file an issue instead of calling internal routes directly.";

function tokenMatches(given: string | null | undefined, expected: string): boolean {
  if (!given || given.length !== expected.length) return false;
  try {
    return timingSafeEqual(Buffer.from(given, "utf8"), Buffer.from(expected, "utf8"));
  } catch {
    return false;
  }
}

function cookieOf(header: string | null, name: string): string | null {
  if (!header) return null;
  for (const part of header.split(";")) {
    const eq = part.indexOf("=");
    if (eq <= 0) continue;
    if (part.slice(0, eq).trim() === name) return part.slice(eq + 1).trim();
  }
  return null;
}

/** Set-Cookie value granting Edit's own browser pages access to `/api/*` for this server run. */
export function sessionCookieHeader(token: string): string {
  return `${SESSION_COOKIE}=${token}; Path=/; HttpOnly; SameSite=Strict`;
}

/**
 * Refuses direct callers to internal `/api/*` routes unless they present Edit's per-run token (CLI header,
 * browser HttpOnly session cookie, or query token on local media/proxy streams). Null when allowed.
 */
export function checkApiAccess(request: Request, token: string | null | undefined): Response | null {
  if (!token) return null;
  const url = new URL(request.url);
  const pathname = url.pathname;
  if (!pathname.startsWith("/api/")) return null;
  // Intentionally public/protocol or capability-gated paths:
  if (request.method === "GET" && (pathname === "/api/health" || pathname === "/api/window/next")) return null;
  for (const prefix of keyedPaths) if (pathname.startsWith(prefix)) return null;
  // Cloud footage's stream (cloud_playback.ts): a project's media keeps this address, credential-free, as its path, so
  // ffmpeg, the engine, the native player and Chrome's renders read it with no token (Dec 3: gated, every cloud-only
  // footage read was refused, 403). It streams only previewable R2 keys, read-only; Host and Origin are checked first.
  if ((request.method === "GET" || request.method === "HEAD") && pathname === PLAYBACK_ROUTE) return null;
  // Cloud footage FFmpeg reads for an import's cuts (cloud_media.ts `readerFor`): each address names a file by a hash
  // keyed with this run's own secret, so it answers only addresses Edit gave out (Dec 4, JJ: gated since nightly-115,
  // every import of cloud-only footage failed "couldn't read the footage in the cloud", 403).
  if ((request.method === "GET" || request.method === "HEAD") && pathname.startsWith(READER_PREFIX)) return null;
  // Sibling-loopback media reads (already validated by `checkHost` via browser Origin/Referer on loopback).
  if ((request.method === "GET" || request.method === "HEAD" || request.method === "OPTIONS") && mediaPath(pathname)) {
    const host = request.headers.get("host") ?? "";
    const origin = request.headers.get("origin");
    const page = origin ?? refererOrigin(request.headers.get("referer"));
    if (page !== null && loopbackSibling(page, host)) return null;
  }
  if (tokenMatches(request.headers.get(API_TOKEN_HEADER), token)) return null;
  if (tokenMatches(cookieOf(request.headers.get("cookie"), SESSION_COOKIE), token)) return null;
  // Native AVFoundation/FFmpeg local streams carry `?token=` on GET/HEAD media/proxy paths.
  if ((request.method === "GET" || request.method === "HEAD") && (mediaPath(pathname) || /^\/api\/writer\/scripts\/[^/]+\/proxy$/u.test(pathname))) {
    if (tokenMatches(url.searchParams.get("token"), token)) return null;
  }
  return Response.json({ error: INTERNAL_API_REFUSAL }, { status: 403 });
}

/** A Host header's parts, or null when it isn't an authority (`host[:port]`). */
export function authority(value: string): { host: string; port: number | null } | null {
  if (value === "" || /[\s/?#\\]/.test(value)) return null;
  // An authority may carry user info; the host is what follows it.
  const raw = value.slice(value.lastIndexOf("@") + 1);
  if (raw === "") return null;
  let url: URL;
  try {
    url = new URL(`http://${raw}`);
  } catch {
    return null;
  }
  const port = /:(\d+)$/.exec(raw)?.[1];
  if (port !== undefined && Number(port) > 65535) return null;
  return { host: url.hostname, port: port === undefined ? null : Number(port) };
}

let strangers: string | null = null;

/** The one path a page with no origin may read from (GET): the effects' files, under a key in the path itself (effects.ts). */
export function letStrangersRead(prefix: string): void {
  strangers = prefix;
  keyedPaths.add(prefix);
}

/** Paths whose own address carries a secret key (the effects' files, a map shot's page): the API gate lets them by. */
const keyedPaths = new Set<string>();

/** Lets `prefix`, under which each address names its own secret key, by the API gate (an internal Chrome reads it, with no token). */
export function keyedPath(prefix: string): void {
  keyedPaths.add(prefix);
}

/**
 * Refuses a request that names a host this server doesn't answer to, comes
 * from another site's page, or says it's cross-site. Null when it may go on.
 */
export function checkHost(request: Request, allowed: string[]): Response | null {
  const host = request.headers.get("host") ?? "";
  const parsed = authority(host);
  if (parsed === null) return empty(403);
  const name = parsed.host.replace(/^\[/, "").replace(/\]$/, "").toLowerCase();
  if (!(allowed.includes(name) || name.endsWith(".localhost"))) {
    return text(`host ${name} is not allowed; set EDIT_HOSTS`, 403);
  }
  // The sign-in's loopback redirect (accounts.ts, RFC 8252) is a top-level
  // GET from accounts.spheceo.com: cross-site by nature. It's safe to let in:
  // it only takes the `state` of a sign-in this server started, with a
  // one-use code that's useless without the PKCE verifier kept here.
  if (request.method === "GET" && new URL(request.url).pathname === "/callback") return null;
  const origin = request.headers.get("origin");
  // Media bytes and map tiles come from a sibling loopback host (below), so
  // they get their own connection pool and can't queue the API behind them.
  const pathname = new URL(request.url).pathname;
  if ((request.method === "GET" || request.method === "OPTIONS") && origin !== null && (pathname.startsWith("/v1/3dtiles/") || mediaPath(pathname)) && loopbackSibling(origin, host)) return null;
  // An <img>, a CSS background or an <audio> sends no Origin; the browser names
  // the page in Referer instead, which no other site can set. Without this the
  // timeline's thumbnails and smooth playback's sound were refused as
  // cross-site in Edit's window (Nov 4, JJ's log: 88 in a day).
  if (request.method === "GET" && origin === null && mediaPath(pathname)) {
    const page = refererOrigin(request.headers.get("referer"));
    if (page !== null && loopbackSibling(page, host)) return null;
  }
  // A coded effect's page has no origin of its own (effects.ts shuts it in), so what it loads from its own folder
  // comes as a stranger's request would: an Origin of "null" or none, marked cross-site, and no Referer at all
  // (Chrome sends none from such a page). Let in by the path alone, which holds a key only Edit's own page is told.
  if (request.method === "GET" && (origin === null || origin === "null") && strangers !== null && pathname.startsWith(strangers)) return null;
  // Opening Edit from a link in another app (a chat, Slack) is a top-level GET
  // the browser marks cross-site; the page that loads only shows Edit, which
  // the other site can't read or frame (x-frame-options). The API stays
  // closed to it. Nov 7: a link to the editor in T3 Code was refused.
  if (request.method === "GET" && origin === null && request.headers.get("sec-fetch-mode") === "navigate" && request.headers.get("sec-fetch-dest") === "document" && !pathname.startsWith("/api/") && pathname !== "/mcp") return null;
  if (origin !== null && !sameOrigin(origin, host)) return text("cross-origin requests are not allowed", 403);
  if (request.headers.get("sec-fetch-site") === "cross-site") return text("cross-site requests are not allowed", 403);
  return null;
}

/**
 * Whether a path serves media bytes the viewer reads (as opposed to a control
 * call): a project's media files, smooth playback's file, chunks and sound,
 * and the scrub tier's pieces. These go on the sibling host; the small JSON
 * around them (`playback/stream`, `playback`, the scrub asks) stays on the
 * page's host with the rest of the API.
 */
export function mediaPath(pathname: string): boolean {
  return (
    /^\/api\/projects\/[^/]+\/media\//.test(pathname) ||
    /^\/api\/projects\/[^/]+\/playback\.mp4$/.test(pathname) ||
    /^\/api\/projects\/[^/]+\/playback\/(segment\/|sound$|file$)/.test(pathname) ||
    /^\/api\/projects\/[^/]+\/scrub\/[^/]+\/[^/]+$/.test(pathname)
  );
}

/**
 * Whether a request comes from Edit's own page on another loopback name of
 * this same server: the page is on one loopback address and reads media (and
 * the map page its tiles, from `t0…t7.localhost`) from a sibling on the same
 * port, which browsers reach over more connections at once (six a host over
 * HTTP/1.1: a map's hundreds of tiles took minutes, Oct 28; on nightly-50 a
 * handful of slow media reads queued every API call behind them).
 */
export function loopbackSibling(origin: string, host: string): boolean {
  const match = /^http:\/\/([^/?#]+)$/.exec(origin);
  const from = match === null ? null : authority(match[1]!);
  const to = authority(host);
  const loopback = (name: string) => name === "127.0.0.1" || name === "localhost" || name.endsWith(".localhost");
  return from !== null && to !== null && loopback(from.host.toLowerCase()) && loopback(to.host.toLowerCase()) && from.port !== null && from.port === to.port;
}

/** The page a Referer names, as an origin (`http://127.0.0.1:7700`); null when there's none to read. */
export function refererOrigin(referer: string | null): string | null {
  if (referer === null || referer === "") return null;
  try {
    const url = new URL(referer);
    return url.protocol === "http:" || url.protocol === "https:" ? url.origin : null;
  } catch {
    return null;
  }
}

/** The map page's name for `loopbackSibling` (its tiles were the first sibling reads). */
export const mapSibling = loopbackSibling;

/** The headers every answer that passed the check carries. */
export function secure(response: Response): Response {
  response.headers.set("x-content-type-options", "nosniff");
  // Nothing of Edit's is framed by anyone, but a coded effect's page, which Edit's own viewer frames: its policy says who may (effects.ts).
  if (!(response.headers.get("content-security-policy") ?? "").includes("frame-ancestors")) response.headers.set("x-frame-options", "DENY");
  return response;
}

/** Whether an Origin header is the site the Host header names (scheme's default port allowed). */
export function sameOrigin(origin: string, host: string): boolean {
  const match = /^([A-Za-z][A-Za-z0-9+.-]*):\/\/([^/?#]*)(\/[^?#]*)?(\?[^#]*)?(#.*)?$/.exec(origin);
  if (match === null) return false;
  const [, scheme, auth, path, query, fragment] = match;
  if (scheme !== "http" && scheme !== "https") return false;
  if (fragment !== undefined) return false;
  const from = authority(auth ?? "");
  const to = authority(host);
  if (from === null || to === null) return false;
  const defaultPort = scheme === "https" ? 443 : 80;
  return (
    from.host.toLowerCase() === to.host.toLowerCase() &&
    (from.port ?? defaultPort) === (to.port ?? defaultPort) &&
    (path === undefined || path === "/") &&
    query === undefined
  );
}

/** Reads this machine's Tailscale address and name again (serve.ts sets it); null until it does. */
let tailscaleNow: (() => Promise<(string | null)[]>) | null = null;
/** When they were last read again, so a stream of refusals reads them once every few seconds at most. */
let lookedAt = 0;
const LOOK_EVERY_MS = 10_000;

export function readTailscaleWith(read: (() => Promise<(string | null)[]>) | null): void {
  tailscaleNow = read;
  lookedAt = 0;
}

/**
 * A refused host that may be this machine's Tailscale name or address (a
 * `.ts.net` name, or 100.64.0.0/10), read again and added to `allowed` when it
 * is. The names are read once at start, and Edit started at a boot comes up
 * before Tailscale has its name (Nov 21: Sphe's prod Edit on mandalorian
 * refused every request through `tailscale serve` for hours, "host
 * mandalorian.tail863066.ts.net is not allowed", until a restart). True when
 * it was added.
 */
export async function admitTailscale(request: Request, allowed: string[]): Promise<boolean> {
  if (tailscaleNow === null) return false;
  const parsed = authority(request.headers.get("host") ?? "");
  if (parsed === null) return false;
  const name = parsed.host.toLowerCase();
  const octets = /^100\.(\d+)\.\d+\.\d+$/.exec(name);
  if (!(name.endsWith(".ts.net") || (octets !== null && Number(octets[1]) >= 64 && Number(octets[1]) <= 127))) return false;
  const now = Date.now();
  if (now - lookedAt < LOOK_EVERY_MS) return false;
  lookedAt = now;
  const read: (string | null)[] = await tailscaleNow().catch(() => []);
  const found = read.filter((entry): entry is string => entry !== null && entry !== "").map((entry) => entry.toLowerCase());
  for (const entry of found) if (!allowed.includes(entry)) allowed.push(entry);
  return allowed.includes(name);
}

/**
 * The host names this server answers to: localhost, this machine's name, its
 * Tailscale address and name when there is one (serve.ts gathers those), the
 * host it was told to bind, and `EDIT_HOSTS` (comma-separated).
 */
export function allowedHosts(extra: { host?: string | null; tailscale?: (string | null)[] } = {}): string[] {
  const allowed = ["localhost", "127.0.0.1", "::1"];
  // The machine's own name only when it listens beyond this Mac (Tailscale, or a host it was told): on loopback alone it's never needed.
  const name = hostname();
  const offLoopback = (extra.tailscale ?? []).some((entry) => entry !== null && entry !== "") || (extra.host !== undefined && extra.host !== null && !["localhost", "127.0.0.1", "::1"].includes(extra.host.toLowerCase()));
  if (name !== null && offLoopback) allowed.push(name);
  for (const entry of extra.tailscale ?? []) {
    if (entry !== null && entry !== "") allowed.push(entry);
  }
  if (extra.host !== undefined && extra.host !== null) allowed.push(extra.host.toLowerCase());
  const listed = process.env.EDIT_HOSTS;
  if (listed !== undefined) {
    for (const entry of listed.split(",")) {
      const trimmed = entry.trim().toLowerCase();
      if (trimmed !== "") allowed.push(trimmed);
    }
  }
  return allowed;
}
