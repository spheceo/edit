// The farm's and remote support's line to the relay (src/machines_line.ts) against the relay's own `Machines` hub
// over real sockets (helpers/machines_relay.ts), broken on purpose: what a watch hears when the socket drops, when an
// answer is lost on a socket that stays open, when the store's line behind the relay is down, when the token turns,
// when the Mac wakes, and when the store itself says no. Times are short here; the real ones are under the deadlines
// the line's header names.

import { afterEach, expect, test } from "bun:test";
import * as net from "node:net";

import { Line, StoreSaid, type LineDeps } from "../src/machines_line.ts";
import type { SessionChange } from "../src/accounts.ts";
import { MachinesRelay } from "./helpers/machines_relay.ts";

const ARGS = { deviceId: "d1", kinds: ["update", "run"] };
const opened: { relay: MachinesRelay; line: Line }[] = [];

afterEach(() => {
  for (const one of opened.splice(0)) {
    one.line.close();
    one.relay.stop();
  }
});

async function until(what: string, test: () => boolean, ms = 3_000): Promise<void> {
  const began = Date.now();
  // Ends when `test` holds, or after `ms` (failing with what was waited for).
  while (!test()) {
    if (Date.now() - began > ms) throw new Error(`waited ${ms} ms for ${what}`);
    await Bun.sleep(10);
  }
}

