// What the parity scenarios (scripts/d1/scenarios/accounts-*.ts) can't show, being one call at a time: the D1
// transaction (apps/relay/src/db/tx.ts) when calls race. Two refreshes of one sign-in at once turn it once, the other
// answered as the replay it is; a read that changed under a mutation aborts its whole batch, change log included, and
// the mutation runs again; a refusal or an answer without writes never comes from a view that changed while it was
// read. Only on a local D1 (Miniflare), with sessions made up for it. And no accounts function is Edit's to call through
// the relay: on D1 they check no service token, so only the accounts Worker, in its own process, may reach them.

import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { callable } from "../../../relay/src/cloud";
import { ACCOUNTS_FUNCTIONS } from "../../../relay/src/db/accounts-functions";
import { stringify } from "../../../relay/src/db/cjson";
import { encode } from "../../../relay/src/db/ids";
import type { D1, D1Statement } from "../../../relay/src/db/d1";
import { local, type Local } from "../../../relay/src/db/local";
import { PortError, type PortCtx } from "../../../relay/src/db/port-kit";
import { PORTS } from "../../../relay/src/db/ports";
import { GRACE_MS } from "../../../relay/src/db/ports/accounts";
import { insertOf, rowOf, SCHEMA } from "../../../relay/src/db/rows";
import { mutation, Tx } from "../../../relay/src/db/tx";

const T0 = 1_800_000_000_000;
const DAY = 86_400_000;
let d1: Local;
let ctx: PortCtx;
let clock = T0;
let n = 0;
const PEOPLE = 10_001 + Object.keys(SCHEMA.tables).indexOf("accountPeople");
const PERSON = encode(PEOPLE, new Uint8Array(16).fill(1));

async function insert(table: string, fields: Record<string, unknown>): Promise<string> {
  const number = Object.keys(SCHEMA.tables).indexOf(table) + 10_001;
  const _id = encode(number, new Uint8Array(16).map((_, i) => (i * 31 + ++n) & 0xff));
  const { row } = rowOf(table, stringify({ _id: table === "accountPeople" ? PERSON : _id, _creationTime: T0 - DAY + n, ...fields }));
  const { sql, values } = insertOf(table, row);
  await d1.db.prepare(sql).bind(...values).run();
  return String(row._id);
}

const session = (key: string, secretHash: string) => ({ key, secretHash, previousHash: null, rotatedAt: null, personId: PERSON, app: "edit", label: "Edit on macOS", createdAt: T0 - DAY, lastUsedAt: T0 - DAY, expiresAt: T0 + DAY, refreshes: 0 });
const refresh = (sessionKey: string, secretHash: string, nextSecretHash: string) => PORTS.get("accounts:refresh")!.run(ctx, { app: "edit", sessionKey, secretHash, nextSecretHash }) as Promise<Record<string, unknown>>;
const sessionRow = (key: string) => d1.db.prepare('SELECT "secretHash", "previousHash", "refreshes" FROM "accountSessions" WHERE "key" = ?').bind(key).first<Record<string, unknown>>();
const changesOf = (id: string) => d1.db.prepare('SELECT "op" FROM "_changes" WHERE "rowId" = ? ORDER BY "seq"').bind(id).all<{ op: string }>().then((all) => all.results.map((row) => row.op));

beforeEach(async () => {
  d1 = await local();
  const names = Object.keys(SCHEMA.tables);
  await d1.db.batch(names.map((name, i) => d1.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, name === "_storage" ? 540 : 10_001 + i)));
  clock = T0;
  n = 0;
  ctx = { db: d1.db, now: () => clock, random: (size) => crypto.getRandomValues(new Uint8Array(size)), origin: "https://relay.test", effects: [] };
  await insert("accountPermissions", { app: "edit", feature: "use", label: "Use", addedAt: T0 - 200 * DAY });
  await insert("accountPeople", { email: "jj@example.com", emailKey: "jj@example.com", name: null, image: null, googleSub: null, perms: ["edit:use"], epoch: 0, addedAt: T0 - 100 * DAY, addedBy: null, lastSignInAt: null, apps: {} });
}, 30_000);
afterEach(async () => {
  await d1.dispose();
});

describe("accounts through the relay", () => {
  it("validates account requests before any query or write, preserving the first error", async () => {
    const run = async (name: string, args: Record<string, unknown>) => PORTS.get(`accounts:${name}`)!.run(ctx, args);
    await expect(run("refresh", { token: false, extra: 0 })).rejects.toThrow("Object contains extra field \`extra\`");
    await expect(run("refresh", { token: false })).rejects.toThrow("Value does not match validator. Path: .token");
    await expect(run("refresh", {})).rejects.toThrow("missing the required field \`app\`");
    await expect(run("seed", { admins: ["ok", 1] })).rejects.toThrow("Value does not match validator. Path: .admins");
    for (const key of ["constructor", "toString", "__proto__"]) {
      await expect(run("apps", { [key]: 1 })).rejects.toThrow("Object contains extra field");
    }
  });

  it("can't be called: every accounts function is the accounts Worker's alone", () => {
    expect(ACCOUNTS_FUNCTIONS).toHaveLength(35);
    for (const name of ACCOUNTS_FUNCTIONS) for (const kind of ["query", "mutation", "action"]) expect(callable(name, kind)).toBe(false);
  });
});

