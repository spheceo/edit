// Dev reads prod's footage, read only (relay/src/live_footage.ts, Dec 16): a GET or HEAD of a footage key dev's bucket
// hasn't got is answered by the live relay (LIVE_RELAY, asked with the caller's own sign-in); every write, delete,
// copy, other listing and sweep stays on dev's bucket; a relay without LIVE_RELAY (prod) is as it was.

import { createLocalJWKSet, exportJWK, generateKeyPair, SignJWT } from "jose";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import { readCutOffsWith, useKeys } from "../../../relay/src/auth";
import { emptyCleanups, forgetProjects } from "../../../relay/src/cloud";
import { stringify } from "../../../relay/src/db/cjson";
import { encode } from "../../../relay/src/db/ids";
import { local, type Local } from "../../../relay/src/db/local";
import { insertOf, rowOf, SCHEMA } from "../../../relay/src/db/rows";
import { forgetNoted } from "../../../relay/src/footage_use";
import relay, { type Env } from "../../../relay/src/index";
import { forgetWhere, readsThrough } from "../../../relay/src/live_footage";

let ADMIN = "";
let EDITOR = "";
beforeAll(async () => {
  const { privateKey, publicKey } = await generateKeyPair("RS256", { extractable: true });
  useKeys(createLocalJWKSet({ keys: [{ ...(await exportJWK(publicKey)), kid: "t1", alg: "RS256" }] }));
  readCutOffsWith(async () => Response.json({ at: Date.now(), revoked: [] }));
  const sign = (claims: Record<string, unknown>, sub: string) => new SignJWT(claims).setProtectedHeader({ alg: "RS256", kid: "t1" }).setIssuer("https://accounts.spheceo.com").setAudience("edit").setSubject(sub).setIssuedAt().setExpirationTime("1h").sign(privateKey);
  ADMIN = await sign({ perms: ["use"], admin: true, name: "Admin" }, "person-a");
  EDITOR = await sign({ perms: ["use", "edit.bodycam"], admin: false, name: "Editor" }, "person-e");
  vi.spyOn(console, "log").mockImplementation(() => {});
});
afterAll(() => {
  useKeys(null);
  readCutOffsWith(null);
  vi.restoreAllMocks();
});
beforeEach(() => {
  forgetWhere();
  forgetNoted();
  forgetProjects();
});
afterEach(() => vi.unstubAllGlobals());

const R2_ENV = { R2_ACCOUNT_ID: "account", R2_ACCESS_KEY_ID: "AKID", R2_SECRET_ACCESS_KEY: "SECRET", R2_BUCKET: "edit-dev" };
const PROD_ONLY = "edit/originals/drive/prodOnly123/interview.mp4";
const PROD_PROXY = "edit/proxies/drive/prodOnly123.mp4";
const DEV_HAS = "edit/originals/drive/devHas12345/clip.mp4";
const NOWHERE = "edit/originals/drive/nowhere1234/new.mp4";

/** Dev's bucket over fetch: what it holds, and every call made of it (method and key). Anything not R2 fails the test. */
function devBucket(holds: Set<string>, listed: Record<string, string[]> = {}) {
  const calls: string[] = [];
  const fetch = vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
    const url = new URL(String(input));
    if (!url.hostname.endsWith("r2.cloudflarestorage.com") || !url.pathname.startsWith("/edit-dev")) throw new Error(`not dev's bucket: ${url}`);
    const method = init?.method ?? "GET";
    const key = decodeURIComponent(url.pathname.split("/").slice(2).join("/"));
    calls.push(`${method} ${key}${url.searchParams.has("uploads") ? "?uploads" : ""}${url.searchParams.has("uploadId") ? "?uploadId" : ""}`);
    if (method === "GET" && url.searchParams.get("list-type") === "2") {
      const keys = listed[url.searchParams.get("prefix") ?? ""] ?? [];
      return new Response(`<ListBucketResult><IsTruncated>false</IsTruncated>${keys.map((one) => `<Contents><Key>${one}</Key><Size>5</Size></Contents>`).join("")}</ListBucketResult>`);
    }
    if (method === "HEAD") return new Response(null, holds.has(key) ? { status: 200, headers: { "content-length": "7", etag: '"dev"' } } : { status: 404 });
    if (method === "POST" && url.searchParams.has("uploads")) return new Response("<InitiateMultipartUploadResult><UploadId>up-1</UploadId></InitiateMultipartUploadResult>");
    if (method === "POST") return new Response("<CompleteMultipartUploadResult><ETag>&quot;e&quot;</ETag></CompleteMultipartUploadResult>");
    if (method === "DELETE") return new Response(null, { status: holds.delete(key) ? 204 : 404 });
    if (method === "PUT") {
      holds.add(key);
      return new Response("<CopyObjectResult></CopyObjectResult>");
    }
    return new Response(null, { status: 404 });
  });
  vi.stubGlobal("fetch", fetch);
  return { calls };
}

