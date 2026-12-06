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
// Live updates: one `Review` Durable Object per review link holds that review's sockets and one subscription per
// query they follow (`reviewPage:page`, `reviewPage:version` as the site), however many people have it open. A
// socket reads on subscribe: the latest value is sent at once (or as soon as the store answers), then every change.
// The page reconnects, and so reads again, when its socket drops, goes quiet or the page is shown again; a socket
// ends at its token's expiry (4001: the page renews its sign-in and reconnects), when accounts cuts the person off
// (4003), or when the page stops pinging (4000). Where the values come from is a `Source`: Convex's own
// subscription while Convex is the store; the relay's writes once it isn't.
//
// The store is the backend state's (db/backend.ts): Convex, as always, until the switch, and while frozen (reads
// from Convex, the site's writes told to wait); on D1 the calls are the `reviewPage:` ports (db/ports/review-page.ts),
// signed as the reviewer's token says (`ctx.identity`), and the `Review` object reads its pages from D1 (`d1Source`):
// at once, again whenever a write on this relay changed the review (`tellReviews`: the site's, Edit's and Writer's),
// and every `D1_POLL_MS` for what changes by time alone (a claim lapsing). An object follows a flip on its next
// socket, notice or poll, moving every watch to the new store's source.

import { ConvexClient } from "convex/browser";
import { withoutToken } from "./backend/convex";
import { makeFunctionReference } from "convex/server";
import { decodeJwt } from "jose";

import { caller, cutOff, issuer, KeysUnread, uncheckable, type AuthEnv } from "./auth";
import { backendState, backendView, fencedAnswer, PAUSED_MESSAGE, type BackendNamespace } from "./db/backend";
import type { D1 } from "./db/d1";
import { livePortCtx, type PortIdentity } from "./db/port-kit";
import { answerOf } from "./db/ports";

/** A Durable Object namespace, as far as the relay uses one here. */
type Namespace = { idFromName(name: string): unknown; get(id: unknown): { fetch(request: Request): Promise<Response> } };

export interface FeedbackEnv extends AuthEnv {
  CONVEX_URL?: string;
  CONVEX_SERVICE_TOKEN?: string;
  /** "1" while the database moves (cloud.ts `convexPaused`): writes and reads wait. */
  CONVEX_PAUSED?: string;
  /** The `Review` objects, one per link. */
  REVIEWS?: Namespace;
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
    await tellReviews(env, ctx.notices);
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
 * at once (its reads run after); a tell that fails is logged and the pages catch up on their next poll. Never fails
 * the write.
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

/** One end of a socket, as the room uses it. */
export type Peer = { send(text: string): void; close(code: number, reason: string): void };
/** Who holds a socket: their accounts id, and their token's issue and expiry (seconds). */
export type Viewer = { sub: string; iat: number; exp: number };
/**
 * Where a review's values come from: `watch` calls `value` with each new one (the first as soon as it's read) until
 * stopped; `changed` is told when a write changed the review (a source that hears of writes itself has none).
 */
export type Source = {
  watch(name: string, args: Record<string, unknown>, value: (value: unknown) => void, failed: (message: string) => void): () => void;
  changed?(): void;
  close(): void;
};
/** The timers the room keeps, so tests can run them. */
export type Clock = {
  now(): number;
  after(ms: number, run: () => void): unknown;
  cancel(timer: unknown): void;
  every(ms: number, run: () => void): unknown;
  stop(timer: unknown): void;
};
const realClock: Clock = {
  now: () => Date.now(),
  after: (ms, run) => setTimeout(run, ms),
  cancel: (timer) => clearTimeout(timer as ReturnType<typeof setTimeout>),
  every: (ms, run) => setInterval(run, ms),
  stop: (timer) => clearInterval(timer as ReturnType<typeof setInterval>),
};

/** How often the room looks for quiet sockets and people cut off since they connected (ends when the last socket goes). */
export const SWEEP_MS = 30_000;
/** A page pings every 25 s; one not heard from in this long is gone (its socket half-open), and is closed. */
export const QUIET_MS = 75_000;
/** A socket ends this long before its token does, so the page reconnects with a renewed one. */
export const RENEW_EARLY_MS = 60_000;
/** ...but never sooner than this after it opened (a token about to run out still gets its first values). */
const RENEW_MIN_MS = 5_000;
/** What one socket may follow at once: a page follows the review and the version on screen. */
const MAX_SUBS = 8;

type Watch = { key: string; name: string; args: Record<string, unknown>; json: string | null; failed: string | null; stop: () => void; peers: Map<Peer, string> };
type Seat = { viewer: Viewer; heard: number; renew: unknown; subs: Map<string, string> };

/**
 * A review's open pages: who's here, what each follows, and one `Source` watch per query shared by all of them.
 * The Durable Object (`Review`) gives it sockets; tests give it peers.
 */
export class ReviewRoom {
  private seats = new Map<Peer, Seat>();
  private watches = new Map<string, Watch>();
  private source: Source | null = null;
  private sweeper: unknown = null;

