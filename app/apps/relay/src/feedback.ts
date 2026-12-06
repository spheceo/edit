// The review site's reviews, through the relay (D1_REWRITE.md, "Before the switch", item 3; Dec 6):
// feedback.spheceo.com's Worker and its pages reach reviews only here, never Convex themselves, so the store behind
// them can change without touching the site.
//
//   POST /v1/feedback/call  {name, args}  one of the site's `reviewPage:` functions (CALLS), forwarded to the store (below)
//                                         with the service token added, answered in Convex's own shape
//                                         ({status: "success", value} | {status: "error", errorMessage, errorData})
//   GET  /v1/feedback/live?link=<link>    a WebSocket to the review's `Review` object: the page and its versions,
//                                         pushed as they change
//
// Only the site's Worker calls these: every request carries its service token (`x-feedback-service`, the
// CONVEX_SERVICE_TOKEN the relay holds too). A reviewer's own writes (`note`, `deleteNote`, `check`) and the live
// socket also carry their accounts token (aud "feedback"), checked here as every route's is (cut-offs included)
// and, for writes, passed on so the store writes as them.
//
// Live updates: one `Review` Durable Object per review link holds that review's sockets, hibernating between events
// (the runtime keeps the sockets and answers pings), and what they follow (`reviewPage:page`, `reviewPage:version` as
// the site), however many people have it open. A socket reads on subscribe: the latest value is sent at once (or as
// soon as the store answers), then every change. The page reconnects, and so reads again, when its socket drops,
// goes quiet or the page is shown again; a socket ends at its token's expiry (4001: the page renews its sign-in and
// reconnects), when accounts cuts the person off (4003), or when the page stops pinging (4000).
//
// The store is the backend state's (db/backend.ts): Convex, as always, until the switch; while frozen, writes wait
// and reads come from the store it was frozen from (`backendView().reads`: Convex on the way in, D1 on the way back).
// On D1 the calls are the `reviewPage:` ports (db/ports/review-page.ts), signed as the reviewer's token says
// (`ctx.identity`), and the `Review` object reads its pages from D1: on subscribe, again whenever a write on this
// relay changed the review (`tellReviews`: the site's, Edit's and Writer's), when a claim on screen lapses, and every
// `RECONCILE_MS` for a notice lost on the way. On Convex it holds Convex's own subscription. An object follows a flip
// on its next socket, message, notice or alarm, moving every followed value to the new store.

import { ConvexClient } from "convex/browser";
import { withoutToken } from "./backend/convex";
import { makeFunctionReference } from "convex/server";
import { decodeJwt } from "jose";

import { caller, cutOff, issuer, KeysUnread, uncheckable, type AuthEnv } from "./auth";
import { backendView, fencedAnswer, PAUSED_MESSAGE, type BackendNamespace, type Reads } from "./db/backend";
import type { D1 } from "./db/d1";
import { livePortCtx, type PortIdentity } from "./db/port-kit";
import { answerOf } from "./db/ports";
import { tellChanged } from "./changes";

/** A Durable Object namespace, as far as the relay uses one here. */
type Namespace = { idFromName(name: string): unknown; get(id: unknown): { fetch(request: Request): Promise<Response> } };

export interface FeedbackEnv extends AuthEnv {
  CONVEX_URL?: string;
  CONVEX_SERVICE_TOKEN?: string;
  /** "1" while the database moves (cloud.ts `convexPaused`): writes and reads wait. */
  CONVEX_PAUSED?: string;
  /** The `Review` objects, one per link. */
  REVIEWS?: Namespace;
  /** The `Machines` object (machines.ts): told the topics a write on D1 changed (db/topics.ts). */
  MACHINES?: Namespace;
  /** The environment's D1 database: the store once the backend state is "d1". */
  DB?: D1;
  /** The backend state's Durable Object (db/backend.ts): convex, frozen or d1. */
  BACKEND?: BackendNamespace;
}

/** What the site's writes are told while the store moves (the backend state is frozen): try again shortly. */
const MOVING = "Reviews are moving to their new home: try again in a minute.";

/** The site's service token, on every call the site makes here. */
export const SERVICE_HEADER = "x-feedback-service";

/** What the site may call, as which `reviewPage:` function; `person`: only as the signed-in reviewer, passed on. */
export const CALLS: Record<string, { kind: "query" | "mutation"; person: boolean }> = {
  page: { kind: "query", person: false },
  version: { kind: "query", person: false },
  media: { kind: "query", person: false },
  recordSize: { kind: "mutation", person: false },
  note: { kind: "mutation", person: true },
  deleteNote: { kind: "mutation", person: true },
  check: { kind: "mutation", person: true },
};

