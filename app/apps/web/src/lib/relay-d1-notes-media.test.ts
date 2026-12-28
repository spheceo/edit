// The move off Convex, step 3's notes, Later, footage and cleanup area on D1 (D1_REWRITE.md): what the scenarios
// (scripts/d1/scenarios/, run against Convex and D1 by `bun scripts/d1/scenarios/run.ts`) can't show. Writes that
// meet another write between their reads and their batch (each guard refuses the batch, and the port plans again as
// Convex's OCC would run it again), the upload sweep's own rules on D1, the footage plan still accounts' own, and the
// relay by backend state: its jobs and routes on D1's ports, R2 emptied before a cleanup row is settled, nothing run
// while frozen, Convex as before otherwise.

import { createLocalJWKSet, exportJWK, generateKeyPair, SignJWT } from "jose";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { readCutOffsWith, useKeys } from "../../../relay/src/auth";
import { d1Backend } from "../../../relay/src/backend/d1";
import { emptyCleanups, sweepStorage, sweepUploads } from "../../../relay/src/cloud";
import { gather, SWEEP_ON } from "../../../relay/src/r2_sweep";
import { bodyKey, ORPHAN_MS, sweepBodies } from "../../../relay/src/db/bodies";
import { stringify } from "../../../relay/src/db/cjson";
import type { D1 } from "../../../relay/src/db/d1";
import { encode } from "../../../relay/src/db/ids";
import { local, type Local } from "../../../relay/src/db/local";
import type { Effect, FileStore, PortCaller, PortCtx } from "../../../relay/src/db/port-kit";
import { answerOf } from "../../../relay/src/db/ports";
import { insertOf, rowOf, SCHEMA, type Sql } from "../../../relay/src/db/rows";
import relay, { type Env } from "../../../relay/src/index";

let ADMIN_TOKEN = "";
beforeAll(async () => {
  const { privateKey, publicKey } = await generateKeyPair("RS256", { extractable: true });
  useKeys(createLocalJWKSet({ keys: [{ ...(await exportJWK(publicKey)), kid: "t1", alg: "RS256" }] }));
  readCutOffsWith(async () => Response.json({ at: Date.now(), revoked: [] }));
  ADMIN_TOKEN = await new SignJWT({ perms: ["use"], admin: true, name: "Admin" }).setProtectedHeader({ alg: "RS256", kid: "t1" }).setIssuer("https://accounts.spheceo.com").setAudience("edit").setSubject("person-a").setIssuedAt().setExpirationTime("1h").sign(privateKey);
  vi.spyOn(console, "log").mockImplementation(() => {});
  vi.spyOn(console, "error").mockImplementation(() => {});
});
afterAll(() => {
  useKeys(null);
  readCutOffsWith(null);
  vi.restoreAllMocks();
});

const NOW = 1_800_000_000_000;
const DAY = 86_400_000;
const EDITOR: PortCaller = { sub: "person-s", admin: false, perms: ["use", "cloud", "edit.bodycam"] };

/** Table numbers as the scenario runner gives them. */
const NUMBERS = new Map(Object.keys(SCHEMA.tables).map((name, i) => [name, name === "_storage" ? 540 : 10_001 + i]));

async function fresh(): Promise<Local> {
  const d1 = await local();
  await d1.db.batch([...NUMBERS].map(([name, number]) => d1.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, number)));
  return d1;
}

/** A row as Convex would have it (`fields` in Convex-JSON's terms), plus D1's own columns (`extra`); its id. */
async function put(db: D1, table: string, fields: Record<string, unknown>, at = NOW, extra: Record<string, Sql> = {}): Promise<string> {
  const id = encode(NUMBERS.get(table)!, crypto.getRandomValues(new Uint8Array(16)));
  const { row, problems } = rowOf(table, stringify({ _id: id, _creationTime: at, ...fields }));
  if (problems.length > 0) throw new Error(`${table}: ${problems.join(", ")}`);
  const { sql, values } = insertOf(table, { ...row, ...(table === "_storage" ? { key: bodyKey(id) } : {}), ...extra });
  await db.prepare(sql).bind(...values).run();
  return id;
}

const ctxOn = (db: D1, extra: Partial<PortCtx> = {}): PortCtx => ({ db, now: () => NOW, random: (n) => crypto.getRandomValues(new Uint8Array(n)), origin: "https://relay.test", ...extra });

/** `db`, with `before` run once just ahead of its `at`th batch: another write landing between a port's reads and its write. */
function racing(db: D1, before: () => Promise<unknown>, at = 1): D1 {
  let batches = 0;
  return {
    prepare: (sql) => db.prepare(sql),
    exec: (sql) => db.exec(sql),
    async batch(statements) {
      if (++batches === at) await before();
      return db.batch(statements);
    },
  };
}

const call = async (ctx: PortCtx, kind: string, path: string, args: Record<string, unknown>, internal = false) => answerOf(path, kind, ctx, args, { internal });
const valueOf = async (ctx: PortCtx, kind: string, path: string, args: Record<string, unknown>, internal = false) => {
  const answer = await call(ctx, kind, path, args, internal);
  if (answer.status !== "success") throw new Error(`${path}: ${String(answer.errorMessage)}`);
  return answer.value as Record<string, unknown>;
};

