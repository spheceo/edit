// The farm and remote support through the relay (apps/relay/src/machines.ts): calls made as the person asking, only
// the functions Edit calls, and the `Machines` hub's socket protocol (watches numbered, a lost answer sent again, the
// sign-in checked on renewal and as pings come, a fresh token asked of the Edit when the store wants one).

import { createLocalJWKSet, exportJWK, generateKeyPair, SignJWT, type JWK } from "jose";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { KeysUnread, readCutOffsWith, useKeys } from "../../../relay/src/auth";
import type { Session, SessionAuth } from "../../../relay/src/backend";
import { CALLS, FRESH_LEFT_MS, Hub, RECHECK_MS, TOKEN_WAIT_MS, type LineSocket } from "../../../relay/src/machines";
import relay, { type Env } from "../../../relay/src/index";

const ISSUER = "https://accounts.example.test";
let privateKey: CryptoKey;
let jwk: JWK;

beforeAll(async () => {
  readCutOffsWith(async () => Response.json({ at: Date.now(), revoked: [] }));
  const pair = await generateKeyPair("RS256", { extractable: true });
  privateKey = pair.privateKey;
  jwk = { ...(await exportJWK(pair.publicKey)), kid: "k1", alg: "RS256", use: "sig" };
});

afterEach(() => {
  vi.useRealTimers();
  useKeys(null);
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

async function token(claims: Record<string, unknown> = {}) {
  return new SignJWT({ perms: ["use"], admin: false, ...claims })
    .setProtectedHeader({ alg: "RS256", kid: "k1" })
    .setIssuer(ISSUER)
    .setAudience("edit")
    .setSubject("person-1")
    .setIssuedAt()
    .setExpirationTime(Math.floor(Date.now() / 1000) + 3600)
    .sign(privateKey);
}

const CONVEX = "https://deployment.convex.test";
const env = (extra: Partial<Env> = {}) => ({ ACCOUNTS_ISSUER: ISSUER, CONVEX_URL: CONVEX, CONVEX_SERVICE_TOKEN: "svc", ...extra }) as Env;
const call = async (body: unknown, bearer: string | null, given = env()) =>
  relay.fetch(new Request("https://relay/v1/machines/call", { method: "POST", headers: { "content-type": "application/json", ...(bearer === null ? {} : { authorization: `Bearer ${bearer}` }) }, body: JSON.stringify(body) }), given);

describe("/v1/machines/call", () => {
  it("calls only the functions Edit calls, each as its kind, for a signed-in person, and says 503 without MACHINES", async () => {
    useKeys(createLocalJWKSet({ keys: [jwk] }));
    vi.spyOn(console, "log").mockImplementation(() => {});
    const made = await token();
    expect((await call({ area: "farm", kind: "mutation", name: "sweep", args: {} }, made)).status).toBe(403);
    expect((await call({ area: "farm", kind: "query", name: "heartbeat", args: {} }, made)).status).toBe(403);
    expect((await call({ area: "edit", kind: "query", name: "listProjects", args: {} }, made)).status).toBe(403);
    expect((await call({ area: "support", kind: "mutation", name: "toString", args: {} }, made)).status).toBe(403);
    expect((await call({ area: "farm", kind: "query", name: "mine", args: [] }, made)).status).toBe(400);
    expect((await call({ area: "farm", kind: "query", name: "mine", args: {} }, null)).status).toBe(401);
    expect((await call({ area: "farm", kind: "query", name: "mine", args: {} }, made)).status).toBe(503);
    expect(Object.keys(CALLS.farm)).toContain("heartbeat");
    expect(Object.keys(CALLS.support)).toContain("pending");
  });
});

describe("/v1/machines/socket", () => {
  it("hands a signed-in person's WebSocket to the environment's one `Machines` object, with who they are", async () => {
    useKeys(createLocalJWKSet({ keys: [jwk] }));
    vi.spyOn(console, "log").mockImplementation(() => {});
    const made = await token();
    const handed: Request[] = [];
    const named: string[] = [];
    const MACHINES = { idFromName: (name: string) => (named.push(name), name), get: () => ({ fetch: async (request: Request) => (handed.push(request), new Response("upgraded")) }) };
    const open = (headers: Record<string, string>, given = env({ MACHINES })) => relay.fetch(new Request("https://relay/v1/machines/socket", { headers }), given);
    expect((await open({ authorization: `Bearer ${made}` })).status).toBe(426);
    expect((await open({ upgrade: "websocket" })).status).toBe(401);
    expect((await open({ authorization: `Bearer ${made}`, upgrade: "websocket" }, env())).status).toBe(503);
    expect(await (await open({ authorization: `Bearer ${made}`, upgrade: "websocket" })).text()).toBe("upgraded");
    expect(named).toEqual(["machines"]);
    expect([handed[0]?.headers.get("upgrade"), handed[0]?.headers.get("x-edit-sub"), handed[0]?.headers.get("x-edit-token")]).toEqual(["websocket", "person-1", made]);
  });
});

describe("/v1/machines/backfill", () => {
  it("requires a signed-in caller with access to the existing cloud project", async () => {
    useKeys(createLocalJWKSet({ keys: [jwk] }));
    vi.spyOn(console, "log").mockImplementation(() => {});
    const forward = vi.fn(async (request: Request) => {
      expect(new URL(request.url).pathname).toBe("/backfill");
      return Response.json({ asked: [] });
    });
    const MACHINES = { idFromName: (name: string) => name, get: () => ({ fetch: forward }) };
    const DB = {
      prepare: () => ({ bind: (id: string) => id }),
      batch: async ([id]: string[]) => [
        { results: id !== "p1-1" ? [] : [{ projectId: id, summary: '{"style":"bodycam"}', archived: null, restore: null, createdBy: null, footageCleared: null }] },
        { results: [] },
        { results: [] },
      ],
    } as unknown as NonNullable<Env["DB"]>;
    const request = (project: string, bearer?: string) => relay.fetch(new Request("https://relay/v1/machines/backfill", {
      method: "POST",
      headers: bearer === undefined ? {} : { authorization: `Bearer ${bearer}` },
      body: JSON.stringify({ project, holder: null, roots: ["a".repeat(64)], fallback: false }),
    }), env({ DB, MACHINES }));
    const editor = await token({ perms: ["use", "edit.bodycam"] });
    expect((await request("p1-1")).status).toBe(401);
    expect((await request("p1-1", await token())).status).toBe(403);
    expect((await request("p1-2", editor)).status).toBe(403);
    expect((await request("p1-1", editor)).status).toBe(200);
    expect(forward).toHaveBeenCalledTimes(1);
  });
});

/** A store's session for the hub: each watch's callbacks, held for the test to answer. */
function fakeStore() {
  const watches = new Map<string, { onValue: (value: unknown) => void; onError: (message: string) => void; stopped: boolean }>();
  const renewed: string[] = [];
  let auth: SessionAuth | null = null;
  let healthy = true;
  let closed = 0;
  return {
    watches,
    renewed,
    auth: () => auth!,
    setHealthy: (value: boolean) => void (healthy = value),
    closed: () => closed,
    session(given: SessionAuth): Session {
      auth = given;
      return {
        watch(area, name, args, onValue, onError) {
          const one = { onValue, onError, stopped: false };
          watches.set(`${area}:${name}:${JSON.stringify(args)}`, one);
          return () => void (one.stopped = true);
        },
        healthy: () => healthy,
        renewed: (made) => void renewed.push(made),
        close: () => void (closed += 1),
      };
    },
  };
}

function fakeSocket() {
  const sent: Record<string, unknown>[] = [];
  const closes: [number, string][] = [];
  const socket: LineSocket = { send: (text) => void sent.push(JSON.parse(text) as Record<string, unknown>), close: (code, reason) => void closes.push([code, reason]) };
  return { socket, sent, closes };
}

describe("the Machines hub", () => {
  it("routes a backfill only to a signed-in machine that announces the exact storage root", async () => {
    const store = fakeStore();
    const hub = new Hub({ session: (auth) => store.session(auth), verify: async (token) => token === "expired" ? null : token });
    const legacy = fakeSocket();
    hub.open(legacy.socket, "older", "older");
    const source = fakeSocket();
    const connection = hub.open(source.socket, "source", "source");
    const root = "a".repeat(64);
    await hub.message(connection, JSON.stringify({ t: "backfill-address", root, holder: "source-mac #0123456789ab", machine: "source-mac" }));
    const request = { project: "p1-1", roots: [root], holder: null, fallback: false };
    expect(await hub.askBackfill(request)).toEqual([{ root, machine: "source-mac" }]);
    expect(source.sent).toEqual([{ t: "backfill", project: "p1-1" }]);
    expect(legacy.sent).toEqual([]);

    const other = fakeSocket();
    const duplicate = hub.open(other.socket, "other", "other");
    await hub.message(duplicate, JSON.stringify({ t: "backfill-address", root, holder: "other #0123456789ab", machine: "other" }));
    expect(await hub.askBackfill(request)).toEqual([]);
    expect(await hub.askBackfill({ ...request, holder: "source-mac #0123456789ab" })).toEqual([{ root, machine: "source-mac" }]);
    expect(other.sent).toEqual([]);

    connection.token = "expired";
    hub.closed(duplicate);
    expect(await hub.askBackfill(request)).toEqual([]);
    expect(source.sent).toHaveLength(2);
  });

  it("numbers each watch's answers, sends the last again when asked, and says in each pong how far each is and whether its store line is up", async () => {
    const store = fakeStore();
    const hub = new Hub({ session: (auth) => store.session(auth), verify: async () => "person-1" });
    const { socket, sent } = fakeSocket();
    const connection = hub.open(socket, "person-1", "t1");
    await hub.message(connection, JSON.stringify({ t: "sub", id: "w1", area: "support", name: "pending", args: { deviceId: "d1" } }));
    const watch = store.watches.get('support:pending:{"deviceId":"d1"}')!;
    watch.onValue([]);
    watch.onValue([{ commandId: "c1" }]);
    expect(sent).toEqual([{ t: "value", id: "w1", seq: 1, value: [] }, { t: "value", id: "w1", seq: 2, value: [{ commandId: "c1" }] }]);
    await hub.message(connection, JSON.stringify({ t: "resend", id: "w1" }));
    expect(sent[2]).toEqual({ t: "value", id: "w1", seq: 2, value: [{ commandId: "c1" }] });
    store.setHealthy(false);
    await hub.message(connection, JSON.stringify({ t: "ping", n: 7 }));
    expect(sent[3]).toEqual({ t: "pong", n: 7, seqs: { w1: 2 }, upstream: false });
    // Unwatched: stopped, and no longer in the pong.
    await hub.message(connection, JSON.stringify({ t: "unsub", id: "w1" }));
    expect(watch.stopped).toBe(true);
    store.setHealthy(true);
    await hub.message(connection, JSON.stringify({ t: "ping", n: 8 }));
    expect(sent[4]).toEqual({ t: "pong", n: 8, seqs: {}, upstream: true });
    hub.closed(connection);
    expect(store.closed()).toBe(1);
    expect(hub.connections.size).toBe(0);
  });

  it("watches only the farm's and support's queries, ends a watch whose query fails, and holds at most 32", async () => {
    const store = fakeStore();
    const hub = new Hub({ session: (auth) => store.session(auth), verify: async () => "person-1" });
    const { socket, sent } = fakeSocket();
    const connection = hub.open(socket, "person-1", "t1");
    await hub.message(connection, JSON.stringify({ t: "sub", id: "x", area: "farm", name: "claim", args: {} }));
    await hub.message(connection, JSON.stringify({ t: "sub", id: "y", area: "edit", name: "listProjects", args: {} }));
    expect(sent.map((one) => [one.t, one.id])).toEqual([["error", "x"], ["error", "y"]]);
    await hub.message(connection, JSON.stringify({ t: "sub", id: "w", area: "farm", name: "task", args: { task: "t" } }));
    store.watches.get('farm:task:{"task":"t"}')!.onError("Task not found.");
    expect(sent[2]).toEqual({ t: "error", id: "w", message: "Task not found." });
    for (let index = 0; index < 33; index++) await hub.message(connection, JSON.stringify({ t: "sub", id: `m${index}`, area: "farm", name: "mine", args: { machineId: String(index) } }));
    expect(sent.at(-1)).toEqual({ t: "error", id: "m32", message: "Too many watches on one connection." });
    expect(connection.watches.size).toBe(32);
  });

  it("takes a renewed token for the same person and signs the store in again with it; another person's or a dead one closes the socket", async () => {
    const store = fakeStore();
    const who = new Map([["t2", "person-1"], ["other", "person-2"]]);
    const hub = new Hub({ session: (auth) => store.session(auth), verify: async (made) => who.get(made) ?? null });
    const { socket, closes } = fakeSocket();
    const connection = hub.open(socket, "person-1", "t1");
    await hub.message(connection, JSON.stringify({ t: "sub", id: "w", area: "farm", name: "mine", args: {} }));
    await hub.message(connection, JSON.stringify({ t: "auth", token: "t2" }));
    expect([connection.token, store.renewed, store.auth().token()]).toEqual(["t2", ["t2"], "t2"]);
    await hub.message(connection, JSON.stringify({ t: "auth", token: "other" }));
    expect(closes).toEqual([[4003, "That token is another person's."]]);
    const second = fakeSocket();
    const again = hub.open(second.socket, "person-1", "t2");
    await hub.message(again, JSON.stringify({ t: "auth", token: "dead" }));
    expect(second.closes[0]?.[0]).toBe(4001);
    // The accounts site's keys unread: can't be told, so nothing is closed for it.
    const third = fakeSocket();
    const unread = new Hub({ session: (auth) => store.session(auth), verify: async () => { throw new KeysUnread(); } });
    const kept = unread.open(third.socket, "person-1", "t1");
    await unread.message(kept, JSON.stringify({ t: "auth", token: "t3" }));
    expect([third.closes, kept.token]).toEqual([[], "t3"]);
  });

  it("checks the sign-in again as pings come, at most once a minute, and closes on a cut-off", async () => {
    let now = 1_000_000;
    let good = true;
    let checks = 0;
    const store = fakeStore();
    const hub = new Hub({ session: (auth) => store.session(auth), verify: async () => (checks++, good ? "person-1" : null), now: () => now });
    const { socket, sent, closes } = fakeSocket();
    const connection = hub.open(socket, "person-1", "t1");
    await hub.message(connection, JSON.stringify({ t: "ping", n: 1 }));
    expect(checks).toBe(0);
    now += RECHECK_MS;
    good = false;
    await hub.message(connection, JSON.stringify({ t: "ping", n: 2 }));
    expect([checks, closes[0]?.[0], connection.closed]).toEqual([1, 4001, true]);
    expect(sent.map((one) => one.t)).toEqual(["pong"]);
  });

  // A real signature can take longer than a short test timeout on a busy machine.
  // Drive the hub's own deadline, including the last millisecond it still accepts a reply.
  async function expectTokenTimeout(fresh: Promise<string | null>) {
    const reply = vi.fn();
    void fresh.then(reply);
    await vi.advanceTimersByTimeAsync(TOKEN_WAIT_MS - 1);
    expect(reply).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    expect(reply).toHaveBeenCalledWith(null);
  }

  it("asks the Edit for a fresh token when the store wants one, and gives up after its wait", async () => {
    const store = fakeStore();
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    const hub = new Hub({ session: (auth) => store.session(auth), verify: async () => "person-1" });
    const { socket, sent } = fakeSocket();
    const connection = hub.open(socket, "person-1", "t1");
    await hub.message(connection, JSON.stringify({ t: "sub", id: "w", area: "farm", name: "mine", args: {} }));
    const fresh = store.auth().fresh();
    expect(sent.at(-1)).toEqual({ t: "need-token" });
    await vi.advanceTimersByTimeAsync(TOKEN_WAIT_MS - 1);
    await hub.message(connection, JSON.stringify({ t: "auth", token: "t2" }));
    expect(await fresh).toBe("t2");
    await expectTokenTimeout(store.auth().fresh());
  });

  // Dec 6, the dev relay: Convex's client asked for a fresh token every ~300 ms, each one a renewal at the accounts
  // site, until it answered 429. A token the Edit renewed on its own is handed over without asking it again.
  it("hands the store a newer token the Edit sent on its own without asking for another; the one the store has, or one about to run out, is asked for", async () => {
    const store = fakeStore();
    let now = Date.now();
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    const hub = new Hub({ session: (auth) => store.session(auth), verify: async () => "person-1", now: () => now });
    const { socket, sent } = fakeSocket();
    const first = await token();
    const connection = hub.open(socket, "person-1", first);
    await hub.message(connection, JSON.stringify({ t: "sub", id: "w", area: "farm", name: "mine", args: {} }));
    // The store signs in with the token held, then asks for a fresh one: it has that one, so the Edit is asked.
    expect(store.auth().token()).toBe(first);
    const asked = store.auth().fresh();
    expect(sent.filter((one) => one.t === "need-token")).toHaveLength(1);
    const second = await token({ n: 2 });
    await hub.message(connection, JSON.stringify({ t: "auth", token: second }));
    expect(await asked).toBe(second);
    // The Edit renews on its own and sends it: the store's next ask takes it at once.
    const third = await token({ n: 3 });
    await hub.message(connection, JSON.stringify({ t: "auth", token: third }));
    expect(await store.auth().fresh()).toBe(third);
    expect(sent.filter((one) => one.t === "need-token")).toHaveLength(1);
    // Asked again with nothing newer: the Edit is asked (no answer within the wait: none).
    await expectTokenTimeout(store.auth().fresh());
    expect(sent.filter((one) => one.t === "need-token")).toHaveLength(2);
    // A newer one about to run out isn't handed over: the Edit is asked.
    const fourth = await token({ n: 4 });
    await hub.message(connection, JSON.stringify({ t: "auth", token: fourth }));
    now += 3600_000 - FRESH_LEFT_MS + 1_000;
    await expectTokenTimeout(store.auth().fresh());
    expect(sent.filter((one) => one.t === "need-token")).toHaveLength(3);
  });
});
