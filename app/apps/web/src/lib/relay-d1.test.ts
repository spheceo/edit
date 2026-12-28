// The move off Convex, its foundations (D1_REWRITE.md, step 2): Convex-JSON and ids kept exactly, the D1 schema and
// its change log, the snapshot loader and the way back (on a small snapshot of every kind of value, with the
// differences they must catch), the backend state and its admin route, the relay while frozen and on D1, project
// bodies' upload URL as Edit speaks it, and the generic R2 routes refusing bodies. D1 and R2 are Cloudflare's own
// local runtime (Miniflare, apps/relay/src/db/local.ts).

import { readdirSync } from "node:fs";

import { createLocalJWKSet, exportJWK, generateKeyPair, SignJWT } from "jose";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { readCutOffsWith, useKeys } from "../../../relay/src/auth";
import { bodyRefused } from "../../../relay/src/authz";
import { backendOf } from "../../../relay/src/backend/index";
import { forgetProjects, sweepUploads } from "../../../relay/src/cloud";
import { attach, attachRefusal, ATTACH_MS, bodyKey, ORPHAN_MS, storedBody, sweepBodies, UPLOAD_MS, uploadUrl, type BodyStore } from "../../../relay/src/db/bodies";
import { differences, float, read, stringify } from "../../../relay/src/db/cjson";
import { afterChange, type D1 } from "../../../relay/src/db/d1";
import { TRIES } from "../../../relay/src/db/occ";
import { decode, encode, newId } from "../../../relay/src/db/ids";
import { local, MACHINES_MIGRATIONS, migrate, MIGRATIONS, type Local } from "../../../relay/src/db/local";
import type { PortCtx } from "../../../relay/src/db/port-kit";
import { answerOf } from "../../../relay/src/db/ports";
import { checkedDoc, docOf, lineOf, patchOf, rowOf } from "../../../relay/src/db/rows";
import relay, { type Env } from "../../../relay/src/index";

const sha256 = async (bytes: Uint8Array): Promise<string> => Buffer.from(await crypto.subtle.digest("SHA-256", new Uint8Array(bytes))).toString("base64");

let PERSON = "";
let ADMIN = "";
let NO_VIDEO = "";
let INTERROGATION = "";
beforeAll(async () => {
  const { privateKey, publicKey } = await generateKeyPair("RS256", { extractable: true });
  useKeys(createLocalJWKSet({ keys: [{ ...(await exportJWK(publicKey)), kid: "t1", alg: "RS256" }] }));
  readCutOffsWith(async () => Response.json({ at: Date.now(), revoked: [] }));
  const sign = (claims: Record<string, unknown>, sub: string) => new SignJWT(claims).setProtectedHeader({ alg: "RS256", kid: "t1" }).setIssuer("https://accounts.spheceo.com").setAudience("edit").setSubject(sub).setIssuedAt().setExpirationTime("1h").sign(privateKey);
  PERSON = await sign({ perms: ["use", "cloud", "edit.bodycam"], admin: false }, "person-t");
  ADMIN = await sign({ perms: ["use"], admin: true }, "person-a");
  NO_VIDEO = await sign({ perms: ["use", "cloud"], admin: false }, "person-n");
  INTERROGATION = await sign({ perms: ["use", "cloud", "edit.interrogation"], admin: false }, "person-i");
  vi.spyOn(console, "log").mockImplementation(() => {});
});
afterAll(() => {
  useKeys(null);
  readCutOffsWith(null);
  vi.restoreAllMocks();
});

/** Table numbers as dev's Convex has them (its `_tables`). */
const PROJECTS = 10014;
const SEEN = 10035;
const LATER = 10016;
const STORAGE = 540;
const bytesOf = (n: number) => new Uint8Array(16).map((_, i) => (i * 37 + n) & 0xff);