/** What a page may follow live: the review and one version's meta. */
const LIVE = new Set(["page", "version"]);

/** The longest a call to the store may take before the site is told to try again. */
const CALL_MS = 20_000;
/** A review link, as the site's are (`reviewStore.ts` tokens): anything longer isn't one. */
const MAX_LINK = 200;

function json(status: number, body: unknown) {
  return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
}

const isObject = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);

/** Two secrets compared in time that doesn't depend on where they differ. */
function same(a: string, b: string): boolean {
  if (a.length !== b.length || a === "") return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return diff === 0;
}

/** A reviewer as their token says: checked against accounts' keys and cut-offs for `aud: "feedback"`. */
type Reviewer = { sub: string; iat: number; exp: number; token: string; identity: PortIdentity };

/** The token's claims as Convex's `UserIdentity` gives them to `reviewPage:` (its `picture` is `pictureUrl`). */
function identityOf(sub: string, claims: Record<string, unknown>): PortIdentity {
  const identity: PortIdentity = { issuer: typeof claims.iss === "string" ? claims.iss : "", subject: sub };
  for (const [claim, field] of [["app_id", "app_id"], ["name", "name"], ["email", "email"], ["picture", "pictureUrl"]] as const) {
    if (claims[claim] !== undefined) identity[field] = claims[claim];
  }
  return identity;
}

async function reviewerOf(request: Request, env: FeedbackEnv): Promise<Reviewer | null | "unread"> {
  const found = await caller(request, env, "feedback").catch((error: unknown) => {
    if (error instanceof KeysUnread) return "unread" as const;
    throw error;
  });
  if (found === "unread") return found;
  if (found === null || found.kind !== "person") return null;
  const token = (request.headers.get("authorization") ?? "").slice("Bearer ".length);
  const claims = decodeJwt(token);
  return { sub: found.sub, iat: typeof claims.iat === "number" ? claims.iat : 0, exp: typeof claims.exp === "number" ? claims.exp : 0, token, identity: identityOf(found.sub, claims) };
}

/** `/v1/feedback/*`: the site's calls and its pages' live sockets. */
export async function feedback(request: Request, url: URL, env: FeedbackEnv): Promise<Response> {
  const route = url.pathname.slice("/v1/".length);
  if (!env.CONVEX_URL || !env.CONVEX_SERVICE_TOKEN) return json(503, { error: "Reviews are not configured on the relay yet." });
  if (!same(request.headers.get(SERVICE_HEADER) ?? "", env.CONVEX_SERVICE_TOKEN)) {
    console.log(JSON.stringify({ route, refused: 403 }));
    return json(403, { error: "Only the review site calls this." });
  }
  if (env.CONVEX_PAUSED === "1") return json(503, { error: "Reviews are moving to their new home: try again in a minute." });
  if (url.pathname === "/v1/feedback/call") {
    if (request.method !== "POST") return json(405, { error: "POST a call." });
    return call(request, env, route, url.origin);
  }
  if (url.pathname === "/v1/feedback/live") {
    if (request.method !== "GET") return json(405, { error: "GET, as a WebSocket." });
    return live(request, url, env, route);
  }
  return json(404, { error: "not found" });
}

