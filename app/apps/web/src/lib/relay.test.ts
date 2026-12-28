import * as fs from "node:fs";

import { createLocalJWKSet, exportJWK, generateKeyPair, SignJWT } from "jose";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { readCutOffsWith, useKeys } from "../../../relay/src/auth";
import { postObject } from "../../../relay/src/http";
import { atMost, emptyCleanups, forgetProjects, sweepFootage, validKey, validPrefix, scriptFileReadable } from "../../../relay/src/cloud";
import { bodyKey } from "../../../relay/src/db/bodies";
import { stringify } from "../../../relay/src/db/cjson";
import type { D1 } from "../../../relay/src/db/d1";
import { encode } from "../../../relay/src/db/ids";
import { local, type Local } from "../../../relay/src/db/local";
import { insertOf, rowOf, SCHEMA } from "../../../relay/src/db/rows";
import { SCRIPT_CLEANUP_KIND } from "../../../relay/src/db/ports/script-archive-plan";
import { presign } from "../../../relay/src/r2";
import { forgetScripts } from "../../../relay/src/script_cloud";
import relay, { TranscriptionBudget, type Env } from "../../../relay/src/index";
import { signed } from "../../../relay/src/transcribe_jobs";
import { DOC_KIND_PROPERTY, DOC_SCRIPT_PROPERTY, DOCS_FOLDER, OLD_SCRIPT_ROUTE, renamedCall, SCRIPT_APP, SCRIPT_KEYS, SCRIPTS_TABLE } from "../../../relay/src/script_names";

const NUMBERS = new Map(Object.keys(SCHEMA.tables).map((name, i) => [name, name === "_storage" ? 540 : 10_001 + i]));
let d1: Local;

async function putRow(db: D1, table: string, fields: Record<string, unknown>, at = 1_800_000_000_000): Promise<string> {
  const id = encode(NUMBERS.get(table)!, crypto.getRandomValues(new Uint8Array(16)));
  const { row, problems } = rowOf(table, stringify({ _id: id, _creationTime: at, ...fields }));
  if (problems.length > 0) throw new Error(`${table}: ${problems.join(", ")}`);
  const { sql, values } = insertOf(table, { ...row, ...(table === "_storage" ? { key: bodyKey(id) } : {}) });
  await db.prepare(sql).bind(...values).run();
  return id;
}

async function clearD1(...tables: string[]) {
  await d1.db.batch(tables.map((t) => d1.db.prepare(`DELETE FROM "${t}"`)));
}

async function seedProject(p: Record<string, unknown>) {
  const body = await putRow(d1.db, "_storage", { sha256: "x", size: 2n, contentType: "application/json", internalId: `u-${String(p.projectId)}-${Math.random()}` });
  await putRow(d1.db, "editProjects", { name: String(p.projectId), rev: 1, body, bodySize: 2, updatedAt: 1, updatedBy: "s", ...p });
}

async function seedScript(s: Record<string, unknown>) {
  await putRow(d1.db, SCRIPTS_TABLE, { title: String(s.scriptId), rev: 1, bodyKey: `${SCRIPT_KEYS}scripts/${String(s.scriptId)}/body/1-ff.json`, bodySize: 2, summary: {}, files: [], updatedAt: 1, changedAt: 1, updatedBy: "s", ...s });
}

/** A signed-in person's token (every permission), checked against a key of the test's own. */
let PERSON = "";
/** The same person's token with their name, email and Google photo. */
let NAMED = "";
/** Kinds of video (contract v2): a subtitler, a bodycam editor (the same person-t), an admin. */
let SUBS = "";
let EDITOR = "";
let ADMIN = "";
/** Script mode: someone who writes interrogation scripts and shares their reviews, and an Edit-only editor. */
let SCRIPTER = "";
let USE_ONLY = "";
/** A token from before commentary and horror were taken out (Dec 2026), still carrying their ids. */
let OLD_KINDS = "";
beforeAll(async () => {
  d1 = await local();
  await d1.db.batch([...NUMBERS].map(([name, number]) => d1.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, number)));
  const { privateKey, publicKey } = await generateKeyPair("RS256", { extractable: true });
  useKeys(createLocalJWKSet({ keys: [{ ...(await exportJWK(publicKey)), kid: "t1", alg: "RS256" }] }));
  // Nobody cut off (the accounts site's list), unless a test says so.
  readCutOffsWith(async () => Response.json({ at: Date.now(), revoked: [] }));
  PERSON = await new SignJWT({ perms: ["use", "cloud", "drive", "ai", "export", "edit.bodycam"], admin: false }).setProtectedHeader({ alg: "RS256", kid: "t1" }).setIssuer("https://accounts.spheceo.com").setAudience("edit").setSubject("person-t").setIssuedAt().setExpirationTime("1h").sign(privateKey);
  NAMED = await new SignJWT({ perms: ["use", "edit.bodycam"], admin: false, name: "Some One", email: "someone@gmail.com", picture: "https://lh3.googleusercontent.com/a/someone=s96-c" }).setProtectedHeader({ alg: "RS256", kid: "t1" }).setIssuer("https://accounts.spheceo.com").setAudience("edit").setSubject("person-t").setIssuedAt().setExpirationTime("1h").sign(privateKey);
  const sign = (claims: Record<string, unknown>, sub = "person-t") => new SignJWT(claims).setProtectedHeader({ alg: "RS256", kid: "t1" }).setIssuer("https://accounts.spheceo.com").setAudience("edit").setSubject(sub).setIssuedAt().setExpirationTime("1h").sign(privateKey);
  SUBS = await sign({ perms: ["use", "video.subtitles"], admin: false }, "person-s");
  EDITOR = await sign({ perms: ["use", "edit.bodycam", "video.subtitles"], admin: false });
  ADMIN = await sign({ perms: ["use"], admin: true }, "person-a");
  SCRIPTER = await sign({ perms: ["use", "scripts.interrogation"], admin: false }, "person-w");
  USE_ONLY = await sign({ perms: ["use", "cloud", "drive"], admin: false }, "person-u");
  OLD_KINDS = await sign({ perms: ["use", "edit.commentary", "edit.horror", "scripts.commentary"], admin: false }, "person-o");
  vi.spyOn(console, "log").mockImplementation(() => {});
}, 60_000);
afterAll(async () => {
  useKeys(null);
  readCutOffsWith(null);
  await d1?.dispose();
});

function dailyStorage() {
  const values = new Map<string, number>();
  let chain = Promise.resolve();
  type Storage = ConstructorParameters<typeof TranscriptionBudget>[0]["storage"];
  const storage: Storage = {
    get: async <T>(key: string) => values.get(key) as T | undefined,
    put: async (key: string, value: number) => { values.set(key, value); },
    transaction: <T>(callback: (store: Storage) => Promise<T>): Promise<T> => {
      const result = chain.then(() => callback(storage));
      chain = result.then(() => {}); return result;
    },
    setAlarm: async () => {}, deleteAll: async () => { values.clear(); },
  };
  return { storage, values };
}

describe("relay atomic spend reservations", () => {
  it("counts concurrent in-flight requests before permitting more spend", async () => {
    const { storage, values } = dailyStorage();
    const budget = new TranscriptionBudget({ storage }, { DAILY_BYTES_PER_IP: "100", DAILY_BYTES_TOTAL: "120", MAX_UPLOAD_BYTES: "100" } as Env);
    const reserve = (client: string, size: number) => budget.fetch(new Request("https://budget/reserve", { method: "POST", body: JSON.stringify({ client: client.repeat(64), size }) }));
    const responses = await Promise.all([reserve("a", 70), reserve("a", 70), reserve("b", 70)]);
    expect(responses.map(response => response.status)).toEqual([200, 429, 429]);
    expect(values.get("all")).toBe(70);
    expect((await reserve("b", 50)).status).toBe(200);
    expect(values.get("all")).toBe(120);
    // A recording heard by link goes past one request's limit (Nov 1: every 5-hour job was refused here); the day's caps still hold.
    const job = (client: string, size: number) => budget.fetch(new Request("https://budget/reserve", { method: "POST", body: JSON.stringify({ client: client.repeat(64), size, job: true }) }));
    await budget.alarm();
    expect((await reserve("c", 110)).status).toBe(400);
    expect((await job("c", 110)).status).toBe(429);
    const roomy = new TranscriptionBudget({ storage }, { DAILY_BYTES_PER_IP: "1000", DAILY_BYTES_TOTAL: "1000", MAX_UPLOAD_BYTES: "100" } as Env);
    expect((await roomy.fetch(new Request("https://budget/reserve", { method: "POST", body: JSON.stringify({ client: "d".repeat(64), size: 500, job: true }) }))).status).toBe(200);
    expect((await roomy.fetch(new Request("https://budget/reserve", { method: "POST", body: JSON.stringify({ client: "d".repeat(64), size: 500 }) }))).status).toBe(400);
    await budget.alarm(); expect(values.size).toBe(0);
  });

  it("reserves a voice or map allowance once, without charging a rejected request", async () => {
    const { storage, values } = dailyStorage();
    const env = { DAILY_SPEECH_CHARS_PER_IP: "4", DAILY_SPEECH_CHARS_TOTAL: "6", DAILY_MAP_SESSIONS_PER_IP: "1", DAILY_MAP_SESSIONS_TOTAL: "2" };
    const budget = new TranscriptionBudget({ storage }, env as Env);
    const client = "a".repeat(64);
    const take = (path: string, who = client, chars = 4) => budget.fetch(new Request("https://budget/" + path, {
      method: "POST", body: JSON.stringify({ client: who, chars }),
    }));
    expect((await take("speech", client, 0.5)).status).toBe(400);
    expect((await take("speech")).status).toBe(200);
    expect((await take("speech", client, 1)).status).toBe(429);
    expect((await take("speech", "b".repeat(64))).status).toBe(429);
    expect(values.get("speech")).toBe(4);
    expect(values.has("speech:" + "b".repeat(64))).toBe(false);
    expect((await take("maps")).status).toBe(200);
    expect((await take("maps")).status).toBe(429);
    expect(values.get("maps")).toBe(1);
    expect((await take("isolate", client)).status).toBe(400);
    expect(values.has("isolate")).toBe(false);
  });

  it("rejects malformed daily limits before a billable call", async () => {
    const { storage, values } = dailyStorage();
    const budget = new TranscriptionBudget({ storage }, {
      DAILY_BYTES_PER_IP: "10", DAILY_BYTES_TOTAL: "missing", MAX_UPLOAD_BYTES: "10",
      DAILY_SPEECH_CHARS_PER_IP: "bad", DAILY_SPEECH_CHARS_TOTAL: "10",
    } as Env);
    for (const name of ["speech", "reserve", "maps"]) {
      const response = await budget.fetch(new Request("https://budget/" + name, {
        method: "POST", body: JSON.stringify({ client: "a".repeat(64), size: 5, chars: 4 }),
      }));
      expect(response.status).toBe(503);
    }
    expect(values.size).toBe(0);
  });

  it("keeps disabled re-hearing separate from new imports and refuses corrupt counters", async () => {
    const { storage, values } = dailyStorage();
    const budget = new TranscriptionBudget({ storage }, {
      MAX_UPLOAD_BYTES: "50", DAILY_BYTES_PER_IP: "100", DAILY_BYTES_TOTAL: "100", DAILY_REHEAR_BYTES: "0",
    } as Env);
    const client = "a".repeat(64);
    const take = (again: boolean) => budget.fetch(new Request("https://budget/reserve", {
      method: "POST", body: JSON.stringify({ client, size: 25, again }),
    }));
    expect((await take(true)).status).toBe(429);
    expect((await take(false)).status).toBe(200);
    values.set("all", NaN);
    expect((await take(false)).status).toBe(503);
    expect(values.get("ip:" + client)).toBe(25);
    expect(values.has("again")).toBe(false);
  });

  it("counts map lookups per account and across everyone", async () => {
    const { storage } = dailyStorage();
    const budget = new TranscriptionBudget({ storage }, { DAILY_LOOKUPS_PER_IP: "2", DAILY_LOOKUPS_TOTAL: "3" } as Env);
    // Map lookups: two a day for this account, three for everyone.
    const lookup = (client: string) => budget.fetch(new Request("https://budget/lookups", { method: "POST", body: JSON.stringify({ client: client.repeat(64) }) }));
    expect([(await lookup("a")).status, (await lookup("a")).status, (await lookup("a")).status, (await lookup("b")).status, (await lookup("c")).status]).toEqual([200, 200, 429, 200, 429]);
  });

  it("hearing footage again for its names gets only a share of the day; new footage still gets the rest", async () => {
    const { storage, values } = dailyStorage();
    const budget = new TranscriptionBudget({ storage }, { DAILY_BYTES_PER_IP: "100", DAILY_BYTES_TOTAL: "100", DAILY_REHEAR_BYTES: "30", MAX_UPLOAD_BYTES: "100" } as Env);
    const reserve = (size: number, again: boolean) => budget.fetch(new Request("https://budget/reserve", { method: "POST", body: JSON.stringify({ client: "a".repeat(64), size, again }) }));
    expect((await reserve(20, true)).status).toBe(200);
    expect((await reserve(20, true)).status).toBe(429);
    expect((await reserve(70, false)).status).toBe(200);
    expect(values.get("all")).toBe(90);
  });
});

describe("relay request bodies", () => {
  const send = (body: ReadableStream<Uint8Array>, limit: number) =>
    postObject(new Request("https://relay.test/", { method: "POST", body, duplex: "half" } as RequestInit), limit);

  it("decodes split Unicode at the exact limit and refuses another byte", async () => {
    const original = { word: "café 🌎" };
    const bytes = new TextEncoder().encode(JSON.stringify(original));
    const split = () => new ReadableStream<Uint8Array>({
      start(controller) {
        for (const byte of bytes) controller.enqueue(Uint8Array.of(byte));
        controller.close();
      },
    });
    expect(await send(split(), bytes.length)).toEqual(original);
    expect(await send(split(), bytes.length - 1)).toMatchObject({ status: 413 });
  });

  it("cancels an oversized input without waiting for another chunk", async () => {
    const cancel = vi.fn();
    const body = new ReadableStream<Uint8Array>({
      start(controller) { controller.enqueue(new Uint8Array(12)); },
      cancel,
    });
    expect(await send(body, 10)).toMatchObject({ status: 413 });
    expect(cancel).toHaveBeenCalledOnce();
    expect(body.locked).toBe(false);
  });

  it("releases an interrupted input and reports malformed JSON", async () => {
    const body = new ReadableStream<Uint8Array>({
      start(controller) { controller.error(new Error("disconnected")); },
    });
    expect(await send(body, 100)).toMatchObject({ status: 400 });
    expect(body.locked).toBe(false);
  });
});

