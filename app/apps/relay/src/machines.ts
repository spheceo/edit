// The farm and remote support through the relay (D1_REWRITE.md, "Before the switch", item 1): every Edit since this
// build makes all its farm and support calls here, never to Convex itself, so the store behind them can be switched
// in one place (backend/). Older builds still reach Convex directly and keep working: nothing in Convex changed.
//
//   POST /v1/machines/call    {area: "farm"|"support", kind: "query"|"mutation", name, args}
//                             → {status: "success", value} | {status: "error", errorMessage}  (as /v1/cloud/convex)
//                             the call made as the person whose token it carries (backend/convex.ts)
//   GET  /v1/machines/socket  a WebSocket to the `Machines` Durable Object (one per environment), which pushes the
//                             answers of the queries an Edit watches (its farm work, a parent export's chunks, its
//                             remote-support commands)
//   POST /v1/admin/machines/sql  the object's SQLite for an admin (db/machines/remote.ts): the switch's loader fills
//                             it and the way back reads it; writes only while the backend state isn't d1
//
// How the pushes come while Convex is still the store (the plan's open question): `Machines` holds Convex's own
// subscription, one Convex client per Edit connection, signed in with that Edit's token. Not polling: a poll every
// couple of seconds for each Edit's three live reads would be ~100,000 Convex calls a day per Mac where a
// subscription costs one run per real change (Dec 5's outage was the free plan's call limit). Convex re-runs a query
// when what it read changes and `Machines` passes the answer on, so an Edit hears what it heard before, as fast.
// After the switch the same object holds the farm's tables in its own SQLite and pushes from its own writes; the
// sockets and their protocol don't change.
//
// The socket's protocol (JSON text frames), client → `Machines`:
//   {t: "sub", id, area, name, args}   watch a query (the first answer is read fresh from the store)
//   {t: "unsub", id}                   stop
//   {t: "auth", token}                 a renewed token (same person): the store is signed in again with it
//   {t: "ping", n}                     → {t: "pong", n, seqs: {id: seq}, upstream}: the last answer's number for
//                                        each watch, and whether the line to the store is up and signed in
//   {t: "resend", id}                  the last answer again (the client saw from a pong that it missed one)
// `Machines` → client:
//   {t: "value", id, seq, value}       an answer, numbered from 1 per watch
//   {t: "error", id, message}          the query failed: that watch has ended
//   {t: "need-token"}                  the store asked for a fresh token: an `auth` is waited for TOKEN_WAIT_MS
//   {t: "hello", feed: true}           as it opens, when this relay sends the team's feed (db/topics.ts): while D1 is
//                                        the store (none while Convex is, as from a relay before the feed)
//   {t: "changed", topics}             a write on D1 changed these topics ("projects", "later"…): read them again
// Closes: 4001 the sign-in ended (cut off by an admin, or ran out unrenewed: checked again at most every RECHECK_MS,
// on a ping), 4003 a token for another person, 1011 the store isn't set up.
//
// What the Edit side does with it (missed answers, a dropped socket, a wake, a token change) is in the server's
// machines_line.ts.

import { allow, burstKey, caller, KeysUnread, type AuthEnv, type Caller } from "./auth";
import { backendOf, StoreUnreachable, type Area, type BackendEnv, type Kind, type Session, type SessionAuth } from "./backend";
import { backendState, backendView, fencedAnswer, PAUSED_MESSAGE, type BackendNamespace, type BackendState } from "./db/backend";
import type { D1 } from "./db/d1";
import type { SqlAnswer, SqlCall } from "./db/machines/remote";
import { objectSql, type ObjectStorage, type SqlValue } from "./db/machines/sql";
import { ALARM_MS, MachinesStore, whoOf } from "./db/machines/store";

declare const WebSocketPair: { new (): { 0: WorkerSocket; 1: WorkerSocket } };

interface WorkerSocket {
  accept(): void;
  send(text: string): void;
  close(code?: number, reason?: string): void;
  addEventListener(type: "message", listener: (event: { data: unknown }) => void): void;
  addEventListener(type: "close" | "error", listener: () => void): void;
}

interface Namespace {
  idFromName(name: string): unknown;
  get(id: unknown): { fetch(request: Request): Promise<Response> };
}

