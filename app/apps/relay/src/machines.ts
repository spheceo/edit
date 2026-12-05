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
// Closes: 4001 the sign-in ended (cut off by an admin, or ran out unrenewed: checked again at most every RECHECK_MS,
// on a ping), 4003 a token for another person, 1011 the store isn't set up.
//
// What the Edit side does with it (missed answers, a dropped socket, a wake, a token change) is in the server's
// machines_line.ts.

import { allow, burstKey, caller, KeysUnread, type AuthEnv } from "./auth";
import { backendOf, StoreUnreachable, type Area, type BackendEnv, type Kind, type Session, type SessionAuth } from "./backend";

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
  if (url.pathname === "/v1/machines/socket") {
    if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") return json(426, { error: "Open /v1/machines/socket as a WebSocket." });
    if (env.MACHINES === undefined || backendOf(env) === null) return json(503, { error: "The farm and remote support aren't set up on this relay yet." });
    const machines = env.MACHINES.get(env.MACHINES.idFromName("machines"));
    return machines.fetch(new Request("https://machines/socket", { headers: { upgrade: "websocket", "x-edit-sub": found.sub, "x-edit-token": token } }));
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
  const backend = backendOf(env);
  if (backend === null) return json(503, { error: "The farm and remote support aren't set up on this relay yet." });
  if (env.CLOUD_BURST !== undefined && !(await env.CLOUD_BURST.limit({ key: `machines:${burstKey(request, found)}` })).success) return json(429, { error: "Too many requests at once; try again in a minute." });
  try {
    return json(200, await backend.machines(area, kind as Kind, name as string, args as Record<string, unknown>, token));
  } catch (error) {
    if (error instanceof StoreUnreachable) return json(502, { error: error.message });
    throw error;
  }
}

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

  open(socket: LineSocket, sub: string, token: string): Connection {
    const connection: Connection = { socket, sub, token, given: null, session: null, watches: new Map(), checkedAt: this.now(), waiting: [], closed: false };
    this.connections.add(connection);
    return connection;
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

  private send(connection: Connection, message: Record<string, unknown>): void {
    if (connection.closed) return;
    try {
      connection.socket.send(JSON.stringify(message));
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
            watch.last = JSON.stringify(value ?? null);
            this.send(connection, { t: "value", id, seq: watch.seq, value: value ?? null });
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
        if (!connection.closed) connection.socket.send(`{"t":"value","id":${JSON.stringify(id)},"seq":${watch.seq},"value":${watch.last}}`);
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

/**
 * `Machines`: one per environment (idFromName "machines"), the home of every Edit's socket for the farm and remote
 * support. Its sockets aren't hibernated: it holds the store's subscriptions in memory, so it's awake while any Edit
 * is connected. When it's evicted or redeployed, every socket closes and each Edit connects again, which reads every
 * watch fresh (machines_line.ts).
 */
export class Machines {
  private readonly hub: Hub;

  constructor(_state: unknown, env: MachinesEnv) {
    this.hub = new Hub({
      session: (auth) => {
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

  async fetch(request: Request): Promise<Response> {
    const sub = request.headers.get("x-edit-sub") ?? "";
    const token = request.headers.get("x-edit-token") ?? "";
    if (request.headers.get("upgrade")?.toLowerCase() !== "websocket" || sub === "" || token === "") return json(400, { error: "Machines takes the relay's sockets only." });
    const pair = new WebSocketPair();
    const client = pair[0];
    const server = pair[1];
    server.accept();
    const connection = this.hub.open({ send: (text) => server.send(text), close: (code, reason) => server.close(code, reason) }, sub, token);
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
}

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
}