describe("Convex-JSON and ids", () => {
  it("keeps a float64 a float and an int64 an int, and any change of either is a difference", () => {
    expect(read("6.0")).toMatchObject({ t: "float", v: 6 });
    expect(read("6")).toMatchObject({ t: "int" });
    expect([float(6), float(-0), float(2.5), float(1e21)]).toEqual(["6.0", "-0.0", "2.5", "1e+21"]);
    expect(stringify({ a: 1, b: [2.5, "x"], c: undefined, d: null, e: 3n })).toBe('{"a":1.0,"b":[2.5,"x"],"d":null,"e":3}');
    expect(differences(read('{"a":6.0,"b":{"c":"x"}}'), read('{"b":{"c":"x"},"a":6.0}'))).toEqual([]);
    expect(differences(read('{"a":6.0}'), read('{"a":6}'))).toEqual([".a: float vs int"]);
    expect(differences(read('{"a":1795330243882.3545}'), read('{"a":1795330243882.354}'))).toHaveLength(1);
    expect(() => float(Number.NaN)).toThrow();
  });

  it("reads and makes ids as Convex does: the table's number, 16 bytes, a checksum", () => {
    // Ids from dev's snapshot: an editSeen row and a stored body.
    expect(decode("pd7013hg49732hs01q2cg5xrrn8jpw7w")?.table).toBe(SEEN);
    const body = decode("kg20314s4sy5bvhjrwhcymg1f18jqn5c");
    expect(body?.table).toBe(STORAGE);
    expect(encode(STORAGE, body!.internal)).toBe("kg20314s4sy5bvhjrwhcymg1f18jqn5c");
    // A character off and the checksum refuses it.
    expect(decode("pd7013hg49732hs01q2cg5xrrn8jpw7x")).toBeNull();
    expect(decode("not an id")).toBeNull();
    const made = newId(PROJECTS);
    expect(decode(made)?.table).toBe(PROJECTS);
    expect(newId(PROJECTS)).not.toBe(made);
  });

  it("turns a document line into a row and back unchanged, and names what wouldn't come back the same", () => {
    const line = `{"_id":"${encode(PROJECTS, bytesOf(1))}","_creationTime":1795330243882.3545,"projectId":"p1","name":"A cut","rev":67.0,"body":"${encode(STORAGE, bytesOf(2))}","bodySize":11910.0,"updatedAt":1795349607053.0,"updatedBy":"person-t","summary":{"clips":3.0,"n":[1,2.5],"s":null}}`;
    const { row, problems } = rowOf("editProjects", line);
    expect(problems).toEqual([]);
    expect(row.summary).toBe('{"clips":3.0,"n":[1,2.5],"s":null}');
    expect(row.archived).toBeNull();
    expect(lineOf("editProjects", row)).toBe(line);
    expect(checkedDoc("editProjects", row)).toStrictEqual(JSON.parse(line));
    expect(checkedDoc("editProjects", { ...row, rev: "-0.0" }).rev).toBe(-0);
    expect(docOf("editProjects", { name: row.name, archived: null })).toStrictEqual({ name: "A cut" });
    expect(() => checkedDoc("editProjects", { ...row, name: null })).toThrow("name is empty");
    expect(() => checkedDoc("editProjects", { ...row, summary: 'null,"owner":"x"' })).toThrow();
    expect(() => patchOf("editProjects", { _id: "changed" })).toThrow("has no field _id");
    expect(rowOf("editProjects", line.replace('"rev":67.0', '"rev":67')).problems).toEqual(["rev: int, the schema says float"]);
    expect(rowOf("editProjects", line.replace('"name":"A cut",', "")).problems).toEqual(["name: missing"]);
    expect(rowOf("editProjects", line.replace('"rev":67.0', '"rev":67.0,"extra":1.0')).problems).toEqual(["extra: not in the schema"]);
    // A stored file's size is an int64, its absent content type stays absent.
    const file = `{"_id":"${encode(STORAGE, bytesOf(3))}","_creationTime":1795336931637.6914,"sha256":"ZZv66hl3u8keiJWl93anB5naMOVHM7Q6TjcnXq+nLRo=","size":9394,"internalId":"98c2c7fd-e717-486a-bb0e-0e55de955181"}`;
    expect(lineOf("_storage", rowOf("_storage", file).row)).toBe(file);
    expect(checkedDoc("_storage", { ...rowOf("_storage", file).row, key: "internal" })).toStrictEqual(JSON.parse(file));
  });
});

describe("D1: the schema and its change log", () => {
  let d1: Local;
  beforeAll(async () => {
    d1 = await local();
  }, 60_000);
  afterAll(() => d1?.dispose());

  it("builds both fresh schemas with every migration recorded in order", async () => {
    for (const [db, dir] of [[d1.db, MIGRATIONS], [d1.machines, MACHINES_MIGRATIONS]] as const) {
      const rows = await db.prepare("SELECT name FROM d1_migrations ORDER BY id").all<{ name: string }>();
      expect(rows.results.map((row) => row.name)).toEqual(readdirSync(dir).filter((file) => file.endsWith(".sql")).sort());
      expect(await migrate(db, dir)).toEqual([]);
    }
  });

  it("logs every insert, change and delete with the row as it is, exact to the last digit", async () => {
    const id = encode(SEEN, bytesOf(4));
    await d1.db.prepare('INSERT INTO "editSeen" ("_id", "_creationTime", "sub", "key", "at") VALUES (?, ?, ?, ?, ?)').bind(id, 1795330243882.3545, "person-t", "edit:p1", 1795349607053).run();
    await d1.db.prepare('UPDATE "editSeen" SET "at" = ? WHERE "_id" = ?').bind(1795349607054.5, id).run();
    await d1.db.prepare('DELETE FROM "editSeen" WHERE "_id" = ?').bind(id).run();
    const log = (await d1.db.prepare('SELECT "tbl", "rowId", "op", "row" FROM "_changes" WHERE "rowId" = ? ORDER BY "seq"').bind(id).all<{ tbl: string; rowId: string; op: string; row: string | null }>()).results;
    expect(log.map((change) => change.op)).toEqual(["insert", "update", "delete"]);
    expect(log.every((change) => change.tbl === "editSeen")).toBe(true);
    expect(JSON.parse(log[0].row!)).toEqual({ _id: id, _creationTime: 1795330243882.3545, sub: "person-t", key: "edit:p1", at: 1795349607053 });
    expect(JSON.parse(log[1].row!).at).toBe(1795349607054.5);
    expect(log[2].row).toBeNull();
  });

  it("a statement guarded on the one before it (changes()) sees that statement's rows, never its log's", async () => {
    const id = encode(SEEN, bytesOf(5));
    const later = (n: number) => d1.db.prepare(`INSERT INTO "editLater" ("_id", "_creationTime", "key", "at", "by") SELECT ?, 1.5, 'edit:p1', 1.5, '{}' WHERE ${afterChange("1")}`).bind(encode(LATER, bytesOf(n)));
    // Nothing to update: the guarded insert doesn't happen.
    await d1.db.batch([d1.db.prepare('UPDATE "editSeen" SET "at" = 2.5 WHERE "_id" = ?').bind(id), later(6)]);
    expect((await d1.db.prepare('SELECT count(*) AS n FROM "editLater"').first<{ n: number }>())?.n).toBe(0);
    await d1.db.prepare('INSERT INTO "editSeen" ("_id", "_creationTime", "sub", "key", "at") VALUES (?, 1.5, ?, ?, 1.5)').bind(id, "person-t", "edit:p2").run();
    await d1.db.batch([d1.db.prepare('UPDATE "editSeen" SET "at" = 2.5 WHERE "_id" = ?').bind(id), later(7)]);
    expect((await d1.db.prepare('SELECT count(*) AS n FROM "editLater"').first<{ n: number }>())?.n).toBe(1);
  });

  it("keeps the Machines object's tables in their own database", async () => {
    const tables = (db: Local["db"]) => db.prepare("SELECT name FROM sqlite_master WHERE type = 'table'").all<{ name: string }>().then((found) => found.results.map((row) => row.name));
    expect(await tables(d1.machines)).toEqual(expect.arrayContaining(["editMachines", "editTasks", "editTaskLogs", "editSupportDevices", "editSupportCommands", "_changes"]));
    expect(await tables(d1.machines)).not.toContain("editProjects");
    expect(await tables(d1.db)).not.toContain("editTasks");
    expect(await tables(d1.db)).toEqual(expect.arrayContaining(["editProjects", "_storage", "_tables", "_uploads", "_changes"]));
  });
});