export interface MachinesEnv extends AuthEnv, BackendEnv {
  /** The `Machines` Durable Object (wrangler.toml): one per environment, by the name "machines". */
  MACHINES?: Namespace;
  /** The backend state (db/backend.ts): convex, frozen or d1. */
  BACKEND?: BackendNamespace;
  /** The environment's D1: a kick's denial record (db/machines/store.ts). */
  DB?: D1;
  /** The cloud's calls a minute per person (wrangler.toml). */
  CLOUD_BURST?: { limit(options: { key: string }): Promise<{ success: boolean }> };
}

/** The functions Edit calls, each as its kind: accounts' convex/editFarm.ts and convex/editSupport.ts, nothing else. */
export const CALLS: Record<Area, Record<string, Kind>> = {
  farm: {
    heartbeat: "mutation", claim: "mutation", renew: "mutation", finish: "mutation", release: "mutation", log: "mutation", split: "mutation",
    create: "mutation", cancel: "mutation", retry: "mutation", move: "mutation", machine: "mutation",
    mine: "query", pool: "query", demand: "query", tasks: "query", task: "query", logs: "query", machines: "query",
  },
  support: {
    register: "mutation", checkIn: "mutation", requestUpdate: "mutation", requestAction: "mutation", requestRun: "mutation", claim: "mutation", finish: "mutation",
    devices: "query", claimed: "query", pending: "query", history: "query",
  },
};

/** Whether `area`'s `name` is a function Edit calls, as `kind`. */
export function callable(area: unknown, kind: unknown, name: unknown): area is Area {
  return (area === "farm" || area === "support") && typeof name === "string" && Object.hasOwn(CALLS[area], name) && CALLS[area][name] === kind;
}

const MAX_BODY = 1024 * 1024;

export async function machinesRoute(request: Request, url: URL, env: MachinesEnv): Promise<Response> {
  if (url.pathname !== "/v1/machines/call" && url.pathname !== "/v1/machines/socket") return json(404, { error: "not found" });
  const found = await allow(request, env, "use", url.pathname.slice("/v1/".length));
  if (found instanceof Response) return found;
  if (found.kind !== "person") return json(401, { error: "Sign in to Edit." });
  const token = /^Bearer (\S+)$/.exec(request.headers.get("authorization") ?? "")?.[1] ?? "";
  // Which store answers (db/backend.ts): told to `Machines` with every request, so its sockets read from the same one.
  // A state this relay can't read isn't guessed at and told: every call and socket waits as a write does while frozen
  // (the object would otherwise close every Edit's socket for one isolate's hiccup).
  const view = await backendView(env);
  if (view.unread) return json(503, { error: PAUSED_MESSAGE });
  const state = view.state;
  if (url.pathname === "/v1/machines/socket") {
    if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") return json(426, { error: "Open /v1/machines/socket as a WebSocket." });
    if (env.MACHINES === undefined || (state !== "d1" && backendOf(env) === null)) return json(503, { error: "The farm and remote support aren't set up on this relay yet." });
    const machines = env.MACHINES.get(env.MACHINES.idFromName("machines"));
    return machines.fetch(new Request("https://machines/socket", { headers: { upgrade: "websocket", "x-edit-sub": found.sub, "x-edit-token": token, "x-edit-backend": state } }));
  }
  if (request.method !== "POST") return json(405, { error: "POST JSON to /v1/machines/call" });
  if (Number(request.headers.get("content-length") ?? 0) > MAX_BODY) return json(413, { error: "Request too large." });
  let body: Record<string, unknown>;
  try {
    const parsed: unknown = await request.json();
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) throw new Error("not an object");
    body = parsed as Record<string, unknown>;
  } catch {
    return json(400, { error: "Send a JSON object." });
  }
  const { area, kind, name } = body;
  if (!callable(area, kind, name)) return json(403, { error: "Only the farm's and remote support's functions Edit calls can be called." });
  const args = body.args ?? {};
  if (typeof args !== "object" || args === null || Array.isArray(args)) return json(400, { error: "args must be an object." });
  if (env.CLOUD_BURST !== undefined && !(await env.CLOUD_BURST.limit({ key: `machines:${burstKey(request, found)}` })).success) return json(429, { error: "Too many requests at once; try again in a minute." });
  // While the store moves (frozen), a write waits as every cloud write does (cloud.ts); reads still come from Convex.
  if (state === "frozen" && kind === "mutation") return json(503, { error: PAUSED_MESSAGE });
  // On D1, the farm and support are `Machines`' own (db/machines/store.ts), as the person the relay verified.
  if (state === "d1") {
    if (env.MACHINES === undefined) return json(503, { error: "The farm and remote support aren't set up on this relay yet." });
    const machines = env.MACHINES.get(env.MACHINES.idFromName("machines"));
    return machines.fetch(new Request("https://machines/call", { method: "POST", headers: { "content-type": "application/json", "x-edit-caller": callerHeader(found), "x-edit-backend": state }, body: JSON.stringify({ area, kind, name, args }) }));
  }
  const backend = backendOf(env);
  if (backend === null) return json(503, { error: "The farm and remote support aren't set up on this relay yet." });
  try {
    const answer = await backend.machines(area, kind as Kind, name as string, args as Record<string, unknown>, token);
    return fencedAnswer(answer) ? json(503, { error: PAUSED_MESSAGE }) : json(200, answer);
  } catch (error) {
    if (error instanceof StoreUnreachable) return json(502, { error: error.message });
    throw error;
  }
}