function setup() {
  const relay = new MachinesRelay();
  const state = { token: "t1", renews: 0, skew: 0, observers: [] as ((what: SessionChange) => void)[] };
  const deps: LineDeps = {
    call: async (area, kind, name, args) => {
      const answer = await fetch(`${relay.url}/v1/machines/call`, { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${state.token}` }, body: JSON.stringify({ area, kind, name, args }) });
      if (answer.status !== 200) throw new Error(`the relay answered ${answer.status}`);
      const parsed = (await answer.json()) as { status: string; value?: unknown; errorMessage?: string };
      if (parsed.status === "error") throw new StoreSaid(parsed.errorMessage ?? "");
      return parsed.value;
    },
    token: () => state.token,
    person: () => "person-1",
    renew: async () => {
      state.renews += 1;
      state.token = `t${state.renews + 1}`;
    },
    onSessionChange: (observer) => {
      state.observers.push(observer);
      return () => {};
    },
    socket: (url, token) => new WebSocket(url, { headers: { authorization: `Bearer ${token}` } } as unknown as string[]),
    now: () => Date.now() + state.skew,
    times: { tickMs: 40, pingMs: 150, pongMs: 150, backoffMs: [50, 100], idleMs: 300, fallbackMs: 250 },
  };
  const line = new Line(relay.url, deps);
  opened.push({ relay, line });
  const got: unknown[] = [];
  const errors: Error[] = [];
  const has = (id: string) => got.some((value) => Array.isArray(value) && value.some((one) => (one as { commandId?: string }).commandId === id));
  const watch = () => line.watch("support", "pending", ARGS, (value) => got.push(value), (error) => errors.push(error));
  return { relay, line, state, got, errors, has, watch };
}

/** A line with its watch on, its first answer in, and its socket open with the watch held by the hub. */
async function watching() {
  const one = setup();
  one.relay.set("support", "pending", ARGS, []);
  one.watch();
  await until("the first answer", () => one.got.length > 0);
  await until("the socket and its watch", () => [...one.relay.hub.connections].some((connection) => connection.watches.size === 1));
  return one;
}

test("a watch reads at once as it starts, then takes the pushes, and reads nothing more while the line is healthy", async () => {
  const { relay, got, has } = await watching();
  expect(relay.readsOf("support", "pending")).toBe(1);
  relay.set("support", "pending", ARGS, [{ commandId: "c1" }]);
  await until("the pushed command", () => has("c1"));
  await Bun.sleep(600);
  expect(relay.readsOf("support", "pending")).toBe(1);
  expect(relay.opened).toBe(1);
  expect(got.at(-1)).toEqual([{ commandId: "c1" }]);
});

test("the socket dropping: a command asked for meanwhile comes by a read within the deadline, and pushes come again once it's back", async () => {
  const { relay, has } = await watching();
  relay.down = true;
  relay.drop();
  await Bun.sleep(30);
  // Written while the socket is down and the relay refuses new ones: nothing can push it.
  relay.set("support", "pending", ARGS, [{ commandId: "c2" }]);
  relay.down = false;
  await until("the command, by a read", () => has("c2"), 1_500);
  // Back: connected again, and what's written now is pushed.
  await until("the socket again", () => relay.opened >= 2);
  await until("its watch held again", () => [...relay.hub.connections].some((connection) => connection.watches.size === 1));
  const reads = relay.readsOf("support", "pending");
  relay.set("support", "pending", ARGS, [{ commandId: "c3" }]);
  await until("the pushed command after the drop", () => has("c3"), 1_000);
  await Bun.sleep(500);
  // Healthy again: no more reads than the one the reconnection made.
  expect(relay.readsOf("support", "pending")).toBeLessThanOrEqual(reads + 1);
});

test("refused for a while (the relay down): every watch is read every fallbackMs, and the socket is tried again until it's back", async () => {
  const { relay, has } = await watching();
  relay.drop();
  relay.down = true;
  const before = relay.attempts;
  // Reads go to the same relay, so they're refused too: what matters is that they keep being made, every fallbackMs.
  await Bun.sleep(900);
  expect(relay.attempts - before).toBeGreaterThanOrEqual(2);
  relay.down = false;
  relay.set("support", "pending", ARGS, [{ commandId: "c9" }]);
  await until("the command once the relay answers", () => has("c9"), 1_500);
  await until("the socket again", () => relay.opened >= 2, 2_000);
});

test("a committed write whose notice is lost, on a socket that stays open: the next pong shows it, and it's sent again", async () => {
  const { relay, has } = await watching();
  relay.loseNext = true;
  relay.set("support", "pending", ARGS, [{ commandId: "c4" }]);
  await until("the lost command", () => has("c4"), 1_000);
  // Neither a new socket nor a read: the pong's numbers caught it.
  expect(relay.opened).toBe(1);
  expect(relay.readsOf("support", "pending")).toBe(1);
});

test("the store's line behind the relay down (a notice lost before `Machines`): read by the deadline until it's back", async () => {
  const { relay, has } = await watching();
  relay.storeDown = true;
  relay.set("support", "pending", ARGS, [{ commandId: "c5" }], true);
  await until("the command, by a read", () => has("c5"), 1_500);
  expect(relay.readsOf("support", "pending")).toBeGreaterThan(1);
  expect(relay.opened).toBe(1);
  relay.storeDown = false;
  await Bun.sleep(400);
  const settled = relay.readsOf("support", "pending");
  await Bun.sleep(600);
  expect(relay.readsOf("support", "pending")).toBe(settled);
});

test("a renewed token goes on the open socket, the store signs in again with it, and every watch is read as it sees it", async () => {
  const { relay, state } = await watching();
  state.token = "t9";
  for (const observer of state.observers) observer("renewed");
  await until("the store signed in again", () => relay.renewed.includes("t9"));
  await until("the read on the token's change", () => relay.readsOf("support", "pending") === 2);
  expect(relay.opened).toBe(1);
});

test("the store asks for a fresh token: the sign-in is renewed and the new token sent", async () => {
  const { relay, state } = await watching();
  const fresh = await relay.auths[0]!.fresh();
  expect(state.renews).toBe(1);
  expect(fresh).toBe("t2");
});

test("a sign-in that ended closes the socket (4001): the token is renewed and the line opens again with it", async () => {
  const { relay, state } = await watching();
  relay.verify = (token) => (token === "dead" ? null : "person-1");
  state.token = "dead";
  for (const observer of state.observers) observer("renewed");
  await until("the renewal", () => state.renews === 1);
  await until("the socket again", () => relay.opened === 2);
  expect(state.token).toBe("t2");
});

test("a Mac waking (a tick long overdue): every watch is read at once", async () => {
  const { relay, state } = await watching();
  state.skew += 60_000;
  await until("the read on waking", () => relay.readsOf("support", "pending") === 2, 1_000);
});

test("the store saying no ends the watch, once, in its words; nothing watched closes the socket", async () => {
  const one = setup();
  one.relay.failing.set("farm:task", "Task not found.");
  const errors: Error[] = [];
  one.line.watch("farm", "task", { task: "x" }, () => {}, (error) => errors.push(error));
  await until("the error", () => errors.length > 0);
  await Bun.sleep(200);
  expect(errors.map((error) => [error instanceof StoreSaid, error.message])).toEqual([[true, "Task not found."]]);
  expect(one.line.watches.size).toBe(0);
  await until("the idle socket closed", () => one.relay.hub.connections.size === 0, 2_000);
});

test("a socket that stays open but hears nothing (its ping unanswered) is closed and made again; meanwhile every watch is read", async () => {
  const { relay, has } = await watching();
  relay.deaf = true;
  relay.set("support", "pending", ARGS, [{ commandId: "c6" }], true);
  await until("the command, by a read", () => has("c6"), 2_000);
  await until("a new socket", () => relay.opened >= 2, 2_000);
  relay.deaf = false;
  await until("its watch held again", () => [...relay.hub.connections].some((connection) => connection.watches.size === 1), 2_000);
});

test("a socket asked for and never opened (a line that takes connections and says nothing) is asked for again, and the watch is read meanwhile", async () => {
  const held: net.Socket[] = [];
  const silent = net.createServer((socket) => void held.push(socket));
  await new Promise<void>((resolve) => silent.listen(0, "127.0.0.1", resolve));
  const port = (silent.address() as net.AddressInfo).port;
  const relay = new MachinesRelay();
  relay.set("support", "pending", ARGS, [{ commandId: "c7" }], true);
  let sockets = 0;
  const line = new Line(relay.url, {
    call: async (area, _kind, name, args) => ((await (await fetch(`${relay.url}/v1/machines/call`, { method: "POST", body: JSON.stringify({ area, kind: "query", name, args }) })).json()) as { value: unknown }).value,
    token: () => "t1",
    person: () => "person-1",
    renew: async () => {},
    onSessionChange: () => () => {},
    socket: (_url, token) => {
      sockets += 1;
      return new WebSocket(`ws://127.0.0.1:${port}/v1/machines/socket`, { headers: { authorization: `Bearer ${token}` } } as unknown as string[]);
    },
    now: () => Date.now(),
    times: { tickMs: 40, pingMs: 150, pongMs: 150, backoffMs: [50], idleMs: 300, fallbackMs: 250, connectMs: 200 },
  });
  opened.push({ relay, line });
  const got: unknown[] = [];
  line.watch("support", "pending", ARGS, (value) => got.push(value), () => {});
  try {
    await until("the command, by a read", () => got.length > 0, 1_000);
    await until("the socket asked for again", () => sockets >= 3, 2_000);
  } finally {
    for (const socket of held) socket.destroy();
    silent.close();
  }
});

