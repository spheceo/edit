// The farm's and remote support's line to the cloud (D1_REWRITE.md, "Before the switch", item 1): every call goes
// through Edit's relay (`POST /v1/machines/call`), and every live answer comes on one WebSocket per relay to its
// `Machines` object (`/v1/machines/socket`, the relay's machines.ts), never to Convex itself, so the store behind them
// can be switched in the relay alone. The farm's relay is always the live one (farm/backend.ts); remote support's is
// this Edit's.
//
// A watch hears its query's answers until stopped, whatever happens to the socket:
// - It reads the answer itself (an HTTP call, authoritative) when it starts, when the socket opens again after a drop,
//   when the Mac wakes, and when the sign-in's token changes; then it takes what the socket pushes. An answer read
//   that way is dropped if the socket brought a newer one meanwhile.
// - While the line isn't healthy (the socket closed or connecting, a ping unanswered for PONG_MS, or `Machines` saying
//   its own line to the store is down), every watch is read again every `everyMs`: bounded by the real deadlines
//   (FALLBACK_MS): a support command can expire a minute after it's asked for (editSupport.ts requestRun's
//   `minutes`), the farm renews every 30 s (farm/worker.ts) and a parent export waits on its chunks (farm/run.ts).
// - A pushed answer lost on a connection that stays open is seen at the next pong, which carries the number of each
//   watch's last answer: a newer one than this side has is asked for again (`resend`).
// - The socket that closes is made again after BACKOFF_MS (1 s, then longer, at most 30 s); 4001 (the sign-in ended)
//   renews the token first. One unanswered ping (PONG_MS after it) closes it.
// - An error from the query itself (the store said so) ends the watch (`onError`), as Convex's did: its owner makes it
//   again (worker.ts, remote_support.ts).
// Every wait here names what ends it: a timer's next tick (TICK_MS), the socket's open or close, a pong.
//
// The same socket carries the team's feed (the relay's db/topics.ts, the server's team_feed.ts): `Machines` says
// `{t: "hello", feed: true}` as it opens when its relay sends it, then `{t: "changed", topics}` after each write on
// D1. `follow` hears them (and keeps the line open as a watch does); `feedLive` says whether they can be trusted now
// (a hello on this socket, and the line healthy). A socket opened again after a drop tells its followers that
// anything may have changed (topics null), as its watches are read again.

import * as accounts from "./accounts.ts";
import * as diag from "./diag.ts";
import { runPromise } from "./effect/runtime.ts";
import * as relay from "./relay.ts";

export type Area = "farm" | "support";
export type Kind = "query" | "mutation";

/** How long one call waits for its answer (it may still have arrived: the farm's calls are safe to repeat). */
export const CALL_MS = 25_000;
/** How often the line looks at itself: pings due, a pong missing, reads due, a wake. */
export const TICK_MS = 5_000;
/** A ping every this long on an open socket. */
export const PING_MS = 20_000;
/** A ping unanswered this long closes the socket (made again at once). */
export const PONG_MS = 10_000;
/** A socket not open this long after it was asked for (a line that takes connections and says nothing) is closed and asked for again. */
export const CONNECT_MS = 10_000;
/** The waits before connecting again, one after another; the last repeats. */
export const BACKOFF_MS = [1_000, 2_000, 5_000, 10_000, 20_000, 30_000];
/** With nothing watched for this long, the socket is closed. */
const IDLE_MS = 30_000;
/** A tick this late means the Mac slept (or the thread was held): every watch is read now. */
const WAKE_MS = 3 * TICK_MS;
/** How often each watch is read while the line isn't healthy, by area and query: under each one's real deadline. */
export const FALLBACK_MS: Record<string, number> = { "support:pending": 20_000, "farm:mine": 15_000, "farm:task": 15_000 };
const FALLBACK_DEFAULT_MS = 15_000;
/** The line down this long is said in the Mac's report (remote_actions.ts selfCheck). */
const SAID_DOWN_MS = 2 * 60_000;

