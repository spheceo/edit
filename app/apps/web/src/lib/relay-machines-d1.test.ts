// The farm and remote support on D1 (D1_REWRITE.md): the `Machines` object's own store (apps/relay/src/db/machines),
// as the relay sends to it by backend state. Parity with Convex, function by function, is the scenarios'
// (scripts/d1/scenarios, run.ts); the object in workerd and its benchmark are scripts/d1/bench-machines.ts. Here: a
// kick finished durably when D1 fails or its answer is lost, live reads pushed after each write, the route choosing
// the store by backend state, the placement code kept identical to Convex's, and every function counted as ported.

import { createLocalJWKSet, exportJWK, generateKeyPair, SignJWT } from "jose";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { readCutOffsWith, useKeys } from "../../../relay/src/auth";
import { stringify } from "../../../relay/src/db/cjson";
import type { D1 } from "../../../relay/src/db/d1";
import { encode } from "../../../relay/src/db/ids";
import { local, type Local } from "../../../relay/src/db/local";
import { creationClock } from "../../../relay/src/db/machines/docs";
import { localSql } from "../../../relay/src/db/machines/local-sql";
import { MACHINE_FUNCTIONS, MachinesStore, whoOf, whoOfToken } from "../../../relay/src/db/machines/store";
import { missingPorts } from "../../../relay/src/db/ports";
import { insertOf, rowOf, SCHEMA } from "../../../relay/src/db/rows";
import { CALLS } from "../../../relay/src/machines";
import relay, { type Env } from "../../../relay/src/index";

const START = 1_800_000_000_000;
const SPHE = whoOf({ sub: "person-sphe", admin: true, perms: ["use"], name: "Sphe" });
const JJ = whoOf({ sub: "person-jj", admin: false, perms: ["use"], name: "JJ" });
const HEADROOM = { idleSeconds: 3600, userActive: false, load: 0.5, trend: "flat", availableBytes: 20e9, totalBytes: 32e9, memory: "ok", power: "mains", small: true, heavy: true };
const beat = (machineId: string) => ({ machineId, label: machineId, env: "prod", build: "nightly-120", platform: "darwin", cores: 10, memoryBytes: 32e9, encoders: ["sw-x264"], kind: "own", claude: true, headroom: HEADROOM, speeds: {}, footage: { totalBytes: 0, projects: [] } });
const task = (n: number) => ({ taskId: `task-${n}`, shortId: `qaaa${"bcdefg"[n]}`, kind: "export", projectId: "p1", projectName: "Cops", what: "Export", args: "{}", pinned: "mac-1", estimates: { seconds: 300, memoryBytes: 2e9, footageBytes: 10e9 } });

/** Ids from a counter, the same every run. */
const counter = () => {
  let n = 0;
  return (length: number) => Uint8Array.from({ length }, (_, i) => (n + i * 31) & 0xff, n++);
};

/** D1 that fails (`fail`), or does the batch and loses its answer (`lose`), on its next `batch` calls. */
function flaky(d1: D1) {
  const state = { fail: 0, lose: 0 };
  const db = new Proxy(d1, {
    get(target, key) {
      if (key !== "batch") return Reflect.get(target, key) as unknown;
      return async (statements: Parameters<D1["batch"]>[0]) => {
        if (state.fail > 0) {
          state.fail--;
          throw new Error("D1_ERROR: Network connection lost.");
        }
        const out = await target.batch(statements);
        if (state.lose > 0) {
          state.lose--;
          throw new Error("D1_ERROR: the answer was lost.");
        }
        return out;
      };
    },
  });
  return { db, state };
}