/** `POST /v1/admin/machines/sql`: the Machines object's SQLite for an admin (db/machines/remote.ts), the switch's loader and the way back. */
export async function machinesSqlRoute(request: Request, env: MachinesEnv, admin: boolean): Promise<Response> {
  if (!admin) return json(403, { error: "Only an admin reads or loads the Machines object." });
  if (request.method !== "POST") return json(405, { error: "POST {statements: [{sql, params}]}." });
  if (env.MACHINES === undefined) return json(503, { error: "This relay has no Machines object." });
  const machines = env.MACHINES.get(env.MACHINES.idFromName("machines"));
  return machines.fetch(new Request("https://machines/sql", { method: "POST", headers: { "content-type": "application/json" }, body: await request.text() }));
}

/** The verified person as `Machines` takes them (never what the Edit sent): its ports read who's asking from this. */
const callerHeader = (found: Extract<Caller, { kind: "person" }>) => JSON.stringify({ sub: found.sub, admin: found.admin, perms: found.perms, ...(found.name === undefined ? {} : { name: found.name }) });

// --- The hub: every connection's watches (the Durable Object below is its home) -------------------------------------

/** One Edit's socket, as the hub needs it. */
export interface LineSocket {
  send(text: string): void;
  close(code: number, reason: string): void;
}

export interface HubDeps {
  /** A connection's live reads on the store (backend `session`). */
  session(auth: SessionAuth): Session;
  /** Who a token is now: a person's id, or null when it's no good (ran out, cut off). Throws `KeysUnread` when it can't be told. */
  verify(token: string): Promise<string | null>;
  now?(): number;
  /** Tests make it short. */
  tokenWaitMs?: number;
}

/** A connection's sign-in is checked again (cut off, run out) at most this often, as its pings come. */
export const RECHECK_MS = 60_000;
/** How long a fresh token the store asked for is waited for, after which the store is told there's none. */
export const TOKEN_WAIT_MS = 20_000;
/**
 * A token the Edit sent on its own (renewed before it ran out) with at least this long left is handed to the store
 * when it asks for a fresh one, without asking the Edit again: Convex's client asks before each token runs out, and
 * asking the Edit then would renew its sign-in twice for every once it needs to.
 */
export const FRESH_LEFT_MS = 90_000;

/** When a JWT runs out (ms), or null when it can't be read. */
export function expiresAt(token: string): number | null {
  try {
    const part = token.split(".")[1] ?? "";
    const claims = JSON.parse(atob(part.replace(/-/g, "+").replace(/_/g, "/"))) as { exp?: unknown };
    return typeof claims.exp === "number" ? claims.exp * 1000 : null;
  } catch {
    return null;
  }
}
/** Watches one connection may hold (an Edit holds three or four). */
const MAX_WATCHES = 32;
const MAX_MESSAGE = 64_000;

interface Watch {
  stop: () => void;
  seq: number;
  last: string | null;
}

export interface Connection {
  socket: LineSocket;
  sub: string;
  token: string;
  /** The token last handed to the store (null: none yet). */
  given: string | null;
  session: Session | null;
  watches: Map<string, Watch>;
  checkedAt: number;
  waiting: ((token: string | null) => void)[];
  closed: boolean;
}

export class Hub {
  readonly connections = new Set<Connection>();