async function call(request: Request, env: FeedbackEnv, route: string, origin: string): Promise<Response> {
  let body: unknown;
  try {
    body = await request.json();
  } catch {
    return json(400, { error: "The call must be JSON." });
  }
  if (!isObject(body) || typeof body.name !== "string" || !Object.hasOwn(CALLS, body.name)) return json(400, { error: `name must be one of: ${Object.keys(CALLS).join(", ")}.` });
  if (body.args !== undefined && !isObject(body.args)) return json(400, { error: "args must be an object." });
  const name = body.name;
  const { kind, person } = CALLS[name]!;
  let reviewer: Reviewer | null = null;
  if (person) {
    const found = await reviewerOf(request, env);
    if (found === "unread") return uncheckable();
    if (found === null) {
      console.log(JSON.stringify({ route, name, refused: 401 }));
      return json(401, { error: "Sign in to the review page (this answers signed-in reviewers only)." });
    }
    reviewer = found;
  }
  console.log(JSON.stringify({ route, name, ...(reviewer ? { who: reviewer.sub } : {}) }));
  const { token: _sent, ...args } = (body.args ?? {}) as Record<string, unknown>;
  // Writes wait while frozen; reads come from the store it was frozen from (D1, on the way back).
  const { state, reads } = await backendView(env);
  if (state === "frozen" && kind === "mutation") return json(503, { error: MOVING });
  if (reads === "d1") {
    if (env.DB === undefined) return json(503, { error: "This relay has no D1 database bound." });
    // The reviewer signs a person's write as their token did Convex's; the site's own calls are nobody's.
    const ctx = livePortCtx(env.DB, origin, reviewer?.identity, issuer(env));
    let answered: Record<string, unknown>;
    try {
      answered = await answerOf(`reviewPage:${name}`, kind, ctx, args);
    } catch (error) {
      return json(502, { error: `D1: ${error instanceof Error ? error.message : String(error)}` });
    }
    await tellChanged(env, ctx.notices);
    return json(200, answered);
  }
  let answer: Response;
  try {
    answer = await fetch(`${env.CONVEX_URL!.replace(/\/+$/, "")}/api/${kind}`, {
      method: "POST",
      headers: { "content-type": "application/json", ...(reviewer ? { authorization: `Bearer ${reviewer.token}` } : {}) },
      body: JSON.stringify({ path: `reviewPage:${name}`, args: { ...args, token: env.CONVEX_SERVICE_TOKEN }, format: "json" }),
      signal: AbortSignal.timeout(CALL_MS),
    });
  } catch (error) {
    return json(502, { error: `Convex: ${error instanceof Error ? error.message : String(error)}` });
  }
  const text = await answer.text();
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    parsed = undefined;
  }
  if (isObject(parsed) && parsed.status === "success") return json(200, { status: "success", value: parsed.value ?? null });
  if (fencedAnswer(parsed)) return json(503, { error: PAUSED_MESSAGE });
  if (isObject(parsed) && parsed.status === "error") {
    // Without the service token: Convex quotes every argument back when it refuses one (backend/convex.ts `withoutToken`).
    return json(200, { status: "error", errorMessage: withoutToken(String(parsed.errorMessage ?? "unknown error").trim(), env), ...(parsed.errorData !== undefined ? { errorData: parsed.errorData } : {}) });
  }
  const message = isObject(parsed) && parsed.code ? `${String(parsed.code)}: ${String(parsed.message ?? "")}` : text.slice(0, 500) || `HTTP ${answer.status}`;
  return json(answer.ok ? 502 : answer.status, { error: withoutToken(`Convex: ${message}`, env) });
}

async function live(request: Request, url: URL, env: FeedbackEnv, route: string): Promise<Response> {
  if ((request.headers.get("upgrade") ?? "").toLowerCase() !== "websocket") return json(426, { error: "This is a review's live updates: open it as a WebSocket." });
  const link = url.searchParams.get("link") ?? "";
  if (link === "" || link.length > MAX_LINK) return json(400, { error: "link is a review link." });
  if (!env.REVIEWS) return json(503, { error: "Live reviews are not configured on the relay yet." });
  const found = await reviewerOf(request, env);
  if (found === "unread") return uncheckable();
  if (found === null) {
    console.log(JSON.stringify({ route, refused: 401 }));
    return json(401, { error: "Sign in to the review page (this answers signed-in reviewers only)." });
  }
  console.log(JSON.stringify({ route, who: found.sub }));
  const headers = new Headers(request.headers);
  headers.delete("authorization");
  headers.delete(SERVICE_HEADER);
  headers.delete("cookie");
  headers.set("x-review-link", link);
  headers.set("x-review-sub", found.sub);
  headers.set("x-review-iat", String(found.iat));
  headers.set("x-review-exp", String(found.exp));
  return env.REVIEWS.get(env.REVIEWS.idFromName(link)).fetch(new Request("https://review/live", { headers }));
}

/**
 * After a write on D1 (here, cloud.ts, writer_cloud.ts): each review it changed (`ctx.notices`, "review:<link>") is
 * told to its `Review` object, whose open pages read it again. Each tell ends when the object answers, which it does
 * at once (its reads run after); a tell that fails is logged and the pages catch up on the object's reconciliation
 * read (`RECONCILE_MS`). Never fails the write.
 */
export async function tellReviews(env: { REVIEWS?: Namespace }, notices: Set<string> | undefined): Promise<void> {
  const reviews = env.REVIEWS;
  if (reviews === undefined || notices === undefined) return;
  const links = [...notices].filter((notice) => notice.startsWith("review:")).map((notice) => notice.slice("review:".length));
  await Promise.all(
    links.map(async (link) => {
      try {
        await reviews.get(reviews.idFromName(link)).fetch(new Request("https://review/changed", { method: "POST", headers: { "x-review-link": link } }));
      } catch (error) {
        console.log(JSON.stringify({ reviewNotice: link.slice(0, 8), failed: error instanceof Error ? error.message : String(error) }));
      }
    }),
  );
}

// ---- the Review object ----