  constructor(
    private link: string,
    private openSource: () => Source,
    private stillAllowed: (viewer: Viewer) => Promise<boolean>,
    private clock: Clock = realClock,
  ) {}

  get size(): number {
    return this.seats.size;
  }

  join(peer: Peer, viewer: Viewer): void {
    const wait = Math.max(RENEW_MIN_MS, viewer.exp * 1000 - this.clock.now() - RENEW_EARLY_MS);
    const renew = this.clock.after(wait, () => this.kick(peer, 4001, "renew"));
    this.seats.set(peer, { viewer, heard: this.clock.now(), renew, subs: new Map() });
    if (this.sweeper === null) this.sweeper = this.clock.every(SWEEP_MS, () => void this.sweep());
  }

  message(peer: Peer, text: string): void {
    const seat = this.seats.get(peer);
    if (seat === undefined) return;
    seat.heard = this.clock.now();
    let message: unknown;
    try {
      message = JSON.parse(text);
    } catch {
      return;
    }
    if (!isObject(message)) return;
    if (message.type === "ping") return this.send(peer, '{"type":"pong"}');
    if (typeof message.id !== "string" || message.id.length > 100) return;
    if (message.type === "unsub") return this.unsubscribe(peer, seat, message.id);
    if (message.type !== "sub") return;
    const name = message.name;
    if (typeof name !== "string" || !LIVE.has(name)) return this.send(peer, JSON.stringify({ type: "error", id: message.id, message: "Only the page and a version can be followed." }));
    const version = message.version;
    if (name === "version" && !(typeof version === "number" && Number.isInteger(version) && version > 0)) return this.send(peer, JSON.stringify({ type: "error", id: message.id, message: "version is a version's number." }));
    const args = name === "version" ? { link: this.link, version } : { link: this.link };
    const key = name === "version" ? `version:${String(version)}` : "page";
    // One id per thing followed: asked again under another id, that id takes it over (the store's watch stays);
    // an id moved to something else lets go of what it followed.
    for (const [id, held] of [...seat.subs]) {
      if (held === key && id !== message.id) seat.subs.delete(id);
      else if (id === message.id && held !== key) this.unsubscribe(peer, seat, id);
    }
    if (!seat.subs.has(message.id) && seat.subs.size >= MAX_SUBS) return this.send(peer, JSON.stringify({ type: "error", id: message.id, message: "Too many things followed on one page." }));
    seat.subs.set(message.id, key);
    let watch = this.watches.get(key);
    if (watch === undefined) {
      const made: Watch = { key, name, args, json: null, failed: null, stop: () => {}, peers: new Map() };
      this.watches.set(key, made);
      watch = made;
      this.source ??= this.openSource();
      made.stop = this.source.watch(name, args, (value) => this.changed(made, value), (failed) => this.failed(made, failed));
    }
    watch.peers.set(peer, message.id);
    // Read on subscribe: what the store last said, at once; else it comes with the store's first answer.
    if (watch.json !== null) this.send(peer, `{"type":"value","id":${JSON.stringify(message.id)},"value":${watch.json}}`);
    else if (watch.failed !== null) this.send(peer, JSON.stringify({ type: "error", id: message.id, message: watch.failed }));
  }

  /** A write changed the review: the source reads again (D1's; Convex's subscription hears of its own writes). */
  reread(): void {
    this.source?.changed?.();
  }