describe("D1's ports, as Convex runs them", () => {
  it("rejects extra fields in callers and arguments before a note can be written", async () => {
    const d1 = await fresh();
    try {
      const ctx = ctxOn(d1.db);
      const note = { projectId: "p-invalid", text: "Cut here", frame: 1, fps: 30, caller: EDITOR };
      for (const extra of [{ toString: true }, { caller: { ...EDITOR, constructor: {} } }, { token: "unused" }, { caller: { ...EDITOR, perms: [true] } }]) {
        const args = { ...note, ...extra };
        expect(await call(ctx, "mutation", "edit:addNote", args)).toEqual({
          status: "error",
          errorMessage: `ArgumentValidationError: Value does not match validator: ${JSON.stringify(Object.keys(args).sort())}`,
        });
      }
      expect(await valueOf(ctx, "query", "edit:listNotes", { projectId: note.projectId, caller: EDITOR })).toEqual([]);
    } finally {
      await d1.dispose();
    }
  }, 60_000);

  it("protects references on later review pages and beyond the old 8,000 library row limit", async () => {
    const d1 = await fresh();
    try {
      await d1.db.prepare(`WITH RECURSIVE items(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM items WHERE i < 8001)
        INSERT INTO "editLibraryVersions" ("_id", "_creationTime", "key", "n", "text", "at", "by")
        SELECT 'v'||i, 1, 'skill:guide', i, CASE WHEN i=8001 THEN 'drive:lateLibraryFile' ELSE 'text' END, 1, '{"sub":"","name":"Edit"}' FROM items`).run();
      const state = await valueOf(ctxOn(d1.db), "query", "footage:state", {}, true);
      expect(state.held).toContainEqual(["drive:lateLibraryFile", "a library version"]);
      await d1.db.prepare(`WITH RECURSIVE items(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM items WHERE i < 26)
        INSERT INTO "reviewVersions" ("_id", "_creationTime", "reviewId", "n", "kind", "key", "meta", "createdBy", "createdAt")
        SELECT 'r'||i, 1, 'review', i, 'video', 'edit/reviews/r/v'||i, json_object('clipKey','edit/reviews/r/clip'||i), '{}', 1 FROM items`).run();
      const scan = await gather({
        rows: async (sql) => (await d1.db.prepare(sql).all()).results,
        text: async () => null,
        objects: async () => [],
      }, NOW);
      expect(scan.others.has("drive:lateLibraryFile")).toBe(true);
      expect(scan.versions).toHaveLength(26);
      expect(scan.versions.at(-1)?.keys).toContain("edit/reviews/r/clip26");
    } finally {
      await d1.dispose();
    }
  }, 60_000);

  it("refuse an internal function unless the relay itself asks, as Convex's HTTP API does", async () => {
    const d1 = await fresh();
    try {
      const ctx = ctxOn(d1.db, { files: { text: async () => null, delete: async () => {}, url: async (key) => key } });
      for (const [kind, path] of [["mutation", "edit:sweepUploads"], ["mutation", "footage:clear"], ["query", "footage:state"], ["query", "footage:registry"], ["action", "footageSweep:run"], ["action", "footage:archiveScripts"]]) {
        expect(await call(ctx, kind!, path!, {})).toEqual({ status: "error", errorMessage: `Could not find public function for '${path}'.` });
      }
      // The public and internal names share the sweep, with separate access.
      expect(await call(ctx, "action", "footage:sweep", {})).toMatchObject({ errorMessage: expect.stringMatching(/^ArgumentValidationError/) });
      expect(await call(ctx, "action", "footageSweep:run", {}, true)).toMatchObject({ errorMessage: expect.stringMatching(/^ArgumentValidationError/) });
      expect(await call(ctx, "mutation", "edit:sweepUploads", {}, true)).toEqual({ status: "success", value: { removed: 0 } });
    } finally {
      await d1.dispose();
    }
  }, 60_000);
});