/** Who holds a socket: their accounts id, and their token's issue and expiry (seconds). */
export type Viewer = { sub: string; iat: number; exp: number };
/** Convex's values while it is the store (the way back): `watch` calls `value` with each new one until stopped. */
export type Source = {
  watch(name: string, args: Record<string, unknown>, value: (value: unknown) => void, failed: (message: string) => void): () => void;
  close(): void;
};
/** A hibernatable WebSocket, as the object uses one (the runtime's, or a test's). */
export type Socket = {
  send(text: string): void;
  close(code?: number, reason?: string): void;
  serializeAttachment(value: unknown): void;
  deserializeAttachment(): unknown;
};
/** The object's state, as far as it uses it (the runtime's `DurableObjectState`, or a test's). */
export type ReviewState = {
  acceptWebSocket(socket: Socket): void;
  getWebSockets(): Socket[];
  setWebSocketAutoResponse(pair: unknown): void;
  getWebSocketAutoResponseTimestamp(socket: Socket): Date | null;
  storage: {
    get<T>(key: string): Promise<T | undefined>;
    put(key: string, value: unknown): Promise<void>;
    getAlarm(): Promise<number | null>;
    setAlarm(at: number): Promise<void>;
    deleteAlarm(): Promise<void>;
  };
};
/** What the object needs of the Workers runtime beyond its state (tests give their own). */
export type Runtime = {
  now(): number;
  /** A socket pair: the page's end, and the object's, which it accepts. */
  pair(): [client: unknown, server: Socket];
  /** The 101 that hands the page its end. */
  upgraded(client: unknown): Response;
  /** A request the runtime answers itself, without waking the object (`WebSocketRequestResponsePair`). */
  autoResponse(request: string, response: string): unknown;
  /** Convex's own subscription. */
  convex(url: string, token: string): Source;
};

/** What a page sends every 25 s (its live.ts: `JSON.stringify({type: "ping"})`), and what it's answered: by the runtime, the object asleep. */
export const PING = '{"type":"ping"}';
export const PONG = '{"type":"pong"}';
/** How often, while any page is open, the object wakes to end sockets that went quiet or whose person was cut off (accounts' cut-offs are read once a minute). */
export const SWEEP_MS = 30_000;
/** A page pings every 25 s; one not heard from in this long is gone (its socket half-open), and is closed. */
export const QUIET_MS = 75_000;
/** How often, while any page is open, every followed value is read again from D1: a notice lost on the way is caught by then. */
export const RECONCILE_MS = 5 * 60_000;
/** A socket ends this long before its token does, so the page reconnects with a renewed one. */
export const RENEW_EARLY_MS = 60_000;
/** ...but never sooner than this after it opened (a token about to run out still gets its first values). */
const RENEW_MIN_MS = 5_000;
/** What one socket may follow at once: a page follows the review and the version on screen. */
const MAX_SUBS = 8;

/**
 * What a socket carries through hibernation (its attachment, at most ~1.3 KB of the 2 KB allowed): the link, who,
 * when it opened (`o`) and last sent something the object read (`h`), and what it follows: [id, key, a hash of what
 * it was last sent], so a value read again after waking is sent only to the pages it's news to.
 */
type Seat = { l: string; v: Viewer; o: number; h: number; s: [id: string, key: string, sent: string][] };
/** The room's deadlines that outlive a sleep (its storage, "due"): the next reconciliation read, and when a claim on screen lapses. */
type Due = { reconcile: number; claim: number | null };
/** One followed value while the object is awake: the last read (the JSON sent, or the failure), and its read or subscription. */
type Watch = { json: string | null; failed: string | null; stop: (() => void) | null; reading: boolean; again: boolean };

const isSeat = (value: unknown): value is Seat =>
  isObject(value) && typeof value.l === "string" && isObject(value.v) && typeof value.v.sub === "string" && typeof value.o === "number" && typeof value.h === "number" && Array.isArray(value.s);

/** A short hash of what a page was sent (cyrb53): equal values hash equal, so a read that changed nothing sends nothing. */
function hashOf(text: string): string {
  let a = 0xdeadbeef;
  let b = 0x41c6ce57;
  for (let i = 0; i < text.length; i++) {
    const c = text.charCodeAt(i);
    a = Math.imul(a ^ c, 2654435761);
    b = Math.imul(b ^ c, 1597334677);
  }
  a = Math.imul(a ^ (a >>> 16), 2246822507) ^ Math.imul(b ^ (b >>> 13), 3266489909);
  b = Math.imul(b ^ (b >>> 16), 2246822507) ^ Math.imul(a ^ (a >>> 13), 3266489909);
  return (4294967296 * (2097151 & b) + (a >>> 0)).toString(36);
}