describe("removing someone", () => {
  it("says which computers they were signed in to Edit on, never their bots or another app's", async () => {
    const ADMIN = encode(PEOPLE, new Uint8Array(16).fill(9));
    const { row } = rowOf("accountPeople", stringify({ _id: ADMIN, _creationTime: T0, email: "admin@example.com", emailKey: "admin@example.com", name: null, image: null, googleSub: null, perms: ["accounts:admin"], epoch: 0, addedAt: T0, addedBy: null, lastSignInAt: null, apps: {} }));
    const { sql, values } = insertOf("accountPeople", row);
    await d1.db.prepare(sql).bind(...values).run();
    await insert("accountSessions", { ...session("laptop", "a"), machine: "m-laptop" });
    await insert("accountSessions", { ...session("bot-abc-1", "a"), label: "A bot" });
    await insert("accountSessions", { ...session("writer", "a"), app: "writer" });
    const devices = [{ key: "laptop", label: "Edit on macOS", machine: "m-laptop", lastUsedAt: T0 - DAY }];
    const run = (name: string, args: Record<string, unknown>) => PORTS.get(`accounts:${name}`)!.run(ctx, args) as Promise<unknown>;
    expect(await run("editDevices", { actor: ADMIN, personId: PERSON })).toEqual(devices);
    await expect(run("editDevices", { actor: PERSON, personId: ADMIN })).rejects.toThrow();
    expect(await run("removePerson", { actor: ADMIN, personId: PERSON })).toEqual({ ended: 3, devices });
    expect(await run("editDevices", { actor: ADMIN, personId: PERSON })).toEqual([]);
  });
});

describe("bots connected to Edit", () => {
  const run = (name: string, args: Record<string, unknown>) => PORTS.get(`accounts:${name}`)!.run(ctx, args) as Promise<unknown>;

  it("lists and ends a person's own bots, never an app's sign-in or another person's", async () => {
    const bot = await insert("accountSessions", { ...session("bot-abc-1", "a"), label: "Grok Bot · grok.com" });
    const edit = await insert("accountSessions", session("k5", "a"));
    await insert("accountSessions", { ...session("bot-old-1", "a"), expiresAt: T0 - 1 });
    expect(((await run("bots", { personId: PERSON })) as { id: string; label: string }[]).map((one) => [one.id, one.label])).toEqual([[bot, "Grok Bot · grok.com"]]);
    expect(await run("botConnected", { sessionKey: "bot-abc-1" })).toBe(true);
    expect(await run("botConnected", { sessionKey: "k5" })).toBe(false);
    expect(await run("botConnected", { sessionKey: "bot-old-1" })).toBe(false);
    const stranger = encode(PEOPLE, new Uint8Array(16).fill(2));
    expect(await run("endBot", { personId: stranger, sessionId: bot })).toEqual({ ended: 0 });
    expect(await run("endBot", { personId: PERSON, sessionId: edit })).toEqual({ ended: 0 });
    expect(await run("endBot", { personId: PERSON, sessionId: bot })).toEqual({ ended: 1 });
    expect(await run("botConnected", { sessionKey: "bot-abc-1" })).toBe(false);
  });
});

