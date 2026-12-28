// The library, channels and groups on D1 (D1_REWRITE.md step 3, "library → channels and groups"): every function
// ported (db/ports/library.ts, channels.ts, groups.ts; proved against Convex by scripts/d1/scenarios/library.ts,
// channels.ts and groups.ts, run with bun beside the accounts repo), one call's writes as one transaction whose change log comes with it, a call that lost
// a race run again and never two versions of one number, and the relay answering them from D1 when the backend
// state says d1: Edit's calls, the channel list's follow-up and an admin's internal ones.

import { createLocalJWKSet, exportJWK, generateKeyPair, SignJWT } from "jose";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import { readCutOffsWith, useKeys } from "../../../relay/src/auth";
import type { D1, D1Statement } from "../../../relay/src/db/d1";
import { forwardedFunctions } from "../../../relay/src/db/forwarded";
import { local, type Local } from "../../../relay/src/db/local";
import type { PortCtx } from "../../../relay/src/db/port-kit";
import { answerOf, INTERNAL_PORTS, missingPorts, PORTS } from "../../../relay/src/db/ports";
import { stringify } from "../../../relay/src/db/cjson";
import { encode } from "../../../relay/src/db/ids";
import { insertOf, rowOf, SCHEMA } from "../../../relay/src/db/rows";
import relay, { type Env } from "../../../relay/src/index";
import { mutation } from "../../../relay/src/db/tx";
import { followOf } from "../../../relay/src/live_channels";

let TEACHER = "";
let ADMIN = "";
const TEACHER_SUB = "person-t";
beforeAll(async () => {
  const { privateKey, publicKey } = await generateKeyPair("RS256", { extractable: true });
  useKeys(createLocalJWKSet({ keys: [{ ...(await exportJWK(publicKey)), kid: "t1", alg: "RS256" }] }));
  readCutOffsWith(async () => Response.json({ at: Date.now(), revoked: [] }));
  const sign = (claims: Record<string, unknown>, sub: string) => new SignJWT(claims).setProtectedHeader({ alg: "RS256", kid: "t1" }).setIssuer("https://accounts.spheceo.com").setAudience("edit").setSubject(sub).setIssuedAt().setExpirationTime("1h").sign(privateKey);
  TEACHER = await sign({ perms: ["use", "cloud", "agent.teach"], admin: false, name: "Teacher" }, TEACHER_SUB);
  ADMIN = await sign({ perms: ["use"], admin: true }, "person-a");
  vi.spyOn(console, "log").mockImplementation(() => {});
});
afterAll(() => {
  useKeys(null);
  readCutOffsWith(null);
  vi.restoreAllMocks();
});

const AREA = [
  "edit:listLibrary", "edit:libraryVersions", "edit:libraryVersionsSince", "edit:libraryVersion", "edit:saveLibraryVersion", "edit:setLibraryCurrent", "edit:archiveLibrary",
  "channels:listChannels", "channels:getChannel", "channels:saveChannel", "channels:addPlaceholder", "channels:linkChannel", "channels:setChannel", "channels:archiveChannel",
  "groups:listGroups", "groups:makeGroup", "groups:setGroup", "groups:addChannel", "groups:removeChannel", "groups:archiveGroup", "groups:moveIntoGroup", "groups:followLibrary",
];
const INTERNAL = ["edit:setGlobalSkill", "edit:setSkill", "edit:setLibraryNiches", "edit:clearLibrary", "channels:rekey", "channels:remapKeys"];

/** A fresh D1 with every table's number, as the loader leaves it. */
async function fresh(): Promise<Local> {
  const d1 = await local();
  const names = Object.keys(SCHEMA.tables);
  await d1.db.batch(names.map((name, i) => d1.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, name === "_storage" ? 540 : 10_001 + i)));
  return d1;
}

const ctxOf = (db: D1): PortCtx => ({ db, now: Date.now, random: (n) => crypto.getRandomValues(new Uint8Array(n)), origin: "https://relay.test" });
const count = async (db: D1, sql: string, ...values: unknown[]) => ((await db.prepare(sql).bind(...values).first<{ n: number }>())?.n ?? 0);
const TEACH = { sub: TEACHER_SUB, admin: false, perms: ["use", "agent.teach"] };