const R2_ENV = { R2_ACCOUNT_ID: "account", R2_ACCESS_KEY_ID: "AKID", R2_SECRET_ACCESS_KEY: "SECRET", R2_BUCKET: "bucket" };

describe("the relay on D1", () => {
  let d1: Local;
  beforeAll(async () => {
    d1 = await local();
    await d1.db.batch([["editSeen", SEEN], ["_storage", STORAGE], ["editProjects", PROJECTS]].map(([name, number]) => d1.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, number)));
  }, 60_000);
  afterAll(() => d1?.dispose());
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  const withState = async (_state?: string) => ({ ...R2_ENV, DB: d1.db }) as unknown as Env;
  const convexCall = (env: Env, kind: string, path: string, args: Record<string, unknown> = {}, token = PERSON) =>
    relay.fetch(new Request("https://relay.test/v1/cloud/convex", { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${token}` }, body: JSON.stringify({ kind, path, args }) }), env);

  it("rejects unexpected fields before reading or changing a person's seen marks", async () => {
    const env = await withState("d1");
    const call = async (kind: string, path: string, args: Record<string, unknown>) =>
      (await convexCall(env, kind, path, args)).json();
    const before = await call("query", "edit:listSeen", {});
    expect(await call("mutation", "edit:markSeen", { key: "edit:bad", unknown: true })).toMatchObject({
      status: "error", errorMessage: expect.stringMatching(/^ArgumentValidationError/),
    });
    expect(await call("query", "edit:listSeen", { extra: null })).toMatchObject({
      status: "error", errorMessage: expect.stringMatching(/^ArgumentValidationError/),
    });
    expect(await call("query", "edit:listSeen", {})).toEqual(before);
  });

  it("on d1, answers from the ports in Convex's shape, refusals and bad arguments included, and never calls Convex", async () => {
    const upstream = vi.fn();
    vi.stubGlobal("fetch", upstream);
    const env = await withState("d1");
    const marked = (await (await convexCall(env, "mutation", "edit:markSeen", { key: "edit:p1" })).json()) as { status: string; value: { key: string; at: number } };
    expect(marked.status).toBe("success");
    expect(marked.value.key).toBe("edit:p1");
    expect(await (await convexCall(env, "query", "edit:listSeen")).json()).toEqual({ status: "success", value: [marked.value] });
    expect(await (await convexCall(env, "mutation", "edit:markSeen", { key: "p1" })).json()).toMatchObject({ status: "error", errorData: { code: "invalid" } });
    expect(await (await convexCall(env, "mutation", "edit:markSeen", { key: 7 })).json()).toMatchObject({ status: "error", errorMessage: expect.stringMatching(/^ArgumentValidationError/) });
    expect(upstream).not.toHaveBeenCalled();
    expect(await answerOf("edit:markSeen", "query", { db: d1.db, now: Date.now, random: (n) => new Uint8Array(n), origin: "" }, {})).toMatchObject({ status: "error", errorMessage: expect.stringContaining("Could not find public function") });
  });

  it("gives Edit an upload URL it POSTs the project to, once, and gets {storageId} back, as from Convex", async () => {
    const puts: { url: string; body: Uint8Array; type: string | null }[] = [];
    vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
      if (init?.method === "PUT") puts.push({ url, body: new Uint8Array(init.body as Uint8Array), type: new Headers(init.headers).get("content-type") });
      return new Response("", { status: 200 });
    }));
    const env = await withState("d1");
    const first = (await (await convexCall(env, "mutation", "edit:uploadUrl", {})).json()) as { status: string; value: string };
    const second = (await (await convexCall(env, "mutation", "edit:uploadUrl", {})).json()) as { status: string; value: string };
    expect(first.value).toMatch(/^https:\/\/relay\.test\/v1\/cloud\/bodies\/[0-9a-z]{32}\?s=[0-9a-f]{64}$/);
    expect(first.value).not.toBe(second.value);
    const post = (url: string, body: string | null) => relay.fetch(new Request(url, body === null ? {} : { method: "POST", headers: { "content-type": "application/json" }, body }), env);
    const project = '{"version":3,"clips":[]}';
    // No sign-in of its own (the URL is the grant), as Convex's upload URL.
    expect((await post(first.value, null)).status).toBe(405);
    expect((await post(first.value.replace(/s=[0-9a-f]{4}/, "s=0000"), project)).status).toBe(404);
    const uploaded = await post(first.value, project);
    expect(uploaded.status).toBe(200);
    const { storageId } = (await uploaded.json()) as { storageId: string };
    expect(decode(storageId)?.table).toBe(STORAGE);
    expect(first.value).toContain(storageId);
    expect((await post(first.value, project)).status).toBe(404);
    expect(puts).toHaveLength(1);
    expect(puts[0].url).toContain(`/bucket/edit/projects/uploads/${storageId}?`);
    expect(new TextDecoder().decode(puts[0].body)).toBe(project);
    expect(puts[0].type).toBe("application/json");
    const stored = await storedBody(d1.db, storageId);
    expect(stored).toMatchObject({ size: project.length, contentType: "application/json", key: bodyKey(storageId), uploadedBy: "person-t", projectId: null, sha256: await sha256(new TextEncoder().encode(project)) });
    // Two saves from one revision race: each body has its own key.
    const other = (await (await post(second.value, '{"version":3,"clips":[1]}')).json()) as { storageId: string };
    expect(other.storageId).not.toBe(storageId);
    expect(puts[1].url).toContain(`/edit/projects/uploads/${other.storageId}?`);
    // Without the D1 database bound, there's no such route.
    expect((await relay.fetch(new Request(second.value, { method: "POST", body: "{}" }), { ...env, DB: undefined } as Env)).status).toBe(404);
    // An account that edits no video gets no URL.
    // (Convex's forbidden, a 403 as the relay always made it.)
    const refused = await convexCall(env, "mutation", "edit:uploadUrl", {}, NO_VIDEO);
    expect(refused.status).toBe(403);
    expect(await refused.json()).toEqual({ error: "Your account doesn't edit video: ask an admin for a channel at accounts.spheceo.com." });
  });

  it("an upload URL lasts an hour", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => new Response("", { status: 200 })));
    const env = await withState("d1");
    const ctx: PortCtx = { db: d1.db, now: () => Date.now() - UPLOAD_MS - 1, random: (n) => crypto.getRandomValues(new Uint8Array(n)), origin: "https://relay.test" };
    const url = await uploadUrl(ctx, "person-t");
    expect((await relay.fetch(new Request(url, { method: "POST", body: "{}" }), env)).status).toBe(404);
  });
});

describe("project bodies", () => {
  let d1: Local;
  const deleted: string[] = [];
  const store: BodyStore = { put: async () => {}, delete: async (keys) => void deleted.push(...keys) };
  const now = 1_800_000_000_000;
  const body = async (n: number, at: number, by: string | null, project: string | null = null) => {
    const id = encode(STORAGE, bytesOf(n));
    await d1.db.prepare('INSERT INTO "_storage" ("_id", "_creationTime", "sha256", "size", "contentType", "internalId", "key", "uploadedBy", "projectId", "attachedAt") VALUES (?, ?, ?, 2, ?, ?, ?, ?, ?, NULL)').bind(id, at, "x", "application/json", `uuid-${n}`, bodyKey(id), by, project).run();
    return id;
  };
  beforeAll(async () => {
    d1 = await local();
  }, 60_000);
  afterAll(() => d1?.dispose());

  it("is attached by its uploader's commit of one project only, and only while fresh", async () => {
    const id = await body(20, now, "person-t");
    const stored = await storedBody(d1.db, id);
    expect(attachRefusal(null, { projectId: "p1", sub: "person-t", now })?.data.code).toBe("missing_body");
    expect(attachRefusal(stored, { projectId: "p1", sub: "person-o", now })?.data.code).toBe("invalid");
    expect(attachRefusal(stored, { projectId: "p1", sub: "person-t", now: now + ATTACH_MS + 1 })?.data.code).toBe("missing_body");
    expect(attachRefusal(stored, { projectId: "p1", sub: "person-t", now })).toBeNull();
    // (meta.changes counts the change log's row too: 0 or not is what it says.)
    expect((await attach(d1.db, id, "p1", now).run()).meta.changes).toBeGreaterThan(0);
    expect((await attach(d1.db, id, "p2", now).run()).meta.changes).toBe(0);
    expect((await attach(d1.db, id, "p1", now + 5).run()).meta.changes).toBeGreaterThan(0);
    const attached = await storedBody(d1.db, id);
    expect(attachRefusal(attached, { projectId: "p2", sub: "person-t", now })?.data.code).toBe("invalid");
    expect(attachRefusal(attached, { projectId: "p1", sub: "person-o", now: now + 10 * ATTACH_MS })).toBeNull();
    expect((await d1.db.prepare('SELECT "attachedAt" FROM "_storage" WHERE "_id" = ?').bind(id).first<{ attachedAt: number }>())?.attachedAt).toBe(now);
    // Convex's own bodies (the loader's) have no uploader: any commit of their project may take them.
    expect(attachRefusal(await storedBody(d1.db, await body(21, 1, null)), { projectId: "p3", sub: "person-o", now })).toBeNull();
  });

  it("are swept when never attached nor committed after a day; attached, committed or fresh ones stay", async () => {
    const orphan = await body(30, now - ORPHAN_MS - 1, "person-t");
    const fresh = await body(31, now - ORPHAN_MS + 1000, "person-t");
    const attached = await body(32, now - 10 * ORPHAN_MS, "person-t", "p1");
    const committed = await body(33, now - 10 * ORPHAN_MS, null);
    await d1.db.prepare(`INSERT INTO "editProjects" ("_id", "_creationTime", "projectId", "name", "rev", "body", "bodySize", "updatedAt", "updatedBy", "summary") VALUES (?, 1.5, 'p9', 'x', 1.0, ?, 2.0, 1.5, 'person-t', '{}')`).bind(encode(PROJECTS, bytesOf(34)), committed).run();
    await d1.db.prepare('INSERT INTO "_uploads" ("storageId", "secretHash", "by", "createdAt", "expiresAt") VALUES (?, ?, ?, ?, ?), (?, ?, ?, ?, ?)').bind("spent", "h", "person-t", now - UPLOAD_MS - 5, now - 5, "open", "h", "person-t", now, now + UPLOAD_MS).run();
    deleted.length = 0;
    const before = (await d1.db.prepare('SELECT "_id" FROM "_storage" WHERE "_creationTime" < ?').bind(now - ORPHAN_MS).all<{ _id: string }>()).results.map((row) => row._id);
    expect(await sweepBodies(d1.db, store, now)).toEqual({ deleted: before.filter((id) => id !== attached && id !== committed).length });
    expect(deleted).toContain(bodyKey(orphan));
    for (const kept of [fresh, attached, committed]) expect(await storedBody(d1.db, kept)).not.toBeNull();
    expect(await storedBody(d1.db, orphan)).toBeNull();
    expect((await d1.db.prepare('SELECT "storageId" FROM "_uploads"').all<{ storageId: string }>()).results.map((row) => row.storageId)).toEqual(["open"]);
    expect(await sweepBodies(d1.db, store, now)).toEqual({ deleted: 0 });
  });
});

describe("the generic R2 routes and project bodies", () => {
  afterEach(() => vi.unstubAllGlobals());
  const call = (route: string, body: unknown, token = PERSON) =>
    relay.fetch(new Request(`https://relay.test/v1/cloud/${route}`, { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${token}` }, body: JSON.stringify(body) }), R2_ENV as Env);
  const key = "edit/projects/uploads/kg20314s4sy5bvhjrwhcymg1f18jqn5c";

  it("refuse every read, write, copy, listing and delete of a body, admins included", async () => {
    const upstream = vi.fn(async () => new Response("", { status: 200 }));
    vi.stubGlobal("fetch", upstream);
    expect(bodyRefused(key)).not.toBeNull();
    expect(bodyRefused("edit/analysis/x")).toBeNull();
    for (const token of [PERSON, ADMIN]) {
      for (const method of ["GET", "HEAD", "PUT"]) expect((await call("r2/url", { key, method }, token)).status).toBe(403);
      expect((await call("r2/head", { key }, token)).status).toBe(403);
      expect((await call("r2/multipart/create", { key }, token)).status).toBe(403);
      expect((await call("r2/list", { prefix: "edit/projects/" }, token)).status).toBe(403);
      expect((await call("r2/list", { prefix: "edit/projects/uploads/kg" }, token)).status).toBe(403);
      expect((await call("r2/delete", { keys: ["edit/analysis/a.json", key] }, token)).status).toBe(403);
      expect((await call("r2/copy", { from: key, to: "edit/exports/p1/a.json" }, token)).status).not.toBe(200);
    }
    expect(upstream).not.toHaveBeenCalled();
    const body = await (await call("r2/url", { key, method: "GET" }, ADMIN)).json();
    expect(body).toEqual({ error: "A project's file is read only by opening the project in Edit." });
  });

  it("leave bodies out of a wider listing", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => new Response(`<ListBucketResult><Contents><Key>edit/projects/uploads/a</Key><Size>3</Size></Contents><Contents><Key>edit/media/b.mp4</Key><Size>9</Size></Contents><IsTruncated>false</IsTruncated></ListBucketResult>`)));
    const listed = (await (await call("r2/list", { prefix: "edit/" }, ADMIN)).json()) as { objects: { key: string }[] };
    expect(listed.objects.map((object) => object.key)).toEqual(["edit/media/b.mp4"]);
  });
});