/** A fresh D1 (with an Edit sign-in on mac-1 and one on mac-2) and a store on its own SQLite. */
async function world(d1: Local, db: D1 = d1.db) {
  const numbers = new Map(Object.keys(SCHEMA.tables).map((name, i) => [name, 10_001 + i]));
  await d1.db.prepare('DELETE FROM "_tables"').run();
  for (const table of ["accountKicked", "accountSessions", "accountAudit", "accountPeople", "_changes"]) await d1.db.prepare(`DELETE FROM "${table}"`).run();
  await d1.db.batch([...numbers].map(([name, number]) => d1.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, number)));
  let clock = START;
  const ids = counter();
  const created = creationClock(() => clock);
  const seed = async (table: string, doc: Record<string, unknown>) => {
    const id = encode(numbers.get(table)!, ids(16));
    const { row } = rowOf(table, stringify({ _id: id, _creationTime: created(), ...doc }));
    const { sql, values } = insertOf(table, row);
    await d1.db.prepare(sql).bind(...values).run();
    return id;
  };
  const jj = await seed("accountPeople", { email: "jj@example.com", emailKey: "jj@example.com", name: "jj", image: null, googleSub: null, perms: ["edit:use"], epoch: 0, addedAt: START, addedBy: null, lastSignInAt: null, apps: { edit: START } });
  const session = (key: string, machine: string) => ({ key, secretHash: `hash-${key}`, previousHash: null, rotatedAt: null, personId: jj, app: "edit", label: "Edit on macOS", createdAt: START, lastUsedAt: START, expiresAt: START + 1e9, refreshes: 0, machine });
  await seed("accountSessions", session("s1", "mac-1"));
  await seed("accountSessions", session("s2", "mac-2"));
  const sql = await localSql();
  const store = new MachinesStore(sql, { d1: db, now: () => clock, ids, created, pushMs: 0 });
  store.migrate();
  await store.numbers();
  await store.call("farm", "mutation", "heartbeat", beat("mac-1"), JJ);
  await store.call("farm", "mutation", "create", task(1), JJ);
  await store.call("farm", "mutation", "claim", { machineId: "mac-1", small: true, heavy: true }, JJ);
  return { store, sql, tick: () => (clock += 1000) };
}

/** What a kick leaves: the object's rows and D1's, without ids or times. */
async function after(d1: Local, sql: { all(query: string): Record<string, unknown>[] }) {
  const strip = (rows: Record<string, unknown>[]) => rows.map(({ _id, _creationTime, at: _at, ...rest }) => rest);
  return {
    machines: strip(sql.all('SELECT * FROM "editMachines"')),
    tasks: strip(sql.all('SELECT * FROM "editTasks"')),
    kicks: sql.all('SELECT * FROM "_kicks"'),
    kicked: strip((await d1.db.prepare('SELECT * FROM "accountKicked"').all()).results as Record<string, unknown>[]),
    sessions: ((await d1.db.prepare('SELECT "key" FROM "accountSessions" ORDER BY "key"').all()).results as { key: string }[]).map((row) => row.key),
    audit: strip((await d1.db.prepare('SELECT * FROM "accountAudit"').all()).results as Record<string, unknown>[]),
  };
}

it("rolls back a rejected commit and recovers for the next nested transaction", async () => {
  const sql = await localSql();
  try {
    sql.run("PRAGMA foreign_keys = ON");
    sql.run("CREATE TABLE parent(id INTEGER PRIMARY KEY)");
    sql.run("CREATE TABLE child(p INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED)");
    const insert = (id: number) => sql.run("INSERT INTO child VALUES (?)", id);
    expect(() => sql.transaction(() => insert(1))).toThrow(/foreign key/i);
    expect(sql.all("SELECT * FROM child")).toEqual([]);
    sql.transaction(() => {
      sql.run("INSERT INTO parent VALUES (1)");
      expect(() => sql.transaction(() => {
        insert(2);
        throw new Error("nested refusal");
      })).toThrow("nested refusal");
      sql.transaction(() => insert(1));
    });
    expect(sql.all("SELECT * FROM child")).toEqual([{ p: 1 }]);
  } finally {
    sql.close();
  }
});

