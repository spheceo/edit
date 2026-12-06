// A stand-in for the relay's farm and remote support (apps/relay/src/machines.ts) over real sockets: the relay's own
// `Hub` behind Bun's WebSocket server, with an in-memory store under it. `/v1/machines/call` answers from the store;
// `/v1/machines/socket` carries the hub's protocol. A test (or a bad-day case: scripts/bad-day/cloud.ts mounts it)
// breaks it on purpose: sockets refused (`down`), an answer lost on an open socket (`loseNext`), the store's own line
// down (`storeDown`), every socket closed from this side (`drop`).
//
// The store answers a query from `values` when set there, else from `answer` (`supportModel` is remote support's, as
// accounts' convex/editSupport.ts keeps it), and a mutation with `mutate`; after a mutation every watch is told.

import type { Server, ServerWebSocket, WebSocketHandler } from "bun";

import type { Session, SessionAuth } from "../../../relay/src/backend/index.ts";
import { Hub, type Connection } from "../../../relay/src/machines.ts";

type Data = { connection: Connection | null; token: string };

interface Listener {
  area: string;
  name: string;
  args: Record<string, unknown>;
  onValue: (value: unknown) => void;
}

export class MachinesStandIn {
  readonly hub: Hub;
  /** Each query's answer now, by `area:name:args` (else `answer`'s). */
  readonly values = new Map<string, unknown>();
  /** Queries that fail (the store's error), by `area:name`. */
  readonly failing = new Map<string, string>();
  /** HTTP reads made, by `area:name`. */
  readonly reads = new Map<string, number>();
  /** Calls asked of `/v1/machines/call`, refused or not. */
  attempts = 0;
  /** Mutations made through `/v1/machines/call`. */
  readonly writes: { area: string; name: string; args: Record<string, unknown>; at: number }[] = [];
  /** Tokens the store was signed in with again (`renewed`). */
  readonly renewed: string[] = [];
  /** Sockets opened, ever. */
  opened = 0;
  /** Sockets and calls refused while true (503). */
  down = false;
  /** Whether new sockets hear that this relay sends the team's feed (`hello`): false is a relay from before it. */
  feed = false;
  /** The store's own line, as `Machines` reports it in pongs. */
  storeDown = false;
  /** Sockets stay open but nothing sent on them is heard (no pong, no sub): a line that passes nothing one way. */
  deaf = false;
  /** The next answer pushed is lost (never sent) while the socket stays open. */
  loseNext = false;
  /** Who a token is (null: no good). */
  verify: (token: string) => string | null = () => "person-1";
  /** A query's answer when `values` has none. */
  answer: (area: string, name: string, args: Record<string, unknown>) => unknown = () => null;
  /** What a mutation does to the store, and its answer. */
  mutate: (area: string, name: string, args: Record<string, unknown>) => unknown = () => null;
  readonly auths: SessionAuth[] = [];
  private listeners = new Set<Listener>();
  private sockets = new Set<ServerWebSocket<Data>>();

  constructor(now: () => number = () => Date.now()) {
    this.hub = new Hub({ session: (auth) => this.session(auth), verify: async (token) => this.verify(token), now, tokenWaitMs: 2_000 });
  }