/** The store's own answer was an error (the function threw): not a line that's down. */
export class StoreSaid extends Error {}

export interface LineDeps {
  call(area: Area, kind: Kind, name: string, args: Record<string, unknown>): Promise<unknown>;
  /** The access token to connect with now (null: none). */
  token(): string | null;
  /** Who it belongs to (a new person: a new socket). */
  person(): string | null;
  /** Renew the sign-in (the store or `Machines` asked for a fresh token). */
  renew(): Promise<void>;
  /** Tells the line of a sign-in, a renewal or a sign-out; returns its stop. */
  onSessionChange(observer: (what: accounts.SessionChange) => void): () => void;
  socket(url: string, token: string): WebSocket;
  now(): number;
  /** Tests make these short. */
  times?: { tickMs?: number; pingMs?: number; pongMs?: number; backoffMs?: number[]; idleMs?: number; fallbackMs?: number; connectMs?: number };
}

/** One call through `base`'s relay: the store's answer, or its own words as an error (`StoreSaid`). */
export async function call<T>(base: string, area: Area, kind: Kind, name: string, args: Record<string, unknown>, timeoutMs = CALL_MS): Promise<T> {
  if (!relay.cloudEnabled()) throw new Error("Sign in to Edit first.");
  const answer = await runPromise(relay.ask("POST", "/v1/machines/call", { area, kind, name, args }, timeoutMs, base));
  if (answer.status !== 200) throw new Error(relay.failure(String(answer.status), answer.body, "the farm and remote support"));
  let parsed: { status?: unknown; value?: unknown; errorMessage?: unknown };
  try {
    parsed = JSON.parse(answer.text()) as typeof parsed;
  } catch {
    throw new Error("The relay's answer for the farm wasn't JSON.");
  }
  if (parsed.status === "success") return (parsed.value ?? null) as T;
  if (parsed.status === "error") throw new StoreSaid(typeof parsed.errorMessage === "string" ? parsed.errorMessage : "unknown error");
  throw new Error("The relay's answer for the farm had no value.");
}

interface Watch {
  id: string;
  area: Area;
  name: string;
  args: Record<string, unknown>;
  onValue: (value: unknown) => void;
  onError: (error: Error) => void;
  everyMs: number;
  /** The number of the last answer the socket brought (0: none on this socket). */
  seq: number;
  /** When the socket last brought one. */
  pushedAt: number;
  /** When it was last read over HTTP. */
  readAt: number;
  reading: boolean;
  ended: boolean;
}

let nextWatch = 0;

export class Line {
  readonly watches = new Map<string, Watch>();
  /** Since when the line hasn't been healthy (null: it is), for the report. */
  downSince: number | null = null;
  private socket: WebSocket | null = null;
  private open = false;
  /** Who the socket was opened as. */
  private as: string | null = null;
  private upstream = true;
  private pingAt = 0;
  private pongAt = 0;
  private pingN = 0;
  /** When the socket held now was asked for. */
  private connectingAt = 0;
  private tries = 0;
  /** Whether a socket was ever open: opening again after that is a reconnect (every watch read). */
  private wasOpen = false;
  /** Whether the socket open now is one opened again after a drop. */
  private reopened = false;
  private reconnect: ReturnType<typeof setTimeout> | null = null;
  private ticker: ReturnType<typeof setInterval> | null = null;
  private lastTick = 0;
  private idleSince: number | null = null;
  private unobserve: (() => void) | null = null;
  private warnedAt = 0;
  /** Whether this socket's `Machines` said it sends the team's feed (`hello`). */
  private feed = false;
  /** Who hears the feed's topics (null: anything may have changed). */
  private readonly followers = new Set<(topics: string[] | null) => void>();

  constructor(
    readonly base: string,
    private readonly deps: LineDeps,
  ) {}