test("the team's feed: a relay that sends it says so as the socket opens, its notices reach the followers, and a reconnect says anything may have changed", async () => {
  const { relay, line } = setup();
  relay.feed = true;
  const heard: (string[] | null)[] = [];
  const stop = line.follow((topics) => heard.push(topics));
  await until("the socket, held by the hub", () => relay.hub.connections.size === 1);
  await until("the feed live", () => line.feedLive());
  relay.hub.changed(["later", "seen@person-1", "seen@person-2"]);
  await until("the notice", () => heard.length === 1);
  expect(heard[0]).toEqual(["later", "seen"]);
  // Dropped and back: anything may have changed meanwhile.
  relay.drop();
  await until("the feed down", () => !line.feedLive());
  await until("the socket again", () => relay.opened >= 2 && line.feedLive(), 2_000);
  await until("told to read everything", () => heard.at(-1) === null);
  // With no follower and no watch, the line goes idle as before.
  stop();
  await until("the socket closed when idle", () => relay.hub.connections.size === 0, 2_000);
});

test("against a relay without the feed (an older one, or one on Convex): the line never says it's live", async () => {
  const { relay, line } = setup();
  const heard: unknown[] = [];
  line.follow((topics) => heard.push(topics));
  await until("the socket, held by the hub", () => relay.hub.connections.size === 1);
  await Bun.sleep(200);
  expect(line.healthy()).toBe(true);
  expect(line.feedLive()).toBe(false);
  expect(heard).toEqual([]);
});