  /** The store changed (the backend state flipped): every watch moves to a source opened anew. */
  reopen(): void {
    if (this.source === null) return;
    this.source.close();
    const source = this.openSource();
    this.source = source;
    for (const watch of this.watches.values()) watch.stop = source.watch(watch.name, watch.args, (value) => this.changed(watch, value), (failed) => this.failed(watch, failed));
  }

  leave(peer: Peer): void {
    const seat = this.seats.get(peer);
    if (seat === undefined) return;
    this.seats.delete(peer);
    this.clock.cancel(seat.renew);
    for (const id of [...seat.subs.keys()]) this.unsubscribe(peer, seat, id);
    if (this.seats.size === 0) {
      if (this.sweeper !== null) this.clock.stop(this.sweeper);
      this.sweeper = null;
      this.source?.close();
      this.source = null;
    }
  }

  private unsubscribe(peer: Peer, seat: Seat, id: string): void {
    const key = seat.subs.get(id);
    seat.subs.delete(id);
    if (key === undefined) return;
    const watch = this.watches.get(key);
    if (watch === undefined) return;
    watch.peers.delete(peer);
    if (watch.peers.size === 0) {
      watch.stop();
      this.watches.delete(key);
    }
  }

  private changed(watch: Watch, value: unknown): void {
    if (this.watches.get(watch.key) !== watch) return;
    const text = JSON.stringify(value ?? null);
    if (text === watch.json && watch.failed === null) return;
    watch.json = text;
    watch.failed = null;
    for (const [peer, id] of watch.peers) this.send(peer, `{"type":"value","id":${JSON.stringify(id)},"value":${text}}`);
  }

  private failed(watch: Watch, message: string): void {
    if (this.watches.get(watch.key) !== watch) return;
    watch.failed = message;
    for (const [peer, id] of watch.peers) this.send(peer, JSON.stringify({ type: "error", id, message }));
  }

  private send(peer: Peer, text: string): void {
    try {
      peer.send(text);
    } catch {
      // Gone without a close: let it go as if it had closed.
      this.leave(peer);
    }
  }

  private kick(peer: Peer, code: number, reason: string): void {
    this.leave(peer);
    try {
      peer.close(code, reason);
    } catch {
      // Already closed.
    }
  }

  /** Quiet sockets closed, and anyone cut off since they connected. */
  async sweep(): Promise<void> {
    const now = this.clock.now();
    for (const [peer, seat] of [...this.seats]) {
      if (now - seat.heard > QUIET_MS) {
        this.kick(peer, 4000, "quiet");
        continue;
      }
      let allowed = true;
      try {
        allowed = await this.stillAllowed(seat.viewer);
      } catch {
        // The cut-offs couldn't be read: the token's own expiry still ends the socket.
      }
      if (!allowed && this.seats.has(peer)) this.kick(peer, 4003, "signed out");
    }
  }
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

/** How often an open page's values are read again from D1 with no write heard of (what changes by time alone); ends with the watch. */
export const D1_POLL_MS = 15_000;

/** A store's answer to one read, as `answerOf` gives it; null: not read (the store has changed since). */
type Read = (name: string, args: Record<string, unknown>) => Promise<Record<string, unknown> | null>;

/**
 * D1's values, as the site: each watch reads at once, again when told a write changed the review, and every
 * `D1_POLL_MS`. One read at a time per watch: told again while reading, it reads once more after.
 */
export function d1Source(read: Read, clock: Clock = realClock): Source {
  const pulls = new Map<() => void, () => void>();
  return {
    watch(name, args, value, failed) {
      let stopped = false;
      let reading = false;
      let again = false;
      const pull = async () => {
        if (stopped) return;
        if (reading) {
          again = true;
          return;
        }
        reading = true;
        try {
          do {
            again = false;
            let answer: Record<string, unknown> | null;
            try {
              answer = await read(name, args);
            } catch (error) {
              answer = { status: "error", errorMessage: `D1: ${error instanceof Error ? error.message : String(error)}` };
            }
            if (stopped || answer === null) continue;
            if (answer.status === "success") value(answer.value ?? null);
            else failed(String(answer.errorMessage ?? "unknown error"));
          } while (again && !stopped);
        } finally {
          reading = false;
        }
      };
      const run = () => void pull();
      const timer = clock.every(D1_POLL_MS, run);
      const stop = () => {
        stopped = true;
        clock.stop(timer);
        pulls.delete(run);
      };
      pulls.set(run, stop);
      run();
      return stop;
    },
    changed() {
      for (const run of [...pulls.keys()]) run();
    },
    close() {
      for (const stop of [...pulls.values()]) stop();
    },
  };
}

/** The Workers runtime's socket pair, as far as the object uses it. */
type Socket = {
  accept(): void;
  send(text: string): void;
  close(code?: number, reason?: string): void;
  addEventListener(type: "message", listener: (event: { data: unknown }) => void): void;
  addEventListener(type: "close" | "error", listener: () => void): void;
};
declare const WebSocketPair: { new (): { 0: Socket; 1: Socket } };

/** One review link's live pages (`REVIEWS.idFromName(link)`); nothing is stored: it lives while sockets are open. */
export class Review {
  private room: ReviewRoom | null = null;
  /** The store the room's source reads: D1 once the backend state is "d1", Convex otherwise (frozen included). */
  private store: "convex" | "d1" = "convex";