describe("relay cloud endpoints", () => {
  const envOf = (extra: Partial<Env> = {}) => ({
    R2_ACCOUNT_ID: "account",
    R2_ACCESS_KEY_ID: "AKID",
    R2_SECRET_ACCESS_KEY: "SECRET",
    R2_BUCKET: "bucket",
    DB: d1.db,
    ...extra,
  }) as Env;
  const call = (route: string, body: unknown, options: { token?: string | null; env?: Env; method?: string } = {}) => {
    const headers: Record<string, string> = { "content-type": "application/json" };
    const token = options.token === undefined ? PERSON : options.token;
    if (token !== null) headers.authorization = `Bearer ${token}`;
    const method = options.method ?? "POST";
    return relay.fetch(new Request(`https://relay.test/v1/cloud/${route}`, { method, headers, body: method === "GET" ? undefined : JSON.stringify(body) }), options.env ?? envOf());
  };
  afterEach(() => { vi.unstubAllGlobals(); forgetProjects(); forgetScripts(); });

  it.each([
    ["cloud/r2/head", 8],
    ["cloud/scripts/r2/head", 8],
    ["ideas/convex", 1],
    ["machines/call", 1],
  ] as const)("counts actual bytes before handling %s", async (path, mib) => {
    const upstream = vi.fn(async () => new Response("unexpected upstream", { status: 500 }));
    vi.stubGlobal("fetch", upstream);
    const send = (body: string) => relay.fetch(new Request("https://relay.test/v1/" + path, {
      method: "POST", headers: { authorization: `Bearer ${ADMIN}` }, body,
    }), envOf());
    expect((await send("[]")).status).toBe(400);
    const large = await send(JSON.stringify({ note: "🌎".repeat(mib * 256 * 1024) }));
    expect(large.status).toBe(413);
    expect(await large.json()).toEqual({ error: "Request too large." });
    expect(upstream).not.toHaveBeenCalled();
  });

  it.each([["r2", "edit/test.bin"], ["scripts/r2", `${SCRIPT_KEYS}test.bin`]])(
    "completes %s multipart uploads and reports R2 failures",
    async (route, key) => {
      const upstream = vi.fn(async (_url: string, init: RequestInit) => {
        if (init.method === "HEAD") return new Response(null, { headers: { "content-length": "12", "content-type": "application/octet-stream" } });
        if (init.method === "DELETE") return new Response(null, { status: 404 });
        if (init.body === undefined) return new Response("<UploadId>upload</UploadId>");
        if (String(init.body).includes("bad")) return new Response("<Error><Code>InvalidPart</Code><Message>Missing part</Message></Error>");
        return new Response("<CompleteMultipartUploadResult><ETag>&quot;done&quot;</ETag></CompleteMultipartUploadResult>");
      });
      vi.stubGlobal("fetch", upstream);
      const request = (path: string, fields: Record<string, unknown> = {}) => call(`${route}/${path}`, { key, ...fields }, { token: ADMIN });
      expect(await (await request("multipart/create", { contentType: "application/octet-stream" })).json()).toEqual({ uploadId: "upload" });
      const urls = await (await request("multipart/urls", { uploadId: "upload", parts: [2, 1] })).json() as { urls: Record<string, string> };
      for (const part of ["1", "2"]) {
        const url = new URL(urls.urls[part]!);
        expect(url.pathname).toBe(`/bucket/${key}`);
        expect(url.searchParams.get("partNumber")).toBe(part);
        expect(url.searchParams.get("uploadId")).toBe("upload");
        expect(url.searchParams.get("X-Amz-Expires")).toBe("3600");
      }
      const parts = [{ partNumber: 2, etag: "b" }, { partNumber: 1, etag: '"a&"' }];
      const completed = await request("multipart/complete", { uploadId: "upload", parts });
      expect(await completed.json()).toEqual({ ok: true, size: 12, etag: '"done"' });
      expect(upstream.mock.calls[1]?.[1].body).toBe(
        "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>&quot;a&amp;&quot;</ETag></Part><Part><PartNumber>2</PartNumber><ETag>b</ETag></Part></CompleteMultipartUpload>",
      );
      const refused = await request("multipart/complete", { uploadId: "upload", parts: [{ partNumber: 1, etag: "bad" }] });
      expect(refused.status).toBe(502);
      expect(await refused.json()).toEqual({ error: "R2: InvalidPart: Missing part" });
      expect(await (await request("head")).json()).toEqual({ exists: true, size: 12, contentType: "application/octet-stream" });
      expect(await (await request("multipart/abort", { uploadId: "upload" })).json()).toEqual({ ok: true });
    },
  );

  it("makes import master PUT and multipart completion create-only", async () => {
    const key = `edit/originals/sha256/${"a".repeat(64)}/camera.master.mp4`;
    const upstream = vi.fn(async (_url: string, _init: RequestInit) =>
      new Response("<Error><Code>PreconditionFailed</Code></Error>", { status: 412 }),
    );
    vi.stubGlobal("fetch", upstream);
    const put = await call("r2/url", { key, method: "PUT", createOnly: true }, { token: ADMIN });
    const signed = new URL((await put.json() as { url: string }).url);
    expect(signed.searchParams.get("X-Amz-SignedHeaders")).toBe("host;if-none-match");
    const completed = await call("r2/multipart/complete", {
      key,
      uploadId: "import",
      parts: [{ partNumber: 1, etag: "one" }],
    }, { token: ADMIN });
    expect(await completed.json()).toEqual({ exists: true });
    expect(upstream).toHaveBeenCalledTimes(1);
    expect(new Headers(upstream.mock.calls[0]?.[1].headers).get("if-none-match")).toBe("*");
  });

  it("refuses every request without a signed-in person's token, the old shared one included", async () => {
    const upstream = vi.fn(); vi.stubGlobal("fetch", upstream);
    const body = { key: "edit/a.mp4", method: "GET" };
    expect((await call("r2/url", body, { token: null })).status).toBe(401);
    expect((await call("r2/url", body, { token: "wrong" })).status).toBe(401);
    // The retired shared token, even on a relay that still had it set.
    expect((await call("r2/url", body, { token: "cloud-secret" })).status).toBe(401);
    expect((await call("r2/url", body, { token: "" })).status).toBe(401);
    expect((await call("convex", { kind: "query", path: "edit:get" }, { token: "wrong" })).status).toBe(401);
    expect((await call("r2/url", body, { method: "GET" })).status).toBe(405);
    expect((await call("r2/url", body)).status).toBe(200);
    expect((await call("r2/constructor", body)).status).toBe(404);
    expect((await call("r2/head", { key: "edit/a" }, { env: envOf({ R2_BUCKET: undefined }) })).status).toBe(503);
    expect(upstream).not.toHaveBeenCalled();
  });

  it("reads script mode's scripts for the handoff, never writes them, and calls only edit:, reviews: and the script reads", async () => {
    await clearD1(SCRIPTS_TABLE, "reviews", "reviewVersions", "reviewNotes", "editProjects");
    expect(scriptFileReadable(`${SCRIPT_KEYS}scripts/abc/body/3-ff.json`)).toBe(true);
    for (const key of [`${SCRIPT_KEYS}lessons.json`, `${SCRIPT_KEYS}scripts/../x`, `${SCRIPT_KEYS}scripts/a//b`, "repack/scripts/a"]) expect(scriptFileReadable(key)).toBe(false);
    expect((await call("r2/url", { key: `${SCRIPT_KEYS}scripts/abc/body/3-ff.json` })).status).toBe(200);
    expect((await call("r2/url", { key: `${SCRIPT_KEYS}scripts/abc/body/3-ff.json`, method: "PUT" })).status).toBe(400);
    expect((await call("convex", { kind: "query", path: "scripts:getScript", args: { scriptId: "abc" } })).status).toBe(200);
    expect((await call("convex", { kind: "mutation", path: "scripts:commitScript", args: {} })).status).toBe(403);
    expect((await call("convex", { kind: "mutation", path: "records:anything", args: {} })).status).toBe(403);
    // A review call is always Edit's, whatever it says.
    const pub = await call("convex", { kind: "mutation", path: "reviews:publish", args: { app: SCRIPT_APP, sourceId: "p1", title: "P1", kind: "video", key: "edit/reviews/p1/v1/v.mp4", meta: {}, by: "s" } });
    expect(pub.status).toBe(200);
    expect(await d1.db.prepare('SELECT "app" FROM "reviews" WHERE "sourceId" = ?').bind("p1").first()).toEqual({ app: "edit" });
    // Only the reviews functions Edit calls, each as its kind.
    expect((await call("convex", { kind: "mutation", path: "reviews:setAccess", args: {} })).status).toBe(403);
    expect((await call("convex", { kind: "mutation", path: "reviews:get", args: {} })).status).toBe(403);
    expect((await call("convex", { kind: "query", path: "reviews:get", args: { app: SCRIPT_APP, sourceId: "p1" } })).status).toBe(200);
    // Deleting a review link for good: anyone signed in, always Edit's review.
    const remove = (token: string) => call("convex", { kind: "mutation", path: "reviews:remove", args: { app: SCRIPT_APP, sourceId: "p1" } }, { token });
    expect((await call("convex", { kind: "query", path: "reviews:remove", args: {} }, { token: ADMIN })).status).toBe(403);
    for (const token of [PERSON, EDITOR, USE_ONLY, SCRIPTER, ADMIN]) {
      expect((await remove(token)).status).toBe(200);
    }
    expect(await d1.db.prepare('SELECT 1 FROM "reviews" WHERE "app" = ? AND "sourceId" = ?').bind("edit", "p1").first()).toBeNull();
  });

  it("Script mode's cloud keeps its rules: reads for who writes or edits the script's kind, writes for script work of the script's kind, reviews under the scripts' app", async () => {
    await clearD1(SCRIPTS_TABLE, "reviews", "reviewVersions", "reviewNotes");
    await seedScript({ scriptId: "a", summary: { kind: "interrogation" } });
    vi.stubGlobal("fetch", async () => new Response(null, { status: 204 }));
    const scriptCall = (route: string, body: unknown, token: string) => call(`scripts/${route}`, body, { token });
    // Reading: the interrogation scripter and an admin; a bodycam editor and a subtitler not.
    expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}scripts/a/body/1-ff.json` }, SCRIPTER)).status).toBe(200);
    expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}scripts/a/body/1-ff.json` }, ADMIN)).status).toBe(200);
    expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}scripts/a/body/1-ff.json` }, EDITOR)).status).toBe(403);
    expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}scripts/a/body/1-ff.json` }, SUBS)).status).toBe(403);
    expect((await scriptCall("convex", { kind: "query", path: "scripts:listScripts" }, EDITOR)).status).toBe(200);
    // Writing needs script work: an Edit-only editor can't, a scripter can.
    expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}scripts/a/body/2-ff.json`, method: "PUT" }, EDITOR)).status).toBe(403);
    expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}scripts/a/body/2-ff.json`, method: "PUT" }, SCRIPTER)).status).toBe(200);
    // The shared lessons need review.lessons.
    expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}lessons.json`, method: "PUT" }, SCRIPTER)).status).toBe(403);
    expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}lessons.json`, method: "PUT" }, ADMIN)).status).toBe(200);
    // `use` with no capability is no one's admin: it reads no script, and writes nothing.
    expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}scripts/a/body/1-ff.json` }, USE_ONLY)).status).toBe(403);
    expect((await scriptCall("convex", { kind: "mutation", path: "scripts:commitScript", args: { summary: { kind: "interrogation" } } }, USE_ONLY)).status).toBe(403);
    expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}lessons.json`, method: "PUT" }, USE_ONLY)).status).toBe(403);
    // A commit of the scripter's own kind goes through; another kind's doesn't.
    expect((await scriptCall("convex", { kind: "mutation", path: "scripts:commitScript", args: { scriptId: "a", summary: { kind: "interrogation" } } }, SCRIPTER)).status).toBe(200);
    expect((await scriptCall("convex", { kind: "mutation", path: "scripts:commitScript", args: { scriptId: "a", summary: { kind: "courtroom" } } }, SCRIPTER)).status).toBe(403);
    expect((await scriptCall("convex", { kind: "mutation", path: "scripts:commitScript", args: { summary: { kind: "interrogation" } } }, EDITOR)).status).toBe(403);
    // Reviews: shared by who writes the script, always under the scripts' app.
    expect((await scriptCall("convex", { kind: "mutation", path: "reviews:publish", args: { app: "edit", sourceId: "a" } }, EDITOR)).status).toBe(403);
    expect((await scriptCall("convex", { kind: "mutation", path: "reviews:publish", args: { app: "edit", sourceId: "a", title: "A", kind: "script", key: `${SCRIPT_KEYS}reviews/a/v1/s.json`, meta: {}, by: "w" } }, SCRIPTER)).status).toBe(200);
    expect(await d1.db.prepare('SELECT "app" FROM "reviews" WHERE "sourceId" = ?').bind("a").first()).toEqual({ app: SCRIPT_APP });
    // A script's review link is deleted by who writes the script.
    expect((await scriptCall("convex", { kind: "mutation", path: "reviews:remove", args: { app: "edit", sourceId: "a" } }, EDITOR)).status).toBe(403);
    expect((await scriptCall("convex", { kind: "mutation", path: "reviews:remove", args: { app: "edit", sourceId: "a" } }, USE_ONLY)).status).toBe(403);
    expect((await scriptCall("convex", { kind: "mutation", path: "reviews:remove", args: { app: "edit", sourceId: "a" } }, SCRIPTER)).status).toBe(200);
    expect(await d1.db.prepare('SELECT 1 FROM "reviews" WHERE "app" = ? AND "sourceId" = ?').bind(SCRIPT_APP, "a").first()).toBeNull();
    // A delete is judged by what the script is in the cloud.
    expect((await scriptCall("convex", { kind: "mutation", path: "scripts:deleteScript", args: { scriptId: "a" } }, SCRIPTER)).status).toBe(200);
    // Nothing else is reachable, and keys stay under SCRIPT_KEYS (or Edit's shared footage, never deleted from here).
    expect((await scriptCall("convex", { kind: "mutation", path: "edit:deleteProject", args: {} }, ADMIN)).status).toBe(403);
    expect((await scriptCall("r2/url", { key: "edit/projects/p/project.json" }, SCRIPTER)).status).toBe(400);
    expect((await scriptCall("r2/url", { key: "edit/originals/youtube/x/a.mp4", method: "PUT" }, SCRIPTER)).status).toBe(200);
    expect((await scriptCall("r2/delete", { keys: ["edit/originals/youtube/x/a.mp4"] }, SCRIPTER)).status).toBe(400);
    expect((await scriptCall("r2/list", { prefix: "edit/" }, ADMIN)).status).toBe(400);
    // Listing is only of one script's own files (a deleted review link's), for who may see it.
    await seedScript({ scriptId: "b", summary: { kind: "interrogation" } });
    expect((await scriptCall("r2/list", { prefix: SCRIPT_KEYS }, SCRIPTER)).status).toBe(403);
    expect((await scriptCall("r2/list", { prefix: `${SCRIPT_KEYS}reviews/b/` }, SCRIPTER)).status).toBe(200);
    expect((await scriptCall("r2/list", { prefix: `${SCRIPT_KEYS}reviews/b/` }, EDITOR)).status).toBe(403);
    // Problem reports: anyone puts one, only an admin reads them.
    expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}reports/r1.json`, method: "PUT" }, EDITOR)).status).toBe(200);
    expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}reports/r1.json` }, SCRIPTER)).status).toBe(403);
    expect((await scriptCall("r2/url", { key: `${SCRIPT_KEYS}reports/r1.json` }, ADMIN)).status).toBe(200);
  });

  it("a script is seen only by who writes its kind or edits its style, on either route (Nov 4)", async () => {
    await clearD1(SCRIPTS_TABLE, "reviews", "reviewVersions", "reviewNotes");
    await seedScript({ scriptId: "i1", summary: { kind: "interrogation" } });
    await seedScript({ scriptId: "c1", summary: { kind: "courtroom" } });
    await seedScript({ scriptId: "f1", summary: { kind: "foia" } });
    const seedReview = async (sourceId: string, seq: number) => {
      const reviewId = await putRow(d1.db, "reviews", { app: SCRIPT_APP, sourceId, title: sourceId, token: `tok-${sourceId}-1234567890`, access: "open", currentVersion: 1, openCount: 1, noteCount: 1, createdBy: "w", createdAt: 1, updatedAt: 1 });
      await putRow(d1.db, "reviewVersions", { reviewId, n: 1, kind: "script", key: `${SCRIPT_KEYS}reviews/${sourceId}/v1/s.json`, meta: {}, createdBy: "w", createdAt: 1 });
      await putRow(d1.db, "reviewNotes", { reviewId, app: SCRIPT_APP, sourceId, version: 1, text: "hi", author: "Ana", fromApp: false, status: "open", seq, createdAt: 1, updatedAt: 1 });
    };
    await seedReview("i1", 1);
    await seedReview("c1", 2);
    await seedReview("f1", 3);
    await seedReview("gone", 4);
    const listed = async (route: string, token: string) => ((await (await call(route, { kind: "query", path: "scripts:listScripts" }, { token })).json()) as { value: { scriptId: string }[] }).value.map((row) => row.scriptId).sort();
    // The interrogation scripter: their kind. The bodycam editor: foia scripts (made into bodycam edits). The subtitler: none.
    expect(await listed("scripts/convex", SCRIPTER)).toEqual(["i1"]);
    expect(await listed("convex", EDITOR)).toEqual(["f1"]);
    expect(await listed("convex", SUBS)).toEqual([]);
    expect(await listed("convex", ADMIN)).toEqual(["c1", "f1", "i1"]);
    // What changed since a cursor, the same way: only their kind's.
    const changed = (await (await call("scripts/convex", { kind: "query", path: "scripts:scriptChanges", args: { since: 0 } }, { token: SCRIPTER })).json()) as { value: { cursor: number; scripts: { scriptId: string }[] } };
    expect(changed.value.scripts.map((row) => row.scriptId)).toEqual(["i1"]);
    expect((await call("scripts/convex", { kind: "query", path: "scripts:getScript", args: { scriptId: "c1" } }, { token: SCRIPTER })).status).toBe(403);
    expect((await call("convex", { kind: "query", path: "scripts:getScript", args: { scriptId: "i1" } }, { token: EDITOR })).status).toBe(403);
    expect((await call("convex", { kind: "query", path: "scripts:getScript", args: { scriptId: "f1" } }, { token: EDITOR })).status).toBe(200);
    // Its files for the handoff, on Edit's route.
    expect((await call("r2/url", { key: `${SCRIPT_KEYS}scripts/c1/body/1-ff.json` }, { token: EDITOR })).status).toBe(403);
    expect((await call("r2/url", { key: `${SCRIPT_KEYS}scripts/f1/body/1-ff.json` }, { token: EDITOR })).status).toBe(200);
    // Another kind's script isn't committed over, even as one's own kind.
    expect((await call("scripts/convex", { kind: "mutation", path: "scripts:commitScript", args: { scriptId: "c1", summary: { kind: "interrogation" } } }, { token: SCRIPTER })).status).toBe(403);
    // Its reviews: listed, read and changed only for who may see the script.
    const open = (await (await call("scripts/convex", { kind: "query", path: "reviews:open" }, { token: SCRIPTER })).json()) as { value: { sourceId: string }[] };
    expect(open.value.map((row) => row.sourceId).sort()).toEqual(["gone", "i1"]);
    const changes = (await (await call("scripts/convex", { kind: "query", path: "reviews:changes", args: { cursor: 0 } }, { token: SCRIPTER })).json()) as { value: { notes: { sourceId: string }[]; cursor: number } };
    expect(changes.value.notes.map((n) => n.sourceId).sort()).toEqual(["gone", "i1"]);
    expect((await call("scripts/convex", { kind: "query", path: "reviews:get", args: { sourceId: "c1" } }, { token: SCRIPTER })).status).toBe(403);
    expect((await call("scripts/convex", { kind: "mutation", path: "reviews:approve", args: { sourceId: "c1" } }, { token: SCRIPTER })).status).toBe(403);
    expect((await call("scripts/convex", { kind: "mutation", path: "reviews:approve", args: { sourceId: "i1", version: 1, by: "w" } }, { token: SCRIPTER })).status).toBe(200);
  });

  // What's stored or read outside this relay under script mode's first names (script_names.ts): changed only with
  // those places (TODO.md), never by a rename here.
  it("keeps the names the review site, Repack, accounts, Drive and older builds know script mode's data by", () => {
    expect([SCRIPT_KEYS, SCRIPT_APP, SCRIPTS_TABLE, DOCS_FOLDER, DOC_SCRIPT_PROPERTY, DOC_KIND_PROPERTY, OLD_SCRIPT_ROUTE]).toEqual(["writer/", "writer", "writerScripts", "Writer scripts", "writerScript", "writerKind", "/v1/cloud/writer/"]);
    expect(renamedCall("writer:getScript")).toBe("scripts:getScript");
    expect(renamedCall("scripts:getScript")).toBe("scripts:getScript");
    expect(renamedCall("edit:getProject")).toBe("edit:getProject");
    expect(renamedCall(7)).toBe(7);
  });

  // Older builds and the iPhone app call script mode by the names it had before (TODO.md): the same rules answer them.
  it("answers an older build's script route and `writer:` names as script mode's own", async () => {
    await clearD1(SCRIPTS_TABLE, "reviews", "reviewVersions", "reviewNotes");
    await seedScript({ scriptId: "i1", summary: { kind: "interrogation" } });
    await seedScript({ scriptId: "c1", summary: { kind: "courtroom" } });
    const listed = async (route: string, token: string) => ((await (await call(route, { kind: "query", path: "writer:listScripts" }, { token })).json()) as { value: { scriptId: string }[] }).value.map((row) => row.scriptId).sort();
    expect(await listed("writer/convex", SCRIPTER)).toEqual(["i1"]);
    expect(await listed("convex", ADMIN)).toEqual(["c1", "i1"]);
    expect((await call("writer/convex", { kind: "query", path: "writer:getScript", args: { scriptId: "c1" } }, { token: SCRIPTER })).status).toBe(403);
    expect((await call("writer/convex", { kind: "query", path: "writer:getScript", args: { scriptId: "i1" } }, { token: SCRIPTER })).status).toBe(200);
    expect((await call("convex", { kind: "query", path: "writer:getScript", args: { scriptId: "i1" } }, { token: EDITOR })).status).toBe(403);
    expect((await call("writer/convex", { kind: "mutation", path: "writer:commitScript", args: { scriptId: "c1", summary: { kind: "interrogation" } } }, { token: SCRIPTER })).status).toBe(403);
    expect((await call("writer/r2/url", { key: `${SCRIPT_KEYS}scripts/i1/body/1-ff.json` }, { token: SCRIPTER })).status).toBe(200);
    expect((await call("writer/r2/url", { key: `${SCRIPT_KEYS}scripts/c1/body/1-ff.json` }, { token: SCRIPTER })).status).toBe(403);
    // Only the old names of script mode's own functions: nothing else gets in under them.
    expect((await call("writer/convex", { kind: "mutation", path: "writer:setHandoff", args: {} }, { token: ADMIN })).status).toBe(403);
    expect((await call("convex", { kind: "mutation", path: "writer:commitScript", args: {} }, { token: ADMIN })).status).toBe(403);
  });

  it("a project's chat, exports, research and reviews are only for who may work on it (Nov 4)", async () => {
    await clearD1("editProjects", "reviews", "reviewVersions", "reviewNotes");
    await seedProject({ projectId: "p1", summary: { style: "bodycam", subtitles: false, footageOnly: false } });
    await seedProject({ projectId: "s1", summary: { style: "bodycam", subtitles: true } });
    for (const [i, sourceId] of ["p1", "s1", "local"].entries()) {
      const reviewId = await putRow(d1.db, "reviews", { app: "edit", sourceId, title: sourceId, token: `etok-${sourceId}-1234567890`, access: "open", currentVersion: 1, openCount: 1, noteCount: 1, createdBy: "e", createdAt: 1, updatedAt: 1 });
      await putRow(d1.db, "reviewVersions", { reviewId, n: 1, kind: "video", key: `edit/reviews/${sourceId}/v1/v.mp4`, meta: {}, createdBy: "e", createdAt: 1 });
      if (sourceId !== "local") await putRow(d1.db, "reviewNotes", { reviewId, app: "edit", sourceId, version: 1, text: "hi", author: "Ana", fromApp: false, status: "open", seq: i + 1, createdAt: 1, updatedAt: 1 });
    }
    // The farm's snapshots of an export and their watermark pictures are the project's too.
    const snapshot = `edit/farm-snapshots/p1/${"a".repeat(64)}.json`;
    for (const key of ["edit/chats/p1.json", "edit/exports/p1/final.mp4", "edit/exports/playback/p1/abc.mp4", "edit/research/projects/p1/report.md", snapshot, `edit/farm-snapshots/p1/${"b".repeat(64)}.png`]) {
      expect((await call("r2/url", { key }, { token: SUBS })).status).toBe(403);
      expect((await call("r2/url", { key }, { token: EDITOR })).status).toBe(200);
    }
    expect((await call("r2/url", { key: "edit/chats/p1.json", method: "PUT" }, { token: SUBS })).status).toBe(403);
    expect((await call("r2/url", { key: snapshot, method: "PUT" }, { token: SUBS })).status).toBe(403);
    expect((await call("r2/url", { key: snapshot, method: "PUT" }, { token: EDITOR })).status).toBe(200);
    expect((await call("r2/url", { key: `edit/farm-snapshots/s1/${"a".repeat(64)}.json`, method: "PUT" }, { token: SUBS })).status).toBe(200);
    // The subtitler's own project's, and a project not in the cloud (anyone's to start).
    expect((await call("r2/url", { key: "edit/chats/s1.json" }, { token: SUBS })).status).toBe(200);
    expect((await call("r2/url", { key: "edit/chats/new.json", method: "PUT" }, { token: SUBS })).status).toBe(200);
    // Reviews by project, and the lists of them.
    expect((await call("convex", { kind: "query", path: "reviews:get", args: { sourceId: "p1" } }, { token: SUBS })).status).toBe(403);
    expect((await call("convex", { kind: "mutation", path: "reviews:approve", args: { sourceId: "p1" } }, { token: SUBS })).status).toBe(403);
    expect((await call("convex", { kind: "query", path: "reviews:get", args: { sourceId: "s1" } }, { token: SUBS })).status).toBe(200);
    const open = (await (await call("convex", { kind: "query", path: "reviews:open" }, { token: SUBS })).json()) as { value: { sourceId: string }[] };
    expect(open.value.map((row) => row.sourceId).sort()).toEqual(["local", "s1"]);
    const changes = (await (await call("convex", { kind: "query", path: "reviews:changes", args: { cursor: 0 } }, { token: SUBS })).json()) as { value: { notes: { sourceId: string }[] } };
    expect(changes.value.notes.map((note) => note.sourceId)).toEqual(["s1"]);
    const all = (await (await call("convex", { kind: "query", path: "reviews:open" }, { token: ADMIN })).json()) as { value: unknown[] };
    expect(all.value).toHaveLength(3);
  });

  it("Script mode's cloud has its own limit, not the 4 a minute of maps and lookups", async () => {
    const read = (limits: Partial<Env>) => call("scripts/convex", { kind: "query", path: "scripts:listScripts" }, { env: envOf(limits) });
    const no = { limit: async () => ({ success: false }) };
    const yes = { limit: async () => ({ success: true }) };
    expect((await read({ BURST: no, CLOUD_BURST: yes } as Partial<Env>)).status).toBe(200);
    expect((await read({ BURST: yes, CLOUD_BURST: no } as Partial<Env>)).status).toBe(429);
  });

  it("publishes only teaching: a channel given is all of a channel's work (Dec 17), so no kinds are offered", async () => {
    const answer = await relay.fetch(new Request("https://relay.test/.well-known/spheceo-app.json"), envOf());
    const ids = ((await answer.json()) as { capabilities: { id: string }[] }).capabilities.map((one) => one.id);
    expect(ids).toEqual(["agent.teach"]);
    for (const id of ["edit.bodycam", "scripts.interrogation", "ideas.bodycam", "review.share"]) expect(ids).not.toContain(id);
  });

  it("only touches keys under edit/", async () => {
    const upstream = vi.fn(); vi.stubGlobal("fetch", upstream);
    for (const key of ["edit/a.mp4", "edit/projects/p1/media/clip-1.mov", "edit/test/a b+c.mov"]) expect(validKey(key)).toBe(true);
    for (const key of ["", "edit", "edit/", "edit//a", "edit/a/", "edit/../repack/x", "edit/a/../../b", "edit/./a", "/edit/a", "repack/a", "editor/a", "edit/a\nb", "edit\\a", 7, null]) {
      expect(validKey(key)).toBe(false);
      expect((await call("r2/url", { key })).status).toBe(400);
      expect((await call("r2/head", { key })).status).toBe(400);
      expect((await call("r2/multipart/create", { key })).status).toBe(400);
    }
    expect((await call("r2/delete", { keys: ["edit/a", "repack/b"] })).status).toBe(400);
    expect(validPrefix("edit/")).toBe(true);
    expect(validPrefix("edit/test/")).toBe(true);
    expect(validPrefix("edit/test/clip-")).toBe(true);
    for (const prefix of ["", "e", "edit", "repack/", "edit/../", "edit//", "edit/a/../"]) expect(validPrefix(prefix)).toBe(false);
    expect((await call("r2/list", { prefix: "repack/" })).status).toBe(400);
    expect((await call("r2/list", { prefix: "" })).status).toBe(400);
    expect(upstream).not.toHaveBeenCalled();
  });

  it("presigns R2 URLs with default and capped lifetimes", async () => {
    const answer = async (body: unknown) => new URL(((await (await call("r2/url", body)).json()) as { url: string }).url);
    const get = await answer({ key: "edit/test/a b.mp4" });
    expect(get.origin).toBe("https://account.r2.cloudflarestorage.com");
    expect(get.pathname).toBe("/bucket/edit/test/a%20b.mp4");
    expect(get.searchParams.get("X-Amz-Expires")).toBe("3600");
    expect(get.searchParams.get("X-Amz-Credential")).toMatch(/^AKID\/\d{8}\/auto\/s3\/aws4_request$/);
    expect(get.href).not.toContain("SECRET");
    expect((await answer({ key: "edit/originals/sha256/ab/a.mp4", method: "PUT" })).searchParams.get("X-Amz-Expires")).toBe("3600");
    // At most an hour (the audit, Oct 23: links lasted 7 days); a GET of footage up to 6 h, for FFmpeg reading a whole original.
    expect((await answer({ key: "edit/a", expires: 30 * 86400 })).searchParams.get("X-Amz-Expires")).toBe("3600");
    expect((await answer({ key: "edit/originals/drive/f1/a.mp4", expires: 30 * 86400 })).searchParams.get("X-Amz-Expires")).toBe(String(6 * 3600));
    expect((await answer({ key: "edit/originals/drive/f1/a.mp4", method: "PUT", expires: 30 * 86400 })).searchParams.get("X-Amz-Expires")).toBe("3600");
    expect((await call("r2/url", { key: "edit/a", method: "DELETE" })).status).toBe(400);
    expect((await call("r2/url", { key: "edit/a", expires: -1 })).status).toBe(400);
  });

  it("signs exactly as AWS SigV4 does (AWS's documented example)", async () => {
    const url = await presign({
      method: "GET", url: "https://examplebucket.s3.amazonaws.com/test.txt", accessKeyId: "AKIAIOSFODNN7EXAMPLE",
      secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", region: "us-east-1", expires: 86400, date: new Date("2013-05-24T00:00:00Z"),
    });
    expect(new URL(url).searchParams.get("X-Amz-Signature")).toBe("aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404");
  });

  it("runs only allowlisted edit: functions on D1", async () => {
    await clearD1("editMedia");
    for (const path of ["repack:list", "editor:get", "edit/sub:get", "edit:", "edit:get/x", ":edit:get", "users:edit", "Edit:get", 3]) {
      expect((await call("convex", { kind: "query", path })).status).toBe(403);
    }
    expect((await call("convex", { kind: "internalQuery", path: "edit:get" })).status).toBe(400);
    expect((await call("convex", { kind: "query", path: "edit:getMedia", args: [1] })).status).toBe(400);

    const answer = await call("convex", { kind: "mutation", path: "edit:putMedia", args: { source: "drive:m1", name: "a.mp4", originalKey: "edit/originals/drive/m1/a.mp4", size: 10, originalReady: true } });
    expect(answer.status).toBe(200);
    expect(await answer.json()).toMatchObject({ status: "success" });
    expect(await d1.db.prepare('SELECT "source", "originalReady" FROM "editMedia" WHERE "source" = ?').bind("drive:m1").first()).toEqual({ source: "drive:m1", originalReady: 1 });
  });

  it("Home's Later: who set something aside comes from the token, never the caller", async () => {
    await clearD1("editLater");
    const set = await call("convex", { kind: "mutation", path: "edit:setLater", args: { key: "edit:p1", actor: { sub: "forged", name: "Someone Else" } } }, { token: NAMED });
    expect(set.status).toBe(200);
    const row = await d1.db.prepare('SELECT "by" FROM "editLater" WHERE "key" = ?').bind("edit:p1").first<{ by: string }>();
    expect(JSON.parse(row!.by)).toMatchObject({ sub: "person-t", name: "Some One" });
    expect((await call("convex", { kind: "query", path: "edit:listLater" }, { token: NAMED })).status).toBe(200);
    expect((await call("convex", { kind: "mutation", path: "edit:clearLater", args: { key: "edit:p1" } }, { token: NAMED })).status).toBe(200);
    expect((await call("convex", { kind: "query", path: "edit:setLater" }, { token: NAMED })).status).toBe(403);
  });

  it("Home's seen marks: whose they are comes from the token, never the caller", async () => {
    await clearD1("editSeen");
    const mark = await call("convex", { kind: "mutation", path: "edit:markSeen", args: { key: "edit:p1", caller: { sub: "someone-else", admin: true, perms: [] } } }, { token: SUBS });
    expect(mark.status).toBe(200);
    const listed = (await (await call("convex", { kind: "query", path: "edit:listSeen", args: {} }, { token: SUBS })).json()) as { status: string; value: { key: string }[] };
    expect(listed.status).toBe("success");
    expect(listed.value.map((r) => r.key)).toEqual(["edit:p1"]);
    expect((await call("convex", { kind: "query", path: "edit:markSeen", args: { key: "edit:p1" } }, { token: SUBS })).status).toBe(403);
  });

  it("the lessons inbox is retired (Dec 3): its calls are refused", async () => {
    for (const [kind, path] of [["query", "edit:listLessons"], ["mutation", "edit:noteLesson"], ["mutation", "edit:closeLesson"]])
      expect((await call("convex", { kind, path, args: {} }, { token: NAMED })).status).toBe(403);
  });

  it("Edit's own notes: who left one comes from the token; a project's notes are for who may work on it", async () => {
    await clearD1("editProjects", "editNotes");
    await seedProject({ projectId: "p1", summary: { style: "bodycam" } });
    await seedProject({ projectId: "p2", summary: { style: "courtroom" } });
    const added = (await (await call("convex", { kind: "mutation", path: "edit:addNote", args: { projectId: "p1", text: "mute it", frame: 10, fps: 30, actor: { sub: "forged", name: "x" } } }, { token: NAMED })).json()) as { status: string; value: { id: string; by: unknown } };
    expect(added.status).toBe("success");
    expect(added.value.by).toMatchObject({ sub: "person-t", name: "Some One", picture: "https://lh3.googleusercontent.com/a/someone=s96-c" });
    for (const path of ["edit:editNote", "edit:sendNotes", "edit:resolveNote", "edit:removeNote"]) {
      expect((await call("convex", { kind: "mutation", path, args: { projectId: "p1", id: added.value.id, text: "mute it now" } }, { token: NAMED })).status).toBe(200);
    }
    expect((await call("convex", { kind: "query", path: "edit:listNotes", args: { projectId: "p1" } }, { token: NAMED })).status).toBe(200);
    expect((await call("convex", { kind: "query", path: "edit:listNotes", args: {} }, { token: NAMED })).status).toBe(400);
    // A courtroom edit's notes aren't for someone given only bodycam.
    expect((await call("convex", { kind: "query", path: "edit:listNotes", args: { projectId: "p2" } }, { token: NAMED })).status).toBe(403);
    expect((await call("convex", { kind: "mutation", path: "edit:addNote", args: { projectId: "p2", text: "x", frame: 1, fps: 30 } }, { token: NAMED })).status).toBe(403);
    expect((await call("convex", { kind: "query", path: "edit:addNote", args: { projectId: "p1" } }, { token: NAMED })).status).toBe(403);
  });

  const bodycam = { projectId: "p1", summary: { style: "bodycam", subtitles: false, footageOnly: false }, createdBy: { sub: "person-t", name: "T" } };
  const seedCloud = async (cards: Record<string, unknown>[]) => {
    await clearD1("editProjects", "editLocks", "reviews", "reviewVersions", "reviewNotes");
    for (const c of cards) await seedProject(c);
    vi.stubGlobal("fetch", async (url: string) => new Response(String(url).includes("list-type") ? "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>" : null, { status: String(url).includes("list-type") ? 200 : 204 }));
  };

  it("calls only the edit: functions Edit uses, each as its kind", async () => {
    for (const [kind, path] of [["mutation", "edit:deleteMedia"], ["mutation", "edit:sweepUploads"], ["mutation", "edit:getProject"], ["query", "edit:commitProject"]]) {
      expect((await call("convex", { kind, path, args: {} })).status).toBe(403);
    }
    expect((await call("convex", { kind: "query", path: "edit:listMedia", args: {} })).status).toBe(200);
  });

  it("reads a project saved in a style Edit took out as bodycam, and an old kind's id fails nothing", async () => {
    await seedCloud([{ projectId: "p4", summary: { style: "horror" } }]);
    expect((await call("convex", { kind: "mutation", path: "edit:acquireLock", args: { projectId: "p4", holder: "x" } }, { token: EDITOR })).status).toBe(200);
    const listed = await call("convex", { kind: "query", path: "edit:listProjects", args: {} }, { token: OLD_KINDS });
    expect(listed.status).toBe(200);
    expect(((await listed.json()) as { value: unknown[] }).value).toEqual([]);
    expect((await call("convex", { kind: "query", path: "edit:getProject", args: { projectId: "p4" } }, { token: OLD_KINDS })).status).toBe(403);
  });

  it("keeps a project outside the caller's kinds of video from being read or changed", async () => {
    await seedCloud([bodycam, { projectId: "p2", summary: { style: "bodycam", subtitles: true } }, { projectId: "p3", summary: { footageOnly: true } }]);
    // A subtitler: the bodycam edit is left out of the list, refused when opened, locked or saved.
    const listed = (await (await call("convex", { kind: "query", path: "edit:listProjects", args: {} }, { token: SUBS })).json()) as { value: { projectId: string }[] };
    expect(listed.value.map((card) => card.projectId).sort()).toEqual(["p2", "p3"]);
    expect((await call("convex", { kind: "query", path: "edit:getProject", args: { projectId: "p1" } }, { token: SUBS })).status).toBe(403);
    expect((await call("convex", { kind: "mutation", path: "edit:acquireLock", args: { projectId: "p1", holder: "x", force: true } }, { token: SUBS })).status).toBe(403);
    expect((await call("convex", { kind: "mutation", path: "edit:commitProject", args: { projectId: "p1", baseRev: 3, summary: { subtitles: true } } }, { token: SUBS })).status).toBe(403);
    // Its review's files and cover too.
    expect((await call("r2/url", { key: "edit/reviews/p1/abc/video.mp4" }, { token: SUBS })).status).toBe(403);
    expect((await call("r2/url", { key: "edit/covers/p1.jpg", method: "PUT" }, { token: SUBS })).status).toBe(403);
    // The bodycam editor may; and anyone may start a project of their own kind.
    expect((await call("convex", { kind: "mutation", path: "edit:acquireLock", args: { projectId: "p1", holder: "x" } }, { token: EDITOR })).status).toBe(200);
    expect((await call("r2/url", { key: "edit/reviews/p1/abc/video.mp4" }, { token: EDITOR })).status).toBe(200);
    expect((await call("convex", { kind: "mutation", path: "edit:commitProject", args: { projectId: "p9", baseRev: 0, summary: { style: "bodycam", footageOnly: true } } }, { token: SUBS })).status).toBe(200);
    expect((await call("convex", { kind: "mutation", path: "edit:commitProject", args: { projectId: "p9", baseRev: 0, summary: { style: "courtroom" } } }, { token: EDITOR })).status).toBe(403);
  });

  it("deletes a project only for who started it, or an admin", async () => {
    await seedCloud([{ ...bodycam, createdBy: { sub: "someone-else", name: "O" } }]);
    expect((await call("convex", { kind: "mutation", path: "edit:deleteProject", args: { projectId: "p1" } }, { token: EDITOR })).status).toBe(403);
    // An older project (no creator): an admin's to delete.
    await seedCloud([{ ...bodycam, createdBy: undefined }]);
    expect((await call("convex", { kind: "mutation", path: "edit:deleteProject", args: { projectId: "p1" } }, { token: EDITOR })).status).toBe(403);
    await seedCloud([bodycam]);
    expect((await call("convex", { kind: "mutation", path: "edit:deleteProject", args: { projectId: "p1" } }, { token: EDITOR })).status).toBe(200);
    await seedCloud([{ ...bodycam, createdBy: { sub: "someone-else", name: "O" } }]);
    expect((await call("convex", { kind: "mutation", path: "edit:deleteProject", args: { projectId: "p1" } }, { token: ADMIN })).status).toBe(200);
    expect(await d1.db.prepare('SELECT 1 FROM "editProjects" WHERE "projectId" = ?').bind("p1").first()).toBeNull();
  });

  it("cancels a Drive copy only for who started it, or an admin", async () => {
    const values = new Map<string, unknown>();
    type Storage = ConstructorParameters<typeof TranscriptionBudget>[0]["storage"];
    const storage = {
      get: async <T>(key: string) => values.get(key) as T | undefined,
      put: async (key: string, value: unknown) => { values.set(key, value); },
      transaction: <T>(callback: (store: Storage) => Promise<T>) => callback(storage as Storage),
      setAlarm: async () => {}, deleteAll: async () => { values.clear(); },
    };
    const owners = new TranscriptionBudget({ storage: storage as Storage }, envOf());
    const terminated: string[] = [];
    let found: { id: string; status(): Promise<{ status: string }>; terminate(): Promise<void> } | null = null;
    const jobs = { ...envOf(), GOOGLE_DRIVE_CLIENT_ID: "c", GOOGLE_DRIVE_CLIENT_SECRET: "s", GOOGLE_DOCS_REFRESH_TOKEN: "r",
      BUDGET: { idFromName: (name: string) => name, get: () => owners },
      DRIVE_TO_R2: {
        async get() { if (!found) throw new Error("not found"); return found; },
        async create({ id }: { id: string }) { found = { id, status: async () => ({ status: "running" }), terminate: async () => { terminated.push(id); } }; return found; },
      } } as unknown as Env;
    vi.stubGlobal("fetch", async (input: string | URL | Request) => {
      const url = new URL(String(input));
      if (url.hostname === "oauth2.googleapis.com") return Response.json({ access_token: "t" });
      return Response.json({ name: "a.mp4", size: "10", md5Checksum: "v1" });
    });
    // Edit with nothing ticked doesn't copy from the team's Drive (Nov 5), as it doesn't read it.
    expect((await call("jobs/drive", { file: "FILEabcdefgh", key: "edit/originals/drive/FILEabcdefgh/a.mp4" }, { token: USE_ONLY, env: jobs })).status).toBe(403);
    expect(found).toBeNull();
    const started = (await (await call("jobs/drive", { file: "FILEabcdefgh", key: "edit/originals/drive/FILEabcdefgh/a.mp4" }, { token: EDITOR, env: jobs })).json()) as { id: string };
    // Another project joining the same copy doesn't make it theirs.
    await call("jobs/drive", { file: "FILEabcdefgh", key: "edit/originals/drive/FILEabcdefgh/a.mp4" }, { token: SUBS, env: jobs });
    expect((await call("jobs/cancel", { id: started.id }, { token: SUBS, env: jobs })).status).toBe(403);
    expect(terminated).toEqual([]);
    expect((await call("jobs/cancel", { id: started.id }, { token: EDITOR, env: jobs })).status).toBe(200);
    expect((await call("jobs/cancel", { id: started.id }, { token: ADMIN, env: jobs })).status).toBe(200);
    expect(terminated.length).toBe(2);
  });

  it("writes keys only where Edit writes them; deletes and lists beyond the analysis only for an admin", async () => {
    await seedCloud([]);
    for (const key of ["edit/projects/p1.json", "edit/elsewhere/x.mp4", "edit/test/a.mp4"]) {
      expect((await call("r2/url", { key, method: "PUT" })).status).toBe(403);
      expect((await call("r2/multipart/create", { key })).status).toBe(403);
    }
    // Where Edit writes, anyone signed in writes.
    for (const key of ["edit/pieces/v3/sha256/ab/video/0.m4s", "edit/exports/p1/edit.mp4", "edit/chats/p1.json"]) {
      expect((await call("r2/url", { key, method: "PUT" })).status).toBe(200);
    }
    expect((await call("r2/url", { key: "edit/elsewhere/x.mp4" })).status).toBe(200);
    expect((await call("r2/multipart/abort", { key: "edit/elsewhere/x.mp4", uploadId: "u1" })).status).toBe(403);
    expect((await call("r2/url", { key: "edit/test/a.mp4", method: "PUT" }, { token: ADMIN })).status).toBe(200);
    expect((await call("r2/delete", { keys: ["edit/originals/drive/f/a.mp4"] })).status).toBe(403);
    expect((await call("r2/delete", { keys: ["edit/originals/drive/f/a.mp4"] }, { token: ADMIN })).status).toBe(200);
    expect((await call("r2/list", { prefix: "edit/" })).status).toBe(403);
    expect((await call("r2/list", { prefix: "edit/reviews/" })).status).toBe(403);
    expect((await call("r2/list", { prefix: "edit/analysis/drive/f/" })).status).toBe(200);
    expect((await call("r2/list", { prefix: "edit/" }, { token: ADMIN })).status).toBe(200);
  });

  it("a deleted review link's files are deleted by anyone signed in, only once its review is gone (Nov 1)", async () => {
    const files = ["edit/reviews/p1/v1/edit.mp4", "edit/reviews/p1/v1/poster.jpg"];
    await seedCloud([]);
    // The review still there: only an admin.
    await putRow(d1.db, "reviews", { app: "edit", sourceId: "p1", title: "P1", token: "tok-p1-1234567890", access: "open", currentVersion: 1, openCount: 0, noteCount: 0, createdBy: "e", createdAt: 1, updatedAt: 1 });
    expect((await call("r2/delete", { keys: files }, { token: SCRIPTER })).status).toBe(403);
    expect((await call("r2/list", { prefix: "edit/reviews/p1/" }, { token: SCRIPTER })).status).toBe(403);
    // Gone: anyone signed in deletes and lists its files, nothing beyond them.
    await clearD1("reviews");
    expect((await call("r2/delete", { keys: files }, { token: SCRIPTER })).status).toBe(200);
    expect((await call("r2/list", { prefix: "edit/reviews/p1/" }, { token: SCRIPTER })).status).toBe(200);
    expect((await call("r2/delete", { keys: files })).status).toBe(200);
    expect((await call("r2/delete", { keys: [...files, "edit/reviews/p2/v1/edit.mp4"] }, { token: SCRIPTER })).status).toBe(403);
    expect((await call("r2/delete", { keys: ["edit/originals/drive/f/a.mp4"] }, { token: SCRIPTER })).status).toBe(403);
    expect((await call("r2/list", { prefix: "edit/reviews/" }, { token: SCRIPTER })).status).toBe(403);
  });

  it("whoever may work on a project deletes its export archives, never footage or another project's (Nov 11)", async () => {
    await seedCloud([bodycam]);
    expect((await call("r2/delete", { keys: ["edit/exports/p1/edit.mp4", "edit/exports/p1/edit (2).mp4"] })).status).toBe(200);
    // Not footage, not two projects at once, not the shared renders and results, nothing deeper.
    expect((await call("r2/delete", { keys: ["edit/exports/p1/edit.mp4", "edit/originals/drive/f/a.mp4"] })).status).toBe(403);
    expect((await call("r2/delete", { keys: ["edit/exports/p1/edit.mp4", "edit/exports/p2/edit.mp4"] })).status).toBe(403);
    expect((await call("r2/delete", { keys: ["edit/exports/playback/p1/abc.mp4"] })).status).toBe(403);
    expect((await call("r2/delete", { keys: ["edit/exports/results/x.json"] })).status).toBe(403);
    expect((await call("r2/delete", { keys: ["edit/exports/p1/deeper/edit.mp4"] })).status).toBe(403);
  });

  /** R2 for a copy: objects by key and size, each request it was sent (its method, key, query and headers). */
  const r2With = async (sizes: Record<string, number>, card: Record<string, unknown> | null = bodycam) => {
    await clearD1("editProjects");
    if (card !== null) await seedProject(card);
    const sent: { method: string; key: string; query: URLSearchParams; headers: Record<string, string> }[] = [];
    vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
      const at = new URL(url);
      const key = decodeURIComponent(at.pathname.split("/").slice(2).join("/"));
      const headers = (init?.headers ?? {}) as Record<string, string>;
      const method = init?.method ?? "GET";
      sent.push({ method, key, query: at.searchParams, headers });
      if (method === "HEAD") return sizes[key] === undefined ? new Response(null, { status: 404 }) : new Response(null, { status: 200, headers: { "content-length": String(sizes[key]) } });
      if (method === "POST" && at.searchParams.has("uploads")) return new Response("<InitiateMultipartUploadResult><UploadId>u1</UploadId></InitiateMultipartUploadResult>");
      if (method === "PUT" && at.searchParams.has("partNumber")) return new Response(`<CopyPartResult><ETag>"e${at.searchParams.get("partNumber")}"</ETag></CopyPartResult>`);
      const source = decodeURIComponent(String(headers["x-amz-copy-source"] ?? "")).replace(/^\/bucket\//, "");
      if (method === "PUT" && sizes[source] !== undefined) sizes[key] = sizes[source]!;
      if (method === "POST" && at.searchParams.has("uploadId")) sizes[key] = sizes[sent.find((one) => one.headers["x-amz-copy-source"] !== undefined)!.headers["x-amz-copy-source"]!.replace(/^\/bucket\//, "").split("/").map(decodeURIComponent).join("/")]!;
      return new Response("<CopyObjectResult><ETag>\"e\"</ETag></CopyObjectResult>");
    }));
    return { sent, sizes };
  };

  it("copies one of a project's exports to its review inside R2, the copy's source signed into the request (Nov 22)", async () => {
    const { sent, sizes } = await r2With({ "edit/exports/p1/edit.mp4": 4_000_000_000 });
    const answer = await call("r2/copy", { from: "edit/exports/p1/edit.mp4", to: "edit/reviews/p1/v2/full.mp4" });
    expect(answer.status).toBe(200);
    expect(await answer.json()).toEqual({ ok: true, size: 4_000_000_000 });
    expect(sizes["edit/reviews/p1/v2/full.mp4"]).toBe(4_000_000_000);
    const put = sent.find((one) => one.method === "PUT")!;
    expect(put.headers["x-amz-copy-source"]).toBe("/bucket/edit/exports/p1/edit.mp4");
    expect(put.query.get("X-Amz-SignedHeaders")).toBe("host;x-amz-copy-source");
    // And back again, as a deleted link's export goes back to its own archive.
    expect((await call("r2/copy", { from: "edit/reviews/p1/v2/full.mp4", to: "edit/exports/p1/edit.mp4" })).status).toBe(200);
  });

  it("copies a file past 5 GiB a part at a time, each part's range signed", async () => {
    const size = 6 * 1024 ** 3 + 5;
    const { sent, sizes } = await r2With({ "edit/exports/p1/edit.mp4": size });
    expect((await call("r2/copy", { from: "edit/exports/p1/edit.mp4", to: "edit/reviews/p1/v1/full.mp4" })).status).toBe(200);
    const parts = sent.filter((one) => one.query.has("partNumber"));
    expect(parts.map((one) => one.headers["x-amz-copy-source-range"])).toEqual([0, 1, 2, 3, 4, 5, 6].map((n) => `bytes=${n * 1024 ** 3}-${Math.min((n + 1) * 1024 ** 3, size) - 1}`));
    expect(parts[0]!.query.get("X-Amz-SignedHeaders")).toBe("host;x-amz-copy-source;x-amz-copy-source-range");
    expect(sizes["edit/reviews/p1/v1/full.mp4"]).toBe(size);
  });

  it("copies an archive in the folder the Rust server keeps it in, and one back into such a folder (Dec 25)", async () => {
    const [short, long] = ["0123456789abcdef".repeat(2), "0123456789abcdef".repeat(4)];
    await r2With({ [`edit/exports/p1/${short}/edit.mp4`]: 10, "edit/reviews/p1/v1/full.mp4": 10 });
    expect((await call("r2/copy", { from: `edit/exports/p1/${short}/edit.mp4`, to: "edit/reviews/p1/v2/full.mp4" })).status).toBe(200);
    expect((await call("r2/copy", { from: "edit/reviews/p1/v1/full.mp4", to: `edit/exports/p1/${long}/edit.mp4` })).status).toBe(200);
  });

  it("takes a part of an upload out of another of the project's files, by its range (Dec 25)", async () => {
    const { sent } = await r2With({});
    const asked = { key: "edit/reviews/p1/v2/full.mp4", uploadId: "u1", part: 3, from: "edit/reviews/p1/v1/full.mp4", start: 100, length: 50 };
    const answer = await call("r2/multipart/copy", asked);
    expect(await answer.json()).toEqual({ etag: '"e3"' });
    expect(sent).toHaveLength(1);
    expect(sent[0]).toMatchObject({ method: "PUT", key: asked.key, headers: { "x-amz-copy-source": "/bucket/edit/reviews/p1/v1/full.mp4", "x-amz-copy-source-range": "bytes=100-149" } });
    expect(sent[0]!.query.get("X-Amz-SignedHeaders")).toBe("host;x-amz-copy-source;x-amz-copy-source-range");
    for (const wrong of [{ start: -1 }, { length: 0 }, { length: 1.5 }, { part: 0 }, { uploadId: "" }, { from: "edit/originals/drive/f/a.mp4" }, { from: "edit/reviews/p2/v1/full.mp4" }, { key: "edit/originals/drive/f/b.mp4" }]) {
      expect((await call("r2/multipart/copy", { ...asked, ...wrong })).status).toBe(400);
    }
    expect((await call("r2/multipart/copy", asked, { token: SUBS })).status).toBe(403);
    expect(sent).toHaveLength(1);
    // The file it's in was swept meanwhile: said as that, for its bytes to be sent.
    vi.stubGlobal("fetch", vi.fn(async () => new Response("<Error><Code>NoSuchKey</Code></Error>", { status: 404 })));
    expect(await (await call("r2/multipart/copy", asked)).json()).toEqual({ gone: true });
  });

  it("copies only within one project's own exports and reviews, for who may work on it", async () => {
    await r2With({ "edit/exports/p1/edit.mp4": 10, "edit/originals/drive/f/a.mp4": 10, "edit/exports/p2/edit.mp4": 10 });
    for (const [from, to] of [
      ["edit/originals/drive/f/a.mp4", "edit/reviews/p1/v1/full.mp4"],
      ["edit/exports/p1/edit.mp4", "edit/originals/drive/f/b.mp4"],
      ["edit/exports/p2/edit.mp4", "edit/reviews/p1/v1/full.mp4"],
      ["edit/exports/p1/edit.mp4", "edit/exports/p1/edit.mp4"],
      ["edit/exports/playback/p1/a.mp4", "edit/reviews/p1/v1/full.mp4"],
      ["edit/exports/p1/edit.mp4", "edit/exports/p1/deeper/edit.mp4"],
      ["edit/../exports/p1/edit.mp4", "edit/reviews/p1/v1/full.mp4"],
    ]) expect((await call("r2/copy", { from, to })).status).toBe(400);
    // The project isn't the subtitler's to work on.
    expect((await call("r2/copy", { from: "edit/exports/p1/edit.mp4", to: "edit/reviews/p1/v1/full.mp4" }, { token: SUBS })).status).toBe(403);
    // Nothing there to copy: said as that, nothing written.
    expect((await call("r2/copy", { from: "edit/exports/p1/gone.mp4", to: "edit/reviews/p1/v1/full.mp4" })).status).toBe(404);
  });
});