describe("a write meeting another between its reads and its batch", () => {
  let d1: Local;
  beforeAll(async () => {
    d1 = await fresh();
  }, 60_000);
  afterAll(() => d1?.dispose());

  it("putMedia: a source registered meanwhile is updated, never registered twice", async () => {
    const source = "drive:race0001";
    const other = () => valueOf(ctxOn(d1.db), "mutation", "edit:putMedia", { source, name: "First.mp4", originalKey: "edit/originals/drive/race0001.mp4", size: 10, caller: EDITOR });
    const value = await valueOf(ctxOn(racing(d1.db, other)), "mutation", "edit:putMedia", { source, name: "Second.mp4", originalKey: "edit/originals/drive/race0001.mp4", size: 20, caller: EDITOR });
    const rows = (await d1.db.prepare('SELECT "name", "size" FROM "editMedia" WHERE "source" = ?').bind(source).all<{ name: string; size: number }>()).results;
    expect(rows).toEqual([{ name: "Second.mp4", size: 20 }]);
    expect(value).toMatchObject({ source, name: "Second.mp4", size: 20 });
  });

  it("editNote: a note sent to the agent meanwhile is refused, not changed", async () => {
    const projectId = "p-race-notes";
    const note = await valueOf(ctxOn(d1.db), "mutation", "edit:addNote", { projectId, text: "Tighten this", frame: 10, fps: 30, caller: EDITOR });
    const send = () => valueOf(ctxOn(d1.db), "mutation", "edit:sendNotes", { projectId, caller: EDITOR });
    const answer = await call(ctxOn(racing(d1.db, send)), "mutation", "edit:editNote", { projectId, id: note.id, text: "Changed", caller: EDITOR });
    expect(answer).toMatchObject({ status: "error", errorData: { code: "invalid", message: "Only a queued note can be changed: the agent has it." } });
    expect(await d1.db.prepare('SELECT "text", "status" FROM "editNotes" WHERE "_id" = ?').bind(note.id).first()).toEqual({ text: "Tighten this", status: "sent" });
  });

  it("removeNote: a note changed meanwhile is removed as it is now (planned again)", async () => {
    const projectId = "p-race-remove";
    const note = await valueOf(ctxOn(d1.db), "mutation", "edit:addNote", { projectId, text: "Cut here", frame: 1, fps: 30, caller: EDITOR });
    const edit = () => valueOf(ctxOn(d1.db), "mutation", "edit:editNote", { projectId, id: note.id, text: "Cut there", caller: EDITOR });
    expect(await valueOf(ctxOn(racing(d1.db, edit)), "mutation", "edit:removeNote", { projectId, id: note.id, caller: EDITOR })).toEqual({ removed: true });
    expect(await d1.db.prepare('SELECT 1 FROM "editNotes" WHERE "_id" = ?').bind(note.id).first()).toBeNull();
  });

  it("cleanup:settle: two failures settled at once count two attempts", async () => {
    const id = await valueOf(ctxOn(d1.db), "mutation", "cleanup:enqueue", { kind: "r2", target: "edit/reviews/race/v1/video.mp4" });
    const first = () => valueOf(ctxOn(d1.db), "mutation", "cleanup:settle", { id, error: "first" });
    await valueOf(ctxOn(racing(d1.db, first)), "mutation", "cleanup:settle", { id, error: "second" });
    expect(await d1.db.prepare('SELECT "attempts", "lastError", "nextAt" FROM "cleanup" WHERE "_id" = ?').bind(id).first()).toEqual({ attempts: 2, lastError: "second", nextAt: NOW + 30 * 60_000 });
  });

  it("separates genuine opens and work from listing, seen marks and even rejected or renewed leases", async () => {
    const projectId = "p-measured";
    const key = `edit:${projectId}`;
    const caller = { sub: "user", admin: true, perms: ["use"] };
    const ctx = ctxOn(d1.db);
    const before = NOW - 30 * DAY;
    await put(d1.db, "editProjects", { projectId, name: projectId, rev: 1, body: await put(d1.db, "_storage", { sha256: "x", size: 2n, contentType: "application/json", internalId: "i-measured" }), bodySize: 2, updatedAt: before, openedAt: before, updatedBy: "Mac", summary: {} });
    const activity = () => d1.db.prepare('SELECT "openedAt", "workedAt" FROM "_activity" WHERE "key" = ?').bind(key).first();
    expect(await valueOf(ctx, "query", "edit:listProjects", { caller })).toContainEqual(expect.objectContaining({ projectId, openedAt: null }));
    await valueOf(ctx, "mutation", "edit:markSeen", { caller, key, at: NOW });
    const lease = await valueOf(ctx, "mutation", "edit:acquireLock", { caller, projectId, holder: "mac" });
    await valueOf(ctx, "mutation", "edit:renewLock", { caller, projectId, lockToken: lease.token });
    expect(await valueOf(ctx, "mutation", "edit:acquireLock", { caller, projectId, holder: "other" })).toMatchObject({ acquired: false });
    expect(await activity()).toBeNull();
    expect(await d1.db.prepare('SELECT "openedAt" FROM "editProjects" WHERE "projectId" = ?').bind(projectId).first()).toEqual({ openedAt: before });
    const mark = (event: string, at: number) => valueOf(ctx, "mutation", "edit:markActivity", { caller, key, event, at });
    expect(await mark("open", NOW - 100)).toEqual({ recorded: true });
    expect(await mark("open", NOW - 200)).toEqual({ recorded: false });
    await mark("work", NOW + DAY);
    expect(await activity()).toEqual({ openedAt: NOW - 100, workedAt: NOW });
    expect(await valueOf(ctx, "query", "edit:listProjects", { caller })).toContainEqual(expect.objectContaining({ projectId, openedAt: NOW - 100 }));
    expect(await valueOf(ctx, "query", "edit:getProject", { projectId, caller })).toMatchObject({ openedAt: NOW - 100 });
    const state = await valueOf(ctx, "query", "footage:state", {}, true);
    expect(state.projects).toContainEqual(expect.objectContaining({ projectId, activityAt: NOW }));
    // A project whose first cloud save is still to come: the visit has to be sent again, unlike an older one.
    expect(await valueOf(ctx, "mutation", "edit:markActivity", { caller, key: "edit:p-unsaved", event: "open", at: NOW })).toEqual({ recorded: false, missing: true });
    for (const bad of [{ caller: undefined }, { caller: { sub: "outsider", admin: false, perms: [] } }, { key: "idea:1" }, { event: "idle" }]) {
      expect(await call(ctx, "mutation", "edit:markActivity", { caller, key, event: "open", at: NOW, ...bad })).toMatchObject({ status: "error" });
    }
  });

  it("footage:clear: a project committed meanwhile isn't cleared, one left alone is", async () => {
    // footage:clear reads in one batch, then writes in another: the race lands between them (the second).
    const seed = async (projectId: string) => {
      await put(d1.db, "editProjects", { projectId, name: projectId, rev: 3, body: await put(d1.db, "_storage", { sha256: "x", size: 2n, contentType: "application/json", internalId: `i-${projectId}` }), bodySize: 2, updatedAt: NOW - 40 * DAY, updatedBy: "Sphe's Mac", summary: {} });
      await put(d1.db, "editLater", { key: `edit:${projectId}`, done: true, at: NOW - 40 * DAY, by: { sub: "person-s", name: "Sphe" } });
    };
    const planned = (projectId: string) => ({ projectId, rev: 3, lastActive: NOW - 40 * DAY, media: [], targets: [`edit/originals/drive/${projectId}.mp4`], sources: [`drive:${projectId}`], freedBytes: 5 });
    await seed("p-clear-opened");
    const visit = () => valueOf(ctxOn(d1.db), "mutation", "edit:markActivity", { caller: { sub: "person", admin: true, perms: ["use"] }, key: "edit:p-clear-opened", event: "open", at: NOW });
    expect(await valueOf(ctxOn(racing(d1.db, visit, 2)), "mutation", "footage:clear", { projects: [planned("p-clear-opened")] }, true)).toEqual({ cleared: 0, why: "p-clear-opened is no longer due" });
    expect(await d1.db.prepare('SELECT "footageCleared" FROM "editProjects" WHERE "projectId" = ?').bind("p-clear-opened").first()).toEqual({ footageCleared: null });
    await seed("p-clear-raced");
    await seed("p-clear-calm");
    const commit = () => d1.db.prepare('UPDATE "editProjects" SET "rev" = 4.0 WHERE "projectId" = ?').bind("p-clear-raced").run();
    expect(await valueOf(ctxOn(racing(d1.db, commit, 2)), "mutation", "footage:clear", { projects: [planned("p-clear-raced")] }, true)).toEqual({ cleared: 0, why: "p-clear-raced changed since" });
    expect(await d1.db.prepare('SELECT 1 FROM "cleanup" WHERE "target" = ?').bind("edit/originals/drive/p-clear-raced.mp4").first()).toBeNull();
    expect(await d1.db.prepare('SELECT "footageCleared" FROM "editProjects" WHERE "projectId" = ?').bind("p-clear-raced").first()).toEqual({ footageCleared: null });
    expect(await valueOf(ctxOn(d1.db), "mutation", "footage:clear", { projects: [planned("p-clear-calm")] }, true)).toEqual({ cleared: 1 });
    expect(await d1.db.prepare('SELECT "kind" FROM "cleanup" WHERE "target" = ?').bind("edit/originals/drive/p-clear-calm.mp4").first()).toEqual({ kind: "edit-footage" });
    // Guarded on each planned project's own rows: a lease renewed on another project, or a project marked Done
    // meanwhile, doesn't send it round again; its own lease taken does (and then it's no longer due).
    await seed("p-clear-busy");
    await seed("p-clear-leased");
    const elsewhere = await put(d1.db, "editLocks", { projectId: "p-elsewhere", holder: "JJ's Mac", token: "t", until: NOW + 60_000 });
    let batches = 0;
    const counted: D1 = { prepare: (sql) => d1.db.prepare(sql), exec: (sql) => d1.db.exec(sql), batch: (statements) => (batches++, d1.db.batch(statements)) };
    const renew = async () => {
      await d1.db.prepare('UPDATE "editLocks" SET "until" = ? WHERE "_id" = ?').bind(NOW + 120_000, elsewhere).run();
      await put(d1.db, "editLater", { key: "edit:p-other-done", done: true, at: NOW, by: { sub: "person-s", name: "Sphe" } });
    };
    expect(await valueOf(ctxOn(racing(counted, renew, 2)), "mutation", "footage:clear", { projects: [planned("p-clear-busy")] }, true)).toEqual({ cleared: 1 });
    // Its reads' batch and its write's: not sent round again.
    expect(batches).toBe(2);
    const take = () => put(d1.db, "editLocks", { projectId: "p-clear-leased", holder: "JJ's Mac", token: "t", until: NOW + 60_000 });
    expect(await valueOf(ctxOn(racing(d1.db, take, 2)), "mutation", "footage:clear", { projects: [planned("p-clear-leased")] }, true)).toEqual({ cleared: 0, why: "p-clear-leased is no longer due" });
    expect(await d1.db.prepare('SELECT "footageCleared" FROM "editProjects" WHERE "projectId" = ?').bind("p-clear-leased").first()).toEqual({ footageCleared: null });
  });

  it("putMedia: another field changed meanwhile is planned on again, so the row answered is the row written", async () => {
    const source = "drive:race0002";
    await valueOf(ctxOn(d1.db), "mutation", "edit:putMedia", { source, name: "Clip.mp4", originalKey: "edit/originals/drive/race0002.mp4", size: 10, caller: EDITOR });
    const rename = () => valueOf(ctxOn(d1.db), "mutation", "edit:putMedia", { source, name: "Renamed.mp4", caller: EDITOR });
    const value = await valueOf(ctxOn(racing(d1.db, rename)), "mutation", "edit:putMedia", { source, proxyKey: "edit/proxies/drive/race0002.mp4", proxyReady: true, caller: EDITOR });
    expect(value).toMatchObject({ source, name: "Renamed.mp4", proxyKey: "edit/proxies/drive/race0002.mp4", proxyReady: true });
    expect(await d1.db.prepare('SELECT "name", "proxyReady" FROM "editMedia" WHERE "source" = ?').bind(source).first()).toEqual({ name: "Renamed.mp4", proxyReady: 1 });
  });

  it("projectsPage:archive: a lease taken meanwhile refuses it", async () => {
    const projectId = "p-archive-raced";
    await put(d1.db, "editProjects", { projectId, name: projectId, rev: 1, body: await put(d1.db, "_storage", { sha256: "x", size: 2n, contentType: "application/json", internalId: "i-archive" }), bodySize: 2, updatedAt: NOW - DAY, updatedBy: "Sphe's Mac", summary: {} });
    const lease = () => put(d1.db, "editLocks", { projectId, holder: "JJ's Mac", token: "t", until: NOW + 60_000 });
    const answer = await call(ctxOn(racing(d1.db, lease)), "mutation", "projectsPage:archive", { app: "edit", id: projectId, by: "Repack", freedBytes: 10, sources: [] });
    expect(answer).toMatchObject({ status: "error", errorData: { code: "locked", message: "JJ's Mac is editing this project." } });
    expect(await d1.db.prepare('SELECT "archived" FROM "editProjects" WHERE "projectId" = ?').bind(projectId).first()).toEqual({ archived: null });
  });
});