  /** Answers `/v1/machines/*` (undefined: upgraded to a socket); null for any other path. */
  async fetch(request: Request, server: Server<Data>): Promise<Response | undefined | null> {
    const url = new URL(request.url);
    const token = /^Bearer (\S+)$/.exec(request.headers.get("authorization") ?? "")?.[1] ?? "";
    if (url.pathname === "/v1/machines/socket") {
      if (this.down) return Response.json({ error: "down" }, { status: 503 });
      if (this.verify(token) === null) return Response.json({ error: "Sign in to Edit." }, { status: 401 });
      if (server.upgrade(request, { data: { connection: null, token } })) return undefined;
      return Response.json({ error: "not a WebSocket" }, { status: 426 });
    }
    if (url.pathname !== "/v1/machines/call") return null;
    this.attempts += 1;
    if (this.down) return Response.json({ error: "down" }, { status: 503 });
    const body = (await request.json()) as { area: string; kind: string; name: string; args: Record<string, unknown> };
    const name = `${body.area}:${body.name}`;
    const failed = this.failing.get(name);
    if (failed !== undefined) return Response.json({ status: "error", errorMessage: failed });
    if (body.kind === "mutation") {
      this.writes.push({ area: body.area, name: body.name, args: body.args, at: Date.now() });
      let value: unknown;
      try {
        value = this.mutate(body.area, body.name, body.args);
      } catch (error) {
        return Response.json({ status: "error", errorMessage: error instanceof Error ? error.message : String(error) });
      }
      this.changed();
      return Response.json({ status: "success", value: value ?? null });
    }
    this.reads.set(name, (this.reads.get(name) ?? 0) + 1);
    return Response.json({ status: "success", value: this.value(body.area, body.name, body.args) ?? null });
  }

  readonly websocket: WebSocketHandler<Data> = {
    open: (socket) => {
      this.opened += 1;
      this.sockets.add(socket);
      socket.data.connection = this.hub.open(
        {
          send: (text) => {
            if (this.loseNext && text.startsWith('{"t":"value"')) {
              this.loseNext = false;
              return;
            }
            socket.send(text);
          },
          close: (code, reason) => socket.close(code, reason),
        },
        this.verify(socket.data.token) ?? "",
        socket.data.token,
        this.feed,
      );
    },
    message: (socket, message) => {
      const connection = socket.data.connection;
      if (connection !== null && typeof message === "string" && !this.deaf) void this.hub.message(connection, message);
    },
    close: (socket) => {
      this.sockets.delete(socket);
      if (socket.data.connection !== null) this.hub.closed(socket.data.connection);
    },
  };

  private value(area: string, name: string, args: Record<string, unknown>): unknown {
    const key = `${area}:${name}:${JSON.stringify(args)}`;
    return this.values.has(key) ? this.values.get(key) : this.answer(area, name, args);
  }

  private session(auth: SessionAuth): Session {
    this.auths.push(auth);
    const mine = new Set<Listener>();
    return {
      watch: (area, name, args, onValue, onError) => {
        const failed = this.failing.get(`${area}:${name}`);
        if (failed !== undefined) {
          queueMicrotask(() => onError(failed));
          return () => {};
        }
        const listener: Listener = { area, name, args, onValue };
        this.listeners.add(listener);
        mine.add(listener);
        // The first answer is read fresh, as the store's subscription does.
        queueMicrotask(() => {
          if (this.listeners.has(listener)) onValue(this.value(area, name, args) ?? null);
        });
        return () => {
          this.listeners.delete(listener);
          mine.delete(listener);
        };
      },
      healthy: () => !this.storeDown,
      renewed: (token) => void this.renewed.push(token),
      close: () => {
        for (const listener of mine) this.listeners.delete(listener);
        mine.clear();
      },
    };
  }

  /** Every watch told its answer now (a write landed). */
  changed(): void {
    for (const listener of [...this.listeners]) listener.onValue(this.value(listener.area, listener.name, listener.args) ?? null);
  }

  /** Writes `value` as `area:name(args)`'s answer and tells every watch (`quietly`: nobody, as a notice lost before `Machines`). */
  set(area: string, name: string, args: Record<string, unknown>, value: unknown, quietly = false): void {
    this.values.set(`${area}:${name}:${JSON.stringify(args)}`, value);
    if (!quietly) this.changed();
  }

  /** Closes every open socket from this side (the relay redeployed, the object evicted). */
  drop(code = 1012): void {
    for (const socket of this.sockets) socket.close(code, "dropped");
  }

  /** Sockets open now. */
  get open(): number {
    return this.sockets.size;
  }

  readsOf(area: string, name: string): number {
    return this.reads.get(`${area}:${name}`) ?? 0;
  }
}