describe("relay cloud: Edit's queued files", () => {
  it("runs a job's R2 calls a few at a time, answering in order (atMost)", async () => {
    let running = 0;
    let most = 0;
    const answers = await atMost(6, Array.from({ length: 40 }, (_, i) => i), async (i) => {
      most = Math.max(most, ++running);
      await new Promise((done) => setTimeout(done, (i * 7) % 5));
      running--;
      return i * 2;
    });
    expect(most).toBe(6);
    expect(answers).toEqual(Array.from({ length: 40 }, (_, i) => i * 2));
    expect(await atMost(6, [], async () => 1)).toEqual([]);
    await expect(atMost(2, [1, 2, 3], async (i) => (i === 2 ? Promise.reject(new Error("R2 500")) : i))).rejects.toThrow("R2 500");
  });

  it("deletes what D1 queued under edit/ and settles each, a failure settled with its error (Nov 11)", async () => {
    await clearD1("cleanup");
    const c1 = await putRow(d1.db, "cleanup", { kind: "r2", target: "edit/reviews/p1/v1/video.mp4", attempts: 0, lastError: null, nextAt: 1, createdAt: 1 });
    const c2 = await putRow(d1.db, "cleanup", { kind: "r2", target: "edit/reviews/p1/v1/broken.mp4", attempts: 0, lastError: null, nextAt: 1, createdAt: 1 });
    await putRow(d1.db, "cleanup", { kind: "r2", target: `${SCRIPT_KEYS}x`, attempts: 0, lastError: null, nextAt: 1, createdAt: 1 });
    const deleted: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (url: string) => {
      const key = decodeURIComponent(new URL(String(url)).pathname.split("/").slice(2).join("/"));
      if (key.endsWith("broken.mp4")) return new Response("nope", { status: 500 });
      deleted.push(key);
      return new Response(null, { status: 204 });
    }));
    const env = { R2_ACCOUNT_ID: "account", R2_ACCESS_KEY_ID: "key", R2_SECRET_ACCESS_KEY: "secret", R2_BUCKET: "bucket", DB: d1.db } as unknown as Env;
    expect(await emptyCleanups(env)).toEqual({ deleted: 1, failed: 1 });
    expect(deleted).toEqual(["edit/reviews/p1/v1/video.mp4"]);
    expect(await d1.db.prepare('SELECT 1 FROM "cleanup" WHERE "_id" = ?').bind(c1).first()).toBeNull();
    expect(await d1.db.prepare('SELECT "attempts" FROM "cleanup" WHERE "_id" = ?').bind(c2).first()).toEqual({ attempts: 1 });
  });

  it("empties a footage folder the footage sweep queued, and refuses any other folder (Nov 15)", async () => {
    await clearD1("cleanup");
    const c1 = await putRow(d1.db, "cleanup", { kind: "edit-footage", target: "edit/pieces/v3/drive/AAA/", attempts: 0, lastError: null, nextAt: 1, createdAt: Date.now() });
    const c2 = await putRow(d1.db, "cleanup", { kind: "edit-footage", target: "edit/reviews/", attempts: 0, lastError: null, nextAt: 1, createdAt: Date.now() });
    const c3 = await putRow(d1.db, "cleanup", { kind: "edit-footage", target: "edit/pieces/", attempts: 0, lastError: null, nextAt: 1, createdAt: Date.now() });
    const deleted: string[] = [];
    const stored = ["edit/pieces/v3/drive/AAA/head.mp4", "edit/pieces/v3/drive/AAA/video/1.m4s", "edit/pieces/v3/drive/AAAB/head.mp4"];
    vi.stubGlobal("fetch", vi.fn(async (url: string) => {
      const at = new URL(String(url));
      if (at.searchParams.get("list-type") === "2") {
        const prefix = at.searchParams.get("prefix") ?? "";
        const keys = stored.filter((key) => key.startsWith(prefix) && !deleted.includes(key));
        return new Response(`<ListBucketResult><IsTruncated>false</IsTruncated>${keys.map((key) => `<Contents><Key>${key}</Key><Size>1</Size><LastModified>2025-01-01T00:00:00Z</LastModified><ETag>&quot;piece&quot;</ETag></Contents>`).join("")}</ListBucketResult>`);
      }
      deleted.push(decodeURIComponent(at.pathname.split("/").slice(2).join("/")));
      return new Response(null, { status: 204 });
    }));
    const env = { R2_ACCOUNT_ID: "account", R2_ACCESS_KEY_ID: "key", R2_SECRET_ACCESS_KEY: "secret", R2_BUCKET: "bucket", DB: d1.db } as unknown as Env;
    expect(await emptyCleanups(env)).toEqual({ deleted: 2, failed: 2 });
    // Only what's in that folder: not its neighbour with a longer name.
    expect(deleted.sort()).toEqual(["edit/pieces/v3/drive/AAA/head.mp4", "edit/pieces/v3/drive/AAA/video/1.m4s"]);
    expect(await d1.db.prepare('SELECT 1 FROM "cleanup" WHERE "_id" = ?').bind(c1).first()).toBeNull();
    expect(await d1.db.prepare('SELECT "attempts" FROM "cleanup" WHERE "_id" = ?').bind(c2).first()).toEqual({ attempts: 1 });
    expect(await d1.db.prepare('SELECT "attempts" FROM "cleanup" WHERE "_id" = ?').bind(c3).first()).toEqual({ attempts: 1 });
  });

  it("deletes an archived script's footage the archive queued, and nothing else under the scripts' keys (Dec 16)", async () => {
    await clearD1("cleanup");
    const c1 = await putRow(d1.db, "cleanup", { kind: SCRIPT_CLEANUP_KIND, target: `${SCRIPT_KEYS}scripts/abc1/files/u-1/proxy.mp4`, attempts: 0, lastError: null, nextAt: 1, createdAt: Date.now() });
    const c2 = await putRow(d1.db, "cleanup", { kind: SCRIPT_CLEANUP_KIND, target: `${SCRIPT_KEYS}scripts/abc1/files/u-1/transcript.json`, attempts: 0, lastError: null, nextAt: 1, createdAt: Date.now() });
    const c3 = await putRow(d1.db, "cleanup", { kind: "r2", target: `${SCRIPT_KEYS}scripts/abc1/files/u-1/pieces/00.mp4`, attempts: 0, lastError: null, nextAt: 1, createdAt: Date.now() });
    const c4 = await putRow(d1.db, "cleanup", { kind: SCRIPT_CLEANUP_KIND, target: `${SCRIPT_KEYS}scripts/abc1/`, attempts: 0, lastError: null, nextAt: 1, createdAt: Date.now() });
    // Queued by the relay of nightly-143, before script mode's rename: deleted all the same.
    const c5 = await putRow(d1.db, "cleanup", { kind: "writer-footage", target: "writer/scripts/abc2/files/u-1/proxy.mp4", attempts: 0, lastError: null, nextAt: 1, createdAt: Date.now() });
    const deleted: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
      if (init?.method === "HEAD") return new Response(null, { headers: { "last-modified": new Date(1000).toUTCString(), etag: '"original"' } });
      expect(new Headers(init?.headers).get("if-match")).toBe('"original"');
      deleted.push(decodeURIComponent(new URL(String(url)).pathname.split("/").slice(2).join("/")));
      return new Response(null, { status: 204 });
    }));
    const env = { R2_ACCOUNT_ID: "account", R2_ACCESS_KEY_ID: "key", R2_SECRET_ACCESS_KEY: "secret", R2_BUCKET: "bucket", DB: d1.db } as unknown as Env;
    expect(await emptyCleanups(env)).toEqual({ deleted: 2, failed: 3 });
    expect(deleted.sort()).toEqual([`${SCRIPT_KEYS}scripts/abc1/files/u-1/proxy.mp4`, "writer/scripts/abc2/files/u-1/proxy.mp4"]);
    for (const gone of [c1, c5]) expect(await d1.db.prepare('SELECT 1 FROM "cleanup" WHERE "_id" = ?').bind(gone).first()).toBeNull();
    for (const kept of [c2, c3, c4]) expect(await d1.db.prepare('SELECT "attempts", "lastError" FROM "cleanup" WHERE "_id" = ?').bind(kept).first()).toEqual({ attempts: 1, lastError: "not an archived script's footage" });
  });

  it("sends the footage sweep what the live scripts keep in Edit's originals, and stops when one can't be read", async () => {
    await clearD1(SCRIPTS_TABLE, "editProjects", "editMedia", "cleanup");
    await seedScript({ scriptId: "s1", files: [{ name: "edit-shared.json", key: `${SCRIPT_KEYS}scripts/s1/files/r1/edit-shared.json`, size: 10 }, { name: "chat.json", key: `${SCRIPT_KEYS}scripts/s1/files/r1/chat.json`, size: 10 }] });
    await seedScript({ scriptId: "s2", deletedAt: 5, files: [{ name: "edit-shared.json", key: `${SCRIPT_KEYS}scripts/s2/files/r1/edit-shared.json`, size: 10 }] });
    let broken = false;
    vi.stubGlobal("fetch", vi.fn(async () => {
      if (broken) return new Response("<Error><Code>InternalError</Code></Error>", { status: 500 });
      return new Response(JSON.stringify([{ source: "drive:FILE", key: "edit/originals/drive/FILE/a.mp4", file: null }]));
    }));
    const env = { R2_ACCOUNT_ID: "account", R2_ACCESS_KEY_ID: "key", R2_SECRET_ACCESS_KEY: "secret", R2_BUCKET: "bucket", DB: d1.db } as unknown as Env;
    expect(await sweepFootage(env)).toMatchObject({ projects: 0 });
    broken = true;
    await expect(sweepFootage(env)).rejects.toThrow(/R2 500/);
  });
});