  private ms(name: "tickMs" | "pingMs" | "pongMs" | "idleMs" | "connectMs"): number {
    const fixed = { tickMs: TICK_MS, pingMs: PING_MS, pongMs: PONG_MS, idleMs: IDLE_MS, connectMs: CONNECT_MS }[name];
    return this.deps.times?.[name] ?? fixed;
  }

  /** Whether pushes can be trusted now: the socket open, its last ping answered, and `Machines`' own line up. */
  healthy(): boolean {
    if (!this.open || !this.upstream) return false;
    const waiting = this.pingAt > this.pongAt && this.deps.now() - this.pingAt > this.ms("pongMs");
    return !waiting;
  }

  /** Whether the team's feed is live now: its relay sends it, and the line is healthy (team_feed.ts slows its polls only then). */
  feedLive(): boolean {
    return this.feed && this.healthy();
  }

  /** Hears the team's feed (topics, or null for anything) until stopped; keeps the line open meanwhile. */
  follow(listener: (topics: string[] | null) => void): () => void {
    this.followers.add(listener);
    this.idleSince = null;
    this.start();
    return () => {
      if (!this.followers.delete(listener)) return;
      if (!this.busy()) this.idleSince = this.deps.now();
    };
  }

  /** Whether anything needs the socket: a watch, or a follower of the feed. */
  private busy(): boolean {
    return this.watches.size > 0 || this.followers.size > 0;
  }

  private told(topics: string[] | null): void {
    for (const listener of [...this.followers]) {
      try {
        listener(topics);
      } catch (error) {
        diag.warn("machines", `a follower of the team's feed: ${diag.messageOf(error)}`);
      }
    }
  }

  watch<T>(area: Area, name: string, args: Record<string, unknown>, onValue: (value: T) => void, onError: (error: Error) => void): () => void {
    const watch: Watch = {
      id: `w${++nextWatch}`,
      area,
      name,
      args,
      onValue: onValue as (value: unknown) => void,
      onError,
      everyMs: this.deps.times?.fallbackMs ?? FALLBACK_MS[`${area}:${name}`] ?? FALLBACK_DEFAULT_MS,
      seq: 0,
      pushedAt: 0,
      readAt: 0,
      reading: false,
      ended: false,
    };
    this.watches.set(watch.id, watch);
    this.idleSince = null;
    this.start();
    if (this.open) this.send({ t: "sub", id: watch.id, area, name, args });
    // Read at once, whatever the socket's state (on subscribe).
    this.read(watch);
    return () => this.unwatch(watch);
  }

  private unwatch(watch: Watch): void {
    if (watch.ended) return;
    watch.ended = true;
    this.watches.delete(watch.id);
    if (this.open) this.send({ t: "unsub", id: watch.id });
    if (!this.busy()) this.idleSince = this.deps.now();
  }

  /** The ticker and the session's observer, once; the socket when there's someone to open it as. */
  private start(): void {
    if (this.unobserve === null) this.unobserve = this.deps.onSessionChange((what) => this.sessionChanged(what));
    if (this.ticker === null) {
      this.lastTick = this.deps.now();
      this.ticker = setInterval(() => this.tick(), this.ms("tickMs"));
      this.ticker.unref?.();
    }
    if (this.socket === null && this.reconnect === null) this.connect();
  }

