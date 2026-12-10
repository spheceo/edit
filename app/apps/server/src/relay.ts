// Edit's relay (apps/relay/): the Cloudflare Worker that holds every API key,
// so Edit installs never do. It answers signed-in people only: every call
// carries the person's access token (accounts.ts). `EDIT_RELAY_URL` points at
// another relay (e.g. `wrangler dev`), and `EDIT_RELAY_TOKEN`, for tests and
// local relays only, is sent as the bearer instead.
// Requests go out through Bun's fetch. Nothing secret is ever put in a
// child process's arguments: what still runs curl gets `authConfig` on stdin.

import * as fs from "node:fs";

import { Effect, Schema } from "effect";
import type { ChildProcessSpawner } from "effect/process";

import * as accounts from "./accounts.ts";
import { messageOf, warn } from "./diag.ts";
import { relayRefused } from "./events.ts";
import * as mapTiles from "./map_tiles.ts";
import * as outages from "./outages.ts";
import { runPromise } from "./effect/runtime.ts";
import * as service from "./effect/service.ts";
import { serdeParse } from "./rust.ts";

export const DEFAULT_RELAY = "https://edit-relay.sphe-g-personal.workers.dev";

/** The relay's base URL. */
export function url(): string {
  return process.env.EDIT_RELAY_URL ?? DEFAULT_RELAY;
}

/**
 * The start of every error that means the relay couldn't be reached at all
 * (offline), as opposed to one it answered.
 */
export const UNREACHABLE = "could not reach Edit's relay";

/**
 * How Edit's relay has been answering (Nov 17, Sphe's M4 on nightly-78: from
 * 03:03 to 03:04 "getaddrinfo ETIMEOUT" and calls that didn't answer within
 * 15 s, and two map effects' renders taken for their code's fault): when a
 * request last couldn't reach it (offline, timed out) and what was said, and
 * when one last got an answer of any kind. Every request through `ask`,
 * the map's tiles and its root say how they went.
 */
export const reach = { failedAt: 0, failed: "", answeredAt: 0 };

/** A request that couldn't reach the relay (also told to outages.ts, which pauses background checks after a few). */
export function noteUnreachable(said: string): void {
  reach.failedAt = Date.now();
  reach.failed = said;
  outages.failed("relay", said);
}

/** A request the relay answered (any status): an outage, if any, is over. */
export function noteAnswered(): void {
  reach.answeredAt = Date.now();
  outages.answered("relay");
}

/** The relay's `/health` (no sign-in needed), within `timeoutMs`; null when it can't be reached. Said in `reach`. */
export async function health(timeoutMs = 10_000): Promise<{ ok: boolean; maps?: boolean } | null> {
  try {
    const answer = await fetch(`${url()}/health`, { signal: AbortSignal.timeout(timeoutMs) });
    const body = await answer.json().catch(() => null) as { ok?: unknown; maps?: unknown } | null;
    noteAnswered();
    return { ok: answer.ok && body?.ok !== false, ...(typeof body?.maps === "boolean" ? { maps: body.maps } : {}) };
  } catch (error) {
    noteUnreachable(`${UNREACHABLE}: ${messageOf(error)}`);
    return null;
  }
}

/** Whether the relay answers now (its `/health`, no sign-in needed), within `timeoutMs`; said in `reach`. */
export async function answers(timeoutMs = 10_000): Promise<boolean> {
  return (await health(timeoutMs))?.ok === true;
}

/** The signed-in person's access token (accounts.ts), waited for while it's restored or renewed (`tokenWhenReady`), else `EDIT_RELAY_TOKEN` (tests, a local relay), else none. */
export async function token(): Promise<string | null> {
  return accounts.accessToken() ?? (await accounts.tokenWhenReady()) ?? envToken();
}

/** The headers a call made with `fetch` itself sends: the token waited for as `ask` does (`token`). */
export async function signedHeaders(): Promise<Record<string, string>> {
  return authHeaders(await token());
}

/** `EDIT_RELAY_TOKEN`, when set and not empty: for tests and local relays (the team's relay takes only people). */
export function envToken(): string | null {
  const value = process.env.EDIT_RELAY_TOKEN;
  return value !== undefined && value !== "" ? value : null;
}

/**
 * Whether cloud calls can work: someone is signed in (a sign-in kept, even
 * while its access token is being renewed), or `EDIT_RELAY_TOKEN` is set.
 * Here, not in cloud.ts, because the store and import ask it.
 */