describe("relay cloud jobs: Drive → R2", () => {
  it("joins concurrent imports of the same Drive version without aborting another upload", async () => {
    const { driveJob } = await import("../../../relay/src/jobs");
    const r2 = { host: "acct.r2.cloudflarestorage.com", bucket: "bucket", accessKeyId: "key", secret: "secret" };
    let found: { id: string; status(): Promise<{ status: string }>; terminate(): Promise<void> } | null = null;
    let starts = 0;
    vi.stubGlobal("fetch", async (input: string | URL | Request) => {
      const url = new URL(String(input));
      if (url.hostname === "oauth2.googleapis.com") return Response.json({ access_token: "t" });
      if (url.hostname === "www.googleapis.com") return Response.json({ name: "a.mp4", size: "10", md5Checksum: "version1" });
      throw new Error("starting a shared copy must not sweep R2 multipart uploads");
    });
    const env = { GOOGLE_DRIVE_CLIENT_ID: "c", GOOGLE_DRIVE_CLIENT_SECRET: "s", GOOGLE_DOCS_REFRESH_TOKEN: "r", DRIVE_TO_R2: {
      async get() { if (!found) throw new Error("not found"); return found; },
      async create({ id }: { id: string }) { starts++; if (found) throw new Error("already exists"); found = { id, status: async () => ({ status: "queued" }), terminate: async () => {} }; return found; },
    } };
    try {
      const results = await Promise.all([driveJob({ file: "FILEabcdefgh", key: "edit/test/a.mp4" }, env, r2), driveJob({ file: "FILEabcdefgh", key: "edit/test/a.mp4" }, env, r2)]);
      expect(results[0].id).toBe(results[1].id);
      expect(starts).toBeGreaterThanOrEqual(1);
      expect(results.every(result => result.status === "queued")).toBe(true);
    } finally { vi.unstubAllGlobals(); }
  });

  afterEach(() => { vi.unstubAllGlobals(); });

  it("copies a Drive file part by part into an R2 multipart upload, checks its size and registers it", async () => {
    await clearD1("editMedia");
    const { DriveToR2 } = await import("../../../relay/src/jobs");
    const file = new Uint8Array(25).map((_, index) => index);
    const parts = new Map<number, Uint8Array>();
    const calls: string[] = [];
    vi.stubGlobal("FixedLengthStream", class { readable: ReadableStream; writable: WritableStream; constructor() { const pipe = new TransformStream(); this.readable = pipe.readable; this.writable = pipe.writable; } });
    vi.stubGlobal("fetch", async (input: string | URL | Request, init: RequestInit = {}) => {
      const url = new URL(String(input));
      const method = init.method ?? "GET";
      calls.push(`${method} ${url.host}${url.pathname}${url.searchParams.has("partNumber") ? `#${url.searchParams.get("partNumber")}` : ""}`);
      if (url.host === "oauth2.googleapis.com") return Response.json({ access_token: "t" });
      if (url.pathname.endsWith("/files/FILEabcdefgh") && !url.searchParams.has("alt")) return Response.json({ name: "a.mp4", size: "25", md5Checksum: "v1" });
      if (url.searchParams.get("alt") === "media") {
        const [from, to] = new Headers(init.headers).get("range")!.slice(6).split("-").map(Number);
        return new Response(file.slice(from, to + 1), { status: 206 });
      }
      if (url.host.endsWith("r2.cloudflarestorage.com")) {
        if (method === "HEAD") return parts.size === 3 && calls.some((call) => call.startsWith("POST") && call.includes("complete")) ? new Response(null, { headers: { "content-length": "25" } }) : new Response(null, { status: 404 });
        if (method === "POST" && url.searchParams.has("uploads")) return new Response("<InitiateMultipartUploadResult><UploadId>U1</UploadId></InitiateMultipartUploadResult>");
        if (method === "PUT") {
          parts.set(Number(url.searchParams.get("partNumber")), new Uint8Array(await new Response(init.body).arrayBuffer()));
          return new Response(null, { headers: { etag: `"e${url.searchParams.get("partNumber")}"` } });
        }
        if (method === "POST" && url.searchParams.get("uploadId") === "U1") {
          calls.push("POST complete");
          return new Response("<CompleteMultipartUploadResult><ETag>\"all\"</ETag></CompleteMultipartUploadResult>");
        }
      }
      return new Response("unexpected", { status: 500 });
    });
    const env = { GOOGLE_DRIVE_CLIENT_ID: "c", GOOGLE_DRIVE_CLIENT_SECRET: "s", GOOGLE_DOCS_REFRESH_TOKEN: "r", R2_ACCOUNT_ID: "acct", R2_ACCESS_KEY_ID: "k", R2_SECRET_ACCESS_KEY: "x", R2_BUCKET: "b", DB: d1.db };
    const steps: string[] = [];
    const step = { do: async (name: string, config: unknown, work?: () => Promise<unknown>) => { steps.push(name); return (work ?? (config as () => Promise<unknown>))(); } };
    const Job = DriveToR2 as unknown as new (ctx: unknown, env: unknown) => InstanceType<typeof DriveToR2>;
    const job = new Job({}, env);
    const done = await job.run({ payload: { file: "FILEabcdefgh", key: "edit/originals/drive/FILEabcdefgh/a.mp4", name: "a.mp4", size: 25, version: "v1", part: 10 } }, step as never);
    expect(done).toEqual({ key: "edit/originals/drive/FILEabcdefgh/a.mp4", size: 25, name: "a.mp4" });
    expect(steps).toEqual(["check the file", "look for a finished copy", "start the upload", "part 1 of 3", "part 2 of 3", "part 3 of 3", "verify the source version", "finish the upload", "register"]);
    expect([...parts.keys()].sort()).toEqual([1, 2, 3]);
    expect(Array.from(parts.get(3)!)).toEqual([20, 21, 22, 23, 24]);
    expect(await d1.db.prepare('SELECT "source", "originalKey", "size", "originalReady" FROM "editMedia" WHERE "source" = ?').bind("drive:FILEabcdefgh").first()).toEqual({ source: "drive:FILEabcdefgh", originalKey: "edit/originals/drive/FILEabcdefgh/a.mp4", size: 25, originalReady: 1 });
  });
});

describe("relay: the team's Google Drive, its token kept here (Nov 4)", () => {
  const env = { GOOGLE_DRIVE_CLIENT_ID: "c", GOOGLE_DRIVE_CLIENT_SECRET: "s", GOOGLE_DOCS_REFRESH_TOKEN: "r" } as Env;
  const EXPORTS = "12q4jbYhXI53BYZtTwOxzFEOJV2d1wJTk";
  const ask = (method: string, path: string, options: { token?: string | null; body?: string; type?: string } = {}) => {
    const token = options.token === undefined ? PERSON : options.token;
    const headers: Record<string, string> = { "content-type": options.type ?? "application/json" };
    if (token !== null) headers.authorization = `Bearer ${token}`;
    return relay.fetch(new Request(`https://relay.test/v1/google/${path}`, { method, headers, body: options.body }), env);
  };
  const stand = () => {
    const upstream = vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
      const url = new URL(String(input));
      if (url.host === "oauth2.googleapis.com") return Response.json({ access_token: "ya29.team", expires_in: 3599 });
      if (url.pathname === "/drive/v3/files" && (url.searchParams.get("q") ?? "").includes(DOCS_FOLDER)) return Response.json({ files: [{ id: "docsFolder01" }] });
      if (url.searchParams.get("fields") === "parents") return Response.json({ parents: url.pathname.includes("insideFile") ? [EXPORTS] : ["someOtherFolder"] });
      return new Response(init?.method === "POST" ? "{}" : "bytes", { headers: { "content-type": "application/octet-stream", location: "https://www.googleapis.com/upload/drive/v3/files?uploadType=resumable&upload_id=abc" } });
    });
    vi.stubGlobal("fetch", upstream);
    return upstream;
  };
  afterEach(() => { vi.unstubAllGlobals(); });

  it("makes Edit's Drive reads with the team's token for anyone with a kind of work, and never hands the token out", async () => {
    const upstream = stand();
    expect((await ask("GET", "www.googleapis.com/drive/v3/files?q=x", { token: null })).status).toBe(401);
    // `use` alone isn't work that needs Drive.
    expect((await ask("GET", "www.googleapis.com/drive/v3/files?q=x", { token: USE_ONLY })).status).toBe(403);
    expect(upstream).not.toHaveBeenCalled();
    for (const path of [`drive/v3/files?q=${encodeURIComponent("'abcdefghijk1' in parents and trashed = false")}`, "drive/v3/files/abcdefghijk1?alt=media", "drive/v3/files/abcdefghijk1/export?mimeType=text/html", "drive/v3/files/abcdefghijk1/comments"]) {
      const answer = await ask("GET", `www.googleapis.com/${path}`, { token: SUBS });
      expect(answer.status).toBe(200);
      expect(await answer.text()).not.toContain("ya29");
    }
    const [, sent] = upstream.mock.calls.at(-1) as unknown as [string, RequestInit];
    expect(new Headers(sent.headers).get("authorization")).toBe("Bearer ya29.team");
    // The old handout is gone: an old build is told to update.
    const old = await relay.fetch(new Request("https://relay.test/v1/cloud/google/token", { method: "POST", headers: { authorization: `Bearer ${PERSON}` }, body: "{}" }), env);
    expect(old.status).toBe(410);
  });

  it("lists only a folder's files or the scripts' Docs for a teammate, never a search of the whole Drive (Nov 5)", async () => {
    const upstream = stand();
    const list = (q: string | null, token = SUBS) => ask("GET", `www.googleapis.com/drive/v3/files?pageSize=1000${q === null ? "" : `&q=${encodeURIComponent(q)}`}`, { token });
    for (const q of [null, "name contains 'contract'", "fullText contains 'invoice'", "'root' in parents and trashed = false", "'abcdefghijk1' in parents and trashed = false or name contains 'x'"]) {
      expect((await list(q)).status).toBe(403);
    }
    expect(upstream.mock.calls.filter(([input]) => !String(input).includes("oauth2"))).toHaveLength(0);
    // Edit's own searches, as its server builds them.
    expect((await list("'abcdefghijk1' in parents and trashed = false")).status).toBe(200);
    expect((await list(`name = '${DOCS_FOLDER}' and mimeType = 'application/vnd.google-apps.folder' and 'root' in parents and trashed = false`)).status).toBe(200);
    expect((await list(`'docsFolder01' in parents and mimeType = 'application/vnd.google-apps.document' and appProperties has { key='${DOC_SCRIPT_PROPERTY}' and value='abcdef12' }`)).status).toBe(200);
    // An admin may search.
    expect((await list("name contains 'contract'", ADMIN)).status).toBe(200);
  });

  it("lets the Rust server's Docs folder through as it asks for it: searched for by a teammate, made when missing", async () => {
    // Read from the server's source (script/docs.rs), so a rename there that the gateway would refuse fails here.
    const docs = fs.readFileSync(new URL("../../../../crates/edit-server/src/script/docs.rs", import.meta.url), "utf8");
    const constant = (name: string) => new RegExp(`const ${name}: &str = "([^"]*)";`).exec(docs)?.[1];
    const folder = constant("FOLDER");
    const mime = constant("FOLDER_MIME");
    const template = /let query = format!\("(name = '\{FOLDER\}'[^"]*)"\);/.exec(docs)?.[1];
    expect([folder, mime, template].every((one) => one !== undefined)).toBe(true);
    const q = template!.replace("{FOLDER}", folder!).replace("{FOLDER_MIME}", mime!);
    const upstream = stand();
    const found = await ask("GET", `www.googleapis.com/drive/v3/files?q=${encodeURIComponent(q)}&fields=files(id)&pageSize=1`, { token: SUBS });
    expect(found.status).toBe(200);
    expect(await found.json()).toEqual({ files: [{ id: "docsFolder01" }] });
    for (const token of [PERSON, ADMIN]) {
      const made = await ask("POST", "www.googleapis.com/drive/v3/files?fields=id", { token, body: JSON.stringify({ name: folder, mimeType: mime }) });
      expect(made.status).toBe(200);
    }
    expect(upstream.mock.calls.filter(([input]) => !String(input).includes("oauth2")).length).toBeGreaterThanOrEqual(3);
  });

  it("gives the YouTube proxy only to someone with a kind of work", async () => {
    const proxy = (token: string) => relay.fetch(new Request("https://relay.test/v1/proxy", { headers: { authorization: `Bearer ${token}` } }), { ...env, PROXY_URL: "http://login:pass@gw.example:823" } as Env);
    expect((await proxy(USE_ONLY)).status).toBe(403);
    expect(await (await proxy(SUBS)).json()).toEqual({ proxyUrl: "http://login:pass@gw.example:823" });
  });

  it("refuses every other call: deletes, moves, other sharing, other APIs and hosts", async () => {
    const upstream = stand();
    for (const [method, path] of [
      ["DELETE", "www.googleapis.com/drive/v3/files/insideFile123"],
      ["PATCH", "www.googleapis.com/drive/v3/files/insideFile123"],
      ["POST", "www.googleapis.com/drive/v3/files/insideFile123/copy"],
      ["GET", "www.googleapis.com/drive/v3/about"],
      ["GET", "www.googleapis.com/gmail/v1/users/me/messages"],
      ["GET", "gmail.googleapis.com/gmail/v1/users/me/messages"],
      ["PATCH", "www.googleapis.com/upload/drive/v3/files/insideFile123?uploadType=resumable&addParents=x"],
    ] as const) {
      expect((await ask(method, path, { token: ADMIN, body: method === "GET" ? undefined : "{}" })).status).toBe(403);
    }
    expect(upstream.mock.calls.filter(([input]) => !String(input).includes("oauth2"))).toHaveLength(0);
  });

  it("writes only into Edit's folders, and shares only by link", async () => {
    stand();
    const session = (parents: string[]) => ask("POST", "www.googleapis.com/upload/drive/v3/files?uploadType=resumable&supportsAllDrives=true&fields=id", { body: JSON.stringify({ name: "a.mp4", parents }) });
    const started = await session([EXPORTS]);
    expect(started.status).toBe(200);
    // The session's address comes back: the bytes go straight to Google.
    expect(started.headers.get("location")).toContain("upload_id=abc");
    expect((await session(["someOtherFolder"])).status).toBe(403);
    expect((await session([])).status).toBe(403);
    // A re-export: new contents for a file Edit put in its folder, never another's.
    const replace = (file: string, body: unknown) => ask("PATCH", `www.googleapis.com/upload/drive/v3/files/${file}?uploadType=resumable&supportsAllDrives=true&fields=id`, { body: JSON.stringify(body) });
    expect((await replace("insideFile123", { name: "a.mp4" })).status).toBe(200);
    expect((await replace("outsideFile12", { name: "a.mp4" })).status).toBe(403);
    expect((await replace("insideFile123", { name: "a.mp4", parents: ["x"] })).status).toBe(403);
    // Sharing: by link only, of a file in Edit's folders.
    const share = (file: string, body: unknown) => ask("POST", `www.googleapis.com/drive/v3/files/${file}/permissions?supportsAllDrives=true`, { body: JSON.stringify(body) });
    expect((await share("insideFile123", { type: "anyone", role: "reader" })).status).toBe(200);
    expect((await share("insideFile123", { type: "anyone", role: "writer", allowFileDiscovery: false })).status).toBe(200);
    expect((await share("outsideFile12", { type: "anyone", role: "reader" })).status).toBe(403);
    expect((await share("insideFile123", { type: "user", role: "owner", emailAddress: "x@gmail.com" })).status).toBe(403);
    expect((await share("insideFile123", { type: "anyone", role: "writer" })).status).toBe(403);
    // A script's Doc: multipart, into the scripts' folder only.
    const docx = (parents: string[]) => ask("POST", "www.googleapis.com/upload/drive/v3/files?uploadType=multipart&fields=id,name,createdTime", { type: "multipart/related; boundary=b1", body: `--b1\r\nContent-Type: application/json\r\n\r\n${JSON.stringify({ name: "S", parents })}\r\n--b1\r\nContent-Type: x\r\n\r\nDOCX\r\n--b1--` });
    expect((await docx(["docsFolder01"])).status).toBe(200);
    expect((await docx(["someOtherFolder"])).status).toBe(403);
    // The scripts' folder is the only folder made.
    const folder = (body: unknown) => ask("POST", "www.googleapis.com/drive/v3/files?fields=id", { body: JSON.stringify(body) });
    expect((await folder({ name: `${DOCS_FOLDER}`, mimeType: "application/vnd.google-apps.folder" })).status).toBe(200);
    expect((await folder({ name: "Anything", mimeType: "application/vnd.google-apps.folder" })).status).toBe(403);
    expect((await folder({ name: `${DOCS_FOLDER}`, mimeType: "application/vnd.google-apps.folder", parents: ["x"] })).status).toBe(403);
  });
});