/** When a seat's socket ends so its page renews: a minute before the token runs out, never in its first seconds. */
const renewAt = (seat: Seat) => Math.max(seat.o + RENEW_MIN_MS, seat.v.exp * 1000 - RENEW_EARLY_MS);

/** The earliest claim on screen that lapses after `now` (a note's `working.until`, review-page.ts `liveNotes`). */
function claimAt(value: unknown, now: number): number | null {
  if (!isObject(value) || !Array.isArray(value.notes)) return null;
  let next: number | null = null;
  for (const note of value.notes) {
    const until = isObject(note) && isObject(note.working) && typeof note.working.until === "number" ? note.working.until : null;
    if (until !== null && until > now && (next === null || until < next)) next = until;
  }
  return next;
}

/** Convex's own subscription, as the site: one client per review while anyone has it open. */
export function convexSource(url: string, token: string): Source {
  const client = new ConvexClient(url, { unsavedChangesWarning: false });
  return {
    watch(name, args, value, failed) {
      return client.onUpdate(makeFunctionReference<"query">(`reviewPage:${name}`), { ...args, token }, value, (error) => failed(withoutToken(error.message, { CONVEX_SERVICE_TOKEN: token })));
    },
    close() {
      void client.close();
    },
  };
}

declare const WebSocketPair: { new (): { 0: unknown; 1: Socket } };
declare const WebSocketRequestResponsePair: { new (request: string, response: string): unknown };
const workers: Runtime = {
  now: () => Date.now(),
  pair() {
    const pair = new WebSocketPair();
    return [pair[0], pair[1]];
  },
  upgraded: (client) => new Response(null, { status: 101, webSocket: client } as ResponseInit),
  autoResponse: (request, response) => new WebSocketRequestResponsePair(request, response),
  convex: convexSource,
};

/**
 * One review link's live pages (`REVIEWS.idFromName(link)`), on the WebSocket Hibernation API: the runtime holds the
 * sockets and answers pings, so between a page's messages, the relay's notices and the alarm, the object sleeps and
 * costs nothing. Woken, it rebuilds who's here and what they follow from the sockets' attachments; the values it
 * read are gone with the sleep, so a page subscribing then is read for at once.
 *
 * On D1 nothing polls: a value is read on subscribe (unless already held), after every write that changed the review
 * (`tellReviews`), when a claim on screen lapses, and every `RECONCILE_MS` for a notice lost on the way; each read
 * goes only to the pages it's news to. One alarm, at the next deadline, does the time-driven work: a socket's renewal
 * (4001), and every `SWEEP_MS` the quiet (4000) and the cut off (4003). On Convex (the way back, until Dec 20) the
 * object holds Convex's subscription, which keeps it awake as before. A flip of the backend state, seen on any
 * wake, moves every followed value to the other store.
 */
export class Review {
  /** Who's here: rebuilt from the sockets' attachments on the first event after waking (null until then). */
  private seats: Map<Socket, Seat> | null = null;
  private watches = new Map<string, Watch>();
  /** Where values come from, as the backend state's reads say (`backendView`); null until it's been read since waking. */
  private store: Reads | null = null;
  private convex: Source | null = null;
  private due: Due | null = null;
  private work = new Set<Promise<void>>();

  constructor(
    private state: ReviewState,
    private env: FeedbackEnv,
    private runtime: Runtime = workers,
  ) {
    state.setWebSocketAutoResponse(runtime.autoResponse(PING, PONG));
  }

  /** Tests: every read started has been answered and sent. */
  async settled(): Promise<void> {
    while (this.work.size > 0) await Promise.all([...this.work]);
  }

  async fetch(request: Request): Promise<Response> {
    const link = request.headers.get("x-review-link") ?? "";
    // A write on D1 changed the review (`tellReviews`): open pages read again. Nobody here, nothing to read.
    if (new URL(request.url).pathname === "/changed") {
      if (link === "" || request.method !== "POST") return json(400, { error: "Through tellReviews only." });
      if (this.room().size === 0) return new Response(null, { status: 204 });
      await this.follow();
      if (this.store === "d1") for (const key of this.followed()) this.pull(key);
      return new Response(null, { status: 204 });
    }
    const sub = request.headers.get("x-review-sub") ?? "";
    if (link === "" || sub === "" || (request.headers.get("upgrade") ?? "").toLowerCase() !== "websocket") return json(400, { error: "Through /v1/feedback/live only." });
    const seats = this.room();
    await this.follow();
    if (this.store === "convex" && (!this.env.CONVEX_URL || !this.env.CONVEX_SERVICE_TOKEN)) return json(503, { error: "Reviews are not configured on the relay yet." });
    if (this.store === "d1" && this.env.DB === undefined) return json(503, { error: "This relay has no D1 database bound." });
    const now = this.runtime.now();
    const viewer: Viewer = { sub, iat: Number(request.headers.get("x-review-iat") ?? 0), exp: Number(request.headers.get("x-review-exp") ?? 0) };
    const [client, server] = this.runtime.pair();
    this.state.acceptWebSocket(server);
    const seat: Seat = { l: link, v: viewer, o: now, h: now, s: [] };
    server.serializeAttachment(seat);
    const first = seats.size === 0;
    seats.set(server, seat);
    if (first) {
      this.due = { reconcile: now + RECONCILE_MS, claim: null };
      await this.state.storage.put("due", this.due);
    }
    await this.schedule(false);
    return this.runtime.upgraded(client);
  }