/** The live relay, bound: what prod's bucket holds, and every call (route, body, sign-in). */
function liveRelay(holds: Set<string>, listed: Record<string, { pages: string[][] }> = {}) {
  const asked: { route: string; body: Record<string, unknown>; auth: string | null }[] = [];
  const LIVE_RELAY = {
    fetch: async (request: Request) => {
      const route = new URL(request.url).pathname.slice("/v1/cloud/".length);
      const body = (await request.json()) as Record<string, unknown>;
      asked.push({ route, body, auth: request.headers.get("authorization") });
      const key = String(body.key ?? "");
      if (route === "r2/head") return Response.json(holds.has(key) ? { exists: true, size: 99, etag: '"prod"' } : { exists: false });
      if (route === "r2/url") return Response.json({ url: `https://prod-bucket.test/${key}?m=${String(body.method)}${body.edge === true ? "&edge" : ""}`, expires: 3600, ...(body.edge === true ? { edge: true } : {}) });
      if (route === "r2/list") {
        const pages = listed[String(body.prefix)]?.pages ?? [[]];
        const at = body.cursor === undefined ? 0 : Number(body.cursor);
        return Response.json({ objects: (pages[at] ?? []).map((one) => ({ key: one, size: 3 })), cursor: at + 1 < pages.length ? String(at + 1) : undefined });
      }
      return Response.json({ error: "the test's live relay doesn't do that" }, { status: 500 });
    },
  };
  return { LIVE_RELAY, asked };
}