describe("a kick on D1", () => {
  let d1: Local;
  beforeAll(async () => {
    d1 = await local();
  }, 60_000);

  it("is the denial record, the machine's Edit sign-ins ended with an audit line each, then its own effects", async () => {
    const { store, sql, tick } = await world(d1);
    tick();
    expect(await store.call("farm", "mutation", "machine", { machine: "mac-1", action: "kick" }, SPHE)).toEqual({ status: "success", value: { name: "mac-1", status: "kicked" } });
    const clean = await after(d1, sql);
    expect(clean.kicks).toEqual([]);
    expect(clean.kicked).toEqual([{ machine: "mac-1", app: "edit", by: "person-sphe" }]);
    expect(clean.sessions).toEqual(["s2"]);
    expect(clean.audit).toHaveLength(1);
    expect(clean.audit[0]).toMatchObject({ byEmail: "kick by person-sphe", action: "sessions.kicked" });
    expect(clean.machines[0]).toMatchObject({ status: "kicked", kickedBy: "person-sphe" });
    expect(clean.tasks[0]).toMatchObject({ state: "queued" });
    // Its change-log entries came in the same batch.
    const logged = (await d1.db.prepare('SELECT "tbl", "op" FROM "_changes" WHERE "tbl" IN (\'accountKicked\', \'accountSessions\', \'accountAudit\') ORDER BY "seq"').all()).results;
    expect(logged).toEqual([
      { tbl: "accountSessions", op: "insert" },
      { tbl: "accountSessions", op: "insert" },
      { tbl: "accountKicked", op: "insert" },
      { tbl: "accountSessions", op: "delete" },
      { tbl: "accountAudit", op: "insert" },
    ]);
    sql.close();
  });

  it("when D1 fails, answers that it finishes on its own, and the alarm finishes it to the same rows", async () => {
    const clean = await (async () => {
      const { store, sql, tick } = await world(d1);
      tick();
      await store.call("farm", "mutation", "machine", { machine: "mac-1", action: "kick" }, SPHE);
      const rows = await after(d1, sql);
      sql.close();
      return rows;
    })();
    const { db, state } = flaky(d1.db);
    const { store, sql, tick } = await world(d1, db);
    tick();
    state.fail = 1;
    const answer = await store.call("farm", "mutation", "machine", { machine: "mac-1", action: "kick" }, SPHE);
    expect(answer).toEqual({ status: "error", errorMessage: expect.stringContaining("finishes on its own") });
    const half = await after(d1, sql);
    expect(half.kicks).toEqual([expect.objectContaining({ machineId: "mac-1", action: "kick", tries: 1, lastError: expect.stringContaining("Network") })]);
    expect(half.kicked).toEqual([]);
    expect(half.machines[0]).toMatchObject({ status: "up" });
    expect(store.wantsAlarm()).toBe(true);
    state.fail = 1;
    expect(await store.reconcile()).toBe(0);
    expect(sql.all('SELECT "tries" FROM "_kicks"')).toEqual([{ tries: 2 }]);
    await store.alarm();
    expect(await after(d1, sql)).toEqual(clean);
    sql.close();
  });

  it("when D1's answer is lost, finishes it once: no second denial, no second audit line", async () => {
    const clean = await (async () => {
      const { store, sql, tick } = await world(d1);
      tick();
      await store.call("farm", "mutation", "machine", { machine: "mac-1", action: "kick" }, SPHE);
      const rows = await after(d1, sql);
      sql.close();
      return rows;
    })();
    const { db, state } = flaky(d1.db);
    const { store, sql, tick } = await world(d1, db);
    tick();
    state.lose = 1;
    expect(await store.call("farm", "mutation", "machine", { machine: "mac-1", action: "kick" }, SPHE)).toMatchObject({ status: "error" });
    expect(await store.reconcile()).toBe(1);
    expect(await after(d1, sql)).toEqual(clean);
    // A kicked machine is refused; an unkick removes the denial first.
    expect(await store.call("farm", "mutation", "heartbeat", beat("mac-1"), JJ)).toMatchObject({ status: "error", errorMessage: "An admin removed this machine from the farm." });
    expect(await store.call("farm", "mutation", "machine", { machine: "mac-1", action: "unkick" }, SPHE)).toMatchObject({ status: "success" });
    expect((await d1.db.prepare('SELECT COUNT(*) AS "n" FROM "accountKicked"').first<{ n: number }>())?.n).toBe(0);
    sql.close();
  });
});

describe("a kick's sign-ins", () => {
  it("get an audit line only when the kick ended them: one signed out between the read and the batch gets none", async () => {
    const d1 = await local();
    try {
      let signOut = true;
      const db = new Proxy(d1.db, {
        get(target, key) {
          if (key !== "batch") return Reflect.get(target, key) as unknown;
          return async (statements: Parameters<D1["batch"]>[0]) => {
            if (signOut) {
              signOut = false;
              await target.prepare('DELETE FROM "accountSessions" WHERE "key" = ?').bind("s1").run();
            }
            return target.batch(statements);
          };
        },
      });
      const { store, sql, tick } = await world(d1, db);
      tick();
      expect(await store.call("farm", "mutation", "machine", { machine: "mac-1", action: "kick" }, SPHE)).toMatchObject({ status: "success" });
      const rows = await after(d1, sql);
      expect(rows.kicked).toHaveLength(1);
      expect(rows.sessions).toEqual(["s2"]);
      expect(rows.audit).toEqual([]);
      sql.close();
    } finally {
      await d1.dispose();
    }
  }, 60_000);
});