  async webSocketMessage(socket: Socket, data: string | ArrayBuffer): Promise<void> {
    if (typeof data !== "string") return;
    const seat = this.room().get(socket);
    if (seat === undefined) return;
    seat.h = this.runtime.now();
    let message: unknown;
    try {
      message = JSON.parse(data);
    } catch {
      return this.keep(socket, seat);
    }
    if (!isObject(message)) return this.keep(socket, seat);
    // A ping the runtime didn't answer itself (sent some other way than the page's own).
    if (message.type === "ping") {
      this.keep(socket, seat);
      return this.send(socket, PONG);
    }
    if (typeof message.id !== "string" || message.id.length > 100) return this.keep(socket, seat);
    const id = message.id;
    // Woken by this message: the store as it is now (on Convex, its subscriptions open again).
    await this.follow();
    if (!this.room().has(socket)) return;
    if (message.type === "unsub") {
      this.unsubscribe(seat, id);
      return this.keep(socket, seat);
    }
    if (message.type !== "sub") return this.keep(socket, seat);
    const name = message.name;
    if (typeof name !== "string" || !LIVE.has(name)) return this.send(socket, JSON.stringify({ type: "error", id, message: "Only the page and a version can be followed." }));
    const version = message.version;
    if (name === "version" && !(typeof version === "number" && Number.isInteger(version) && version > 0)) return this.send(socket, JSON.stringify({ type: "error", id, message: "version is a version's number." }));
    const key = name === "version" ? `version:${String(version)}` : "page";
    // One id per thing followed: asked again under another id, that id takes it over (the store's watch stays);
    // an id moved to something else lets go of what it followed.
    seat.s = seat.s.filter(([held, heldKey]) => !(heldKey === key && held !== id));
    if (seat.s.some(([held, heldKey]) => held === id && heldKey !== key)) this.unsubscribe(seat, id);
    let entry = seat.s.find(([held]) => held === id);
    if (entry === undefined) {
      if (seat.s.length >= MAX_SUBS) {
        this.keep(socket, seat);
        return this.send(socket, JSON.stringify({ type: "error", id, message: "Too many things followed on one page." }));
      }
      entry = [id, key, ""];
      seat.s.push(entry);
    }
    // Read on subscribe: what the store last said, at once; else it comes with the store's first answer.
    const watch = this.watches.get(key);
    if (watch?.json != null) {
      entry[2] = hashOf(watch.json);
      this.send(socket, `{"type":"value","id":${JSON.stringify(id)},"value":${watch.json}}`);
    } else if (watch?.failed != null) {
      entry[2] = `!${hashOf(watch.failed)}`;
      this.send(socket, JSON.stringify({ type: "error", id, message: watch.failed }));
    } else {
      // Not sent anything yet: the read under way (or the subscription's first value) reaches it.
      entry[2] = "";
      if (this.store !== "d1") this.watch(key);
      else if (watch?.reading !== true) this.pull(key);
    }
    this.keep(socket, seat);
  }

  async webSocketClose(socket: Socket): Promise<void> {
    this.room();
    await this.leave(socket);
    try {
      socket.close(1000, "closed");
    } catch {
      // The runtime answered the close itself.
    }
  }

  async webSocketError(socket: Socket): Promise<void> {
    this.room();
    await this.leave(socket);
  }