describe("the upload sweep on D1", () => {
  let d1: Local;
  beforeAll(async () => {
    d1 = await fresh();
  }, 60_000);
  afterAll(() => d1?.dispose());
  afterEach(() => d1.db.prepare('DELETE FROM "_storage"').run());

  const upload = (at: number, extra: Record<string, Sql> = {}) => put(d1.db, "_storage", { sha256: "x", size: 2n, contentType: "application/json", internalId: `i-${at}-${Math.random()}` }, at, extra);
  /** R2 as the sweep sees it: each key deleted, and whether its row was still there when it was. */
  const bytes = (deleted: { key: string; rowThere: boolean }[]): FileStore => ({
    text: async () => null,
    url: async (key) => key,
    async delete(keys) {
      for (const key of keys) deleted.push({ key, rowThere: (await d1.db.prepare('SELECT 1 FROM "_storage" WHERE "key" = ?').bind(key).first()) !== null });
    },
  });

  it("sets off its next page while a page is full, as Convex's does; the relay's cron sweeps every orphan, each row gone before its bytes", async () => {
    const ids: string[] = [];
    for (let i = 0; i < 3; i++) ids.push(await upload(NOW - 2 * DAY + i));
    const effects: Effect[] = [];
    const deleted: { key: string; rowThere: boolean }[] = [];
    expect(await valueOf(ctxOn(d1.db, { files: bytes(deleted), effects }), "mutation", "edit:sweepUploads", { paginationOpts: { numItems: 2, cursor: null } }, true)).toEqual({ removed: 2 });
    expect(effects).toEqual([{ name: "edit:sweepUploads", args: { cutoff: NOW - ORPHAN_MS, paginationOpts: { numItems: 200, cursor: `${NOW - 2 * DAY + 1}|${ids[1]}` } } }]);
    // 201 orphans: two pages of 200, all of them gone in one run.
    await d1.db.prepare('DELETE FROM "_storage"').run();
    for (let at = 0; at < 201; at += 50) {
      await Promise.all(Array.from({ length: Math.min(50, 201 - at) }, (_, i) => upload(1_000 + at + i)));
    }
    deleted.length = 0;
    expect(await d1Backend(d1.db, bytes(deleted)).sweepUploads()).toEqual({ removed: 201 });
    expect(deleted).toHaveLength(201);
    expect(deleted.some((one) => one.rowThere)).toBe(false);
  }, 60_000);

  it("the cron asks for orphans only: bodies kept, however many, never use up a run before the orphans after them", async () => {
    // More kept bodies (attached by D1 commits) than a page, older than every orphan.
    for (let at = 0; at < 250; at += 50) {
      await Promise.all(Array.from({ length: Math.min(50, 250 - at) }, (_, i) => upload(1_000 + at + i, { projectId: "p1", attachedAt: 1_000, uploadedBy: "person-s" })));
    }
    const orphans = [await upload(5_000), await upload(5_001)];
    const deleted: { key: string; rowThere: boolean }[] = [];
    expect(await sweepBodies(d1.db, bytes(deleted), NOW, 1)).toEqual({ deleted: 2 });
    expect(deleted.map((one) => one.key)).toEqual(orphans.map(bodyKey));
    expect(await d1.db.prepare('SELECT count(*) AS "n" FROM "_storage"').first()).toEqual({ n: 250 });
  }, 60_000);
});