/** A command as accounts' convex/editSupport.ts keeps it. */
export interface Command {
  commandId: string;
  deviceId: string;
  kind: "update" | "diagnostics" | "resume" | "run";
  state: "pending" | "claimed" | "complete" | "failed";
  expiresAt: number;
  projectId?: string;
  payload?: string;
  detail?: string;
  askedAt: number;
  claimedAt?: number;
  finishedAt?: number;
}

/** Remote support's store, as accounts' convex/editSupport.ts behaves for one person: devices and their commands. */
export function supportModel(standIn: MachinesStandIn) {
  const devices = new Map<string, { deviceId: string; label: string; build: string; enabled: boolean; updatedAt: number }>();
  const commands: Command[] = [];
  standIn.answer = (area, name, args) => {
    if (area !== "support") return null;
    const device = String(args.deviceId ?? "");
    if (name === "devices") return [...devices.values()];
    if (name === "claimed") return commands.filter((one) => one.deviceId === device && one.state === "claimed");
    if (name === "pending") {
      const kinds = Array.isArray(args.kinds) ? args.kinds : ["update"];
      return commands.filter((one) => one.deviceId === device && one.state === "pending" && one.expiresAt > Date.now() && kinds.includes(one.kind)).map(({ commandId, deviceId, kind, expiresAt, projectId, payload }) => ({ commandId, deviceId, kind, expiresAt, ...(projectId === undefined ? {} : { projectId }), ...(payload === undefined ? {} : { payload }) }));
    }
    if (name === "history") return commands.filter((one) => one.deviceId === device).map(({ commandId, kind, projectId, state, detail, askedAt }) => ({ commandId, kind, projectId, state, detail, createdAt: askedAt }));
    return null;
  };
  standIn.mutate = (area, name, args) => {
    if (area !== "support") return null;
    const device = String(args.deviceId ?? "");
    if (name === "register" || name === "checkIn") {
      devices.set(device, { deviceId: device, label: String(args.label ?? ""), build: String(args.build ?? ""), enabled: true, updatedAt: Date.now() });
      return { enabled: true };
    }
    const command = commands.find((one) => one.commandId === args.commandId && one.deviceId === device);
    if (name === "claim") {
      if (command === undefined || command.state !== "pending" || command.expiresAt <= Date.now()) return false;
      command.state = "claimed";
      command.claimedAt = Date.now();
      return true;
    }
    if (name === "finish") {
      if (command === undefined) throw new Error("Unknown command.");
      command.state = args.state === "complete" ? "complete" : "failed";
      command.detail = String(args.detail ?? "");
      command.finishedAt = Date.now();
      return null;
    }
    return null;
  };
  return {
    devices,
    commands,
    /** An admin's command for `deviceId`, as `requestAction` makes it (`quietly`: no watch told). */
    ask(deviceId: string, kind: Command["kind"], extra: { projectId?: string; payload?: string; minutes?: number } = {}, quietly = false): Command {
      const command: Command = { commandId: crypto.randomUUID(), deviceId, kind, state: "pending", expiresAt: Date.now() + (extra.minutes ?? 1) * 60_000, askedAt: Date.now(), ...(extra.projectId === undefined ? {} : { projectId: extra.projectId }), ...(extra.payload === undefined ? {} : { payload: extra.payload }) };
      commands.push(command);
      if (!quietly) standIn.changed();
      return command;
    },
  };
}

/** The stand-in on a server of its own (the unit tests'). */
export class MachinesRelay extends MachinesStandIn {
  private server: Server<Data>;

  constructor(now: () => number = () => Date.now()) {
    super(now);
    this.server = Bun.serve<Data>({
      port: 0,
      hostname: "127.0.0.1",
      fetch: async (request, server) => {
        const answered = await this.fetch(request, server);
        if (answered === undefined) return undefined as unknown as Response;
        return answered ?? Response.json({ error: "not found" }, { status: 404 });
      },
      websocket: this.websocket,
    });
  }

  get url(): string {
    return `http://127.0.0.1:${this.server.port}`;
  }

  stop(): void {
    void this.server.stop(true);
  }
}