  /** The next deadline: renewals, then every `SWEEP_MS` the quiet and the cut off, a lapsed claim, and the reconciliation read. */
  async alarm(): Promise<void> {
    const seats = this.room();
    if (seats.size === 0) return;
    await this.follow();
    const now = this.runtime.now();
    for (const [socket, seat] of [...seats]) {
      if (renewAt(seat) <= now) await this.kick(socket, 4001, "renew");
      else if (now - this.heard(socket, seat) > QUIET_MS) await this.kick(socket, 4000, "quiet");
    }
    await Promise.all(
      [...seats].map(async ([socket, seat]) => {
        let allowed = true;
        try {
          allowed = !(await cutOff(this.env, seat.v.sub, seat.v.iat, "feedback"));
        } catch {
          // The cut-offs couldn't be read: the token's own expiry still ends the socket.
        }
        if (!allowed && seats.has(socket)) await this.kick(socket, 4003, "signed out");
      }),
    );
    if (seats.size === 0) return;
    const due = await this.dueOf();
    const reconcile = due.reconcile <= now;
    const lapsed = due.claim !== null && due.claim <= now;
    if (reconcile || lapsed) {
      if (this.store === "d1") for (const key of this.followed()) if (reconcile || key === "page") this.pull(key);
      this.due = { reconcile: reconcile ? now + RECONCILE_MS : due.reconcile, claim: lapsed ? null : due.claim };
      await this.state.storage.put("due", this.due);
    }
    await this.schedule(true);
  }

  /** Who's here, rebuilt from the sockets' attachments after a sleep. */
  private room(): Map<Socket, Seat> {
    if (this.seats !== null) return this.seats;
    const seats = new Map<Socket, Seat>();
    for (const socket of this.state.getWebSockets()) {
      const seat = socket.deserializeAttachment();
      if (isSeat(seat)) seats.set(socket, seat);
    }
    this.seats = seats;
    return seats;
  }

  /** Each followed key, once. */
  private followed(): Set<string> {
    const keys = new Set<string>();
    for (const seat of this.room().values()) for (const [, key] of seat.s) keys.add(key);
    return keys;
  }

  private linkOf(): string {
    for (const seat of this.room().values()) return seat.l;
    return "";
  }

  private query(key: string): { name: string; args: Record<string, unknown> } {
    const link = this.linkOf();
    return key === "page" ? { name: "page", args: { link } } : { name: "version", args: { link, version: Number(key.slice("version:".length)) } };
  }

  private watchOf(key: string): Watch {
    let watch = this.watches.get(key);
    if (watch === undefined) {
      watch = { json: null, failed: null, stop: null, reading: false, again: false };
      this.watches.set(key, watch);
    }
    return watch;
  }

  /**
   * The store as the backend state's reads say now (A2: frozen from D1 still reads D1). A flip moves every followed
   * value: Convex's subscription opened for each, or each read from D1. The first look after waking only opens
   * Convex's (D1's values are read when they're needed).
   */
  private async follow(): Promise<void> {
    const reads = (await backendView(this.env)).reads;
    if (reads === this.store) return;
    const flipped = this.store !== null;
    this.store = reads;
    this.convex?.close();
    this.convex = null;
    for (const watch of this.watches.values()) watch.stop?.();
    this.watches.clear();
    for (const key of this.followed()) {
      if (reads === "convex") this.watch(key);
      else if (flipped) this.pull(key);
    }
  }

  /** Convex: the value's subscription, opened once and shared by every page following it. */
  private watch(key: string): void {
    const watch = this.watchOf(key);
    if (watch.stop !== null) return;
    const { CONVEX_URL: url, CONVEX_SERVICE_TOKEN: token } = this.env;
    if (!url || !token) return this.deliver(key, watch, { failed: "Reviews are not configured on the relay yet." });
    this.convex ??= this.runtime.convex(url, token);
    const { name, args } = this.query(key);
    watch.stop = this.convex.watch(
      name,
      args,
      (value) => this.deliver(key, watch, { value }),
      (failed) => this.deliver(key, watch, { failed }),
    );
  }

  /** D1: the value read now; told again while reading, it's read once more after (never two reads of one value at once). */
  private pull(key: string): void {
    const watch = this.watchOf(key);
    if (watch.reading) {
      watch.again = true;
      return;
    }
    const db = this.env.DB;
    if (db === undefined) return this.deliver(key, watch, { failed: "This relay has no D1 database bound." });
    watch.reading = true;
    const { name, args } = this.query(key);
    const reading = (async () => {
      try {
        do {
          watch.again = false;
          let answer: Record<string, unknown>;
          try {
            answer = await answerOf(`reviewPage:${name}`, "query", livePortCtx(db, ""), args);
          } catch (error) {
            answer = { status: "error", errorMessage: `D1: ${error instanceof Error ? error.message : String(error)}` };
          }
          if (this.store !== "d1" || this.watches.get(key) !== watch) return;
          if (answer.status === "success") this.deliver(key, watch, { value: answer.value ?? null });
          else this.deliver(key, watch, { failed: String(answer.errorMessage ?? "unknown error") });
        } while (watch.again);
      } finally {
        watch.reading = false;
      }
    })();
    this.track(reading);
  }