const call = (env: Env, route: string, body: unknown, token = EDITOR) =>
  relay.fetch(new Request(`https://relay-dev.test/v1/cloud/${route}`, { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${token}` }, body: JSON.stringify(body) }), env);
const answer = async (env: Env, route: string, body: unknown, token = EDITOR) => {
  const response = await call(env, route, body, token);
  expect(response.status).toBe(200);
  return (await response.json()) as Record<string, unknown>;
};

describe("the dev relay reads footage it hasn't got from prod", () => {
  it("reads through only keys named by what they hold, never a project's own files or bodies", () => {
    for (const key of [PROD_ONLY, PROD_PROXY, "edit/excerpts/drive/a/1.mp4", "edit/pieces/v3/drive/a/proxy.mp4", "edit/analysis/drive/a/transcript.json", "edit/cleaned/drive/a/0-10.mp4", "edit/scrub/drive/a.jpg", "edit/sound/a.m4a", "edit/library/effects/a.mp4", "edit/render-chunks/a.mp4"]) expect(readsThrough(key)).toBe(true);
    for (const key of ["edit/exports/p1/final.mp4", "edit/reviews/p1/v1/video.mp4", "edit/chats/p1.json", "edit/research/projects/p1/a.md", "edit/projects/p1/body.json", "edit/channels/ch-1/watermark/a.png", "edit/originals/../projects/x"]) expect(readsThrough(key)).toBe(false);
  });

  it("a GET or HEAD URL of a key only prod has is prod's, asked with the caller's own sign-in; where it is is kept", async () => {
    const { calls } = devBucket(new Set([DEV_HAS]));
    const { LIVE_RELAY, asked } = liveRelay(new Set([PROD_ONLY, PROD_PROXY]));
    const env = { ...R2_ENV, LIVE_RELAY } as unknown as Env;
    expect(await answer(env, "r2/url", { key: PROD_ONLY, method: "GET", expires: 7200 })).toEqual({ url: `https://prod-bucket.test/${PROD_ONLY}?m=GET`, expires: 3600 });
    expect(asked).toEqual([
      { route: "r2/head", body: { key: PROD_ONLY }, auth: `Bearer ${EDITOR}` },
      { route: "r2/url", body: { key: PROD_ONLY, method: "GET", expires: 7200 }, auth: `Bearer ${EDITOR}` },
    ]);
    expect(calls).toEqual([`HEAD ${PROD_ONLY}`]);
    // Kept: the next URL is prod's without asking either bucket whether it has it.
    expect(await answer(env, "r2/url", { key: PROD_ONLY, method: "HEAD" })).toMatchObject({ url: `https://prod-bucket.test/${PROD_ONLY}?m=HEAD` });
    expect(asked.map((one) => one.route)).toEqual(["r2/head", "r2/url", "r2/url"]);
    expect(calls).toHaveLength(1);
    // A proxy through the edge: prod's media URL, signed by prod.
    expect(await answer(env, "r2/url", { key: PROD_PROXY, method: "GET", edge: true })).toEqual({ url: `https://prod-bucket.test/${PROD_PROXY}?m=GET&edge`, expires: 3600, edge: true });
  });

  it("dev's own copy wins; a key neither has is dev's URL, asked again next time (an upload to dev reads at once)", async () => {
    const { calls } = devBucket(new Set([DEV_HAS]));
    const { LIVE_RELAY, asked } = liveRelay(new Set([PROD_ONLY, DEV_HAS]));
    const env = { ...R2_ENV, LIVE_RELAY } as unknown as Env;
    const mine = await answer(env, "r2/url", { key: DEV_HAS, method: "GET" });
    expect(String(mine.url)).toContain(".r2.cloudflarestorage.com/edit-dev/");
    expect(asked).toEqual([]);
    for (let round = 0; round < 2; round++) expect(String((await answer(env, "r2/url", { key: NOWHERE, method: "GET" })).url)).toContain("/edit-dev/");
    expect(asked.map((one) => `${one.route} ${String(one.body.key)}`)).toEqual([`r2/head ${NOWHERE}`, `r2/head ${NOWHERE}`]);
    expect(calls.filter((one) => one.startsWith("HEAD"))).toEqual([`HEAD ${DEV_HAS}`, `HEAD ${NOWHERE}`, `HEAD ${NOWHERE}`]);
  });

  it("r2/head says what prod has when dev hasn't it; dev's word otherwise", async () => {
    devBucket(new Set([DEV_HAS]));
    const { LIVE_RELAY, asked } = liveRelay(new Set([PROD_ONLY]));
    const env = { ...R2_ENV, LIVE_RELAY } as unknown as Env;
    expect(await answer(env, "r2/head", { key: PROD_ONLY })).toEqual({ exists: true, size: 99, etag: '"prod"' });
    expect(await answer(env, "r2/head", { key: DEV_HAS })).toMatchObject({ exists: true, size: 7, etag: '"dev"' });
    expect(await answer(env, "r2/head", { key: NOWHERE })).toEqual({ exists: false });
    // A project's own file is dev's alone, whatever prod has.
    expect(await answer(env, "r2/head", { key: "edit/exports/p1/final.mp4" }, ADMIN)).toEqual({ exists: false });
    expect(asked.map((one) => `${one.route} ${String(one.body.key)}`)).toEqual([`r2/head ${PROD_ONLY}`, `r2/head ${NOWHERE}`]);
  });

  it("a source's analysis lists dev's, then prod's (one key once), prod's next page by its marked cursor; any other listing is dev's", async () => {
    const prefix = "edit/analysis/drive/prodOnly123/";
    devBucket(new Set(), { [prefix]: [`${prefix}faces.json`], "edit/originals/": [DEV_HAS] });
    const { LIVE_RELAY, asked } = liveRelay(new Set(), { [prefix]: { pages: [[`${prefix}faces.json`, `${prefix}transcript.json`], [`${prefix}seats.json`]] } });
    const env = { ...R2_ENV, LIVE_RELAY } as unknown as Env;
    const first = await answer(env, "r2/list", { prefix });
    expect(first).toEqual({ objects: [{ key: `${prefix}faces.json`, size: 5 }, { key: `${prefix}transcript.json`, size: 3 }], cursor: "live:1" });
    expect(await answer(env, "r2/list", { prefix, cursor: "live:1" })).toEqual({ objects: [{ key: `${prefix}seats.json`, size: 3 }] });
    expect(asked.map((one) => one.body)).toEqual([{ prefix }, { prefix, cursor: "1" }]);
    expect(await answer(env, "r2/list", { prefix: "edit/originals/" }, ADMIN)).toEqual({ objects: [{ key: DEV_HAS, size: 5 }] });
    expect(asked).toHaveLength(2);
  });

  it("PUT URLs, multipart uploads, copies and deletes never reach prod, and a write makes the key dev's", async () => {
    const holds = new Set(["edit/exports/p1/a.mp4"]);
    const { calls } = devBucket(holds);
    const { LIVE_RELAY, asked } = liveRelay(new Set([PROD_ONLY, "edit/exports/p1/a.mp4", "edit/exports/p1/b.mp4"]));
    const env = { ...R2_ENV, LIVE_RELAY } as unknown as Env;
    // Read once: prod's, and kept so.
    expect(String((await answer(env, "r2/url", { key: PROD_ONLY, method: "GET" })).url)).toContain("prod-bucket.test");
    asked.length = 0;
    expect(String((await answer(env, "r2/url", { key: PROD_ONLY, method: "PUT" })).url)).toContain("/edit-dev/");
    expect(await answer(env, "r2/multipart/create", { key: PROD_PROXY })).toEqual({ uploadId: "up-1" });
    expect(Object.keys((await answer(env, "r2/multipart/urls", { key: PROD_PROXY, uploadId: "up-1", parts: [1, 2] })).urls as object)).toEqual(["1", "2"]);
    expect(await answer(env, "r2/multipart/complete", { key: PROD_PROXY, uploadId: "up-1", parts: [{ partNumber: 1, etag: '"e"' }] })).toMatchObject({ ok: true });
    expect(await answer(env, "r2/multipart/abort", { key: PROD_PROXY, uploadId: "up-1" })).toEqual({ ok: true });
    expect(await answer(env, "r2/copy", { from: "edit/exports/p1/a.mp4", to: "edit/exports/p1/b.mp4" }, ADMIN)).toMatchObject({ ok: true });
    expect(await answer(env, "r2/delete", { keys: [PROD_ONLY, PROD_PROXY, DEV_HAS] }, ADMIN)).toEqual({ ok: true, deleted: 3 });
    expect(asked).toEqual([]);
    // r2/delete deletes its keys side by side: in any order.
    expect(calls.filter((one) => one.startsWith("DELETE")).sort()).toEqual([`DELETE ${PROD_PROXY}?uploadId`, `DELETE ${PROD_ONLY}`, `DELETE ${PROD_PROXY}`, `DELETE ${DEV_HAS}`].sort());
    // Written on dev since: dev is asked first again.
    await answer(env, "r2/url", { key: PROD_ONLY, method: "GET" });
    expect(calls.at(-1)).toBe(`HEAD ${PROD_ONLY}`);
  });

  it("dev's cleanups delete from dev's bucket alone: a key only prod has is a 404 there, settled, and prod is never asked", async () => {
    const d1: Local = await local();
    try {
      const numbers = new Map(Object.keys(SCHEMA.tables).map((name, i) => [name, name === "_storage" ? 540 : 10_001 + i]));
      await d1.db.batch([...numbers].map(([name, number]) => d1.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, number)));
      const id = encode(numbers.get("cleanup")!, crypto.getRandomValues(new Uint8Array(16)));
      const { row } = rowOf("cleanup", stringify({ _id: id, _creationTime: 1, kind: "r2", target: PROD_ONLY, attempts: 0, lastError: null, nextAt: 1, createdAt: 1 }));
      const { sql, values } = insertOf("cleanup", row);
      await d1.db.prepare(sql).bind(...values).run();
      const { calls } = devBucket(new Set());
      const LIVE_RELAY = { fetch: vi.fn(async () => new Response("prod mustn't be asked", { status: 500 })) };
      expect(await emptyCleanups({ ...R2_ENV, DB: d1.db, LIVE_RELAY } as unknown as Env)).toEqual({ deleted: 1, failed: 0 });
      expect(calls).toEqual([`DELETE ${PROD_ONLY}`]);
      expect(await d1.db.prepare('SELECT 1 FROM "cleanup"').first()).toBeNull();
      expect(LIVE_RELAY.fetch).not.toHaveBeenCalled();
    } finally {
      await d1.dispose();
    }
  }, 60_000);
});

describe("the live relay (no LIVE_RELAY) is as it was", () => {
  it("hands out its own URLs without asking its bucket first, and its HEADs are its own", async () => {
    const { calls } = devBucket(new Set());
    const env = { ...R2_ENV } as unknown as Env;
    expect(String((await answer(env, "r2/url", { key: PROD_ONLY, method: "GET" })).url)).toContain("/edit-dev/");
    expect(calls).toEqual([]);
    expect(await answer(env, "r2/head", { key: PROD_ONLY })).toEqual({ exists: false });
    expect(await answer(env, "r2/list", { prefix: "edit/analysis/drive/x/" })).toEqual({ objects: [] });
    expect(calls).toEqual([`HEAD ${PROD_ONLY}`, "GET "]);
  });
});