describe("relay transcription", () => {
  const env = {
    ELEVENLABS_MAIN_KEY: "xi-key", MAX_UPLOAD_BYTES: "1000", DAILY_BYTES_PER_IP: "1000", DAILY_BYTES_TOTAL: "1000",
    BURST: { limit: async () => ({ success: true }) },
    TRANSCRIBE_BURST: { limit: async () => ({ success: true }) },
    BUDGET: { idFromName: (name: string) => name, get: () => ({ fetch: async () => new Response("{}") }) },
  } as unknown as Env;
  const transcribe = (query: string, given: Env = env, token: string | null = "") =>
    relay.fetch(new Request(`https://relay.test/v1/transcribe${query}`, { method: "POST", headers: { "content-type": "audio/ogg", "content-length": "4", ...(token === null ? {} : { authorization: `Bearer ${token || PERSON}` }) }, body: "OggS" }), given);
  afterEach(() => { vi.unstubAllGlobals(); });

  it("needs a signed-in person's token; the retired shared one is told to update", async () => {
    vi.stubGlobal("FixedLengthStream", class extends TransformStream<Uint8Array, Uint8Array> { constructor(_length: number) { super(); } });
    vi.stubGlobal("fetch", async () => Response.json({ words: [] }));
    expect((await transcribe("", env, null)).status).toBe(401);
    const old = await transcribe("", { ...env, CLOUD_TOKEN: "cloud-secret" } as Env, "cloud-secret");
    expect([old.status, (await old.text()).includes("out of date")]).toEqual([401, true]);
    expect((await transcribe("", env)).status).toBe(200);
  });

  it("uses main for transcription ahead of the legacy key", async () => {
    vi.stubGlobal("FixedLengthStream", class extends TransformStream<Uint8Array, Uint8Array> { constructor(_length: number) { super(); } });
    let key: string | null = null;
    vi.stubGlobal("fetch", async (_url: unknown, init: RequestInit) => {
      key = new Headers(init.headers).get("xi-api-key");
      await new Response(init.body).text();
      return Response.json({ words: [] });
    });
    expect((await transcribe("", { ...env, ELEVENLABS_MAIN_KEY: "main-key" })).status).toBe(200);
    expect(key).toBe("main-key");
  });

  // The interrogation's "John Ruetten" was heard as "John Rutten" and "John Bruton" without them.
  it("tells Scribe the case's names to listen for, each its own keyterms field", async () => {
    vi.stubGlobal("FixedLengthStream", class extends TransformStream<Uint8Array, Uint8Array> { constructor(_length: number) { super(); } });
    let sent = "";
    vi.stubGlobal("fetch", async (_input: string | URL | Request, init: RequestInit = {}) => {
      sent = await new Response(init.body).text();
      return Response.json({ words: [] });
    });
    expect((await transcribe("?keyterm=John%20Ruetten&keyterm=Sherri%20Rasmussen")).status).toBe(200);
    const fields = [...sent.matchAll(/name="keyterms"\r\n\r\n([^\r]*)\r\n/g)].map((match) => match[1]);
    expect(fields).toEqual(["John Ruetten", "Sherri Rasmussen"]);
    expect(sent).toContain('name="model_id"');
    expect(sent).toContain("OggS");
    expect((await transcribe("?keyterm=%7Bbad%7D")).status).toBe(400);
    expect((await transcribe(`?keyterm=${"a".repeat(50)}`)).status).toBe(400);
  });
});