  /** A value read (or its failure): kept, and sent to each page following it that wasn't sent it already. */
  private deliver(key: string, watch: Watch, read: { value: unknown } | { failed: string }): void {
    if (this.watches.get(key) !== watch) return;
    const text = "value" in read ? JSON.stringify(read.value ?? null) : null;
    watch.json = text;
    watch.failed = "failed" in read ? read.failed : null;
    const mark = text !== null ? hashOf(text) : `!${hashOf(watch.failed ?? "")}`;
    for (const [socket, seat] of [...this.room()]) {
      let changed = false;
      for (const entry of seat.s) {
        if (entry[1] !== key || entry[2] === mark) continue;
        entry[2] = mark;
        changed = true;
        this.send(socket, text !== null ? `{"type":"value","id":${JSON.stringify(entry[0])},"value":${text}}` : JSON.stringify({ type: "error", id: entry[0], message: watch.failed }));
      }
      if (changed && this.room().has(socket)) this.keep(socket, seat);
    }
    if (key === "page" && "value" in read && this.store === "d1") this.track(this.claimLapses(claimAt(read.value, this.runtime.now())));
  }

  /** When the page on screen shows a claim, the alarm comes when it lapses, so the page shows it lapsed. */
  private async claimLapses(at: number | null): Promise<void> {
    const due = await this.dueOf();
    if (due.claim === at) return;
    this.due = { ...due, claim: at };
    await this.state.storage.put("due", this.due);
    await this.schedule(false);
  }

  private async dueOf(): Promise<Due> {
    this.due ??= (await this.state.storage.get<Due>("due")) ?? { reconcile: this.runtime.now() + RECONCILE_MS, claim: null };
    return this.due;
  }

  /** The alarm at the room's next deadline (`force`: set even if one is due sooner, as the alarm that ran has gone); none with nobody here. */
  private async schedule(force: boolean): Promise<void> {
    const seats = this.room();
    if (seats.size === 0) return this.state.storage.deleteAlarm();
    const due = await this.dueOf();
    let next = Math.min(this.runtime.now() + SWEEP_MS, due.reconcile, due.claim ?? Infinity);
    for (const seat of seats.values()) next = Math.min(next, renewAt(seat));
    if (!force) {
      const set = await this.state.storage.getAlarm();
      if (set !== null && set <= next) return;
    }
    await this.state.storage.setAlarm(next);
  }

  /** When a socket was last heard from: its own messages, or the last ping the runtime answered for it. */
  private heard(socket: Socket, seat: Seat): number {
    const pinged = this.state.getWebSocketAutoResponseTimestamp(socket)?.getTime() ?? 0;
    return Math.max(seat.h, pinged);
  }

  private unsubscribe(seat: Seat, id: string): void {
    const entry = seat.s.find(([held]) => held === id);
    seat.s = seat.s.filter(([held]) => held !== id);
    if (entry !== undefined) this.release(entry[1]);
  }

  /** A value nobody follows any more: its subscription stopped and what was read of it let go. */
  private release(key: string): void {
    if (this.followed().has(key)) return;
    this.watches.get(key)?.stop?.();
    this.watches.delete(key);
  }

  private async leave(socket: Socket): Promise<void> {
    const seats = this.room();
    const seat = seats.get(socket);
    if (seat === undefined) return;
    seats.delete(socket);
    // Not rebuilt into the room after a sleep while the runtime still holds it closing.
    try {
      socket.serializeAttachment(null);
    } catch {
      // Closed already.
    }
    for (const [, key] of seat.s) this.release(key);
    if (seats.size === 0) {
      this.convex?.close();
      this.convex = null;
      this.watches.clear();
      await this.state.storage.deleteAlarm();
    }
  }

  private async kick(socket: Socket, code: number, reason: string): Promise<void> {
    await this.leave(socket);
    try {
      socket.close(code, reason);
    } catch {
      // Already closed.
    }
  }

  /** The seat written back to its socket, so it outlives the next sleep. */
  private keep(socket: Socket, seat: Seat): void {
    try {
      socket.serializeAttachment(seat);
    } catch {
      // Closed meanwhile.
    }
  }

  private send(socket: Socket, text: string): void {
    try {
      socket.send(text);
    } catch {
      // Gone without a close: let it go as if it had closed.
      this.track(this.leave(socket));
    }
  }

  private track(work: Promise<void>): void {
    const done = work.catch((error: unknown) => console.log(JSON.stringify({ review: "work failed", error: error instanceof Error ? error.message : String(error) }))).finally(() => this.work.delete(done));
    this.work.add(done);
  }
}