  constructor(
    _state: unknown,
    private env: FeedbackEnv,
  ) {}

  async fetch(request: Request): Promise<Response> {
    const link = request.headers.get("x-review-link") ?? "";
    // A write on D1 changed the review (`tellReviews`): open pages read again.
    if (new URL(request.url).pathname === "/changed") {
      if (link === "" || request.method !== "POST") return json(400, { error: "Through tellReviews only." });
      await this.follow();
      this.room?.reread();
      return new Response(null, { status: 204 });
    }
    const sub = request.headers.get("x-review-sub") ?? "";
    if (link === "" || sub === "" || (request.headers.get("upgrade") ?? "").toLowerCase() !== "websocket") return json(400, { error: "Through /v1/feedback/live only." });
    await this.follow();
    if (this.store === "convex" && (!this.env.CONVEX_URL || !this.env.CONVEX_SERVICE_TOKEN)) return json(503, { error: "Reviews are not configured on the relay yet." });
    if (this.store === "d1" && this.env.DB === undefined) return json(503, { error: "This relay has no D1 database bound." });
    const viewer: Viewer = { sub, iat: Number(request.headers.get("x-review-iat") ?? 0), exp: Number(request.headers.get("x-review-exp") ?? 0) };
    this.room ??= new ReviewRoom(link, () => this.openSource(), async (who) => !(await cutOff(this.env, who.sub, who.iat, "feedback")));
    const room = this.room;
    const pair = new WebSocketPair();
    const [client, server] = [pair[0], pair[1]];
    server.accept();
    const peer: Peer = { send: (text) => server.send(text), close: (code, reason) => server.close(code, reason) };
    room.join(peer, viewer);
    server.addEventListener("message", (event) => {
      if (typeof event.data === "string") room.message(peer, event.data);
    });
    server.addEventListener("close", () => room.leave(peer));
    server.addEventListener("error", () => room.leave(peer));
    return new Response(null, { status: 101, webSocket: client } as ResponseInit);
  }

  /** The store as the backend state says now; a flip moves the open pages' watches to the new one. */
  private async follow(): Promise<void> {
    const store = (await backendState(this.env)) === "d1" ? "d1" : "convex";
    if (store === this.store) return;
    this.store = store;
    this.room?.reopen();
  }

  private openSource(): Source {
    const { DB: db, CONVEX_URL: url, CONVEX_SERVICE_TOKEN: token } = this.env;
    if (this.store === "d1" && db !== undefined) {
      return d1Source(async (name, args) => {
        // Each poll looks at the backend state too, so a flip back (d1 to frozen) is followed without a write.
        await this.follow();
        if (this.store !== "d1") return null;
        return answerOf(`reviewPage:${name}`, "query", livePortCtx(db, ""), args);
      });
    }
    if (!url || !token) throw new Error("Reviews are not configured on the relay yet.");
    return convexSource(url, token);
  }
}