describe("a computer's headroom", () => {
  it("is taken from every build, and never kept or told with when its person last used it", async () => {
    const d1 = await local();
    try {
      const { store, sql } = await world(d1);
      const { idleSeconds: _idle, userActive: _active, ...now } = HEADROOM;
      const beats = [
        { ...HEADROOM, heavy: false, why: "in use (idle 3 of 15 minutes)" },
        { ...now, heavy: false, why: "Edit is in use" },
      ];
      for (const headroom of beats) {
        expect(await store.call("farm", "mutation", "heartbeat", { ...beat("mac-1"), headroom }, JJ)).toMatchObject({ status: "success" });
        const [kept] = sql.all('SELECT "headroom" FROM "editMachines"') as { headroom: string }[];
        expect(JSON.parse(kept!.headroom)).toEqual({ ...now, heavy: false, why: "Edit is in use" });
      }
      // One kept by an earlier relay is told without it too, and loses it at its next change.
      sql.run('UPDATE "editMachines" SET "headroom" = ?', JSON.stringify(HEADROOM));
      const told = (await store.call("farm", "query", "machines", {}, JJ)) as { value: { headroom: object }[] };
      expect(told.value[0]!.headroom).toEqual(now);
      await store.call("farm", "mutation", "release", { machineId: "mac-1", taskId: "task-1", why: "in use (idle 0 of 15 minutes)", small: true, heavy: true }, JJ);
      const text = JSON.stringify([sql.all('SELECT * FROM "editMachines"'), sql.all('SELECT * FROM "editTasks"')]);
      expect(text).not.toMatch(/idle|userActive/);
      sql.close();
    } finally {
      await d1.dispose();
    }
  }, 60_000);
});

describe("the Machines store's live reads", () => {
  it("answer at once, again after each write that changes the answer, and end on a query's error", async () => {
    const sql = await localSql();
    let clock = START;
    const store = new MachinesStore(sql, { now: () => clock, pushMs: 0 });
    store.migrate();
    sql.run('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL), (?, ?, NULL)', "editMachines", 10_001, "editTasks", 10_002);
    const token = `x.${btoa(JSON.stringify({ sub: "person-jj", admin: false, perms: ["use"], name: "JJ" })).replace(/=+$/, "")}.y`;
    const session = store.session({ token: () => token } as never);
    const heard: unknown[] = [];
    const errors: string[] = [];
    session.watch("farm", "machines", {}, (value) => heard.push(value), (message) => errors.push(message));
    await Promise.resolve();
    expect(heard).toEqual([[]]);
    await store.call("farm", "mutation", "heartbeat", beat("mac-1"), JJ);
    expect(heard).toHaveLength(2);
    expect(heard[1]).toEqual([expect.objectContaining({ machineId: "mac-1" })]);
    clock += 1000;
    await store.call("farm", "query", "machines", {}, JJ);
    expect(heard).toHaveLength(2);
    // A task that isn't there: the read's refusal ends the watch, as Convex's did.
    session.watch("farm", "task", { task: "nope" }, (value) => heard.push(value), (message) => errors.push(message));
    await Promise.resolve();
    expect(errors).toEqual([expect.stringMatching(/./)]);
    expect(heard).toHaveLength(2);
    session.close();
    await store.call("farm", "mutation", "heartbeat", beat("mac-2"), JJ);
    expect(heard).toHaveLength(2);
    sql.close();
  });
});