describe("projects, locks and bodies on D1", () => {
  const LOCKS = 10_013;
  let d1: Local;
  beforeAll(async () => {
    d1 = await local();
    await d1.db.batch([["editProjects", PROJECTS], ["editLocks", LOCKS], ["_storage", STORAGE]].map(([name, number]) => d1.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, number)));
  }, 60_000);
  afterAll(() => d1?.dispose());
  afterEach(() => {
    vi.unstubAllGlobals();
    forgetProjects();
  });

  it("refuses a body from another table and malformed project operations before taking a lease", async () => {
    const ctx: PortCtx = { db: d1.db, now: Date.now, random: (n) => new Uint8Array(n), origin: "" };
    const projectId = "validation";
    const holder = "laptop";
    const body = { projectId, holder, name: "Test", baseRev: 0, summary: {}, storageId: encode(STORAGE, bytesOf(8)) };
    for (const [path, args] of [
      ["edit:commitProject", { ...body, storageId: encode(PROJECTS, bytesOf(8)) }],
      ["edit:commitProject", { ...body, actor: { sub: "one", name: "One", extra: true } }],
      ["edit:commitProject", { ...body, summary: undefined }],
      ["edit:acquireLock", { projectId, holder, force: "false" }],
      ["edit:acquireLock", { projectId, holder, caller: { sub: "one", admin: false, perms: [3] } }],
      ["edit:renewLock", { projectId }],
      ["edit:releaseLock", { projectId, lockToken: null }],
      ["edit:deleteProject", { projectId, extraneous: "field" }],
    ] as const) {
      expect(await answerOf(path, "mutation", ctx, args), path).toMatchObject({
        status: "error", errorMessage: expect.stringMatching(/^ArgumentValidationError/),
      });
    }
    expect(await d1.db.prepare('SELECT 1 FROM "editLocks" WHERE "projectId" = ?').bind(projectId).first()).toBeNull();
  });

  /** R2 as the relay's S3 calls reach it (a PUT kept, a presigned GET answered, a DELETE dropped); Convex is only counted. */
  const bucket = () => {
    const objects = new Map<string, string>();
    const convex = vi.fn();
    vi.stubGlobal("fetch", vi.fn(async (input: string | Request, init?: RequestInit) => {
      const url = new URL(typeof input === "string" ? input : input.url);
      if (!url.hostname.endsWith(".r2.cloudflarestorage.com")) {
        convex(url.href);
        return Response.json({ status: "success", value: null });
      }
      const key = decodeURIComponent(url.pathname.replace(/^\/bucket\//, ""));
      const method = init?.method ?? "GET";
      if (method === "PUT") objects.set(key, new TextDecoder().decode(init!.body as Uint8Array));
      if (method === "DELETE") objects.delete(key);
      if (method !== "GET") return new Response("", { status: 200 });
      if (url.searchParams.has("list-type")) return new Response("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>");
      const found = objects.get(key);
      return found === undefined ? new Response("", { status: 404 }) : new Response(found);
    }));
    return { objects, convex };
  };
  const onBackend = async (_state?: string) => ({ ...R2_ENV, DB: d1.db }) as unknown as Env;
  type Answer = { status: string; value?: Record<string, unknown> & { token?: string; rev?: number; bodyUrl?: string }; errorData?: Record<string, unknown> };
  const call = async (env: Env, path: string, args: Record<string, unknown>, token = PERSON) => {
    const kind = /:(get|list)/.test(path) ? "query" : "mutation";
    const answer = await relay.fetch(new Request("https://relay.test/v1/cloud/convex", { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${token}` }, body: JSON.stringify({ kind, path, args }) }), env);
    return { code: answer.status, ...((await answer.json()) as Answer) };
  };
  /** A save as every installed Edit makes it (cloud_projects.ts `push`): an upload URL, the JSON POSTed there, its storage id. */
  const upload = async (env: Env, text: string) => {
    const url = (await call(env, "edit:uploadUrl", {})).value as unknown as string;
    const answer = await relay.fetch(new Request(url, { method: "POST", headers: { "content-type": "application/json" }, body: text }), env);
    return ((await answer.json()) as { storageId: string }).storageId;
  };
  const commit = (env: Env, projectId: string, storageId: string, baseRev: number, lockToken?: string) =>
    call(env, "edit:commitProject", { projectId, storageId, baseRev, name: projectId, holder: "Mac A", summary: { style: "bodycam" }, ...(lockToken === undefined ? {} : { lockToken }) });

  it("two saves race from one revision: one commit wins, the other is a conflict, and an old build downloads the winner", async () => {
    const { objects, convex } = bucket();
    const env = await onBackend("d1");
    const lock = await call(env, "edit:acquireLock", { projectId: "race", holder: "Mac A" });
    const token = lock.value!.token!;
    const first = await upload(env, '{"version":3,"rev":1}');
    expect((await commit(env, "race", first, 0, token)).value).toEqual({ rev: 1 });
    // Two saves from rev 1, uploaded and committed at once: each upload its own object, one commit lands.
    const texts = ['{"version":3,"save":"a"}', '{"version":3,"save":"b"}'];
    const ids = await Promise.all(texts.map((text) => upload(env, text)));
    expect(ids[0]).not.toBe(ids[1]);
    const answers = await Promise.all(ids.map((id) => commit(env, "race", id, 1, token)));
    const won = answers.findIndex((answer) => answer.status === "success");
    expect(won).toBeGreaterThanOrEqual(0);
    expect(answers[won]!.value).toEqual({ rev: 2 });
    expect(answers[1 - won]).toMatchObject({ status: "error", errorData: { code: "conflict", rev: 2 } });
    // What every installed build does to open it: getProject, then a plain GET of its bodyUrl.
    const got = await call(env, "edit:getProject", { projectId: "race" });
    expect(got.value).toMatchObject({ rev: 2, lock: { holder: "Mac A" } });
    expect(got.value!.bodyUrl).toContain(`/bucket/${bodyKey(ids[won]!)}?`);
    expect(await (await fetch(got.value!.bodyUrl!)).text()).toBe(texts[won]);
    // The loser's bytes were never overwritten; the replaced body's row went with the commit, its bytes kept for the way back.
    expect(objects.get(bodyKey(ids[1 - won]!))).toBe(texts[1 - won]);
    expect(await storedBody(d1.db, first)).toBeNull();
    expect(objects.has(bodyKey(first))).toBe(true);
    expect((await storedBody(d1.db, ids[won]!))?.projectId).toBe("race");
    // Every write is in the change log, from the commit's own batch.
    const log = (await d1.db.prepare(`SELECT "tbl", "op", "rowId" FROM "_changes" WHERE "tbl" IN ('editProjects', '_storage', 'editLocks') ORDER BY "seq"`).all<{ tbl: string; op: string; rowId: string }>()).results;
    const ops = log.map((entry) => `${entry.tbl} ${entry.op}${entry.rowId === first ? " (first)" : entry.rowId === ids[won] ? " (winner)" : ""}`);
    expect(ops).toEqual(expect.arrayContaining(["editLocks insert", "editProjects insert", "_storage update (first)", "editProjects update", "_storage update (winner)", "_storage delete (first)"]));
    expect(ops.indexOf("_storage delete (first)")).toBeGreaterThan(ops.indexOf("editProjects update"));
    expect(convex).not.toHaveBeenCalled();
  });

  it("a write whose reads changed before it wrote runs again on what's there now, as Convex retries", async () => {
    bucket();
    const ctx = (db: D1): PortCtx => ({ db, now: () => 1_900_000_000_000, random: (n) => crypto.getRandomValues(new Uint8Array(n)), origin: "https://relay.test" });
    await d1.db.prepare('INSERT INTO "editLocks" ("_id", "_creationTime", "projectId", "holder", "token", "until") VALUES (?, 1.0, ?, ?, ?, ?)').bind(encode(LOCKS, bytesOf(70)), "stale", "Mac A", "token-a", 1_900_000_000_000 - 1).run();
    // Mac A renews between Mac B's read (Mac A's lease had run out) and its write.
    let renewed = false;
    const racing: D1 = {
      prepare: (sql) => d1.db.prepare(sql),
      exec: (sql) => d1.db.exec(sql),
      batch: async (statements) => {
        if (!renewed && statements.length === 2) {
          renewed = true;
          await d1.db.prepare('UPDATE "editLocks" SET "until" = ? WHERE "projectId" = ?').bind(1_900_000_120_000, "stale").run();
        }
        return d1.db.batch(statements);
      },
    };
    const answer = await answerOf("edit:acquireLock", "mutation", ctx(racing), { projectId: "stale", holder: "Mac B" });
    expect(renewed).toBe(true);
    expect(answer).toEqual({ status: "success", value: { acquired: false, heldBy: "Mac A", until: 1_900_000_120_000 } });
    expect(await d1.db.prepare('SELECT "holder", "token" FROM "editLocks" WHERE "projectId" = ?').bind("stale").first()).toEqual({ holder: "Mac A", token: "token-a" });
    // A guard that never holds gives up after TRIES, and nothing is written.
    const always: D1 = { ...racing, batch: async (statements) => (statements.length === 2 ? Promise.reject(new Error("D1_ERROR: malformed JSON: SQLITE_ERROR")) : d1.db.batch(statements)) };
    vi.spyOn(console, "error").mockImplementationOnce(() => {});
    await expect(answerOf("edit:acquireLock", "mutation", ctx(always), { projectId: "elsewhere", holder: "Mac B" })).rejects.toThrow(`changed ${TRIES} times`);
    expect(await d1.db.prepare('SELECT 1 FROM "editLocks" WHERE "projectId" = ?').bind("elsewhere").first()).toBeNull();
    // Through the relay, giving up (or D1 failing) is a 502 Edit asks again after, as Convex unreachable is.
    vi.spyOn(console, "error").mockImplementationOnce(() => {});
    const env = { ...(await onBackend("d1")), DB: always } as unknown as Env;
    const relayed = await call(env, "edit:acquireLock", { projectId: "elsewhere", holder: "Mac B" });
    expect(relayed.code).toBe(502);
    expect(String((relayed as unknown as { error: string }).error)).toContain(`changed ${TRIES} times`);
  });

  it("the relay's own project checks read D1 on d1 and Convex otherwise; internal functions answer no client", async () => {
    const { convex } = bucket();
    const env = await onBackend("d1");
    const id = await upload(env, '{"version":3}');
    expect((await commit(env, "mine", id, 0)).value).toEqual({ rev: 1 });
    // Another kind's editor is refused by the relay itself, from D1's card.
    const refused = await call(env, "edit:acquireLock", { projectId: "mine", holder: "Mac I", force: true }, INTERROGATION);
    expect(refused.code).toBe(403);
    const cards = (await backendOf(env as never)!.projects())!;
    expect(cards.map((card) => (card as { projectId: string }).projectId)).toContain("mine");
    expect(await backendOf(env as never)!.project("mine")).toMatchObject({ projectId: "mine", summary: { style: "bodycam" }, rev: 1 });
    // A project's fonts are listed by whoever may work on it (Dec 21: only an admin could, so nobody else had them).
    const list = async (prefix: string, token: string) =>
      (await relay.fetch(new Request("https://relay.test/v1/cloud/r2/list", { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${token}` }, body: JSON.stringify({ prefix }) }), env)).status;
    expect(await list("edit/exports/mine/fonts/", PERSON)).toBe(200);
    expect(await list("edit/exports/mine/fonts/", INTERROGATION)).toBe(403);
    expect(await list("edit/exports/mine/", PERSON)).toBe(403);
    expect(convex).not.toHaveBeenCalled();
    // The sweep is internal: no client reaches it, from a port or through the relay.
    expect(await answerOf("edit:sweepUploads", "mutation", { db: d1.db, now: Date.now, random: (n) => new Uint8Array(n), origin: "" }, {})).toMatchObject({ errorMessage: expect.stringContaining("Could not find public function") });
    expect((await call(env, "edit:sweepUploads", {})).code).toBe(403);
  });

  it("takes a body Convex stored before the switch, by the id Convex gave it (the loader's copy)", async () => {
    const { objects } = bucket();
    const env = await onBackend("d1");
    // As the loader copies one (scripts/d1/load.ts): Convex's id, its bytes under that id, no uploader.
    const convexId = encode(STORAGE, bytesOf(90));
    await d1.db.prepare('INSERT INTO "_storage" ("_id", "_creationTime", "sha256", "size", "contentType", "internalId", "key", "uploadedBy", "projectId", "attachedAt") VALUES (?, ?, ?, 15, ?, ?, ?, NULL, NULL, NULL)').bind(convexId, Date.now() - 2 * 3_600_000, "x", "application/json", "uuid-90", bodyKey(convexId)).run();
    objects.set(bodyKey(convexId), '{"version":3.0}');
    expect((await commit(env, "copied", convexId, 0)).value).toEqual({ rev: 1 });
    const got = await call(env, "edit:getProject", { projectId: "copied" });
    expect(await (await fetch(got.value!.bodyUrl!)).text()).toBe('{"version":3.0}');
    expect(got.value).toMatchObject({ rev: 1, bodySize: 15 });
    // An id that was never stored (uploaded to Convex after the last copy) is missing, and Edit's next save uploads here.
    expect((await commit(env, "copied", encode(STORAGE, bytesOf(91)), 1)).errorData).toMatchObject({ code: "missing_body" });
  });

  it("refuses, past Convex's checks, a commit of someone else's upload or of one past its attach window; a copied one has neither", async () => {
    const { objects } = bucket();
    const env = await onBackend("d1");
    const stored = async (n: number, by: string | null, age: number) => {
      const id = encode(STORAGE, bytesOf(n));
      await d1.db.prepare('INSERT INTO "_storage" ("_id", "_creationTime", "sha256", "size", "contentType", "internalId", "key", "uploadedBy", "projectId", "attachedAt") VALUES (?, ?, ?, 2, ?, ?, ?, ?, NULL, NULL)').bind(id, Date.now() - age, "x", "application/json", `uuid-${n}`, bodyKey(id), by).run();
      objects.set(bodyKey(id), "{}");
      return id;
    };
    // Another person's upload URL is theirs alone: the URL was the grant, and only to them.
    const theirs = await stored(100, "person-o", 60_000);
    expect((await commit(env, "window", theirs, 0)).errorData).toMatchObject({ code: "invalid", message: "That upload is someone else's." });
    // One's own, but older than a commit follows its upload: gone, as Convex's sweep would have made it; Edit uploads again.
    const stale = await stored(101, "person-t", ATTACH_MS + 1);
    expect((await commit(env, "window", stale, 0)).errorData).toMatchObject({ code: "missing_body" });
    const fresh = await stored(102, "person-t", ATTACH_MS - 60_000);
    expect((await commit(env, "window", fresh, 0)).value).toEqual({ rev: 1 });
    // A body copied from Convex has no uploader: anyone who may work on the project commits it, until the sweep takes it.
    const copied = await stored(103, null, ATTACH_MS + 60_000);
    const lock = await call(env, "edit:acquireLock", { projectId: "window", holder: "Mac A" });
    expect((await commit(env, "window", copied, 1, lock.value!.token!)).value).toEqual({ rev: 2 });
    // Both are checked where Convex checks the body is there (before the lease): someone else's upload over a live lease is `invalid`, an admin's too.
    const other = await stored(104, "person-o", 60_000);
    expect((await call(env, "edit:commitProject", { projectId: "window", storageId: other, baseRev: 2, name: "w", holder: "Mac B", summary: { style: "bodycam" } }, ADMIN)).errorData).toMatchObject({ code: "invalid" });
  });

  it("sweeps day-old uploads no project kept, once a day and only on D1", async () => {
    const { objects } = bucket();
    const old = encode(STORAGE, bytesOf(80));
    await d1.db.prepare('INSERT INTO "_storage" ("_id", "_creationTime", "sha256", "size", "contentType", "internalId", "key", "uploadedBy", "projectId", "attachedAt") VALUES (?, ?, ?, 2, ?, ?, ?, ?, NULL, NULL)').bind(old, Date.now() - ORPHAN_MS - 1, "x", "application/json", "uuid-80", bodyKey(old), "person-t").run();
    objects.set(bodyKey(old), "{}");
    const swept = await sweepUploads((await onBackend("d1")) as never);
    expect(swept?.removed).toBeGreaterThanOrEqual(1);
    expect(await storedBody(d1.db, old)).toBeNull();
    expect(objects.has(bodyKey(old))).toBe(false);
  });
});