  constructor(private readonly deps: HubDeps) {}

  private now(): number {
    return this.deps.now?.() ?? Date.now();
  }

  /** `feed`: whether this relay tells the connection of the team's changes (`changed`), said to it at once when it does. */
  open(socket: LineSocket, sub: string, token: string, feed = false): Connection {
    const connection: Connection = { socket, sub, token, given: null, session: null, watches: new Map(), checkedAt: this.now(), waiting: [], closed: false };
    this.connections.add(connection);
    if (feed) this.send(connection, { t: "hello", feed: true });
    return connection;
  }

  /**
   * Topics a write changed (db/topics.ts), told to every connection in one frame each: a scoped one ("seen@<sub>")
   * only to that person's, and named to them without whose. How many connections were told.
   */
  changed(topics: string[]): number {
    let told = 0;
    for (const connection of [...this.connections]) {
      const theirs = new Set<string>();
      for (const topic of topics) {
        const at = topic.indexOf("@");
        if (at === -1) theirs.add(topic);
        else if (topic.slice(at + 1) === connection.sub) theirs.add(topic.slice(0, at));
      }
      if (theirs.size === 0) continue;
      this.send(connection, { t: "changed", topics: [...theirs] });
      told += 1;
    }
    return told;
  }

  closed(connection: Connection): void {
    if (connection.closed) return;
    connection.closed = true;
    this.connections.delete(connection);
    for (const watch of connection.watches.values()) watch.stop();
    connection.watches.clear();
    for (const wake of connection.waiting.splice(0)) wake(null);
    connection.session?.close();
    connection.session = null;
  }

  private end(connection: Connection, code: number, reason: string): void {
    try {
      connection.socket.close(code, reason);
    } catch {
      // Already closed.
    }
    this.closed(connection);
  }

  /** Every connection closed (each Edit connects again and reads every watch fresh, machines_line.ts). */
  closeAll(code: number, reason: string): void {
    for (const connection of [...this.connections]) this.end(connection, code, reason);
  }

  private send(connection: Connection, message: Record<string, unknown>): void {
    if (connection.closed) return;
    try {
      connection.socket.send(JSON.stringify(message));
    } catch {
      this.closed(connection);
    }
  }

  /** A watch's last answer, as `{t: "value", id, seq, value}`. */
  private sendValue(connection: Connection, id: string, watch: Watch): void {
    if (connection.closed) return;
    try {
      connection.socket.send(`{"t":"value","id":${JSON.stringify(id)},"seq":${watch.seq},"value":${watch.last}}`);
    } catch {
      this.closed(connection);
    }
  }

  private session(connection: Connection): Session {
    connection.session ??= this.deps.session({
      token: () => (connection.given = connection.token),
      // A newer token the Edit sent meanwhile, with FRESH_LEFT_MS or more left, at once; else the Edit is asked. Ends
      // when the Edit sends a token (`auth`), the connection closes, or TOKEN_WAIT_MS go by.
      fresh: () => {
        const held = connection.token;
        if (held !== connection.given && (expiresAt(held) ?? 0) - this.now() >= FRESH_LEFT_MS) return Promise.resolve((connection.given = held));
        return new Promise<string | null>((resolve) => {
          if (connection.closed) return resolve(null);
          const timer = setTimeout(() => resolve(null), this.deps.tokenWaitMs ?? TOKEN_WAIT_MS);
          connection.waiting.push((token) => {
            clearTimeout(timer);
            if (token !== null) connection.given = token;
            resolve(token);
          });
          this.send(connection, { t: "need-token" });
        });
      },
    });
    return connection.session;
  }

  /** Who `token` is now: a person's id, null when it's no good, "unknown" when the accounts site's keys can't be read (nothing is closed for that). */
  private async stillSignedIn(token: string): Promise<string | null | "unknown"> {
    try {
      return await this.deps.verify(token);
    } catch (error) {
      if (error instanceof KeysUnread) return "unknown";
      throw error;
    }
  }