describe("the library, channels and groups on D1", () => {
  it("has a port of every function: none of the area is missing, and the internal ones are an admin's alone", () => {
    const missing = missingPorts(forwardedFunctions());
    for (const path of AREA) {
      expect(PORTS.has(path), path).toBe(true);
      expect(missing).not.toContain(path);
    }
    for (const path of INTERNAL) {
      expect(INTERNAL_PORTS.get(path)?.kind, path).toBe("mutation");
      expect(PORTS.has(path), path).toBe(false);
    }
  });

  describe("one call, one transaction", () => {
    let d1: Local;
    beforeEach(async () => {
      d1 = await fresh();
    }, 60_000);
    afterEach(() => d1?.dispose());

    it("checks the complete shape before a query or write and leaves the caller's input alone", async () => {
      const ctx = ctxOf(d1.db);
      const invalid = [
        ["channels:listChannels", "query", { archived: "false" }, ".archived"],
        ["groups:setGroup", "mutation", { key: "g", lanes: { edit: false } }, ".lanes.edit"],
        ["edit:saveLibraryVersion", "mutation", { key: "k", name: "x", files: [{ path: "a", sha256: "s", size: null }] }, ".files[0].size"],
        ["edit:listLibrary", "query", { caller: { ...TEACH, perms: [true] } }, ".caller.perms[0]"],
        ["channels:getChannel", "query", { key: "c", toString: "extra" }, ".toString"],
        ["channels:getChannel", "query", { key: "c", ["__proto__"]: "extra" }, ".__proto__"],
      ] as const;
      for (const [path, kind, fields, where] of invalid) {
        const raw = Object.freeze({ token: "ignored", ...fields });
        const reply = await answerOf(path, kind, ctx, raw);
        expect(reply).toMatchObject({ status: "error", errorMessage: expect.stringContaining("Path: " + where + " ") });
      }
      expect(await count(d1.db, 'SELECT count(*) AS n FROM "_changes"')).toBe(0);
      const valid = Object.freeze({ token: "ignored", archived: false, caller: TEACH });
      expect(await answerOf("channels:listChannels", "query", ctx, valid)).toMatchObject({ status: "success", value: [] });
    });

    it("writes a channel, its adder's grant and the grant's audit in one batch, the change log's entries in it", async () => {
      const people = (await d1.db.prepare('SELECT "number" FROM "_tables" WHERE "name" = ?').bind("accountPeople").first<{ number: number }>())!.number;
      const id = encode(people, new Uint8Array(16).fill(7));
      const person = { _id: id, _creationTime: 1, email: "t@example.com", emailKey: "t@example.com", name: "t", image: null, googleSub: null, perms: ["edit:agent.teach", "edit:use"], epoch: 0, addedAt: 0, addedBy: null, lastSignInAt: null, apps: {} };
      const { row } = rowOf("accountPeople", stringify(person));
      const { sql, values } = insertOf("accountPeople", row);
      await d1.db.prepare(sql).bind(...values).run();
      const before = await count(d1.db, 'SELECT max("seq") AS n FROM "_changes"');
      const answer = (await answerOf("channels:addPlaceholder", "mutation", ctxOf(d1.db), { title: "Kilo", caller: { ...TEACH, sub: id } })) as { status: string; value: { key: string } };
      expect(answer.status).toBe("success");
      const log = (await d1.db.prepare('SELECT "seq", "tbl", "op" FROM "_changes" WHERE "seq" > ? ORDER BY "seq"').bind(before).all<{ seq: number; tbl: string; op: string }>()).results;
      expect(log.map((entry) => `${entry.tbl} ${entry.op}`)).toEqual(["channels insert", "accountPeople update", "accountAudit insert"]);
      expect(log.map((entry) => entry.seq)).toEqual([before + 1, before + 2, before + 3]);
      const perms = JSON.parse((await d1.db.prepare('SELECT "perms" FROM "accountPeople" WHERE "_id" = ?').bind(id).first<{ perms: string }>())!.perms) as string[];
      expect(perms).toContain(`edit:channel.${answer.value.key}`);
      // A refusal writes nothing, its log neither.
      const refused = await answerOf("channels:setChannel", "mutation", ctxOf(d1.db), { key: answer.value.key, label: "x".repeat(61), caller: { ...TEACH, sub: id } });
      expect(refused).toMatchObject({ status: "error", errorData: { code: "invalid" } });
      const retired = await answerOf("channels:setChannel", "mutation", ctxOf(d1.db), { key: answer.value.key, style: "shorts", caller: { ...TEACH, sub: id } });
      expect(retired).toMatchObject({ status: "error", errorMessage: expect.stringMatching(/^ArgumentValidationError:.*\.style/u) });
      expect(await count(d1.db, 'SELECT max("seq") AS n FROM "_changes"')).toBe(before + 3);
    });

    it("replaces a document without keeping old fields or references to caller data", async () => {
      const table = "editLibraryVersions";
      const key = "skill:saved";
      const by = { sub: "t", name: "Taylor" };
      const version = { key, n: 1, text: "Hello", at: 1, by };
      const saved = await mutation(ctxOf(d1.db), async (tx) => {
        const id = await tx.insert(table, { ...version, reason: "draft" });
        const start = await tx.get(table, id);
        await tx.replace(table, id, version);
        by.name = "Changed later";
        const current = await tx.unique(table, { index: "by_key_n", eq: { key, n: 1 } });
        expect(current?._creationTime).toBe(start?._creationTime);
        expect(current).not.toHaveProperty("reason");
        expect(current?.by).toEqual({ sub: "t", name: "Taylor" });
        expect(await tx.get("editLibrary", id)).toBeNull();
        return current;
      });
      expect(await mutation(ctxOf(d1.db), (tx) => tx.get(table, saved!._id))).toEqual(saved);
    });

    it("rechecks a missing library version before refusing to use one that just arrived", async () => {
      const key = "skill:just-arrived";
      const db = d1.db;
      let delivered = false;
      const racing: D1 = {
        prepare: (sql) => db.prepare(sql),
        exec: (sql) => db.exec(sql),
        batch: (async (statements: D1Statement[]) => {
          const rows = await db.batch(statements);
          if (!delivered) {
            delivered = true;
            const other = await answerOf("edit:saveLibraryVersion", "mutation", ctxOf(db), {
              key, name: "just-arrived", text: "Keep the best take.", caller: TEACH,
            });
            expect(other.status).toBe("success");
          }
          return rows;
        }) as D1["batch"],
      };
      const answer = await answerOf("edit:setLibraryCurrent", "mutation", ctxOf(racing), { key, n: 1, caller: TEACH });
      expect(delivered).toBe(true);
      expect(answer).toEqual({ status: "success", value: { key, current: 1 } });
      expect(await count(db, 'SELECT count(*) AS n FROM "editLibraryVersions" WHERE "key" = ?', key)).toBe(1);
    });

    /** Whether a batch is a transaction's commit (its reads are SELECT batches of their own now). */
    const writing = (statements: D1Statement[]) => statements.some((one) => !/^\s*select/iu.test(String((one as unknown as { statement?: unknown }).statement ?? "")));

    /** `db` with someone else's call made between this call's reads and its commit, `times` times. */
    const racing = (db: D1, times: number, other: () => Promise<unknown>): D1 => {
      let left = times;
      return {
        prepare: (sql) => db.prepare(sql),
        exec: (sql) => db.exec(sql),
        batch: (async (statements: D1Statement[]) => {
          if (writing(statements) && left-- > 0) await other();
          return db.batch(statements);
        }) as D1["batch"],
      };
    };

    it("runs a call that lost a race again on what's there now: two saves of one item are versions 1 and 2, never two 1s", async () => {
      const save = (db: D1, text: string) => answerOf("edit:saveLibraryVersion", "mutation", ctxOf(db), { key: "skill:race", name: "race", text, caller: TEACH });
      const first = await save(racing(d1.db, 1, () => save(d1.db, "theirs")), "mine");
      expect(first).toEqual({ status: "success", value: { key: "skill:race", n: 2, current: 2, made: true } });
      const versions = (await d1.db.prepare('SELECT "n", "text" FROM "editLibraryVersions" WHERE "key" = ? ORDER BY "n"').bind("skill:race").all<{ n: number; text: string }>()).results;
      expect(versions).toEqual([{ n: 1, text: "theirs" }, { n: 2, text: "mine" }]);
      expect(await d1.db.prepare('SELECT "latest", "current" FROM "editLibrary" WHERE "key" = ?').bind("skill:race").first()).toEqual({ latest: 2, current: 2 });
      // With `latest`, the one behind is refused as a conflict once it sees the other's, as on Convex.
      const behind = await answerOf("edit:saveLibraryVersion", "mutation", ctxOf(racing(d1.db, 1, () => save(d1.db, "theirs again"))), { key: "skill:race", name: "race", text: "mine again", latest: 2, caller: TEACH });
      expect(behind).toMatchObject({ status: "error", errorData: { code: "conflict" } });
      expect(await count(d1.db, 'SELECT count(*) AS n FROM "editLibraryVersions" WHERE "key" = ?', "skill:race")).toBe(3);
    });

    it("runs a call again only when what it read was written: a write elsewhere (a lock renewed) never costs it a run", async () => {
      const seen = (await d1.db.prepare('SELECT "number" FROM "_tables" WHERE "name" = ?').bind("editSeen").first<{ number: number }>())!.number;
      let n = 0;
      const elsewhere = async () => {
        const row = { _id: encode(seen, new Uint8Array(16).fill(++n)), _creationTime: n, sub: "someone", key: `edit:p${n}`, at: n };
        const { row: values } = rowOf("editSeen", stringify(row));
        const { sql, values: bound } = insertOf("editSeen", values);
        await d1.db.prepare(sql).bind(...bound).run();
      };
      let batches = 0;
      const counting: D1 = { prepare: (sql) => d1.db.prepare(sql), exec: (sql) => d1.db.exec(sql), batch: (async (statements: D1Statement[]) => ((batches += writing(statements) ? 1 : 0), d1.db.batch(statements))) as D1["batch"] };
      const answer = await answerOf("edit:saveLibraryVersion", "mutation", ctxOf(racing(counting, 1, elsewhere)), { key: "skill:calm", name: "calm", text: "Breathe.", caller: TEACH });
      expect(answer).toEqual({ status: "success", value: { key: "skill:calm", n: 1, current: 1, made: true } });
      expect(batches).toBe(1);
      expect(n).toBe(1);
    });

    it("doesn't run a save again for another library item written beside it: only the rows it read count (#117)", async () => {
      const save = (db: D1, key: string, text: string) => answerOf("edit:saveLibraryVersion", "mutation", ctxOf(db), { key, name: key.slice(key.indexOf(":") + 1), text, caller: TEACH });
      let commits = 0;
      const counting: D1 = { prepare: (sql) => d1.db.prepare(sql), exec: (sql) => d1.db.exec(sql), batch: (async (statements: D1Statement[]) => ((commits += writing(statements) ? 1 : 0), d1.db.batch(statements))) as D1["batch"] };
      const answer = await save(racing(counting, 1, () => save(d1.db, "skill:beside-it", "theirs")), "skill:side-by-side", "mine");
      expect(answer).toEqual({ status: "success", value: { key: "skill:side-by-side", n: 1, current: 1, made: true } });
      expect(commits).toBe(1);
      expect(await count(d1.db, 'SELECT count(*) AS n FROM "editLibrary" WHERE "key" IN (?, ?)', "skill:beside-it", "skill:side-by-side")).toBe(2);
    });

    it("keeps one time for the whole of a call, as Convex stops its clock: a channel, its grant's audit and its creation alike", async () => {
      const people = (await d1.db.prepare('SELECT "number" FROM "_tables" WHERE "name" = ?').bind("accountPeople").first<{ number: number }>())!.number;
      const id = encode(people, new Uint8Array(16).fill(9));
      const { row } = rowOf("accountPeople", stringify({ _id: id, _creationTime: 1, email: "c@example.com", emailKey: "c@example.com", name: "c", image: null, googleSub: null, perms: ["edit:agent.teach", "edit:use"], epoch: 0, addedAt: 0, addedBy: null, lastSignInAt: null, apps: {} }));
      const { sql, values } = insertOf("accountPeople", row);
      await d1.db.prepare(sql).bind(...values).run();
      let clock = 5_000_000;
      const ticking: PortCtx = { ...ctxOf(d1.db), now: () => (clock += 7) };
      const answer = (await answerOf("channels:addPlaceholder", "mutation", ticking, { title: "Mike", caller: { ...TEACH, sub: id } })) as { value: { at: number } };
      const channel = (await d1.db.prepare('SELECT "_creationTime" AS created, "at" FROM "channels"').first<{ created: number; at: number }>())!;
      const audit = (await d1.db.prepare('SELECT "_creationTime" AS created, "at" FROM "accountAudit"').first<{ created: number; at: number }>())!;
      expect(answer.value.at).toBe(channel.at);
      expect([channel.created, audit.at]).toEqual([channel.at, channel.at]);
      expect(audit.created).toBeCloseTo(channel.at + 0.001, 6);
    });

    it("resets the library in a few statements, every row's delete in the change log", async () => {
      const number = async (name: string) => (await d1.db.prepare('SELECT "number" FROM "_tables" WHERE "name" = ?').bind(name).first<{ number: number }>())!.number;
      const [items, versions] = [await number("editLibrary"), await number("editLibraryVersions")];
      const rows: D1Statement[] = [];
      let made = 0;
      const put = (table: string, tableNumber: number, fields: Record<string, unknown>) => {
        const { row } = rowOf(table, stringify({ _id: encode(tableNumber, new Uint8Array(16).fill(0).map((_, i) => (i < 4 ? (made >> (8 * i)) & 0xff : 1))), _creationTime: ++made, ...fields }));
        const { sql, values } = insertOf(table, row);
        rows.push(d1.db.prepare(sql).bind(...values));
      };
      for (const name of ["a", "b"]) {
        put("editLibrary", items, { key: `skill:${name}`, kind: "skill", name, current: 1, latest: 120, at: 1, by: { sub: "", name: "Edit" } });
        for (let n = 1; n <= 120; n++) put("editLibraryVersions", versions, { key: `skill:${name}`, n, text: "x", at: 1, by: { sub: "", name: "Edit" } });
      }
      await d1.db.batch(rows);
      const before = await count(d1.db, 'SELECT max("seq") AS n FROM "_changes"');
      let sent = 0;
      const counting: D1 = { prepare: (sql) => d1.db.prepare(sql), exec: (sql) => d1.db.exec(sql), batch: (async (statements: D1Statement[]) => ((sent += writing(statements) ? statements.length : 0), d1.db.batch(statements))) as D1["batch"] };
      expect(await answerOf("edit:clearLibrary", "mutation", ctxOf(counting), {}, { internal: true })).toEqual({ status: "success", value: { removed: 2 } });
      expect(sent).toBeLessThanOrEqual(3 + 3 + 1);
      expect(await count(d1.db, 'SELECT count(*) AS n FROM "editLibraryVersions"')).toBe(0);
      expect(await count(d1.db, 'SELECT count(*) AS n FROM "_changes" WHERE "seq" > ? AND "op" = ?', before, "delete")).toBe(242);
    });

    it("writes nothing of a call that keeps losing, and says so", async () => {
      const save = (db: D1, text: string) => answerOf("edit:saveLibraryVersion", "mutation", ctxOf(db), { key: "skill:busy", name: "busy", text, caller: TEACH });
      let n = 0;
      await expect(save(racing(d1.db, 100, () => save(d1.db, `theirs ${++n}`)), "mine")).rejects.toThrow(/stale_read/);
      const texts = (await d1.db.prepare('SELECT "text" FROM "editLibraryVersions" WHERE "key" = ? ORDER BY "n"').bind("skill:busy").all<{ text: string }>()).results.map((row) => row.text);
      expect(texts).not.toContain("mine");
      expect(texts).toHaveLength(n);
    });

    it("moves a group's teaching all at once: made, then folded and emptied, every version with its item", async () => {
      const ctx = ctxOf(d1.db);
      const add = async (title: string) => ((await answerOf("channels:addPlaceholder", "mutation", ctx, { title, caller: { sub: "", admin: true, perms: [] } })) as { value: { key: string } }).value.key;
      const [a, b] = [await add("Alpha"), await add("Beta")];
      for (const n of [1, 2]) await answerOf("edit:saveLibraryVersion", "mutation", ctx, { key: `skill:@${a}--edit/pacing`, name: "pacing", text: `v${n}`, caller: { sub: "", admin: true, perms: [] } });
      const made = (await answerOf("groups:makeGroup", "mutation", ctx, { channels: [a, b], from: a, caller: { sub: "", admin: true, perms: [] } })) as { value: { key: string } };
      const group = made.value.key;
      expect(await count(d1.db, 'SELECT count(*) AS n FROM "editLibraryVersions" WHERE "key" = ?', `skill:@${group}--edit/pacing`)).toBe(2);
      expect(await count(d1.db, 'SELECT count(*) AS n FROM "editLibraryVersions" WHERE "key" LIKE ?', `%${a}--%`)).toBe(0);
      const archived = await answerOf("groups:archiveGroup", "mutation", ctx, { key: group, caller: { sub: "", admin: true, perms: [] } });
      expect(archived).toEqual({ status: "success", value: { key: group, archived: true } });
      expect(await count(d1.db, 'SELECT count(*) AS n FROM "channels" WHERE "group" IS NOT NULL')).toBe(0);
      for (const key of [a, b]) expect(await count(d1.db, 'SELECT count(*) AS n FROM "editLibrary" WHERE "key" = ?', `skill:@${key}--edit/pacing`)).toBe(1);
    });
  });
});