describe("accounts on D1 when calls race", () => {
  it("uses the rows it already read for a bulk change and discards a failed attempt's effects", async () => {
    const ids = await Promise.all(Array.from({ length: 12 }, (_, i) => insert("accountSessions", session("bulk-" + i, "a"))));
    let roundTrips = 0;
    const db: D1 = {
      prepare: (sql) => d1.db.prepare(sql),
      exec: (sql) => d1.db.exec(sql),
      batch: (async (statements: D1Statement[]) => {
        roundTrips++;
        return d1.db.batch(statements);
      }) as D1["batch"],
    };
    const run = { ...ctx, db, effects: [] as NonNullable<PortCtx["effects"]> };
    let attempt = 0;
    await mutation(run, async (tx) => {
      attempt++;
      const rows = await tx.read("accountSessions", { index: ["personId"], eq: { personId: PERSON } });
      expect(rows).toHaveLength(ids.length);
      for (const { _id } of rows) await tx.patch("accountSessions", _id, { label: "new" });
      expect(await tx.get("accountPeople", ids[0]!)).toBeNull();
      expect((await tx.get("accountSessions", ids[0]!))?.label).toBe("new");
      tx.effect("done", { attempt });
      if (attempt === 1) await d1.db.prepare('UPDATE "accountSessions" SET "refreshes" = 2 WHERE "_id" = ?').bind(ids[0]).run();
    });
    expect(attempt).toBe(2);
    expect(roundTrips).toBe(4); // One range read and one commit per attempt.
    expect(run.effects).toEqual([{ name: "done", args: { attempt: 2 } }]);
    expect(await sessionRow("bulk-0")).toMatchObject({ refreshes: 2 });
  });

  it("turns a sign-in once for two refreshes at once, the other answered as the replay of the first", async () => {
    const id = await insert("accountSessions", session("k0", "a"));
    const [first, second] = await Promise.all([refresh("k0", "a", "b"), refresh("k0", "a", "b")]);
    expect([first, second].map((answer) => answer.ok)).toEqual([true, true]);
    expect([first, second].map((answer) => answer.replayed).sort()).toEqual([false, true]);
    expect(await sessionRow("k0")).toEqual({ secretHash: "b", previousHash: "a", refreshes: 1 });
    // One insert from the seed, one update from the one turn that landed.
    expect(await changesOf(id)).toEqual(["insert", "update"]);
  });

  it("keeps the sign-in for a racing refresh with another next secret, refused as a mismatched replay", async () => {
    await insert("accountSessions", session("k1", "a"));
    const answers = await Promise.all([refresh("k1", "a", "b"), refresh("k1", "a", "c")]);
    expect(answers.filter((answer) => answer.ok === true)).toHaveLength(1);
    expect(answers.filter((answer) => answer.reason === "replay_mismatch")).toHaveLength(1);
    expect((await sessionRow("k1"))?.refreshes).toBe(1);
  });

  it("ends a sign-in once when a stale secret races a turn past the grace", async () => {
    const id = await insert("accountSessions", { ...session("k2", "b"), previousHash: "a", rotatedAt: T0 - GRACE_MS - 1 });
    const answers = await Promise.all([refresh("k2", "a", "b"), refresh("k2", "b", "c")]);
    // Whichever ran first: the reused secret ends it, and the turn either landed before or finds nothing.
    expect(answers.some((answer) => answer.reason === "reused")).toBe(true);
    expect(await sessionRow("k2")).toBeNull();
    const ops = await changesOf(id);
    expect(ops[0]).toBe("insert");
    expect(ops.at(-1)).toBe("delete");
    expect(ops.filter((op) => op === "delete")).toHaveLength(1);
  });

  it("aborts a whole batch, change log included, when something it read has changed", async () => {
    const id = await insert("accountSessions", session("k3", "a"));
    const other = await insert("accountSessions", session("k4", "x"));
    const tx = new Tx(ctx, "write");
    await tx.first("accountSessions", { index: ["key"], eq: { key: "k3" } });
    await tx.patch("accountSessions", other, { label: "changed" });
    await tx.insert("accountAudit", { at: T0, by: null, byEmail: null, action: "test", personId: null, email: null, detail: {} });
    await d1.db.prepare('UPDATE "accountSessions" SET "refreshes" = 5 WHERE "key" = ?').bind("k3").run();
    const before = await d1.db.prepare('SELECT count(*) AS "n" FROM "_changes"').first<{ n: number }>();
    await expect(tx.commit()).rejects.toThrow(/stale_read/);
    expect(await d1.db.prepare('SELECT count(*) AS "n" FROM "_changes"').first<{ n: number }>()).toEqual(before);
    expect(await d1.db.prepare('SELECT "label" FROM "accountSessions" WHERE "_id" = ?').bind(other).first()).toEqual({ label: "Edit on macOS" });
    expect(await d1.db.prepare('SELECT count(*) AS "n" FROM "accountAudit"').first()).toEqual({ n: 0 });
    expect(await changesOf(id)).toEqual(["insert", "update"]);
  });

  it("runs a mutation again on what's there now when its read went stale, a refusal and an answer without writes included", async () => {
    await insert("accountSessions", session("k5", "a"));
    const bump = () => d1.db.prepare('UPDATE "accountSessions" SET "refreshes" = "refreshes" + 1 WHERE "key" = ?').bind("k5").run();
    const seen: unknown[] = [];
    const read = async (tx: Tx) => {
      const found = await tx.first("accountSessions", { index: ["key"], eq: { key: "k5" } });
      seen.push(found?.refreshes);
      if (seen.length === 1) await bump();
      return found!;
    };
    // A write: committed on the second run.
    const patched = await mutation(ctx, async (tx) => {
      await tx.patch("accountSessions", (await read(tx))._id, { label: "x" });
      return "done";
    });
    expect(patched).toBe("done");
    expect(seen).toEqual([0, 1]);
    // An answer without writes.
    seen.length = 0;
    expect(await mutation(ctx, async (tx) => (await read(tx)).refreshes)).toBe(2);
    expect(seen).toEqual([1, 2]);
    // A refusal from what it saw first is asked again, and stands when nothing changed.
    seen.length = 0;
    await expect(
      mutation(ctx, async (tx) => {
        await read(tx);
        throw new PortError({ code: "no", message: "refused" });
      }),
    ).rejects.toThrow("refused");
    expect(seen).toEqual([2, 3]);
  });
});