  private connect(): void {
    if (this.socket !== null || !this.busy()) return;
    const token = this.deps.token();
    if (token === null) {
      // Nobody signed in (or the token being renewed): tried again by the next tick's `start`, after the backoff.
      this.later();
      return;
    }
    const url = `${this.base.replace(/^http/u, "ws")}/v1/machines/socket`;
    let socket: WebSocket;
    try {
      socket = this.deps.socket(url, token);
    } catch (error) {
      this.note(`the line couldn't be opened: ${diag.messageOf(error)}`);
      this.later();
      return;
    }
    this.socket = socket;
    this.connectingAt = this.deps.now();
    this.as = this.deps.person();
    socket.onopen = () => {
      if (this.socket !== socket) return;
      const again = this.wasOpen;
      this.open = true;
      this.wasOpen = true;
      this.tries = 0;
      this.upstream = true;
      this.pingAt = 0;
      this.pongAt = this.deps.now();
      this.feed = false;
      this.reopened = again;
      for (const watch of this.watches.values()) {
        watch.seq = 0;
        this.send({ t: "sub", id: watch.id, area: watch.area, name: watch.name, args: watch.args });
        // Open again after a drop: what changed meanwhile is read now, not left to the store's first push.
        if (again) this.read(watch);
      }
    };
    socket.onmessage = (event: MessageEvent) => {
      if (this.socket === socket && typeof event.data === "string") this.heard(event.data);
    };
    socket.onclose = (event: CloseEvent) => {
      if (this.socket !== socket) return;
      this.socket = null;
      this.open = false;
      this.feed = false;
      this.downSince ??= this.deps.now();
      if (event.code === 4001) void this.deps.renew().catch(() => {});
      if (event.code !== 1000) this.note(`the line closed (${event.code}${event.reason ? `: ${event.reason}` : ""})${this.watches.size === 0 ? "" : `; watches are read every ~${Math.round(Math.min(...[...this.watches.values()].map((w) => w.everyMs), 60_000) / 1000)} s until it's back`}`);
      this.later();
    };
    socket.onerror = () => {
      // A close follows (and says the code).
    };
  }

  /** Connects again after the backoff (ends when the timer fires; nothing if nothing is watched then). */
  private later(): void {
    if (this.reconnect !== null || !this.busy()) return;
    const backoff = this.deps.times?.backoffMs ?? BACKOFF_MS;
    const wait = backoff[Math.min(this.tries, backoff.length - 1)]!;
    this.tries += 1;
    this.reconnect = setTimeout(() => {
      this.reconnect = null;
      this.connect();
    }, wait);
    this.reconnect.unref?.();
  }

  private send(message: Record<string, unknown>): void {
    if (!this.open || this.socket === null) return;
    try {
      this.socket.send(JSON.stringify(message));
    } catch {
      this.drop();
    }
  }

  /** Closes the socket (made again after the backoff while anything is watched). */
  private drop(code = 1000, reason = ""): void {
    const socket = this.socket;
    this.socket = null;
    this.open = false;
    this.feed = false;
    this.downSince ??= this.deps.now();
    if (socket !== null) {
      try {
        socket.close(code, reason);
      } catch {
        // Already closed.
      }
    }
    this.later();
  }

  private heard(text: string): void {
    let message: { t?: unknown; id?: unknown; seq?: unknown; value?: unknown; message?: unknown; seqs?: unknown; upstream?: unknown; feed?: unknown; topics?: unknown };
    try {
      message = JSON.parse(text) as typeof message;
    } catch {
      return;
    }
    const watch = typeof message.id === "string" ? this.watches.get(message.id) : undefined;
    if (message.t === "value" && watch !== undefined && typeof message.seq === "number") {
      // An answer older than (or the same as) one already here is a resend's echo: nothing new.
      if (message.seq <= watch.seq) return;
      watch.seq = message.seq;
      watch.pushedAt = this.deps.now();
      this.deliver(watch, message.value ?? null);
      return;
    }
    if (message.t === "error" && watch !== undefined) {
      this.end(watch, new StoreSaid(typeof message.message === "string" ? message.message : "the watch ended"));
      return;
    }
    if (message.t === "pong") {
      this.pongAt = this.deps.now();
      this.upstream = message.upstream !== false;
      const seqs = typeof message.seqs === "object" && message.seqs !== null ? (message.seqs as Record<string, unknown>) : {};
      for (const one of this.watches.values()) {
        const there = seqs[one.id];
        // `Machines` doesn't hold it (its sub never arrived): asked for again.
        if (typeof there !== "number") this.send({ t: "sub", id: one.id, area: one.area, name: one.name, args: one.args });
        // An answer that never arrived on a connection that stayed open: asked for again.
        else if (there > one.seq) this.send({ t: "resend", id: one.id });
      }
      return;
    }
    if (message.t === "hello") {
      this.feed = message.feed === true;
      // Open again after a drop: what the feed would have said meanwhile is read now.
      if (this.feed && this.reopened) this.told(null);
      return;
    }
    if (message.t === "changed" && Array.isArray(message.topics)) {
      this.told(message.topics.filter((one): one is string => typeof one === "string"));
      return;
    }
    if (message.t === "need-token") {
      void this.deps
        .renew()
        .catch(() => {})
        .then(() => {
          const token = this.deps.token();
          if (token !== null) this.send({ t: "auth", token });
        });
    }
  }

  private deliver(watch: Watch, value: unknown): void {
    if (watch.ended) return;
    try {
      watch.onValue(value);
    } catch (error) {
      diag.warn("machines", `a watch of ${watch.area} ${watch.name}: ${diag.messageOf(error)}`);
    }
  }

  private end(watch: Watch, error: Error): void {
    if (watch.ended) return;
    this.unwatch(watch);
    watch.onError(error);
  }

  /** An authoritative read over HTTP (ends with its answer, or CALL_MS); dropped if the socket brought a newer answer meanwhile. */
  private read(watch: Watch): void {
    if (watch.reading || watch.ended) return;
    watch.reading = true;
    const began = this.deps.now();
    watch.readAt = began;
    this.deps
      .call(watch.area, "query", watch.name, watch.args)
      .then(
        (value) => {
          if (watch.pushedAt <= began) this.deliver(watch, value);
        },
        (error: unknown) => {
          if (error instanceof StoreSaid) this.end(watch, error);
          else this.note(`reading ${watch.area} ${watch.name}: ${diag.messageOf(error)}`);
        },
      )
      .finally(() => {
        watch.reading = false;
      });
  }

  private readAll(): void {
    for (const watch of this.watches.values()) this.read(watch);
  }

  private tick(): void {
    const now = this.deps.now();
    const slept = now - this.lastTick > Math.max(WAKE_MS, 3 * this.ms("tickMs"));
    this.lastTick = now;
    if (!this.busy()) {
      if (this.idleSince !== null && now - this.idleSince >= this.ms("idleMs")) this.stop();
      return;
    }
    if (slept) {
      // Awake again: what changed while asleep is read now, and the socket is asked whether it's still there.
      this.readAll();
      if (this.open) {
        this.pingAt = now;
        this.send({ t: "ping", n: ++this.pingN });
      }
    }
    if (this.socket !== null && !this.open && now - this.connectingAt > this.ms("connectMs")) {
      // Asked for and never opened (a line that takes connections and passes nothing): asked for again.
      this.note(`the line didn't open in ${Math.round(this.ms("connectMs") / 1000)} s; connecting again`);
      this.drop(4000, "never opened");
    } else if (this.open && this.pingAt > this.pongAt && now - this.pingAt > this.ms("pongMs")) {
      this.note(`the line's ping went unanswered for ${Math.round(this.ms("pongMs") / 1000)} s; connecting again`);
      this.drop(4000, "no pong");
    } else if (this.open && now - Math.max(this.pingAt, this.pongAt) >= this.ms("pingMs")) {
      this.pingAt = now;
      this.send({ t: "ping", n: ++this.pingN });
    }
    if (this.socket === null && this.reconnect === null) this.connect();
    if (this.healthy()) {
      this.downSince = null;
      return;
    }
    this.downSince ??= now;
    for (const watch of this.watches.values()) if (now - watch.readAt >= watch.everyMs) this.read(watch);
  }

  private sessionChanged(what: accounts.SessionChange): void {
    if (what === "signed-out") {
      if (this.socket !== null) this.drop(1000, "signed out");
      return;
    }
    // A new token: the same person's goes on the open socket; another person's gets a socket of their own.
    const token = this.deps.token();
    if (this.open && token !== null && this.as !== null && this.as === this.deps.person()) this.send({ t: "auth", token });
    else if (this.socket !== null) this.drop(1000, "another sign-in");
    else if (this.reconnect === null) this.connect();
    // And every watch is read as this token sees it.
    this.readAll();
  }

  /** Nothing watched: the socket closed, the ticker stopped (made again by the next watch). */
  stop(): void {
    if (this.reconnect !== null) clearTimeout(this.reconnect);
    this.reconnect = null;
    if (this.ticker !== null) clearInterval(this.ticker);
    this.ticker = null;
    this.unobserve?.();
    this.unobserve = null;
    const socket = this.socket;
    this.socket = null;
    this.open = false;
    this.feed = false;
    this.downSince = null;
    if (socket !== null) {
      try {
        socket.close(1000, "idle");
      } catch {
        // Already closed.
      }
    }
  }

  /** Closes everything and forgets every watch and follower (Edit quitting, tests). */
  close(): void {
    for (const watch of [...this.watches.values()]) this.unwatch(watch);
    this.followers.clear();
    this.stop();
  }

  /** Said once a minute at most: a line that's down is the usual state of a Mac offline. */
  private note(said: string): void {
    if (this.deps.now() - this.warnedAt < 60_000) return;
    this.warnedAt = this.deps.now();
    diag.warn("machines", `${this.base}: ${said}`);
  }
}

/** The real dependencies: the relay at `base`, the signed-in person, Bun's WebSocket. */
function realDeps(base: string, home: string): LineDeps {
  return {
    call: (area, kind, name, args) => call(base, area, kind, name, args),
    token: () => accounts.accessToken() ?? relay.envToken(),
    person: () => accounts.creator()?.sub ?? null,
    renew: () => accounts.renew(home),
    onSessionChange: accounts.onSessionChange,
    // Bun's WebSocket takes headers: the token goes as the relay's other routes take it, never in the URL.
    socket: (url, token) => new WebSocket(url, { headers: { authorization: `Bearer ${token}` } } as unknown as string[]),
    now: () => Date.now(),
  };
}

const lines = new Map<string, Line>();

/** The line to `base`'s relay (one per relay, made when first needed). */
export function line(base: string, home: string): Line {
  let found = lines.get(base);
  if (found === undefined) {
    found = new Line(base, realDeps(base, home));
    lines.set(base, found);
  }
  return found;
}

/** Remote support's functions on `base`'s relay, calls and watches. */
export interface SupportLine {
  query<T>(name: string, args: Record<string, unknown>): Promise<T>;
  mutation<T>(name: string, args: Record<string, unknown>): Promise<T>;
  watch<T>(name: string, args: Record<string, unknown>, onValue: (value: T) => void, onError: (error: Error) => void): () => void;
}

export function support(base: string, home: string): SupportLine {
  return {
    query: (name, args) => call(base, "support", "query", name, args),
    mutation: (name, args) => call(base, "support", "mutation", name, args),
    watch: (name, args, onValue, onError) => line(base, home).watch("support", name, args, onValue, onError),
  };
}

/** Lines down long enough to say so (remote_actions.ts selfCheck): what's watched still comes, by reads, meanwhile. */
export function report(now = Date.now()): string[] {
  const out: string[] = [];
  for (const one of lines.values()) {
    if (one.watches.size === 0 || one.downSince === null || now - one.downSince < SAID_DOWN_MS) continue;
    out.push(`The live line for the farm and remote support (${one.base}) has been down ${Math.round((now - one.downSince) / 60_000)} min: what it watches is read every 15–20 s meanwhile, and it connects again by itself.`);
  }
  return out;
}

/** Closes every line (Edit quitting, tests). */
export function closeAll(): void {
  for (const one of lines.values()) one.close();
  lines.clear();
}