describe("the relay on D1 for the library, channels and groups", () => {
  let d1: Local;
  beforeAll(async () => {
    d1 = await fresh();
  }, 60_000);
  afterAll(() => d1?.dispose());
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  const withState = async (_state?: string, extra: Record<string, unknown> = {}) =>
    ({ R2_ACCOUNT_ID: "account", R2_ACCESS_KEY_ID: "AKID", R2_SECRET_ACCESS_KEY: "SECRET", R2_BUCKET: "bucket", DB: d1.db, ...extra }) as unknown as Env;
  const post = (env: Env, path: string, body: unknown, token: string) => relay.fetch(new Request(`https://relay.test${path}`, { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${token}` }, body: JSON.stringify(body) }), env);

  it("answers Edit's library, channel and group calls from D1, who saved them from the token, and never calls Convex", async () => {
    const upstream = vi.fn();
    vi.stubGlobal("fetch", upstream);
    const env = await withState("d1");
    const saved = (await (await post(env, "/v1/cloud/convex", { kind: "mutation", path: "edit:saveLibraryVersion", args: { key: "skill:hooks", name: "hooks", text: "Open cold.", actor: { sub: "someone-else", name: "Not me" } } }, TEACHER)).json()) as { status: string; value: unknown };
    expect(saved).toEqual({ status: "success", value: { key: "skill:hooks", n: 1, current: 1, made: true } });
    const version = (await (await post(env, "/v1/cloud/convex", { kind: "query", path: "edit:libraryVersion", args: { key: "skill:hooks" } }, TEACHER)).json()) as { value: { version: { by: { sub: string } } } };
    expect(version.value.version.by.sub).toBe(TEACHER_SUB);
    const placeholder = (await (await post(env, "/v1/cloud/convex", { kind: "mutation", path: "channels:addPlaceholder", args: { title: "Lima" } }, ADMIN)).json()) as { value: { key: string; title: string } };
    expect(placeholder.value.title).toBe("Lima");
    // The teacher's token doesn't carry it, nor an accounts row here: the list leaves it out, as Convex does.
    expect(await (await post(env, "/v1/cloud/convex", { kind: "query", path: "channels:listChannels", args: {} }, TEACHER)).json()).toEqual({ status: "success", value: [] });
    const all = (await (await post(env, "/v1/cloud/convex", { kind: "query", path: "channels:listChannels", args: {} }, ADMIN)).json()) as { value: { key: string }[] };
    expect(all.value.map((one) => one.key)).toEqual([placeholder.value.key]);
    // A channel not theirs is refused as Convex refuses it, with its reason.
    const refused = (await (await post(env, "/v1/cloud/convex", { kind: "mutation", path: "channels:setChannel", args: { key: placeholder.value.key, compilation: true } }, TEACHER)).json()) as { status: string; errorData?: unknown };
    expect(refused.status).toBe("error");
    expect(refused.errorData).toBeDefined();
    expect(await (await post(env, "/v1/cloud/convex", { kind: "query", path: "groups:listGroups", args: {} }, ADMIN)).json()).toEqual({ status: "success", value: [] });
    expect(upstream).not.toHaveBeenCalled();
  });

  it("reads a channel's Trello board for its ideas from D1 too, not from Convex", async () => {
    const upstream = vi.fn();
    vi.stubGlobal("fetch", upstream);
    const env = await withState("d1");
    const added = (await (await post(env, "/v1/cloud/convex", { kind: "mutation", path: "channels:addPlaceholder", args: { title: "Papa" } }, ADMIN)).json()) as { value: { key: string } };
    const board = { boardId: "a".repeat(24), name: "Papa's board", url: "https://trello.com/b/papa", lanes: [{ id: "b".repeat(24), name: "Ideas" }] };
    const set = (await (await post(env, "/v1/cloud/convex", { kind: "mutation", path: "channels:setChannel", args: { key: added.value.key, trello: board } }, ADMIN)).json()) as { status: string };
    expect(set.status).toBe("success");
    const answer = await relay.fetch(new Request(`https://relay.test/v1/ideas/trello/channel?channel=${added.value.key}`, { headers: { authorization: `Bearer ${ADMIN}` } }), env);
    expect(answer.status).toBe(200);
    expect(((await answer.json()) as { board: { id?: string; name?: string } | null }).board).toMatchObject({ name: "Papa's board" });
    expect(upstream).not.toHaveBeenCalled();
  });

  it("runs an internal function for an admin only", async () => {
    const upstream = vi.fn();
    vi.stubGlobal("fetch", upstream);
    const env = await withState("d1");
    expect((await post(env, "/v1/admin/run", { path: "edit:clearLibrary", args: {} }, TEACHER)).status).toBe(403);
    expect((await post(env, "/v1/admin/run", { path: "edit:saveLibraryVersion", args: {} }, ADMIN)).status).toBe(400);
    expect(await (await post(env, "/v1/admin/run", { path: "edit:setGlobalSkill", args: { text: "Be brief." } }, ADMIN)).json()).toEqual({ status: "success", value: { n: 1 } });
    expect(await (await post(env, "/v1/admin/run", { path: "edit:setGlobalSkill", args: {} }, ADMIN)).json()).toMatchObject({ status: "error", errorMessage: expect.stringMatching(/^ArgumentValidationError/) });
    const cleared = (await (await post(env, "/v1/admin/run", { path: "edit:clearLibrary", args: {} }, ADMIN)).json()) as { value: { removed: number } };
    expect(cleared.value.removed).toBeGreaterThan(0);
    // Edit can't reach them through its own route.
    expect((await post(env, "/v1/cloud/convex", { kind: "mutation", path: "edit:clearLibrary", args: {} }, ADMIN)).status).toBe(403);
    expect(upstream).not.toHaveBeenCalled();
  });

  it("follows a group change made on the live relay in this relay's own D1 library", async () => {
    const env = await withState("d1", { CHANNELS_UPSTREAM: "https://live.relay", LIVE_RELAY: { fetch: async () => Response.json({ status: "success", value: { key: "gr-1234567890", lanes: {}, channels: [], at: 1, by: null } }) } });
    const upstream = vi.fn();
    vi.stubGlobal("fetch", upstream);
    await answerOf("edit:saveLibraryVersion", "mutation", ctxOf(d1.db), { key: "skill:@ch-0123456789--edit/pacing", name: "pacing", text: "Cut fast." });
    expect(followOf("groups:makeGroup", { from: "ch-0123456789" }, { key: "gr-1234567890" }, [])).toEqual({ moves: [{ from: "ch-0123456789", to: "gr-1234567890" }] });
    const answer = await post(env, "/v1/cloud/convex", { kind: "mutation", path: "groups:makeGroup", args: { channels: ["ch-0123456789", "ch-0123456788"], from: "ch-0123456789" } }, ADMIN);
    expect(answer.status).toBe(200);
    expect(await count(d1.db, 'SELECT count(*) AS n FROM "editLibrary" WHERE "key" = ?', "skill:@gr-1234567890--edit/pacing")).toBe(1);
    expect(await count(d1.db, 'SELECT count(*) AS n FROM "editLibrary" WHERE "key" = ?', "skill:@ch-0123456789--edit/pacing")).toBe(0);
    expect(upstream).not.toHaveBeenCalled();
  });
});