export function cloudEnabled(): boolean {
  return envToken() !== null || accounts.hasSession();
}

const CONTROL = /[\u0000-\u001f\u007f-\u009f]/u;

/**
 * curl config lines that authenticate with `token` (none without one).
 * Rejects a token that could add config or headers.
 */
export function authConfig(value: string | null): string {
  if (value === null || value === "") return "";
  if (CONTROL.test(value)) throw new Error("EDIT_RELAY_TOKEN contains a control character");
  return `header = "Authorization: Bearer ${quote(value)}"\n`;
}

/** The relay's auth header (none without a token); refuses a token that could add headers. */
export function authHeaders(value: string | null): Record<string, string> {
  if (value === null || value === "") return {};
  if (CONTROL.test(value)) throw new Error("EDIT_RELAY_TOKEN contains a control character");
  return { authorization: `Bearer ${value}` };
}

/** Escapes a value for a double-quoted curl config string. */
export function quote(value: string): string {
  return value.replaceAll("\\", "\\\\").replaceAll('"', '\\"');
}

/**
 * The relay's reason for a failed request: its `{error}`, else the start of
 * the body. A 404 `not found` from the relay itself means it predates
 * `feature` (it needs deploying).
 */
export function failure(code: string, answer: Uint8Array | string, feature: string): string {
  const text = typeof answer === "string" ? answer : new TextDecoder().decode(answer);
  let message: string | null = null;
  try {
    const value = JSON.parse(text) as unknown;
    if (typeof value === "object" && value !== null && typeof (value as { error?: unknown }).error === "string") {
      message = (value as { error: string }).error;
    }
  } catch {
    message = null;
  }
  message ??= [...text].slice(0, 300).join("");
  if (code === "404" && message === "not found") return `Edit's relay doesn't do ${feature} yet (it needs deploying).`;
  return `${message} (${code})`;
}

/**
 * The map page's tiles (`GET /v1/3dtiles/…` on Edit's own server, where
 * the page fetches them): passed on to the relay with this Edit's token, so
 * headless Chrome never holds one and a long render outlives the hour a
 * token lasts. With `keptIn` (a folder), each tile is kept there as long as
 * Google's answer allows (map_tiles.ts) and answered from it while good, and
 * pages asking for the same tile at once wait on the one fetch.
 */
export async function forwardTiles(request: Request, from: URL, keptIn: string | null = null): Promise<Response> {
  if (from.pathname === ROOT) return sharedRoot(request, from);
  const origin = request.headers.get("origin");
  if (keptIn !== null) {
    const kept = await mapTiles.read(keptIn, from);
    if (kept !== null) {
      const headers = new Headers({ "content-type": kept.type, "cache-control": `private, max-age=${kept.left}` });
      if (kept.etag !== null) headers.set("etag", kept.etag);
      if (origin !== null) headers.set("access-control-allow-origin", origin);
      return new Response(kept.body, { status: 200, headers });
    }
    const name = `${keptIn}/${mapTiles.nameOf(from)}`;
    let got = tilesComing.get(name);
    if (got === undefined) {
      got = askTile(request, from).then(async (answer) => {
        const body = new Uint8Array(await answer.arrayBuffer());
        // Kept before the asking ends, so a page asking again meanwhile waits on this rather than fetching it again.
        if (answer.status === 200) await mapTiles.keep(keptIn, from, answer.headers, body);
        return { status: answer.status, headers: answer.headers, body };
      });
      const asked = got;
      tilesComing.set(name, asked);
      void asked.catch(() => {}).finally(() => tilesComing.delete(name));
    }
    let answer: { status: number; headers: Headers; body: Uint8Array };
    try {
      answer = await got;
    } catch (error) {
      return new Response(JSON.stringify({ error: `${UNREACHABLE}: ${messageOf(error)}` }), { status: 502, headers: { "content-type": "application/json" } });
    }
    return tileAnswer(request, from, answer.status, answer.headers, answer.body);
  }
  let answer: Response;
  try {
    answer = await askTile(request, from);
  } catch (error) {
    return new Response(JSON.stringify({ error: `${UNREACHABLE}: ${messageOf(error)}` }), { status: 502, headers: { "content-type": "application/json" } });
  }
  return tileAnswer(request, from, answer.status, answer.headers, answer.body);
}

/** Tiles being fetched now, by the file each is kept in. */
const tilesComing = new Map<string, Promise<{ status: number; headers: Headers; body: Uint8Array }>>();