describe("the Machines store's live reads, read again only when a commit could change them", () => {
  const token = (claims: { sub: string; admin: boolean; perms: string[]; name?: string }) => `x.${Buffer.from(JSON.stringify(claims)).toString("base64url")}.y`;
  const JJ_TOKEN = token({ sub: JJ.subject, admin: false, perms: JJ.perms, name: "JJ" });
  const fresh = async (pushMs: number) => {
    const sql = await localSql();
    let clock = START;
    const store = new MachinesStore(sql, { now: () => clock, pushMs });
    store.migrate();
    sql.run('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL), (?, ?, NULL), (?, ?, NULL)', "editMachines", 10_001, "editTasks", 10_002, "editTaskLogs", 10_003);
    return { sql, store, tick: () => (clock += 1000) };
  };

  it("a task that leaves a machine's work is heard by that machine's watch (the row as it was), and another machine's heartbeat isn't read for it", async () => {
    const { sql, store, tick } = await fresh(0);
    await store.call("farm", "mutation", "heartbeat", beat("mac-1"), JJ);
    await store.call("farm", "mutation", "heartbeat", beat("mac-2"), JJ);
    await store.call("farm", "mutation", "create", task(1), JJ);
    const session = store.session({ token: () => JJ_TOKEN } as never);
    const one: unknown[] = [];
    session.watch("farm", "mine", { machineId: "mac-1" }, (value) => one.push(value), (message) => one.push(message));
    await Promise.resolve();
    expect(one).toEqual([[expect.objectContaining({ taskId: "task-1", state: "placed" })]]);
    // mac-2's heartbeat writes nothing mac-1's watch read: its query isn't made again.
    const made: string[] = [];
    const all = sql.all.bind(sql);
    sql.all = (query, ...values) => (made.push(`${query} ${values.join(",")}`), all(query, ...values));
    tick();
    await store.call("farm", "mutation", "heartbeat", { ...beat("mac-2"), build: "nightly-121" }, JJ);
    expect(made.filter((query) => query.includes('"editMachines"') && query.endsWith(" mac-1"))).toEqual([]);
    // Cancelled: only the row as it was is within mac-1's placed work, so mac-1's watch hears it's gone.
    tick();
    await store.call("farm", "mutation", "cancel", { task: "task-1" }, JJ);
    expect(one.at(-1)).toEqual([]);
    session.close();
    sql.close();
  });

  it("a burst of commits is read for once, PUSH_MS after the first", async () => {
    vi.useFakeTimers();
    try {
      const { sql, store, tick } = await fresh(50);
      await store.call("farm", "mutation", "heartbeat", beat("mac-1"), JJ);
      const session = store.session({ token: () => JJ_TOKEN } as never);
      const heard: unknown[] = [];
      session.watch("farm", "tasks", {}, (value) => heard.push(value), () => {});
      await Promise.resolve();
      expect(heard).toEqual([[]]);
      for (const n of [1, 2, 3]) {
        tick();
        await store.call("farm", "mutation", "create", task(n), JJ);
      }
      expect(heard).toHaveLength(1);
      await vi.advanceTimersByTimeAsync(50);
      expect(heard).toHaveLength(2);
      expect(heard[1]).toHaveLength(3);
      session.close();
      sql.close();
    } finally {
      vi.useRealTimers();
    }
  });

  it("read a name that isn't ASCII from the token as the accounts site wrote it", () => {
    expect(whoOfToken(token({ sub: "person-z", admin: false, perms: ["use"], name: "Zoë Ndlovu ✓" }))?.name).toBe("Zoë Ndlovu ✓");
  });
});