describe("relay transcription by link (Nov 1)", () => {
  const env = {
    ELEVENLABS_MAIN_KEY: "xi-key", ELEVENLABS_WEBHOOK_ID: "wh1", ELEVENLABS_WEBHOOK_SECRET: "whsec",
    R2_ACCOUNT_ID: "account", R2_ACCESS_KEY_ID: "key", R2_SECRET_ACCESS_KEY: "secret", R2_BUCKET: "bucket",
    MAX_UPLOAD_BYTES: "1000", DAILY_BYTES_PER_IP: "1000000000", DAILY_BYTES_TOTAL: "1000000000",
    BURST: { limit: async () => ({ success: true }) },
    TRANSCRIBE_BURST: { limit: async () => ({ success: true }) },
    BUDGET: { idFromName: (name: string) => name, get: () => ({ fetch: async () => new Response("{}") }) },
  } as unknown as Env;
  const ask = (path: string, init: RequestInit = {}, given: Env = env) =>
    relay.fetch(new Request(`https://relay.test${path}`, { ...init, headers: { authorization: `Bearer ${PERSON}`, "content-type": "application/json", ...(init.headers as Record<string, string> | undefined) } }), given);
  const key = "edit/transcribe/0f1e2d3c-4b5a.ogg";
  /** R2 holds `stored`; Scribe answers `scribe`; every call is seen. */
  const world = (scribe: (url: string, init: RequestInit) => Response | Promise<Response>, stored = new Map<string, string>([[key, "x".repeat(500_000)]])) => {
    const seen: { url: string; method: string; body?: BodyInit | null }[] = [];
    vi.stubGlobal("fetch", async (input: string | URL | Request, init: RequestInit = {}) => {
      const url = String(input);
      const method = init.method ?? "GET";
      seen.push({ url, method, body: init.body });
      if (url.includes("r2.cloudflarestorage.com")) {
        const object = decodeURIComponent(new URL(url).pathname.replace(/^\/bucket\//, ""));
        if (method === "PUT") { stored.set(object, String(init.body)); return new Response(null, { status: 200 }); }
        if (method === "DELETE") { stored.delete(object); return new Response(null, { status: 204 }); }
        const found = stored.get(object);
        if (found === undefined) return new Response(null, { status: 404 });
        return method === "HEAD" ? new Response(null, { status: 200, headers: { "content-length": String(found.length) } }) : new Response(found, { status: 200 });
      }
      return scribe(url, init);
    });
    return { seen, stored };
  };
  afterEach(() => { vi.unstubAllGlobals(); });

  it("starts a job with Scribe fetching the audio from R2 by a presigned link, our webhook told, its ids answered", async () => {
    let form: FormData | null = null;
    world(async (url, init) => {
      expect(url).toBe("https://api.elevenlabs.io/v1/speech-to-text");
      form = init.body as FormData;
      return Response.json({ message: "ok", request_id: "rq1abcd", transcription_id: "tx1abcd" }, { status: 202 });
    });
    const started = await ask("/v1/transcribe/jobs", { method: "POST", body: JSON.stringify({ key, keyterms: ["John Ruetten"] }) });
    expect(started.status).toBe(202);
    expect(await started.json()).toEqual({ id: "tx1abcd", request: "rq1abcd" });
    const sent = form as unknown as FormData;
    expect(sent.get("cloud_storage_url")).toMatch(/^https:\/\/account\.r2\.cloudflarestorage\.com\/bucket\/edit\/transcribe\/.*X-Amz-Signature=/);
    expect([sent.get("webhook"), sent.get("webhook_id"), sent.get("diarize"), sent.get("model_id")]).toEqual(["true", "wh1", "true", "scribe_v3"]);
    expect(sent.getAll("keyterms")).toEqual(["John Ruetten"]);
    expect(JSON.parse(String(sent.get("webhook_metadata")))).toEqual({ key });
    // Only Edit's own place for it, an upload that's there, and a set-up relay.
    expect((await ask("/v1/transcribe/jobs", { method: "POST", body: JSON.stringify({ key: "edit/originals/a.mp4" }) })).status).toBe(400);
    world(() => Response.json({}), new Map());
    expect((await ask("/v1/transcribe/jobs", { method: "POST", body: JSON.stringify({ key }) })).status).toBe(400);
    // A start Scribe refuses deletes the audio: nothing will fetch it.
    const refused = world(() => Response.json({ detail: { message: "The webhook ID is not configured for speech-to-text" } }, { status: 400 }));
    expect((await ask("/v1/transcribe/jobs", { method: "POST", body: JSON.stringify({ key }) })).status).toBe(400);
    expect(refused.stored.has(key)).toBe(false);
    const bare = await ask("/v1/transcribe/jobs", { method: "POST", body: JSON.stringify({ key }) }, { ...env, ELEVENLABS_WEBHOOK_ID: undefined } as Env);
    expect([bare.status, ((await bare.json()) as { jobs: boolean }).jobs]).toEqual([503, false]);
    expect((await relay.fetch(new Request("https://relay.test/v1/transcribe/jobs", { method: "POST", body: "{}" }), env)).status).toBe(401);
  });

  it("answers pending until Scribe has it, then its transcript, deleting the audio", async () => {
    let ready = false;
    const { stored } = world((url) => {
      expect(url).toBe("https://api.elevenlabs.io/v1/speech-to-text/transcripts/tx1abcd");
      return ready ? Response.json({ language_code: "eng", words: [{ type: "word", text: "Hi", start: 0, end: 1, speaker_id: "speaker_0" }] }) : Response.json({ detail: "not found" }, { status: 404 });
    });
    const look = () => ask(`/v1/transcribe/jobs/tx1abcd?request=rq1abcd&key=${encodeURIComponent(key)}`);
    const pending = await look();
    expect([pending.status, await pending.json()]).toEqual([202, { pending: true }]);
    expect(stored.has(key)).toBe(true);
    ready = true;
    const done = await look();
    expect(done.status).toBe(200);
    expect(((await done.json()) as { words: unknown[] }).words).toHaveLength(1);
    expect(stored.has(key)).toBe(false);
  });

  it("takes only ElevenLabs' signed callbacks, and a failure it reports is said to the next look", async () => {
    const { stored } = world(() => Response.json({ detail: "not found" }, { status: 404 }));
    const event = JSON.stringify({ type: "webhook_error", request_id: "rq9abcd", error_message: "audio too quiet", webhook_metadata: { key } });
    const now = Math.floor(Date.now() / 1000);
    const mac = await crypto.subtle.importKey("raw", new TextEncoder().encode("whsec"), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
    const hex = [...new Uint8Array(await crypto.subtle.sign("HMAC", mac, new TextEncoder().encode(`${now}.${event}`)))].map((byte) => byte.toString(16).padStart(2, "0")).join("");
    const callback = (signature: string) => relay.fetch(new Request("https://relay.test/v1/transcribe/webhook", { method: "POST", headers: { "elevenlabs-signature": signature }, body: event }), env);
    expect((await callback(`t=${now},v0=${"0".repeat(64)}`)).status).toBe(401);
    expect((await callback(`t=${now - 3600},v0=${hex}`)).status).toBe(401);
    expect((await callback(`t=${now},v0=${hex}`)).status).toBe(200);
    expect(stored.has("edit/transcribe/failed/rq9abcd.json")).toBe(true);
    expect(stored.has(key)).toBe(false);
    const failed = await ask("/v1/transcribe/jobs/tx9abcd?request=rq9abcd");
    expect(failed.status).toBe(502);
    expect(((await failed.json()) as { error: string }).error).toContain("couldn't hear it: audio too quiet");
    expect(await signed(event, `t=${now},v0=${hex}`, "whsec")).toBe(true);
    expect(await signed(event, `t=${now},v0=${hex}`, "other")).toBe(false);
  });
});

describe("relay voices from pyannote (Nov 8)", () => {
  const env = {
    PYANNOTE_API_KEY: "py-key", DIARIZE: "pyannote",
    R2_ACCOUNT_ID: "account", R2_ACCESS_KEY_ID: "key", R2_SECRET_ACCESS_KEY: "secret", R2_BUCKET: "bucket",
    BURST: { limit: async () => ({ success: true }) },
    TRANSCRIBE_BURST: { limit: async () => ({ success: true }) },
  } as unknown as Env;
  const ask = (path: string, init: RequestInit = {}, given: Env = env) =>
    relay.fetch(new Request(`https://relay.test${path}`, { ...init, headers: { authorization: `Bearer ${PERSON}`, "content-type": "application/json" } }), given);
  const key = "edit/transcribe/0f1e2d3c-4b5a.ogg";
  const original = "edit/originals/youtube/JTr4372yI1g/Interrogation.mp4";
  const world = (pyannote: (url: string, init: RequestInit) => Response | Promise<Response>) => {
    const stored = new Map<string, string>([[key, "x".repeat(1000)], [original, "y".repeat(1000)]]);
    vi.stubGlobal("fetch", async (input: string | URL | Request, init: RequestInit = {}) => {
      const url = String(input);
      const method = init.method ?? "GET";
      if (url.includes("r2.cloudflarestorage.com")) {
        const object = decodeURIComponent(new URL(url).pathname.replace(/^\/bucket\//, ""));
        if (method === "DELETE") { stored.delete(object); return new Response(null, { status: 204 }); }
        const found = stored.get(object);
        return found === undefined ? new Response(null, { status: 404 }) : new Response(null, { status: 200, headers: { "content-length": String(found.length) } });
      }
      return pyannote(url, init);
    });
    return stored;
  };
  afterEach(() => { vi.unstubAllGlobals(); });

  it("is on only with the flag and the key, which /health says", async () => {
    world(() => Response.json({}));
    const health = async (given: Env) => ((await (await relay.fetch(new Request("https://relay.test/health"), given)).json()) as { diarize: boolean }).diarize;
    expect(await health(env)).toBe(true);
    expect(await health({ ...env, DIARIZE: "off" } as Env)).toBe(false);
    expect(await health({ ...env, PYANNOTE_API_KEY: undefined } as Env)).toBe(false);
    const off = await ask("/v1/diarize/jobs", { method: "POST", body: JSON.stringify({ key }) }, { ...env, DIARIZE: "off" } as Env);
    expect([off.status, ((await off.json()) as { diarize: boolean }).diarize]).toEqual([503, false]);
    expect((await relay.fetch(new Request("https://relay.test/v1/diarize/jobs", { method: "POST", body: "{}" }), env)).status).toBe(401);
  });

  it("starts a job with pyannote fetching Edit's upload or a whole recording by a presigned link", async () => {
    let sent: { url?: string; model?: string } = {};
    world(async (url, init) => {
      expect(url).toBe("https://api.pyannote.ai/v1/diarize");
      expect((init.headers as Record<string, string>).authorization).toBe("Bearer py-key");
      sent = JSON.parse(String(init.body)) as typeof sent;
      return Response.json({ jobId: "job-1234", status: "created" });
    });
    for (const one of [key, original]) {
      const started = await ask("/v1/diarize/jobs", { method: "POST", body: JSON.stringify({ key: one }) });
      expect([started.status, await started.json()]).toEqual([202, { id: "job-1234" }]);
      expect(sent.model).toBe("precision-3");
      expect(sent.url).toMatch(/^https:\/\/account\.r2\.cloudflarestorage\.com\/bucket\/edit\/.*X-Amz-Signature=/);
    }
    // Only Edit's own uploads and recordings in the cloud, and only ones that are there.
    expect((await ask("/v1/diarize/jobs", { method: "POST", body: JSON.stringify({ key: "edit/reports/a.json" }) })).status).toBe(400);
    expect((await ask("/v1/diarize/jobs", { method: "POST", body: JSON.stringify({ key: "edit/transcribe/missing-1234.ogg" }) })).status).toBe(400);
    // A refused start deletes Edit's upload, never a recording.
    const stored = world(() => new Response("bad audio", { status: 400 }));
    expect((await ask("/v1/diarize/jobs", { method: "POST", body: JSON.stringify({ key }) })).status).toBe(502);
    expect((await ask("/v1/diarize/jobs", { method: "POST", body: JSON.stringify({ key: original }) })).status).toBe(502);
    expect([stored.has(key), stored.has(original)]).toEqual([false, true]);
  });

  it("answers pending, then the voices (deleting an upload), or pyannote's failure", async () => {
    let status = "running";
    const stored = world((url) => {
      expect(url).toBe("https://api.pyannote.ai/v1/jobs/job-1234");
      return Response.json(status === "succeeded" ? { status, output: { diarization: [{ start: 0.5, end: 2, speaker: "SPEAKER_01" }] } } : { status, output: status === "failed" ? { error: "audio too short" } : {} });
    });
    const look = (one = key) => ask(`/v1/diarize/jobs/job-1234?key=${encodeURIComponent(one)}`);
    const pending = await look();
    expect([pending.status, await pending.json()]).toEqual([202, { pending: true }]);
    status = "succeeded";
    const kept = await look(original);
    expect(stored.has(original)).toBe(true);
    expect(await kept.json()).toEqual({ model: "pyannote-precision-3", segments: [{ start: 0.5, end: 2, speaker: "SPEAKER_01" }] });
    expect(stored.has(key)).toBe(true);
    expect((await look()).status).toBe(200);
    expect(stored.has(key)).toBe(false);
    status = "failed";
    const failed = await look();
    expect([failed.status, ((await failed.json()) as { error: string }).error]).toEqual([502, "pyannote couldn't hear it: audio too short"]);
  });
});

describe("relay ElevenLabs accounts", () => {
  const house = "gUABw7pXQjhjt0kNFBTF";
  const extra = "NewVoice1234";
  const env = {
    ELEVENLABS_MAIN_KEY: "main-key", ELEVENLABS_VOICES_KEY: "voices-key",
    ELEVENLABS_VOICES_IDS: ` ${extra}, `,
    MAX_SPEECH_CHARS: "5000", DAILY_SPEECH_CHARS_PER_IP: "50000", DAILY_SPEECH_CHARS_TOTAL: "150000",
    SPEECH_BURST: { limit: async () => ({ success: true }) },
    BUDGET: { idFromName: (name: string) => name, get: () => ({ fetch: async () => Response.json({}) }) },
  } as unknown as Env;
  const speak = (voice: string, given = env) => relay.fetch(new Request("https://relay.test/v1/speech", {
    method: "POST", headers: { authorization: `Bearer ${EDITOR}`, "content-type": "application/json" },
    body: JSON.stringify({ voice_id: voice, text: "Hello." }),
  }), given);
  afterEach(() => vi.unstubAllGlobals());

  it("routes the house voice to main and configured voice IDs to voices", async () => {
    const keys: string[] = [];
    vi.stubGlobal("fetch", async (_url: unknown, init: RequestInit) => {
      keys.push(new Headers(init.headers).get("xi-api-key")!);
      return new Response("audio");
    });
    expect((await speak(house)).status).toBe(200);
    expect((await speak(extra)).status).toBe(200);
    expect(keys).toEqual(["main-key", "voices-key"]);
    expect((await speak(house, { ...env, ELEVENLABS_MAIN_KEY: undefined })).status).toBe(503);
    expect((await speak(extra, { ...env, ELEVENLABS_VOICES_KEY: undefined })).status).toBe(503);
    expect(keys).toHaveLength(2);
  });

  it("lists both accounts with the same routing, pagination and no duplicate IDs", async () => {
    const calls: string[] = [];
    vi.stubGlobal("fetch", async (url: URL, init: RequestInit) => {
      const key = new Headers(init.headers).get("xi-api-key")!;
      calls.push(key);
      if (key === "main-key") return Response.json({ voices: [{ voice_id: house, name: "House" }, { voice_id: extra, name: "Wrong account" }] });
      if (!url.searchParams.has("next_page_token")) return Response.json({ voices: [{ voice_id: house, name: "Duplicate house" }], has_more: true, next_page_token: "next" });
      return Response.json({ voices: [{ voice_id: extra, name: "New" }, { voice_id: extra, name: "Duplicate new" }, { voice_id: "Unconfigured", name: "Other" }] });
    });
    const answer = await relay.fetch(new Request("https://relay.test/v1/voices", { headers: { authorization: `Bearer ${EDITOR}` } }), env);
    expect(answer.status).toBe(200);
    const body = await answer.json() as { voices: { voice_id: string; name: string }[] };
    expect(body.voices.map(voice => [voice.voice_id, voice.name])).toEqual([[house, "House"], [extra, "New"]]);
    expect(calls).toEqual(["main-key", "voices-key", "voices-key"]);
  });
});

describe("relay music removal", () => {
  /** A plain 44.1 kHz, mono, 16-bit WAV of `seconds`. */
  const wav = (seconds: number, rate = 44100) => {
    const bytes = Math.round(seconds * rate) * 2;
    const file = new Uint8Array(44 + bytes);
    const view = new DataView(file.buffer);
    const tag = (at: number, text: string) => [...text].forEach((letter, index) => view.setUint8(at + index, letter.charCodeAt(0)));
    tag(0, "RIFF"); view.setUint32(4, 36 + bytes, true); tag(8, "WAVE"); tag(12, "fmt ");
    view.setUint32(16, 16, true); view.setUint16(20, 1, true); view.setUint16(22, 1, true);
    view.setUint32(24, rate, true); view.setUint32(28, rate * 2, true); view.setUint16(32, 2, true); view.setUint16(34, 16, true);
    tag(36, "data"); view.setUint32(40, bytes, true);
    return file;
  };
  const reservations: { client: string; seconds: number }[] = [];
  let allowed = true;
  const env = {
    ELEVENLABS_MAIN_KEY: "main-key",
    SPEECH_BURST: { limit: async () => ({ success: true }) },
    BUDGET: { idFromName: (name: string) => name, get: () => ({ fetch: async (request: Request) => {
      reservations.push(await request.json() as { client: string; seconds: number });
      return allowed ? Response.json({ ok: true }) : Response.json({ error: "used up" }, { status: 429 });
    } }) },
  } as unknown as Env;
  const send = (file: Uint8Array, token = EDITOR, given = env) => relay.fetch(new Request("https://relay.test/v1/isolate", {
    method: "POST", headers: { authorization: `Bearer ${token}`, "content-type": "audio/wav", "content-length": String(file.byteLength) }, body: new Uint8Array(file).buffer,
  }), given);
  afterEach(() => { vi.unstubAllGlobals(); reservations.length = 0; allowed = true; });

  it("reserves the length read from the file, then sends it with the key kept here", async () => {
    const calls: { url: string; key: string | null; audio: File }[] = [];
    vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
      calls.push({ url, key: new Headers(init.headers).get("xi-api-key"), audio: (init.body as FormData).get("audio") as File });
      return new Response("clean", { headers: { "content-type": "audio/mpeg" } });
    });
    const answer = await send(wav(5));
    expect([answer.status, await answer.text(), answer.headers.get("x-edit-seconds")]).toEqual([200, "clean", "5"]);
    expect(reservations.map((one) => one.seconds)).toEqual([5]);
    expect(calls.map((one) => [one.url, one.key, one.audio.size])).toEqual([["https://api.elevenlabs.io/v1/audio-isolation", "main-key", 44 + 441000]]);
  });

  it("spends nothing on a file it can't measure, past the day's budget, or for someone who can't edit", async () => {
    const paid = vi.fn(async () => new Response("clean"));
    vi.stubGlobal("fetch", paid);
    expect((await send(new TextEncoder().encode("not a wav file, whatever it says it is, and long enough to have a header"))).status).toBe(400);
    expect((await send(wav(1, 48000))).status).toBe(400);
    expect((await send(wav(601))).status).toBe(413);
    // Shorter than ElevenLabs takes (4.6 s): refused before any budget is held.
    expect((await send(wav(3))).status).toBe(400);
    expect(reservations).toEqual([]);
    expect((await send(wav(5), USE_ONLY)).status).toBe(403);
    expect((await send(wav(5), EDITOR, { ...env, ELEVENLABS_MAIN_KEY: undefined } as unknown as Env)).status).toBe(503);
    allowed = false;
    expect((await send(wav(5))).status).toBe(429);
    expect(paid).not.toHaveBeenCalled();
  });

  it("caps each connection and the team per day", async () => {
    const { storage } = dailyStorage();
    const budget = new TranscriptionBudget({ storage }, {} as Env);
    const reserve = (client: string, seconds: number) => budget.fetch(new Request("https://budget/isolate", { method: "POST", body: JSON.stringify({ client: client.repeat(64), seconds }) }));
    for (let turn = 0; turn < 12; turn++) expect((await reserve("a", 600)).status).toBe(200);
    expect((await reserve("a", 600)).status).toBe(429);
    for (let turn = 0; turn < 12; turn++) expect((await reserve("b", 600)).status).toBe(200);
    expect((await reserve("c", 600)).status).toBe(429);
    expect((await reserve("c", 601)).status).toBe(400);
  });
});