/**
 * A tile fetch's bounded retries: a hung one is cut off after `timeoutMs`, and a transient answer or network failure is
 * tried again after `backoffMs`, doubling once. Three tries at these values end within about 25 s, inside the map page's
 * 30 s stall (effect_map.html), so a relay or Google blip no longer throws away a render; a real outage still fails,
 * bounded and saying why. Tests may make these small.
 */
export const tileRetry = { tries: 3, timeoutMs: 8_000, backoffMs: 400 };

/** Whether a tile answer is a moment's trouble worth trying again (never a refusal, a missing tile, or Google's quota). */
function retryTileStatus(status: number): boolean {
  return status === 408 || status === 425 || status >= 500;
}

/** One tile fetch. */
async function askTileOnce(request: Request, from: URL, used: string | null): Promise<Response> {
  return fetch(`${url()}${from.pathname}${from.search}`, {
    headers: { ...authHeaders(used), accept: request.headers.get("accept") ?? "*/*" },
    signal: AbortSignal.timeout(tileRetry.timeoutMs),
  }).then(
    (answer) => {
      noteAnswered();
      return answer;
    },
    (error: unknown) => {
      noteUnreachable(`${UNREACHABLE}: ${messageOf(error)}`);
      throw error;
    },
  );
}

/** A tile from the relay, with the sign-in's token (waited for while it's restored or renewed, as `ask` does: a tile sent without one is refused "Sign in to Edit"). */
async function askTile(request: Request, from: URL): Promise<Response> {
  const used = await token();
  let last: unknown = null;
  for (let attempt = 0; attempt < Math.max(1, tileRetry.tries); attempt++) {
    if (attempt > 0) await Bun.sleep(tileRetry.backoffMs * 2 ** (attempt - 1));
    try {
      const answer = await askTileOnce(request, from, used);
      if (!retryTileStatus(answer.status) || attempt + 1 >= tileRetry.tries) return answer;
      // The failed answer's body is of no use; read it out before the connection is asked again.
      await answer.arrayBuffer().catch(() => {});
      last = new Error(`the relay answered ${answer.status}`);
    } catch (error) {
      last = error;
    }
  }
  throw last instanceof Error ? last : new Error(String(last));
}

/** A tile's answer passed on to the page, its headers Google's. */
function tileAnswer(request: Request, from: URL, status: number, got: Headers, body: ReadableStream<Uint8Array> | Uint8Array | null): Response {
  const headers = new Headers();
  // A body read whole is its own length (fetch may have unzipped it).
  for (const name of body instanceof Uint8Array ? ["content-type", "cache-control", "etag"] : ["content-type", "content-length", "cache-control", "etag"]) {
    const value = got.get(name);
    if (value !== null) headers.set(name, value);
  }
  // The map page asks from its own address (checked by `mapSibling`).
  const origin = request.headers.get("origin");
  if (origin !== null) headers.set("access-control-allow-origin", origin);
  // Refused under the shared session (Google ended it early): the next map opens a new one.
  if (shared !== null && (status === 400 || status === 401 || status === 403 || status === 410) && from.searchParams.get("session") === shared.session) shared = null;
  return new Response(body, { status, headers });
}

/**
 * One map session shared by every map this Edit opens (Sphe, Nov 12). Google
 * bills a root tileset request, which starts a session good for three hours
 * of tile requests at no further cost (Map Tiles API, usage and billing); each
 * map page asking for its own root (each look, each render Chrome, each time
 * the viewer loads a page, V1's renders and their restarts) was a paid session
 * every time. The root's answer is held in memory, never on disk, and handed
 * to every map for two hours, so any map opened on it still has an hour of
 * its session left; then the next map starts a new one. The root is never
 * kept on disk; the tiles are, as long as Google's answer allows
 * (map_tiles.ts).
 */
const ROOT = "/v1/3dtiles/root.json";
export const SHARED_SESSION_MS = 2 * 60 * 60_000;
let shared: { body: Uint8Array; type: string; session: string | null; at: number } | null = null;
let asking: Promise<{ status: number; type: string; body: Uint8Array }> | null = null;