  async message(connection: Connection, text: string): Promise<void> {
    if (connection.closed || text.length > MAX_MESSAGE) return;
    let message: Record<string, unknown>;
    try {
      const parsed: unknown = JSON.parse(text);
      if (typeof parsed !== "object" || parsed === null) return;
      message = parsed as Record<string, unknown>;
    } catch {
      return;
    }
    const id = typeof message.id === "string" && message.id.length <= 64 ? message.id : null;
    switch (message.t) {
      case "sub": {
        if (id === null) return;
        const { area, name } = message;
        const args = message.args ?? {};
        if (!callable(area, "query", name) || typeof args !== "object" || args === null || Array.isArray(args)) {
          this.send(connection, { t: "error", id, message: "Only the farm's and remote support's queries Edit watches can be watched." });
          return;
        }
        if (!connection.watches.has(id) && connection.watches.size >= MAX_WATCHES) {
          this.send(connection, { t: "error", id, message: "Too many watches on one connection." });
          return;
        }
        connection.watches.get(id)?.stop();
        const watch: Watch = { stop: () => {}, seq: 0, last: null };
        connection.watches.set(id, watch);
        watch.stop = this.session(connection).watch(
          area,
          name as string,
          args as Record<string, unknown>,
          (value) => {
            if (connection.watches.get(id) !== watch) return;
            watch.seq += 1;
            // Made into text once (an export's answer with its 1000 chunks is ~300 KB), kept for a resend and sent.
            watch.last = JSON.stringify(value ?? null);
            this.sendValue(connection, id, watch);
          },
          (said) => {
            if (connection.watches.get(id) !== watch) return;
            connection.watches.delete(id);
            this.send(connection, { t: "error", id, message: said });
          },
        );
        return;
      }
      case "unsub": {
        if (id === null) return;
        connection.watches.get(id)?.stop();
        connection.watches.delete(id);
        return;
      }
      case "resend": {
        const watch = id === null ? undefined : connection.watches.get(id);
        if (watch === undefined || watch.last === null) return;
        this.sendValue(connection, id!, watch);
        return;
      }
      case "auth": {
        if (typeof message.token !== "string" || message.token === "") return;
        const who = await this.stillSignedIn(message.token);
        if (connection.closed) return;
        if (who === null) return this.end(connection, 4001, "Your sign-in ended: sign in to Edit again.");
        if (who !== "unknown" && who !== connection.sub) return this.end(connection, 4003, "That token is another person's.");
        connection.token = message.token;
        connection.checkedAt = this.now();
        for (const wake of connection.waiting.splice(0)) wake(message.token);
        connection.session?.renewed(message.token);
        return;
      }
      case "ping": {
        // A cut-off or a token that ran out unrenewed ends the connection within a minute of it, as the relay's routes refuse it.
        if (this.now() - connection.checkedAt >= RECHECK_MS) {
          connection.checkedAt = this.now();
          const who = await this.stillSignedIn(connection.token);
          if (connection.closed) return;
          if (who === null) return this.end(connection, 4001, "Your sign-in ended: sign in to Edit again.");
        }
        const seqs = Object.fromEntries([...connection.watches].map(([key, watch]) => [key, watch.seq]));
        this.send(connection, { t: "pong", n: typeof message.n === "number" ? message.n : 0, seqs, upstream: connection.session?.healthy() ?? true });
        return;
      }
      default:
        return;
    }
  }
}

/** What `Machines` uses of its Durable Object state: its SQLite storage and alarm, and a way to hold events off. */
export interface MachinesState {
  storage: ObjectStorage & { getAlarm(): Promise<number | null>; setAlarm(at: number): Promise<void> };
  blockConcurrencyWhile<T>(fn: () => Promise<T>): Promise<T>;
}

/**
 * `Machines`: one per environment (idFromName "machines"), the home of every Edit's socket for the farm and remote
 * support. Its sockets aren't hibernated: it holds the store's subscriptions in memory, so it's awake while any Edit
 * is connected. When it's evicted or redeployed, every socket closes and each Edit connects again, which reads every
 * watch fresh (machines_line.ts).
 *
 * Which store it answers from is the backend state the relay tells it with each request (`x-edit-backend`):
 * - convex (and frozen): Convex's own subscriptions, one client per Edit connection (backend/convex.ts);
 * - d1: its own SQLite (db/machines/store.ts): `/call` runs the function there, a socket's watches read it and hear
 *   every committed write, and its alarm is editFarm:sweep's minute, asked for again while there's work for it. Its
 *   tables are made the first time it's d1, never before.
 * When the state it's told changes, every socket closes, so each Edit reads every watch again from the store that
 * answers now.
 */