describe("/v1/machines/call by backend state", () => {
  const ISSUER = "https://accounts.spheceo.com";
  let PERSON = "";
  let NOT_ADMIN = "";
  beforeAll(async () => {
    const { privateKey, publicKey } = await generateKeyPair("RS256", { extractable: true });
    useKeys(createLocalJWKSet({ keys: [{ ...(await exportJWK(publicKey)), kid: "t1", alg: "RS256" }] }));
    readCutOffsWith(async () => Response.json({ at: Date.now(), revoked: [] }));
    PERSON = await new SignJWT({ perms: ["use"], admin: true, name: "Sphe" }).setProtectedHeader({ alg: "RS256", kid: "t1" }).setIssuer(ISSUER).setAudience("edit").setSubject("person-sphe").setIssuedAt().setExpirationTime("1h").sign(privateKey);
    NOT_ADMIN = await new SignJWT({ perms: ["use"], admin: false, name: "JJ" }).setProtectedHeader({ alg: "RS256", kid: "t1" }).setIssuer(ISSUER).setAudience("edit").setSubject("person-jj").setIssuedAt().setExpirationTime("1h").sign(privateKey);
  });
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  const withState = async (_state?: string) => {
    const told: Request[] = [];
    const machines = { idFromName: () => "machines", get: () => ({ fetch: async (request: Request) => (told.push(request), Response.json({ status: "success", value: "from the object" })) }) };
    return { env: { ACCOUNTS_ISSUER: ISSUER, MACHINES: machines } as unknown as Env, told };
  };
  const call = (env: Env, kind: string, name: string) =>
    relay.fetch(new Request("https://relay/v1/machines/call", { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${PERSON}` }, body: JSON.stringify({ area: "farm", kind, name, args: {} }) }), env);

  it("sends the call to the object as the person the relay verified", async () => {
    const upstream = vi.fn();
    vi.stubGlobal("fetch", upstream);
    const { env, told } = await withState("d1");
    expect(await (await call(env, "mutation", "heartbeat")).json()).toEqual({ status: "success", value: "from the object" });
    expect(upstream).not.toHaveBeenCalled();
    expect(told).toHaveLength(1);
    expect(JSON.parse(told[0]!.headers.get("x-edit-caller")!)).toEqual({ sub: "person-sphe", admin: true, perms: ["use"], name: "Sphe" });
    expect(await told[0]!.json()).toEqual({ area: "farm", kind: "mutation", name: "heartbeat", args: {} });
  });

  it("hands the object's SQL to an admin only, as the statements sent", async () => {
    vi.stubGlobal("fetch", vi.fn());
    const { env, told } = await withState();
    const sql = (token: string) => relay.fetch(new Request("https://relay/v1/admin/machines/sql", { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${token}` }, body: JSON.stringify({ statements: [{ sql: 'SELECT 1 AS "one"', params: [] }] }) }), env);
    expect((await sql(NOT_ADMIN)).status).toBe(403);
    expect(told).toHaveLength(0);
    expect((await sql(PERSON)).status).toBe(200);
    expect(told).toHaveLength(1);
    expect(new URL(told[0]!.url).pathname).toBe("/sql");
    expect(await told[0]!.json()).toEqual({ statements: [{ sql: 'SELECT 1 AS "one"', params: [] }] });
  });
});

describe("the old remote-support queue", () => {
  let d1: Local;
  beforeAll(async () => {
    d1 = await local();
  }, 60_000);

  it("takes nothing for another person's computer, and never hands out what an admin left there", async () => {
    const { store, sql } = await world(d1);
    const said = async (kind: "query" | "mutation", name: string, args: Record<string, unknown>, who = SPHE) => (await store.call("support", kind, name, args, who)) as { status: string; value?: unknown; errorMessage?: string };
    const device = (deviceId: string) => ({ deviceId, label: deviceId, build: "nightly-120", enabled: true });
    await store.call("support", "mutation", "register", device("mac-jj-1"), JJ);
    await said("mutation", "register", device("mac-sphe-1"));
    for (const [name, more] of [["requestUpdate", {}], ["requestAction", { kind: "diagnostics" }], ["requestRun", { payload: "{}" }]] as const) {
      expect(await said("mutation", name, { deviceId: "mac-jj-1", commandId: `command-${name}`, ...more })).toMatchObject({ status: "error", errorMessage: expect.stringMatching(/^only its owner/iu) as string });
    }
    await said("mutation", "requestRun", { deviceId: "mac-sphe-1", commandId: "command-own", payload: "{}" });
    expect(await said("query", "pending", { deviceId: "mac-sphe-1", kinds: ["run"] })).toMatchObject({ value: [{ commandId: "command-own" }] });
    expect(await said("mutation", "claim", { deviceId: "mac-sphe-1", commandId: "command-own" })).toMatchObject({ value: true });
    // One an admin asked for before the queue was closed.
    await said("mutation", "requestRun", { deviceId: "mac-sphe-1", commandId: "command-before", payload: "{}" });
    sql.run(`UPDATE "editSupportCommands" SET "operator" = 'someone-else' WHERE "commandId" = 'command-before'`);
    expect(await said("query", "pending", { deviceId: "mac-sphe-1", kinds: ["run"] })).toMatchObject({ value: [] });
    expect(await said("mutation", "claim", { deviceId: "mac-sphe-1", commandId: "command-before" })).toMatchObject({ value: false });
    expect(await said("query", "history", { deviceId: "mac-jj-1" })).toMatchObject({ status: "error" });
  });
});

describe("the ported functions", () => {
  it("are every function Edit calls, and none is missing a port", () => {
    const called = Object.entries(CALLS).flatMap(([area, names]) => Object.keys(names).map((name) => `${area === "farm" ? "editFarm" : "editSupport"}:${name}`));
    for (const name of called) expect(MACHINE_FUNCTIONS).toContain(name);
    expect(missingPorts(called).filter((name) => name.startsWith("editFarm:") || name.startsWith("editSupport:"))).toEqual([]);
  });
});