async function sharedRoot(request: Request, from: URL): Promise<Response> {
  const answer = (status: number, type: string, body: Uint8Array) => {
    const headers = new Headers({ "content-type": type, "cache-control": "no-store" });
    const origin = request.headers.get("origin");
    if (origin !== null) headers.set("access-control-allow-origin", origin);
    return new Response(body, { status, headers });
  };
  if (shared !== null && Date.now() - shared.at < SHARED_SESSION_MS) return answer(200, shared.type, shared.body);
  // Maps opening at once wait on the one ask.
  asking ??= (async () => {
    let got: Response;
    try {
      got = await fetch(`${url()}${from.pathname}${from.search}`, { headers: { ...(await signedHeaders()), accept: "application/json" }, signal: AbortSignal.timeout(60_000) });
      noteAnswered();
    } catch (error) {
      noteUnreachable(`${UNREACHABLE}: ${messageOf(error)}`);
      return { status: 502, type: "application/json", body: new TextEncoder().encode(JSON.stringify({ error: `${UNREACHABLE}: ${messageOf(error)}` })) };
    }
    const body = new Uint8Array(await got.arrayBuffer());
    const type = got.headers.get("content-type") ?? "application/json";
    // A refusal (today's maps used up, signed out) is passed on as it is, and asked again next time.
    if (got.status === 200) {
      const session = /[?&]session=([^&"\\]+)/.exec(new TextDecoder().decode(body))?.[1] ?? null;
      shared = { body, type, session, at: Date.now() };
    }
    return { status: got.status, type, body };
  })().finally(() => (asking = null));
  const got = await asking;
  return answer(got.status, got.type, got.body);
}

/** Forgets the shared map session (tests). */
export function forgetMapSession(): void {
  shared = null;
}

/**
 * One relay request: the answer goes to `out`; a failure comes back with the
 * relay's (or the service behind it's) reason. On success, the request id the
 * relay passed on (`x-request-id`), if any. On `ask` (below): a timed
 * request, a refused token renewed once.
 */
export function call(method: string, route: string, body: unknown, out: string, feature: string): Promise<string | null> {
  return runPromise(
    Effect.gen(function* () {
      const answer = yield* ask(method, route, body, 300_000);
      if (answer.status === 200) {
        fs.writeFileSync(out, answer.body);
        const request = (answer.headers.get("x-request-id") ?? "").trim();
        return request === "" ? null : request;
      }
      fs.rmSync(out, { force: true });
      return yield* new service.ServiceRefused({ service: SERVICE, status: answer.status, retryAfterMs: service.retryAfterOf(answer.headers), message: failure(String(answer.status), answer.body, feature) });
    }),
  );
}

// ── The relay as an Effect (since Nov 1) ──
//
// One request (`ask`): timed, a dropped connection and a timeout both said
// as "could not reach Edit's relay" (what the sync loops read as offline),
// a 401 with a person's token renewed once and asked again. Its JSON
// (`askJson`): a status other than 200 is `ServiceRefused` in the relay's own
// words (`failure`), an answer that isn't JSON or not what `schema` says is
// `AnswerInvalid`. Its errors' kinds are effect/service.ts's: temporary
// (unreachable, timed out, 408/429/5xx) or by status.

export const SERVICE = "Edit's relay";


/** The one wait every concurrent caller shares while the relay can't check the sign-in (#96): at startup five calls otherwise each warned and backed off on their own. */
let uncheckedWait: { promise: Promise<void>; until: number } | null = null;
let uncheckedWarnedAt = 0;

function waitForUnchecked(route: string, unchecked: number): Promise<void> {
  const now = Date.now();
  if (uncheckedWait === null || uncheckedWait.until <= now) {
    const wait = Math.min(1000 * unchecked, 5000);
    uncheckedWait = {
      until: now + wait,
      promise: new Promise<void>((resolve) => setTimeout(resolve, wait)).finally(() => {
        uncheckedWait = null;
      }),
    };
    if (now - uncheckedWarnedAt >= UNCHECKED_WAIT_MS) {
      uncheckedWarnedAt = now;
      warn("relay", `${route}: the relay couldn't check the sign-in; asking again for up to ${UNCHECKED_WAIT_MS / 1000} s`);
    }
  }
  return uncheckedWait.promise;
}

/** One request to the relay (`base`: another relay than this Edit's, as the farm's is always the live one); any status is answered. */
export const ask = Effect.fn("relay.ask")(function* (method: string, route: string, body: unknown, timeoutMs: number, base: string = url()) {
  const began = Date.now();
  for (let again = false, unchecked = 0; ; ) {
    // A sign-in being restored or renewed is waited for, never asked without (accounts.tokenWhenReady).
    const used = accounts.accessToken() ?? (yield* Effect.promise(() => accounts.tokenWhenReady())) ?? envToken();
    // Still being renewed after the wait (a Mac just awake, its network coming back): the call doesn't go, said as
    // one that couldn't reach the relay (what the sync loops wait out), not as "Sign in to Edit" (Marc's, Nov 18).
    if (used === null && accounts.renewalUnderWay()) return yield* renewing();
    const headers: Record<string, string> = authHeaders(used);
    let payload: string | undefined;
    if (body !== undefined && body !== null) {
      headers["content-type"] = "application/json";
      payload = JSON.stringify(body);
    }
    const answer = yield* service.request(SERVICE, `${base}${route}`, { method, headers, ...(payload === undefined ? {} : { body: payload }) }, timeoutMs).pipe(
      Effect.mapError((error) =>
        error._tag === "ServiceUnreachable"
          ? new service.ServiceUnreachable({ service: SERVICE, message: `${UNREACHABLE}: ${error.message.replace(/^could not reach Edit's relay: /, "")}` })
          : new service.ServiceTimedOut({ service: SERVICE, afterMs: error.afterMs, message: `${UNREACHABLE}: it didn't answer within ${Math.round(error.afterMs / 1000)} s` }),
      ),
      Effect.tapError((error) => Effect.sync(() => noteUnreachable(error.message))),
      Effect.tap(() => Effect.sync(noteAnswered)),
    );
    // The relay couldn't check the sign-in (the accounts site's keys unread, or too slow): its moment, waited out here
    // for every caller, never a failed turn. Sphe's prod, Nov 22: two such half-minutes (07:14, 19:02) failed an idea's
    // chat and its repackage at once, as the relay's one 503 went straight back to them.
    if (signInUnchecked(answer) && Date.now() - began < UNCHECKED_WAIT_MS) {
      unchecked += 1;
      yield* Effect.promise(() => waitForUnchecked(route, unchecked));
      continue;
    }
    // Refused with a person's token: renewed once (a cut-off refuses tokens made before it).
    if (answer.status === 401 && !again && used !== null && used !== envToken() && (yield* Effect.promise(() => accounts.renewRefused(used)))) {
      again = true;
      continue;
    }
    // Refused while the sign-in is being renewed: that moment's, never recorded as the person signed out.
    if (answer.status === 401 && used !== envToken() && accounts.renewalUnderWay()) return yield* renewing();
    if (!signInUnchecked(answer)) uncheckedWarnedAt = 0;
    if (answer.status === 401 || answer.status >= 500) relayRefused(route, answer.status);
    return answer;
  }
});

/** How long a call waits out the relay's "couldn't check your sign-in" before passing it on. */
const UNCHECKED_WAIT_MS = 90_000;

/** The relay's own 503 for a sign-in it couldn't check (relay auth.ts `uncheckable`), not a service's behind it. */
function signInUnchecked(answer: service.Answer): boolean {
  return answer.status === 503 && answer.text().includes("couldn't check your sign-in");
}

/** A call that waits on the sign-in's renewal: temporary, as a relay out of reach is, so it's tried again and nothing says "Sign in". */
const renewing = () => Effect.fail(new service.ServiceUnreachable({ service: SERVICE, message: `${UNREACHABLE}: ${accounts.renewalWords()}` }));

/** `ask` with a JSON answer checked against `schema` (anything, by default). */
export const askJson = <S extends Schema.Top = typeof Schema.Unknown>(method: string, route: string, body: unknown, feature: string, timeoutMs: number, schema?: S) =>
  Effect.gen(function* () {
    const answer = yield* ask(method, route, body, timeoutMs);
    if (answer.status !== 200) {
      return yield* new service.ServiceRefused({ service: SERVICE, status: answer.status, retryAfterMs: service.retryAfterOf(answer.headers), message: failure(String(answer.status), answer.body, feature) });
    }
    const value = yield* Effect.try({ try: () => serdeParse(answer.text()) as unknown, catch: (error) => new service.AnswerInvalid({ service: SERVICE, message: `the relay's answer: ${messageOf(error)}` }) });
    return yield* service.decodeValue(SERVICE, schema ?? Schema.Unknown, value);
  }) as Effect.Effect<S["Type"], service.ServiceError, S["DecodingServices"] | ChildProcessSpawner.ChildProcessSpawner>;

/** A relay request whose answer is JSON. `timeout` is in seconds. */
export function json<T = unknown>(method: string, route: string, body: unknown, feature: string, timeout: number, signal?: AbortSignal): Promise<T> {
  return runPromise(askJson(method, route, body, feature, timeout * 1000), signal ? { signal } : undefined) as Promise<T>;
}