export class Machines {
  private readonly hub: Hub;
  /** The backend state the relay last told it (null: not told since it started). */
  private mode: BackendState | null = null;
  private store: MachinesStore | null = null;

  constructor(
    private readonly state: MachinesState,
    private readonly env: MachinesEnv,
  ) {
    this.hub = new Hub({
      session: (auth) => {
        if (this.mode === "d1") return this.ours().session(auth);
        const backend = backendOf(env);
        if (backend === null) throw new Error("no store");
        return backend.session(auth);
      },
      verify: async (token) => {
        const found = await caller(new Request("https://machines/", { headers: { authorization: `Bearer ${token}` } }), env);
        return found?.kind === "person" ? found.sub : null;
      },
    });
  }

  /** The store on its own SQLite, its tables made or brought up to date the first time. */
  private ours(): MachinesStore {
    if (this.store === null) {
      const store = new MachinesStore(objectSql(this.state.storage), { ...(this.env.DB === undefined ? {} : { d1: this.env.DB }) });
      store.migrate();
      this.store = store;
    }
    return this.store;
  }

  /** The backend state the relay says answers now; a change closes every socket (each reads again from the new one). */
  private told(request: Request): void {
    const said = request.headers.get("x-edit-backend");
    const mode: BackendState = said === "d1" || said === "frozen" ? said : "convex";
    const before = this.mode;
    this.mode = mode;
    if (before !== null && (before === "d1") !== (mode === "d1")) this.hub.closeAll(1012, "Edit's cloud moved: connect again.");
  }

  /** The sweep's alarm, asked for while there's work it may have to do (a lease, an ended task, a kick to finish). */
  private async arm(): Promise<void> {
    if (this.store === null || !this.store.wantsAlarm()) return;
    if ((await this.state.storage.getAlarm()) === null) await this.state.storage.setAlarm(Date.now() + ALARM_MS);
  }

  async alarm(): Promise<void> {
    // Only while the farm is the object's own: before the switch, while frozen and after the way back, Convex's cron
    // sweeps (or nothing may write). Asked of the backend state itself, not what a request last said: the object may
    // have been started again by the alarm alone, or told by a relay that hadn't yet read a flip.
    const state = await backendState(this.env);
    if (state !== "d1") {
      // Frozen: the switch is under way (the loader just filled the object), so it's asked again for the minute after.
      if (state === "frozen") await this.state.storage.setAlarm(Date.now() + ALARM_MS);
      return;
    }
    if (this.store === null) {
      const made = this.state.storage.sql.exec("SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'editTasks'").toArray();
      if (made.length === 0) return;
    }
    const swept = await this.ours().alarm();
    if (swept.expired > 0 || swept.removed > 0) console.log(JSON.stringify({ machines: "sweep", ...swept }));
    await this.arm();
  }

  async fetch(request: Request): Promise<Response> {
    const path = new URL(request.url).pathname;
    // The admin's SQL (the loader and the way back) says nothing of the state, and changes no one's socket.
    if (path === "/sql") return this.sql(request);
    // A write's topics (changes.ts `tellChanged`): told to the sockets, answered at once.
    if (path === "/changed") return this.changed(request);
    this.told(request);
    if (path === "/call") return this.call(request);
    const sub = request.headers.get("x-edit-sub") ?? "";
    const token = request.headers.get("x-edit-token") ?? "";
    if (request.headers.get("upgrade")?.toLowerCase() !== "websocket" || sub === "" || token === "") return json(400, { error: "Machines takes the relay's sockets only." });
    const pair = new WebSocketPair();
    const client = pair[0];
    const server = pair[1];
    server.accept();
    const connection = this.hub.open({ send: (text) => server.send(text), close: (code, reason) => server.close(code, reason) }, sub, token, this.mode === "d1");
    server.addEventListener("message", (event) => {
      if (typeof event.data !== "string") return;
      this.hub.message(connection, event.data).catch((error: unknown) => {
        console.error(`machines: ${error instanceof Error ? error.message : String(error)}`);
        try {
          server.close(1011, "The relay couldn't carry that out.");
        } catch {
          // Already closed.
        }
        this.hub.closed(connection);
      });
    });
    server.addEventListener("close", () => this.hub.closed(connection));
    server.addEventListener("error", () => this.hub.closed(connection));
    return new Response(null, { status: 101, webSocket: client } as ResponseInit);
  }