const R2_ENV = { R2_ACCOUNT_ID: "account", R2_ACCESS_KEY_ID: "AKID", R2_SECRET_ACCESS_KEY: "SECRET", R2_BUCKET: "bucket" };

describe("the relay's notes, cleanup and sweeps by backend state", () => {
  let d1: Local;
  beforeAll(async () => {
    d1 = await fresh();
  }, 60_000);
  afterAll(() => d1?.dispose());
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  const withState = async (_state?: string) => ({ ...R2_ENV, DB: d1.db }) as unknown as Env;
  const convexCall = (env: Env, kind: string, path: string, args: Record<string, unknown>) =>
    relay.fetch(new Request("https://relay.test/v1/cloud/convex", { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${ADMIN_TOKEN}` }, body: JSON.stringify({ kind, path, args }) }), env);
  /** R2 over fetch: each key deleted (and whether its cleanup row was still there), a key that fails, anything else a test's error. */
  const r2 = (deleted: { key: string; rowThere: boolean }[], failing = "") =>
    vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
      const url = new URL(String(input));
      if (!url.hostname.endsWith("r2.cloudflarestorage.com") || init?.method !== "DELETE") throw new Error(`unexpected ${init?.method} ${url}`);
      const key = decodeURIComponent(url.pathname.split("/").slice(2).join("/"));
      if (key === failing) return new Response("<Error><Code>InternalError</Code></Error>", { status: 500 });
      const row = await d1.db.prepare('SELECT 1 FROM "cleanup" WHERE "target" = ?').bind(key).first();
      deleted.push({ key, rowThere: row !== null });
      return new Response(null, { status: 204 });
    });

  it("on D1, a note's call is the port's, its row and its change log written together", async () => {
    const upstream = vi.fn(async () => new Response("Convex mustn't be asked", { status: 500 }));
    vi.stubGlobal("fetch", upstream);
    const answer = (await (await convexCall(await withState("d1"), "mutation", "edit:addNote", { projectId: "p-wired", text: "Louder", frame: 3, fps: 30 })).json()) as { status: string; value: { id: string; by: unknown } };
    expect(answer).toMatchObject({ status: "success", value: { text: "Louder", status: "queued", by: { sub: "person-a", name: "Admin", picture: null } } });
    expect(await d1.db.prepare('SELECT "op" FROM "_changes" WHERE "tbl" = ? AND "rowId" = ?').bind("editNotes", answer.value.id).all()).toMatchObject({ results: [{ op: "insert" }] });
    expect(upstream).not.toHaveBeenCalled();
  });

  it("on D1, the cleanup consumer deletes from R2 first and settles the row after; a failure stays due, tried again later", async () => {
    const queued = (target: string) => put(d1.db, "cleanup", { kind: "r2", target, attempts: 0, lastError: null, nextAt: 1, createdAt: 1 });
    const done = await queued("edit/reviews/p1/v1/video.mp4");
    const broken = await queued("edit/reviews/p1/v1/broken.mp4");
    const deleted: { key: string; rowThere: boolean }[] = [];
    vi.stubGlobal("fetch", r2(deleted, "edit/reviews/p1/v1/broken.mp4"));
    expect(await emptyCleanups(await withState("d1"))).toEqual({ deleted: 1, failed: 1 });
    expect(deleted).toEqual([{ key: "edit/reviews/p1/v1/video.mp4", rowThere: true }]);
    expect(await d1.db.prepare('SELECT 1 FROM "cleanup" WHERE "_id" = ?').bind(done).first()).toBeNull();
    const kept = await d1.db.prepare('SELECT "attempts", "lastError", "nextAt" FROM "cleanup" WHERE "_id" = ?').bind(broken).first<{ attempts: number; lastError: string; nextAt: number }>();
    expect(kept).toMatchObject({ attempts: 1, lastError: expect.stringContaining("R2 500") });
    expect(kept!.nextAt).toBeGreaterThan(Date.now() + 14 * 60_000);
    // Run again: the failed row isn't due yet, nothing else is queued.
    expect(await emptyCleanups(await withState("d1"))).toEqual({ deleted: 0, failed: 0 });
    await d1.db.prepare('DELETE FROM "cleanup"').run();
  });

  it("a review file a live version names again since it was queued is settled and kept; an unnamed one, or a retired version's, is deleted", async () => {
    await d1.db.prepare('DELETE FROM "cleanup"').run();
    const folder = "edit/reviews/p-lang/c602b072504f075c";
    const meta = { fullKey: `${folder}/full.mp4`, languages: [{ code: "en", original: true }, { code: "es", key: `${folder}/es/video.mp4`, fullKey: `${folder}/es/full.mp4` }] };
    await put(d1.db, "reviewVersions", { reviewId: "r-lang", n: 1, kind: "video", key: `${folder}/video.mp4`, posterKey: `${folder}/poster.jpg`, meta, createdBy: "m", createdAt: 1 });
    await put(d1.db, "reviewVersions", { reviewId: "r-lang", n: 0, kind: "video", key: "edit/reviews/p-lang/old/video.mp4", meta: { fullKey: "edit/reviews/p-lang/old/full.mp4" }, createdBy: "m", createdAt: 1, deletedAt: 2 });
    const queued = (target: string) => put(d1.db, "cleanup", { kind: "review-file", target, attempts: 0, lastError: null, nextAt: 1, createdAt: 1 });
    const ids = await Promise.all([`${folder}/es/full.mp4`, `${folder}/es/full.mp4.old`, "edit/reviews/p-lang/old/full.mp4"].map(queued));
    const deleted: { key: string; rowThere: boolean }[] = [];
    vi.stubGlobal("fetch", r2(deleted));
    expect(await emptyCleanups(await withState("d1"))).toEqual({ deleted: 2, failed: 0 });
    expect(deleted.map((one) => one.key).sort()).toEqual([`${folder}/es/full.mp4.old`, "edit/reviews/p-lang/old/full.mp4"]);
    for (const id of ids) expect(await d1.db.prepare('SELECT 1 FROM "cleanup" WHERE "_id" = ?').bind(id).first()).toBeNull();
    await d1.db.prepare('DELETE FROM "reviewVersions"').run();
  });

  it("the R2 sweep's targets: one written again since it was planned is settled and kept, an old one deleted (r2_sweep.ts)", async () => {
    const queued = (target: string) => put(d1.db, "cleanup", { kind: "edit-sweep:footage", target, attempts: 0, lastError: null, nextAt: 1, createdAt: Date.now() });
    const old = await queued("edit/originals/drive/oldOne1234/old.mp4");
    const again = await queued("edit/originals/drive/againOne12/again.mp4");
    const deleted: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
      const url = new URL(String(input));
      const key = decodeURIComponent(url.pathname.split("/").slice(2).join("/"));
      if (!url.hostname.endsWith("r2.cloudflarestorage.com")) throw new Error(`unexpected ${url}`);
      if (init?.method === "HEAD") return new Response(null, { status: 200, headers: { "last-modified": new Date(key.includes("again") ? Date.now() - DAY : Date.now() - 40 * DAY).toUTCString(), etag: '"old"' } });
      if (init?.method !== "DELETE") throw new Error(`unexpected ${init?.method} ${url}`);
      deleted.push(key);
      return new Response(null, { status: 204 });
    }));
    expect(await emptyCleanups(await withState("d1"))).toEqual({ deleted: 1, failed: 0 });
    expect(deleted).toEqual(["edit/originals/drive/oldOne1234/old.mp4"]);
    for (const id of [old, again]) expect(await d1.db.prepare('SELECT 1 FROM "cleanup" WHERE "_id" = ?').bind(id).first()).toBeNull();
  });

  it("a delayed cleanup leaves a restored file, a rebuilt folder and a replacement between HEAD and DELETE alone", async () => {
    const now = Date.now();
    const old = now - 50 * DAY;
    const restored = now - 20 * DAY;
    const kept = ["edit/originals/drive/abc123/restored.mp4", "edit/pieces/v3/drive/abc123/", "edit/originals/drive/abc123/changed.mp4"];
    for (const target of kept) await put(d1.db, "cleanup", { kind: "edit-footage", target, attempts: 2, lastError: "offline", nextAt: 1, createdAt: now - 30 * DAY });
    const attempted: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
      const url = new URL(String(input));
      const key = decodeURIComponent(url.pathname.split("/").slice(2).join("/"));
      if (url.searchParams.get("list-type") === "2") return new Response(`<ListBucketResult><Contents><Key>${kept[1]}head.mp4</Key><LastModified>${new Date(restored).toISOString()}</LastModified></Contents></ListBucketResult>`);
      if (init?.method === "HEAD") return new Response(null, { headers: { "last-modified": new Date(key === kept[0] ? restored : old).toUTCString(), etag: '"before"' } });
      attempted.push(key);
      expect(new Headers(init?.headers).get("if-match")).toBe('"before"');
      return new Response(null, { status: 412 });
    }));
    expect(await emptyCleanups(await withState())).toEqual({ deleted: 0, failed: 0 });
    expect(attempted).toEqual([kept[2]]);
    expect(await d1.db.prepare('SELECT 1 FROM "cleanup"').first()).toBeNull();
  });

  it("the R2 sweep runs on D1 only: a dry run plans and queues nothing; a class switched on queues its targets and marks their registry rows not ready", async () => {
    const day = 86_400_000;
    const now = Date.now();
    await d1.db.prepare('DELETE FROM "cleanup"').run();
    const media = await put(d1.db, "editMedia", { source: "drive:goneFile123", name: "gone.mp4", originalKey: "edit/originals/drive/goneFile123/gone.mp4", originalReady: true, proxyKey: "edit/proxies/drive/goneFile123.mp4", proxyReady: true, size: 9, createdAt: now - 60 * day, updatedAt: now - 60 * day });
    const listing = (prefix: string) => `<ListBucketResult><IsTruncated>false</IsTruncated>${["edit/originals/drive/goneFile123/gone.mp4", "edit/proxies/drive/goneFile123.mp4"].filter((key) => key.startsWith(prefix)).map((key) => `<Contents><Key>${key}</Key><Size>9</Size><LastModified>${new Date(now - 60 * day).toISOString()}</LastModified></Contents>`).join("")}</ListBucketResult>`;
    vi.stubGlobal("fetch", vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
      const url = new URL(String(input));
      if (!url.hostname.endsWith("r2.cloudflarestorage.com") || (init?.method ?? "GET") !== "GET") throw new Error(`unexpected ${init?.method} ${url}`);
      if (url.searchParams.get("list-type") === "2") return new Response(listing(url.searchParams.get("prefix") ?? ""));
      return new Response("<Error><Code>NoSuchKey</Code></Error>", { status: 404 });
    }));
    const switched = SWEEP_ON.footage;
    try {
      SWEEP_ON.footage = false;
      const dry = await sweepStorage(await withState("d1"));
      expect(dry?.classes.footage).toMatchObject({ objects: 2, bytes: 18, deletes: false });
      expect(await d1.db.prepare('SELECT count(*) AS "n" FROM "cleanup"').first()).toEqual({ n: 0 });
      SWEEP_ON.footage = true;
      await sweepStorage(await withState("d1"));
    } finally {
      SWEEP_ON.footage = switched;
    }
    expect((await d1.db.prepare('SELECT "kind", "target" FROM "cleanup" ORDER BY "target"').all()).results).toEqual([
      { kind: "edit-sweep:footage", target: "edit/originals/drive/goneFile123/gone.mp4" },
      { kind: "edit-sweep:footage", target: "edit/proxies/drive/goneFile123.mp4" },
    ]);
    expect(await d1.db.prepare('SELECT "originalReady", "proxyReady" FROM "editMedia" WHERE "_id" = ?').bind(media).first()).toEqual({ originalReady: 0, proxyReady: 0 });
    await d1.db.prepare('DELETE FROM "cleanup"').run();
  });

  it("a visit through the HTTP relay cancels an in-flight preview cleanup, then five idle days release the preview alone", async () => {
    const env = await withState("d1");
    const now = Date.now();
    const projectId = "p-visit-during-scan";
    const saved = now - 40 * DAY;
    const body = await put(d1.db, "_storage", { sha256: "x", size: 2n, contentType: "application/json", internalId: "i-revisit" });
    await put(d1.db, "editProjects", { projectId, name: "Away", rev: 1, body, bodySize: 2, updatedAt: saved, updatedBy: "mac", summary: {} });
    const source = "drive:visitDuringScan";
    const original = "edit/originals/drive/visitDuringScan/full.mp4";
    const proxy = "edit/proxies/drive/visitDuringScan.mp4";
    const mid = await put(d1.db, "editMedia", { source, name: "full.mp4", originalKey: original, proxyKey: proxy, originalReady: true, proxyReady: true, size: 50, createdAt: saved, updatedAt: saved });
    const flags = () => d1.db.prepare('SELECT "originalReady", "proxyReady" FROM "editMedia" WHERE "_id" = ?').bind(mid).first();
    const queue = async () => (await d1.db.prepare('SELECT "kind", "target" FROM "cleanup"').all()).results;
    const deleted: string[] = [];
    let opened = false;
    vi.stubGlobal("fetch", vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
      const url = new URL(String(input));
      const key = decodeURIComponent(url.pathname.split("/").slice(2).join("/"));
      if (url.searchParams.get("list-type") === "2") {
        const keys = [original, proxy].filter((k) => k.startsWith(url.searchParams.get("prefix")!));
        return new Response(`<ListBucketResult><IsTruncated>false</IsTruncated>${keys.map((k) => `<Contents><Key>${k}</Key><Size>50</Size><LastModified>${new Date(saved).toISOString()}</LastModified></Contents>`).join("")}</ListBucketResult>`);
      }
      if (key === bodyKey(body)) {
        if (!opened) {
          const visit = await convexCall(env, "mutation", "edit:markActivity", { key: "edit:" + projectId, event: "open", at: now });
          opened = (await visit.json() as { value: { recorded: boolean } }).value.recorded;
        }
        return Response.json({ media: [{ kind: "video", cloud: { source, original, proxy, size: 50 } }] });
      }
      if (init?.method === "HEAD") return new Response(null, { headers: { "last-modified": new Date(saved).toUTCString(), etag: '"preview"' } });
      if (init?.method === "DELETE") { deleted.push(key); return new Response(null, { status: 204 }); }
      throw new Error("Unexpected object");
    }));
    try {
      const first = await sweepStorage(env, now);
      expect(opened).toBe(true);
      expect(first?.classes.intermediates.objects).toBe(1);
      expect(await queue()).toEqual([]);
      expect(await flags()).toEqual({ originalReady: 1, proxyReady: 1 });
      expect((await sweepStorage(env, now + 5 * DAY - 1))?.classes.intermediates.objects).toBe(0);
      expect((await sweepStorage(env, now + 5 * DAY))?.classes.intermediates.objects).toBe(1);
      expect(await queue()).toEqual([{ kind: "edit-sweep:intermediates", target: proxy }]);
      expect(await flags()).toEqual({ originalReady: 1, proxyReady: 0 });
      // Registered as ready again, the preview keeps its old timestamp and ETag: its deletion goes with the registration.
      await put(d1.db, "cleanup", { kind: "edit-sweep:footage", target: "edit/pieces/v3/drive/visitDuringScan/head.mp4", attempts: 0, lastError: null, nextAt: 1, createdAt: now });
      await put(d1.db, "cleanup", { kind: "edit-sweep:footage", target: "edit/pieces/v3/drive/visitDuringScanToo/head.mp4", attempts: 0, lastError: null, nextAt: now + 30 * DAY, createdAt: now });
      await valueOf(ctxOn(d1.db), "mutation", "edit:putMedia", { source, proxyReady: true });
      expect(await queue()).toEqual([{ kind: "edit-sweep:footage", target: "edit/pieces/v3/drive/visitDuringScanToo/head.mp4" }]);
      expect(await emptyCleanups(env)).toEqual({ deleted: 0, failed: 0 });
      expect(deleted).toEqual([]);
      await d1.db.prepare('UPDATE "editMedia" SET "updatedAt" = ? WHERE "_id" = ?').bind(saved, mid).run();
      await d1.db.prepare('DELETE FROM "cleanup"').run();
      await sweepStorage(env, now + 5 * DAY);
      expect(await queue()).toEqual([{ kind: "edit-sweep:intermediates", target: proxy }]);
      // Used again before it was deleted, the same object still there: it stays, and the deletion is dropped.
      const [waiting] = (await d1.db.prepare('SELECT * FROM "cleanup"').all<Record<string, unknown>>()).results;
      const ready = (on: number) => d1.db.prepare('UPDATE "editMedia" SET "proxyReady" = ? WHERE "_id" = ?').bind(on, mid).run();
      await ready(1);
      expect(await emptyCleanups(env)).toEqual({ deleted: 0, failed: 0 });
      expect(deleted).toEqual([]);
      expect(await queue()).toEqual([]);
      await ready(0);
      await d1.db.prepare(`INSERT INTO "cleanup" (${Object.keys(waiting!).map((name) => `"${name}"`).join(", ")}) VALUES (${Object.keys(waiting!).map(() => "?").join(", ")})`).bind(...Object.values(waiting!)).run();
      expect(await emptyCleanups(env)).toEqual({ deleted: 1, failed: 0 });
      expect(deleted).toEqual([proxy]);
    } finally {
      await d1.db.prepare('DELETE FROM "editProjects" WHERE "projectId" = ?').bind(projectId).run();
      await d1.db.prepare('DELETE FROM "cleanup"').run();
    }
  });

  it("the R2 sweep retires a done project's older review versions as an approval does: row kept and marked, meta gone, notes kept, files queued; never one a share or approval made newest since the plan", async () => {
    const now = Date.now();
    await d1.db.prepare('DELETE FROM "cleanup"').run();
    const project = "p-done-review";
    const body = await put(d1.db, "_storage", { sha256: "x", size: 2n, contentType: "application/json", internalId: "i-done-review" });
    await put(d1.db, "editProjects", { projectId: project, name: "Done", rev: 3, body, bodySize: 2, updatedAt: now - 60 * DAY, updatedBy: "s", summary: {}, openedAt: now - 50 * DAY });
    await put(d1.db, "editLater", { key: `edit:${project}`, done: true, at: now - 40 * DAY, by: { name: "s" } });
    const review = await put(d1.db, "reviews", { app: "edit", sourceId: project, title: "Done", token: "doneReviewToken0001", access: "open", currentVersion: 3, openCount: 1, noteCount: 1, createdBy: "edit", createdAt: now - 60 * DAY, updatedAt: now - 45 * DAY });
    const files = (n: number) => [`edit/reviews/${project}/v${n}/video.mp4`, `edit/reviews/${project}/v${n}/poster.jpg`];
    const versions = await Promise.all([1, 2, 3].map((n) => put(d1.db, "reviewVersions", { reviewId: review, n, kind: "video", key: files(n)[0], posterKey: files(n)[1], meta: { fps: 30 }, createdBy: "edit", createdAt: now - (60 - n) * DAY })));
    const note = await put(d1.db, "reviewNotes", { reviewId: review, app: "edit", sourceId: project, version: 1, text: "Louder", author: "Ana", fromApp: false, status: "open", seq: 1, createdAt: now - 58 * DAY, updatedAt: now - 58 * DAY });
    const listing = (prefix: string) => `<ListBucketResult><IsTruncated>false</IsTruncated>${[1, 2, 3].flatMap(files).filter((key) => key.startsWith(prefix)).map((key) => `<Contents><Key>${key}</Key><Size>9</Size><LastModified>${new Date(now - 45 * DAY).toISOString()}</LastModified></Contents>`).join("")}</ListBucketResult>`;
    vi.stubGlobal("fetch", vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
      const url = new URL(String(input));
      if (!url.hostname.endsWith("r2.cloudflarestorage.com") || (init?.method ?? "GET") !== "GET") throw new Error(`unexpected ${init?.method} ${url}`);
      if (url.searchParams.get("list-type") === "2") return new Response(listing(url.searchParams.get("prefix") ?? ""));
      return new Response("<Error><Code>NoSuchKey</Code></Error>", { status: 404 });
    }));
    // Even a much older unresolved note protects its review.
    const blocked = await sweepStorage(await withState("d1"), now);
    expect(blocked?.retire).toEqual([]);
    expect(blocked?.unfull).toEqual([]);
    await d1.db.prepare('UPDATE "reviews" SET "openCount" = 0 WHERE "_id" = ?').bind(review).run();
    await d1.db.prepare('UPDATE "reviewNotes" SET "status" = ? WHERE "_id" = ?').bind("resolved", note).run();
    // v2 is approved between the plan and its retirement (v3 retired by that approval): v2 is the newest live then, so it stays whole.
    let batches = 0;
    const env = await withState("d1");
    const db = env.DB!;
    env.DB = { ...db, prepare: (sql: string) => db.prepare(sql), exec: (sql: string) => db.exec(sql), batch: async (statements) => {
      if (++batches === 2) await db.prepare('UPDATE "reviewVersions" SET "deletedAt" = ?, "meta" = ? WHERE "_id" = ?').bind(now, "null", versions[2]).run();
      return db.batch(statements);
    } };
    const swept = await sweepStorage(env, now);
    expect(swept?.classes.versions).toMatchObject({ objects: 4, deletes: true });
    expect(swept?.retire.map((one) => one.n)).toEqual([1, 2]);
    const rows = (await d1.db.prepare('SELECT "n", "deletedAt", "meta" FROM "reviewVersions" WHERE "reviewId" = ? ORDER BY "n"').bind(review).all()).results;
    expect(rows).toEqual([{ n: 1, deletedAt: now, meta: "null" }, { n: 2, deletedAt: null, meta: '{"fps":30.0}' }, { n: 3, deletedAt: now, meta: "null" }]);
    expect((await d1.db.prepare('SELECT "kind", "target" FROM "cleanup" ORDER BY "target"').all()).results).toEqual(files(1).sort().map((target) => ({ kind: "edit-sweep:versions", target })));
    // Through D1's own writes: the way back's change log has it.
    expect(await d1.db.prepare('SELECT "op", json_extract("row", \'$.deletedAt\') AS "at" FROM "_changes" WHERE "tbl" = ? AND "rowId" = ? ORDER BY "seq" DESC LIMIT 1').bind("reviewVersions", versions[0]).first()).toEqual({ op: "update", at: now });
    // Edit and the review page read it as a deleted version; its note stays.
    const got = await valueOf(ctxOn(d1.db), "query", "reviews:get", { app: "edit", sourceId: project, caller: { sub: "a", admin: true, perms: ["use"] } });
    expect((got.versions as { n: number; deleted: boolean }[]).map((one) => [one.n, one.deleted])).toEqual([[1, true], [2, false], [3, true]]);
    expect((got.notes as { noteId: string }[]).map((one) => one.noteId)).toEqual([note]);
    await d1.db.prepare('DELETE FROM "cleanup"').run();
  });

  it("on D1, the daily upload sweep removes orphaned bodies", async () => {
    const orphan = await put(d1.db, "_storage", { sha256: "x", size: 2n, contentType: "application/json", internalId: "i-wired" }, 1);
    const deleted: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
      const url = new URL(String(input));
      if (!url.hostname.endsWith("r2.cloudflarestorage.com") || init?.method !== "DELETE") throw new Error(`unexpected ${init?.method} ${url}`);
      deleted.push(decodeURIComponent(url.pathname.split("/").slice(2).join("/")));
      return new Response(null, { status: 204 });
    }));
    expect(await sweepUploads(await withState("d1"))).toEqual({ removed: 1 });
    expect(deleted).toEqual([bodyKey(orphan)]);
    expect(await d1.db.prepare('SELECT 1 FROM "_storage" WHERE "_id" = ?').bind(orphan).first()).toBeNull();
  });

  it("on D1, a Drive copy registers as its ready original and drops the sweep's deletions still waiting for it", async () => {
    const original = "edit/originals/drive/wired001.mp4";
    await put(d1.db, "cleanup", { kind: "edit-footage", target: original, attempts: 0, lastError: null, nextAt: 1, createdAt: 1 });
    await put(d1.db, "editMedia", { source: "drive:wired001", name: "Wired.mp4", originalKey: original, originalReady: false, proxyReady: false, size: 9, createdAt: 1, updatedAt: 1 });
    await d1Backend(d1.db).registerDriveCopy({ source: "drive:wired001", name: "Wired.mp4", originalKey: original, size: 9 });
    expect(await d1.db.prepare('SELECT "originalReady" FROM "editMedia" WHERE "source" = ?').bind("drive:wired001").first()).toEqual({ originalReady: 1 });
    expect(await d1.db.prepare('SELECT 1 FROM "cleanup" WHERE "target" = ?').bind(original).first()).toBeNull();
  });
});