  /**
   * The object's SQLite for the switch's loader and the way back (db/machines/remote.ts, through
   * /v1/admin/machines/sql): `{statements: [{sql, params}]}` run in one transaction, each one's rows and changes back.
   * Reads at any time; anything else only while its data isn't live (the backend state isn't d1), and then the sweep's
   * alarm is asked for, so it runs from the minute the state is d1.
   */
  private async sql(request: Request): Promise<Response> {
    let statements: SqlCall[];
    try {
      const body = (await request.json()) as { statements?: unknown };
      if (!Array.isArray(body.statements) || body.statements.length === 0) throw new Error("no statements");
      statements = body.statements.map((one: unknown) => {
        const { sql, params } = (one ?? {}) as { sql?: unknown; params?: unknown };
        if (typeof sql !== "string" || !Array.isArray(params) || !params.every((value) => value === null || typeof value === "string" || typeof value === "number")) throw new Error("bad statement");
        return { sql, params: params as SqlValue[] };
      });
    } catch {
      return json(400, { error: "Send {statements: [{sql, params}]}." });
    }
    const writes = statements.some((one) => !/^\s*SELECT\b/i.test(one.sql));
    // Unread (db/backend.ts) may be d1: no write then either.
    const view = writes ? await backendView(this.env) : null;
    if (view !== null && (view.unread || view.state === "d1")) return json(409, { error: "The farm runs on this object now: only its own functions write it." });
    const store = this.ours();
    let answers: SqlAnswer[];
    try {
      answers = this.state.storage.transactionSync(() =>
        statements.map((one) => {
          const results = this.state.storage.sql.exec(one.sql, ...one.params).toArray() as Record<string, unknown>[];
          // The statement's own rows, as D1 counts them (not its change-log trigger's).
          const changes = /^\s*SELECT\b/i.test(one.sql) ? 0 : Number((this.state.storage.sql.exec("SELECT changes() AS n").toArray()[0] as { n?: number } | undefined)?.n ?? 0);
          return { results, meta: { changes } };
        }),
      );
    } catch (error) {
      return json(400, { error: error instanceof Error ? error.message : String(error) });
    }
    if (writes && store.wantsAlarm() && (await this.state.storage.getAlarm()) === null) await this.state.storage.setAlarm(Date.now() + ALARM_MS);
    return json(200, { answers });
  }

  /** `POST /changed {topics}` from the relay's own routes only (never routed from outside: machinesRoute sends /call and sockets). */
  private async changed(request: Request): Promise<Response> {
    const body = (await request.json().catch(() => null)) as { topics?: unknown } | null;
    const topics = Array.isArray(body?.topics) ? body.topics.filter((one): one is string => typeof one === "string" && one.length <= 200).slice(0, 64) : [];
    return json(200, { told: topics.length === 0 ? 0 : this.hub.changed(topics) });
  }

  /** One function on the object's own store (d1 only), as the person the relay verified (`x-edit-caller`). */
  private async call(request: Request): Promise<Response> {
    if (this.mode !== "d1") return json(409, { error: "The farm and remote support are Convex's until the switch." });
    let who: ReturnType<typeof whoOf> | null;
    let body: { area?: unknown; kind?: unknown; name?: unknown; args?: unknown };
    try {
      const said = JSON.parse(request.headers.get("x-edit-caller") ?? "null") as { sub?: unknown; admin?: unknown; perms?: unknown; name?: unknown } | null;
      who = said !== null && typeof said.sub === "string" ? whoOf({ sub: said.sub, admin: said.admin === true, perms: Array.isArray(said.perms) ? said.perms.filter((one): one is string => typeof one === "string") : [], ...(typeof said.name === "string" ? { name: said.name } : {}) }) : null;
      body = (await request.json()) as typeof body;
    } catch {
      return json(400, { error: "Send the caller and a JSON call." });
    }
    const { area, kind, name } = body;
    if (!callable(area, kind, name) || typeof body.args !== "object" || body.args === null || Array.isArray(body.args)) return json(403, { error: "Only the farm's and remote support's functions Edit calls can be called." });
    const store = this.ours();
    if (kind === "mutation") await store.numbers();
    const answer = await store.call(area, kind as Kind, name as string, body.args as Record<string, unknown>, who);
    if (kind === "mutation") await this.arm();
    return json(200, answer);
  }
}

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
}
