import { createLocalJWKSet, exportJWK, generateKeyPair, SignJWT } from "jose";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { readCutOffsWith, useKeys } from "../../../relay/src/auth";
import { atMost, emptyCleanups, forgetProjects, sweepFootage, validKey, validPrefix, writerReadable } from "../../../relay/src/cloud";
import { presign } from "../../../relay/src/r2";
import { forgetScripts } from "../../../relay/src/writer_cloud";
import relay, { TranscriptionBudget, type Env } from "../../../relay/src/index";
import { signed } from "../../../relay/src/transcribe_jobs";

/** A signed-in person's token (every permission), checked against a key of the test's own. */
let PERSON = "";
/** The same person's token with their name, email and Google photo. */
let NAMED = "";
/** Kinds of video (contract v2): a subtitler, a bodycam editor (the same person-t), an admin. */
let SUBS = "";
let EDITOR = "";
let ADMIN = "";
/** Script mode (Writer's capabilities in Edit): an interrogation writer who shares reviews, and an Edit-only editor. */
let WRITER = "";
let USE_ONLY = "";
beforeAll(async () => {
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
  WRITER = await sign({ perms: ["use", "scripts.interrogation"], admin: false }, "person-w");
  USE_ONLY = await sign({ perms: ["use", "cloud", "drive"], admin: false }, "person-u");
  vi.spyOn(console, "log").mockImplementation(() => {});
});
afterAll(() => {
  useKeys(null);
  readCutOffsWith(null);
});

describe("relay atomic spend reservations", () => {
  it("counts concurrent in-flight requests before permitting more spend", async () => {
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

  it("counts map lookups per account and across everyone", async () => {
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
    const budget = new TranscriptionBudget({ storage }, { DAILY_LOOKUPS_PER_IP: "2", DAILY_LOOKUPS_TOTAL: "3" } as Env);
    // Map lookups: two a day for this account, three for everyone.
    const lookup = (client: string) => budget.fetch(new Request("https://budget/lookups", { method: "POST", body: JSON.stringify({ client: client.repeat(64) }) }));
    expect([(await lookup("a")).status, (await lookup("a")).status, (await lookup("a")).status, (await lookup("b")).status, (await lookup("c")).status]).toEqual([200, 200, 429, 200, 429]);
  });

  it("hearing footage again for its names gets only a share of the day; new footage still gets the rest", async () => {
    const values = new Map<string, number>();
    type Storage = ConstructorParameters<typeof TranscriptionBudget>[0]["storage"];
    const storage: Storage = {
      get: async <T>(key: string) => values.get(key) as T | undefined,
      put: async (key: string, value: number) => { values.set(key, value); },
      transaction: <T>(callback: (store: Storage) => Promise<T>) => callback(storage),
      setAlarm: async () => {}, deleteAll: async () => { values.clear(); },
    };
    const budget = new TranscriptionBudget({ storage }, { DAILY_BYTES_PER_IP: "100", DAILY_BYTES_TOTAL: "100", DAILY_REHEAR_BYTES: "30", MAX_UPLOAD_BYTES: "100" } as Env);
    const reserve = (size: number, again: boolean) => budget.fetch(new Request("https://budget/reserve", { method: "POST", body: JSON.stringify({ client: "a".repeat(64), size, again }) }));
    expect((await reserve(20, true)).status).toBe(200);
    expect((await reserve(20, true)).status).toBe(429);
    expect((await reserve(70, false)).status).toBe(200);
    expect(values.get("all")).toBe(90);
  });
});

describe("relay cloud endpoints", () => {
  const env = {
    R2_ACCOUNT_ID: "account",
    R2_ACCESS_KEY_ID: "AKID",
    R2_SECRET_ACCESS_KEY: "SECRET",
    R2_BUCKET: "bucket",
    CONVEX_URL: "https://example.convex.cloud/",
    CONVEX_SERVICE_TOKEN: "service-token",
  } as Env;
  const call = (route: string, body: unknown, options: { token?: string | null; env?: Env; method?: string } = {}) => {
    const headers: Record<string, string> = { "content-type": "application/json" };
    const token = options.token === undefined ? PERSON : options.token;
    if (token !== null) headers.authorization = `Bearer ${token}`;
    const method = options.method ?? "POST";
    return relay.fetch(new Request(`https://relay.test/v1/cloud/${route}`, { method, headers, body: method === "GET" ? undefined : JSON.stringify(body) }), options.env ?? env);
  };
  afterEach(() => { vi.unstubAllGlobals(); forgetProjects(); forgetScripts(); });

  it.each([["r2", "edit/test.bin"], ["writer/r2", "writer/test.bin"]])(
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
    expect((await call("r2/head", { key: "edit/a" }, { env: { ...env, R2_BUCKET: undefined } })).status).toBe(503);
    expect(upstream).not.toHaveBeenCalled();
  });

  it("reads Writer's scripts for the handoff, never writes them, and calls only edit:, reviews: and Writer's two reads", async () => {
    const upstream = vi.fn(async () => new Response(JSON.stringify({ status: "success", value: 1 }))); vi.stubGlobal("fetch", upstream);
    expect(writerReadable("writer/scripts/abc/body/3-ff.json")).toBe(true);
    for (const key of ["writer/lessons.json", "writer/scripts/../x", "writer/scripts/a//b", "repack/scripts/a"]) expect(writerReadable(key)).toBe(false);
    expect((await call("r2/url", { key: "writer/scripts/abc/body/3-ff.json" })).status).toBe(200);
    expect((await call("r2/url", { key: "writer/scripts/abc/body/3-ff.json", method: "PUT" })).status).toBe(400);
    expect((await call("convex", { kind: "query", path: "writer:getScript", args: {} })).status).toBe(200);
    expect((await call("convex", { kind: "mutation", path: "writer:commitScript", args: {} })).status).toBe(403);
    expect((await call("convex", { kind: "mutation", path: "records:anything", args: {} })).status).toBe(403);
    // A review call is always Edit's, whatever it says.
    expect((await call("convex", { kind: "mutation", path: "reviews:publish", args: { app: "writer" } })).status).toBe(200);
    // Only the reviews functions Edit calls, each as its kind.
    expect((await call("convex", { kind: "mutation", path: "reviews:setAccess", args: {} })).status).toBe(403);
    expect((await call("convex", { kind: "mutation", path: "reviews:get", args: {} })).status).toBe(403);
    expect((await call("convex", { kind: "query", path: "reviews:get", args: {} })).status).toBe(200);
    const [, init] = upstream.mock.calls.at(-1) as unknown as [string, RequestInit];
    expect(JSON.parse(String(init.body)).args.app).toBe("edit");
    // Deleting a review link for good (Sphe, Nov 1): anyone signed in (Nov 6, it needed “Share for review”); always Edit's review.
    const remove = (token: string) => call("convex", { kind: "mutation", path: "reviews:remove", args: { app: "writer", sourceId: "p1" } }, { token });
    expect((await call("convex", { kind: "query", path: "reviews:remove", args: {} }, { token: ADMIN })).status).toBe(403);
    for (const token of [PERSON, EDITOR, USE_ONLY, WRITER, ADMIN]) {
      expect((await remove(token)).status).toBe(200);
      const [, sent] = upstream.mock.calls.at(-1) as unknown as [string, RequestInit];
      expect(JSON.parse(String(sent.body))).toMatchObject({ path: "reviews:remove", args: { app: "edit", sourceId: "p1" } });
    }
  });

  it("Script mode's cloud keeps Writer's rules: reads for who writes or edits the script's kind, writes for script work of the script's kind, reviews as Writer", async () => {
    const upstream = vi.fn(async (url: string, init?: RequestInit) => {
      const sent = init?.body ? JSON.parse(String(init.body)) : {};
      // The relay looking a script up before a delete: an interrogation script.
      if (String(url).includes("/api/query") && sent.path === "writer:getScript") return new Response(JSON.stringify({ status: "success", value: { summary: { kind: "interrogation" } } }));
      return new Response(JSON.stringify({ status: "success", value: 1 }));
    });
    vi.stubGlobal("fetch", upstream);
    const writer = (route: string, body: unknown, token: string) => call(`writer/${route}`, body, { token });
    // Reading: the interrogation writer and an admin; a bodycam editor and a subtitler not (Nov 4: it was open to anyone).
    expect((await writer("r2/url", { key: "writer/scripts/a/body/1-ff.json" }, WRITER)).status).toBe(200);
    expect((await writer("r2/url", { key: "writer/scripts/a/body/1-ff.json" }, ADMIN)).status).toBe(200);
    expect((await writer("r2/url", { key: "writer/scripts/a/body/1-ff.json" }, EDITOR)).status).toBe(403);
    expect((await writer("r2/url", { key: "writer/scripts/a/body/1-ff.json" }, SUBS)).status).toBe(403);
    expect((await writer("convex", { kind: "query", path: "writer:listScripts" }, EDITOR)).status).toBe(200);
    // Writing needs script work: an Edit-only editor can't, a writer can.
    expect((await writer("r2/url", { key: "writer/scripts/a/body/2-ff.json", method: "PUT" }, EDITOR)).status).toBe(403);
    expect((await writer("r2/url", { key: "writer/scripts/a/body/2-ff.json", method: "PUT" }, WRITER)).status).toBe(200);
    // The shared lessons need review.lessons.
    expect((await writer("r2/url", { key: "writer/lessons.json", method: "PUT" }, WRITER)).status).toBe(403);
    expect((await writer("r2/url", { key: "writer/lessons.json", method: "PUT" }, ADMIN)).status).toBe(200);
    // `use` with no capability is no one's admin: it reads no script, and writes nothing.
    expect((await writer("r2/url", { key: "writer/scripts/a/body/1-ff.json" }, USE_ONLY)).status).toBe(403);
    expect((await writer("convex", { kind: "mutation", path: "writer:commitScript", args: { summary: { kind: "interrogation" } } }, USE_ONLY)).status).toBe(403);
    expect((await writer("r2/url", { key: "writer/lessons.json", method: "PUT" }, USE_ONLY)).status).toBe(403);
    // A commit of the writer's own kind goes through; another kind's doesn't.
    expect((await writer("convex", { kind: "mutation", path: "writer:commitScript", args: { scriptId: "a", summary: { kind: "interrogation" } } }, WRITER)).status).toBe(200);
    expect((await writer("convex", { kind: "mutation", path: "writer:commitScript", args: { scriptId: "a", summary: { kind: "courtroom" } } }, WRITER)).status).toBe(403);
    expect((await writer("convex", { kind: "mutation", path: "writer:commitScript", args: { summary: { kind: "interrogation" } } }, EDITOR)).status).toBe(403);
    // A delete is judged by what the script is in the cloud.
    expect((await writer("convex", { kind: "mutation", path: "writer:deleteScript", args: { scriptId: "a" } }, WRITER)).status).toBe(200);
    // Reviews: shared by who writes the script (no “Share for review” needed since Nov 6), always as Writer.
    expect((await writer("convex", { kind: "mutation", path: "reviews:publish", args: { app: "edit", sourceId: "a" } }, EDITOR)).status).toBe(403);
    expect((await writer("convex", { kind: "mutation", path: "reviews:publish", args: { app: "edit", sourceId: "a" } }, WRITER)).status).toBe(200);
    const [, init] = upstream.mock.calls.at(-1) as unknown as [string, RequestInit];
    expect(JSON.parse(String(init.body)).args.app).toBe("writer");
    // A script's review link is deleted by who writes the script, as Writer's.
    expect((await writer("convex", { kind: "mutation", path: "reviews:remove", args: { app: "edit", sourceId: "s1" } }, EDITOR)).status).toBe(403);
    expect((await writer("convex", { kind: "mutation", path: "reviews:remove", args: { app: "edit", sourceId: "s1" } }, USE_ONLY)).status).toBe(403);
    expect((await writer("convex", { kind: "mutation", path: "reviews:remove", args: { app: "edit", sourceId: "s1" } }, WRITER)).status).toBe(200);
    const [, removed] = upstream.mock.calls.at(-1) as unknown as [string, RequestInit];
    expect(JSON.parse(String(removed.body))).toMatchObject({ path: "reviews:remove", args: { app: "writer", sourceId: "s1" } });
    // Nothing else is reachable, and keys stay under writer/ (or Edit's shared footage, never deleted from here).
    expect((await writer("convex", { kind: "mutation", path: "edit:deleteProject", args: {} }, ADMIN)).status).toBe(403);
    expect((await writer("r2/url", { key: "edit/projects/p/project.json" }, WRITER)).status).toBe(400);
    expect((await writer("r2/url", { key: "edit/originals/youtube/x/a.mp4", method: "PUT" }, WRITER)).status).toBe(200);
    expect((await writer("r2/delete", { keys: ["edit/originals/youtube/x/a.mp4"] }, WRITER)).status).toBe(400);
    expect((await writer("r2/list", { prefix: "edit/" }, ADMIN)).status).toBe(400);
    // Listing is only of one script's own files (a deleted review link's), for who may see it.
    expect((await writer("r2/list", { prefix: "writer/" }, WRITER)).status).toBe(403);
    expect((await writer("r2/list", { prefix: "writer/reviews/a/" }, WRITER)).status).toBe(200);
    expect((await writer("r2/list", { prefix: "writer/reviews/a/" }, EDITOR)).status).toBe(403);
    // Problem reports: anyone puts one, only an admin reads them.
    expect((await writer("r2/url", { key: "writer/reports/r1.json", method: "PUT" }, EDITOR)).status).toBe(200);
    expect((await writer("r2/url", { key: "writer/reports/r1.json" }, WRITER)).status).toBe(403);
    expect((await writer("r2/url", { key: "writer/reports/r1.json" }, ADMIN)).status).toBe(200);
  });

  it("a script is seen only by who writes its kind or edits its style, on either route (Nov 4)", async () => {
    const scripts: Record<string, unknown> = {
      i1: { scriptId: "i1", summary: { kind: "interrogation" } },
      c1: { scriptId: "c1", summary: { kind: "courtroom" } },
      f1: { scriptId: "f1", summary: { kind: "foia" } },
    };
    const upstream = vi.fn(async (_url: string, init?: RequestInit) => {
      const sent = JSON.parse(String(init?.body ?? "{}")) as { path: string; args: Record<string, unknown> };
      if (sent.path === "writer:listScripts") return Response.json({ status: "success", value: Object.values(scripts) });
      if (sent.path === "writer:scriptChanges") return Response.json({ status: "success", value: { full: false, cursor: 5, scripts: Object.values(scripts) } });
      if (sent.path === "writer:getScript") return Response.json({ status: "success", value: scripts[String(sent.args.scriptId)] ?? null });
      if (sent.path === "reviews:open") return Response.json({ status: "success", value: ["i1", "c1", "f1", "gone"].map((sourceId) => ({ sourceId, reviewId: `r-${sourceId}` })) });
      if (sent.path === "reviews:changes") return Response.json({ status: "success", value: { notes: [{ sourceId: "i1", id: "n1" }, { sourceId: "c1", id: "n2" }], cursor: 9 } });
      return Response.json({ status: "success", value: { ok: 1 } });
    });
    vi.stubGlobal("fetch", upstream);
    const listed = async (route: string, token: string) => ((await (await call(route, { kind: "query", path: "writer:listScripts" }, { token })).json()) as { value: { scriptId: string }[] }).value.map((row) => row.scriptId);
    // The interrogation writer: their kind. The bodycam editor: foia scripts (made into bodycam edits). The subtitler: none.
    expect(await listed("writer/convex", WRITER)).toEqual(["i1"]);
    expect(await listed("convex", EDITOR)).toEqual(["f1"]);
    expect(await listed("convex", SUBS)).toEqual([]);
    expect(await listed("convex", ADMIN)).toEqual(["i1", "c1", "f1"]);
    // What changed since a cursor (Dec 6), the same way: only their kind's, the cursor kept.
    const changed = (await (await call("writer/convex", { kind: "query", path: "writer:scriptChanges", args: { since: 1 } }, { token: WRITER })).json()) as { value: { cursor: number; scripts: { scriptId: string }[] } };
    expect([changed.value.cursor, changed.value.scripts.map((row) => row.scriptId)]).toEqual([5, ["i1"]]);
    expect((await call("writer/convex", { kind: "query", path: "writer:getScript", args: { scriptId: "c1" } }, { token: WRITER })).status).toBe(403);
    expect((await call("convex", { kind: "query", path: "writer:getScript", args: { scriptId: "i1" } }, { token: EDITOR })).status).toBe(403);
    expect((await call("convex", { kind: "query", path: "writer:getScript", args: { scriptId: "f1" } }, { token: EDITOR })).status).toBe(200);
    // Its files for the handoff, on Edit's route.
    expect((await call("r2/url", { key: "writer/scripts/c1/body/1-ff.json" }, { token: EDITOR })).status).toBe(403);
    expect((await call("r2/url", { key: "writer/scripts/f1/body/1-ff.json" }, { token: EDITOR })).status).toBe(200);
    // Another kind's script isn't committed over, even as one's own kind.
    expect((await call("writer/convex", { kind: "mutation", path: "writer:commitScript", args: { scriptId: "c1", summary: { kind: "interrogation" } } }, { token: WRITER })).status).toBe(403);
    // Its reviews: listed, read and changed only for who may see the script.
    const open = (await (await call("writer/convex", { kind: "query", path: "reviews:open" }, { token: WRITER })).json()) as { value: { sourceId: string }[] };
    expect(open.value.map((row) => row.sourceId)).toEqual(["i1", "gone"]);
    const changes = (await (await call("writer/convex", { kind: "query", path: "reviews:changes", args: { cursor: 0 } }, { token: WRITER })).json()) as { value: { notes: { id: string }[]; cursor: number } };
    expect(changes.value).toEqual({ notes: [{ sourceId: "i1", id: "n1" }], cursor: 9 });
    expect((await call("writer/convex", { kind: "query", path: "reviews:get", args: { sourceId: "c1" } }, { token: WRITER })).status).toBe(403);
    expect((await call("writer/convex", { kind: "mutation", path: "reviews:approve", args: { sourceId: "c1" } }, { token: WRITER })).status).toBe(403);
    expect((await call("writer/convex", { kind: "mutation", path: "reviews:approve", args: { sourceId: "i1" } }, { token: WRITER })).status).toBe(200);
  });

  it("a project's chat, exports, research and reviews are only for who may work on it (Nov 4)", async () => {
    const projects = [{ projectId: "p1", summary: { style: "bodycam", subtitles: false, footageOnly: false } }, { projectId: "s1", summary: { style: "bodycam", subtitles: true } }];
    const upstream = vi.fn(async (url: string, init?: RequestInit) => {
      if (String(url).includes("cloudflarestorage.com")) return new Response(null, { status: 204 });
      const sent = JSON.parse(String(init?.body ?? "{}")) as { path: string; args: Record<string, unknown> };
      if (sent.path === "edit:getProject") return Response.json({ status: "success", value: projects.find((one) => one.projectId === sent.args.projectId) ?? null });
      if (sent.path === "edit:listProjects") return Response.json({ status: "success", value: projects });
      if (sent.path === "reviews:open") return Response.json({ status: "success", value: [{ sourceId: "p1" }, { sourceId: "s1" }, { sourceId: "local" }] });
      if (sent.path === "reviews:changes") return Response.json({ status: "success", value: { notes: [{ sourceId: "p1" }, { sourceId: "s1" }] } });
      return Response.json({ status: "success", value: { ok: 1 } });
    });
    vi.stubGlobal("fetch", upstream);
    // The farm's snapshots of an export and their watermark pictures (Nov 30: one prefix for a lifecycle rule) are the project's too.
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
    expect(open.value.map((row) => row.sourceId)).toEqual(["s1", "local"]);
    const changes = (await (await call("convex", { kind: "query", path: "reviews:changes", args: { cursor: 0 } }, { token: SUBS })).json()) as { value: { notes: { sourceId: string }[] } };
    expect(changes.value.notes.map((note) => note.sourceId)).toEqual(["s1"]);
    const all = (await (await call("convex", { kind: "query", path: "reviews:open" }, { token: ADMIN })).json()) as { value: unknown[] };
    expect(all.value).toHaveLength(3);
  });

  it("with CONVEX_CALLER=1, reviews:open and reviews:changes skip redundant edit:listProjects and writer:listScripts scans", async () => {
    const called: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (_url: string, init?: RequestInit) => {
      const sent = JSON.parse(String(init?.body ?? "{}")) as { path: string };
      called.push(sent.path);
      if (sent.path === "reviews:open") return Response.json({ status: "success", value: [{ sourceId: "s1" }] });
      if (sent.path === "reviews:changes") return Response.json({ status: "success", value: { notes: [{ sourceId: "s1" }] } });
      return Response.json({ status: "success", value: [] });
    }));
    const on = { ...env, CONVEX_CALLER: "1" } as Env;
    expect((await call("convex", { kind: "query", path: "reviews:open" }, { token: SUBS, env: on })).status).toBe(200);
    expect((await call("convex", { kind: "query", path: "reviews:changes", args: { cursor: 0 } }, { token: SUBS, env: on })).status).toBe(200);
    expect((await call("writer/convex", { kind: "query", path: "reviews:open" }, { token: WRITER, env: on })).status).toBe(200);
    expect((await call("writer/convex", { kind: "query", path: "reviews:changes", args: { cursor: 0 } }, { token: WRITER, env: on })).status).toBe(200);
    expect(called).toEqual(["reviews:open", "reviews:changes", "reviews:open", "reviews:changes"]);
  });

  it("Script mode's cloud has its own limit, not the 4 a minute of maps and lookups", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => new Response(JSON.stringify({ status: "success", value: [] }))));
    const read = (limits: Partial<Env>) => call("writer/convex", { kind: "query", path: "writer:listScripts" }, { env: { ...env, ...limits } as Env });
    const no = { limit: async () => ({ success: false }) };
    const yes = { limit: async () => ({ success: true }) };
    expect((await read({ BURST: no, CLOUD_BURST: yes } as Partial<Env>)).status).toBe(200);
    expect((await read({ BURST: yes, CLOUD_BURST: no } as Partial<Env>)).status).toBe(429);
  });

  it("publishes Script mode's capabilities with Edit's, their ids unchanged", async () => {
    const answer = await relay.fetch(new Request("https://relay.test/.well-known/spheceo-app.json"), env);
    const ids = ((await answer.json()) as { capabilities: { id: string }[] }).capabilities.map((one) => one.id);
    for (const id of ["edit.bodycam", "scripts.interrogation", "scripts.commentary", "review.lessons"]) expect(ids).toContain(id);
    expect(ids).not.toContain("review.share");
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

  it("forwards only edit: Convex functions, with the service token the caller can't override", async () => {
    const upstream = vi.fn(async (_url: string, _init: RequestInit) => Response.json({ status: "success", value: { id: 1 }, logLines: [] }));
    vi.stubGlobal("fetch", upstream);
    for (const path of ["repack:list", "editor:get", "edit/sub:get", "edit:", "edit:get/x", ":edit:get", "users:edit", "Edit:get", 3]) {
      expect((await call("convex", { kind: "query", path })).status).toBe(403);
    }
    expect((await call("convex", { kind: "internalQuery", path: "edit:get" })).status).toBe(400);
    expect((await call("convex", { kind: "query", path: "edit:getMedia", args: [1] })).status).toBe(400);
    expect(upstream).not.toHaveBeenCalled();

    const answer = await call("convex", { kind: "mutation", path: "edit:putMedia", args: { project: "p1", token: "forged" } });
    expect(answer.status).toBe(200);
    expect(await answer.json()).toEqual({ status: "success", value: { id: 1 } });
    const [url, init] = upstream.mock.calls[0];
    expect(url).toBe("https://example.convex.cloud/api/mutation");
    expect(JSON.parse(String(init.body))).toEqual({ path: "edit:putMedia", args: { project: "p1", token: "service-token" }, format: "json" });
  });

  it("a project's first commit records who started it from the token, never from the caller, once switched on", async () => {
    const upstream = vi.fn(async () => Response.json({ status: "success", value: { rev: 1 } })); vi.stubGlobal("fetch", upstream);
    const sent = () => JSON.parse(String((upstream.mock.calls.at(-1) as unknown as [string, RequestInit])[1].body)).args;
    const commit = { kind: "mutation", path: "edit:commitProject", args: { projectId: "p1", baseRev: 0, actor: { sub: "forged", name: "Someone Else" } } };
    // Off (until Repack's commitProject takes it): nothing new reaches Convex, and a caller's actor never does.
    await call("convex", commit, { token: NAMED });
    expect(sent()).toEqual({ projectId: "p1", baseRev: 0, token: "service-token" });
    const on = { ...env, STAMP_CREATOR: "1" } as Env;
    await call("convex", commit, { token: NAMED, env: on });
    expect(sent()).toEqual({ projectId: "p1", baseRev: 0, actor: { sub: "person-t", name: "Some One", email: "someone@gmail.com", picture: "https://lh3.googleusercontent.com/a/someone=s96-c" }, token: "service-token" });
    // A token without a name: its sub, and an empty name (the UI shows nothing for that).
    await call("convex", commit, { env: on });
    expect(sent().actor).toEqual({ sub: "person-t", name: "" });
    // Other calls are left as they were.
    await call("convex", { kind: "mutation", path: "edit:putMedia", args: { actor: 1 } }, { token: NAMED, env: on });
    expect(sent()).toEqual({ actor: 1, token: "service-token" });
  });

  it("Home's Later: who set something aside comes from the token, never the caller", async () => {
    const upstream = vi.fn(async () => Response.json({ status: "success", value: { key: "edit:p1", until: null } })); vi.stubGlobal("fetch", upstream);
    const sent = () => JSON.parse(String((upstream.mock.calls.at(-1) as unknown as [string, RequestInit])[1].body));
    await call("convex", { kind: "mutation", path: "edit:setLater", args: { key: "edit:p1", actor: { sub: "forged", name: "Someone Else" } } }, { token: NAMED });
    expect(sent()).toEqual({ path: "edit:setLater", args: { key: "edit:p1", actor: { sub: "person-t", name: "Some One", email: "someone@gmail.com", picture: "https://lh3.googleusercontent.com/a/someone=s96-c" }, token: "service-token" }, format: "json" });
    await call("convex", { kind: "query", path: "edit:listLater" }, { token: NAMED });
    expect(sent().path).toBe("edit:listLater");
    await call("convex", { kind: "mutation", path: "edit:clearLater", args: { key: "edit:p1" } }, { token: NAMED });
    expect(sent().args).toEqual({ key: "edit:p1", token: "service-token" });
    expect((await call("convex", { kind: "query", path: "edit:setLater" }, { token: NAMED })).status).toBe(403);
  });

  it("Home's seen marks: whose they are comes from the token, never the caller", async () => {
    const upstream = vi.fn(async () => Response.json({ status: "success", value: { since: null, rows: [] } })); vi.stubGlobal("fetch", upstream);
    const sent = () => JSON.parse(String((upstream.mock.calls.at(-1) as unknown as [string, RequestInit])[1].body));
    const on = { ...env, CONVEX_CALLER: "1" } as Env;
    await call("convex", { kind: "mutation", path: "edit:markSeen", args: { key: "edit:p1", caller: { sub: "someone-else", admin: true, perms: [] } } }, { token: SUBS, env: on });
    expect(sent()).toEqual({ path: "edit:markSeen", args: { key: "edit:p1", caller: { sub: "person-s", admin: false, perms: ["use", "video.subtitles"] }, token: "service-token" }, format: "json" });
    await call("convex", { kind: "query", path: "edit:listSeen", args: {} }, { token: SUBS, env: on });
    expect(sent()).toMatchObject({ path: "edit:listSeen", args: { caller: { sub: "person-s" } } });
    expect((await call("convex", { kind: "query", path: "edit:markSeen", args: { key: "edit:p1" } }, { token: SUBS, env: on })).status).toBe(403);
  });

  it("the lessons inbox is retired (Dec 3): its calls are refused", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => Response.json({ status: "success", value: null })));
    for (const [kind, path] of [["query", "edit:listLessons"], ["mutation", "edit:noteLesson"], ["mutation", "edit:closeLesson"]])
      expect((await call("convex", { kind, path, args: {} }, { token: NAMED })).status).toBe(403);
  });

  it("Edit's own notes: who left one comes from the token; a project's notes are for who may work on it", async () => {
    const upstream = vi.fn(async (_url: string, init: RequestInit) => {
      const { path } = JSON.parse(String(init.body)) as { path: string };
      // The project's row, when the relay looks up its kind: p1 a bodycam edit, p2 a courtroom one.
      if (path === "edit:getProject") {
        const { args } = JSON.parse(String(init.body)) as { args: { projectId: string } };
        return Response.json({ status: "success", value: { summary: { style: args.projectId === "p2" ? "courtroom" : "bodycam" } } });
      }
      return Response.json({ status: "success", value: { id: "n1" } });
    });
    vi.stubGlobal("fetch", upstream);
    const sent = () => JSON.parse(String((upstream.mock.calls.at(-1) as unknown as [string, RequestInit])[1].body));
    const person = { sub: "person-t", name: "Some One", email: "someone@gmail.com", picture: "https://lh3.googleusercontent.com/a/someone=s96-c" };
    await call("convex", { kind: "mutation", path: "edit:addNote", args: { projectId: "p1", text: "mute it", frame: 10, fps: 30, actor: { sub: "forged", name: "x" } } }, { token: NAMED });
    expect(sent()).toMatchObject({ path: "edit:addNote", args: { projectId: "p1", text: "mute it", actor: person } });
    for (const path of ["edit:sendNotes", "edit:resolveNote", "edit:editNote", "edit:removeNote"]) {
      await call("convex", { kind: "mutation", path, args: { projectId: "p1", id: "n1" } }, { token: NAMED });
      expect(sent().path).toBe(path);
    }
    await call("convex", { kind: "query", path: "edit:listNotes", args: { projectId: "p1" } }, { token: NAMED });
    expect(sent().path).toBe("edit:listNotes");
    expect((await call("convex", { kind: "query", path: "edit:listNotes", args: {} }, { token: NAMED })).status).toBe(400);
    // A courtroom edit's notes aren't for someone given only bodycam.
    expect((await call("convex", { kind: "query", path: "edit:listNotes", args: { projectId: "p2" } }, { token: NAMED })).status).toBe(403);
    expect((await call("convex", { kind: "mutation", path: "edit:addNote", args: { projectId: "p2", text: "x", frame: 1, fps: 30 } }, { token: NAMED })).status).toBe(403);
    expect((await call("convex", { kind: "query", path: "edit:addNote", args: { projectId: "p1" } }, { token: NAMED })).status).toBe(403);
  });

  it("tells Convex who's asking once it checks them itself, and passes its refusal on as a 403 (Nov 4)", async () => {
    const upstream = vi.fn(async (_url: string, init?: RequestInit) => {
      const sent = JSON.parse(String(init?.body ?? "{}")) as { path: string };
      if (sent.path === "edit:listLater") return Response.json({ status: "error", errorMessage: "forbidden", errorData: { code: "forbidden", message: "This project isn't available to your account." } });
      return Response.json({ status: "success", value: [] });
    });
    vi.stubGlobal("fetch", upstream);
    const argsOf = () => JSON.parse(String((upstream.mock.calls.at(-1) as unknown as [string, RequestInit])[1].body)).args as Record<string, unknown>;
    // Off (prod until its Convex has the module): no caller, and a forged one is dropped.
    await call("convex", { kind: "query", path: "edit:listMedia", args: { caller: { sub: "x", admin: true, perms: [] } } }, { token: SUBS });
    expect(argsOf().caller).toBeUndefined();
    // On: who the token says, never who the caller says.
    const on = { ...env, CONVEX_CALLER: "1" } as Env;
    await call("convex", { kind: "query", path: "edit:listMedia", args: { caller: { sub: "x", admin: true, perms: [] } } }, { token: SUBS, env: on });
    expect(argsOf()).toMatchObject({ caller: { sub: "person-s", admin: false, perms: ["use", "video.subtitles"] }, token: "service-token" });
    await call("writer/convex", { kind: "query", path: "writer:listScripts" }, { token: WRITER, env: on });
    expect(argsOf().caller).toEqual({ sub: "person-w", admin: false, perms: ["use", "scripts.interrogation"] });
    const refused = await call("convex", { kind: "query", path: "edit:listLater", args: {} }, { token: SUBS, env: on });
    expect(refused.status).toBe(403);
    expect(await refused.json()).toEqual({ error: "This project isn't available to your account." });
  });

  it("passes Convex's errors on", async () => {
    // A function's error (or no such function): Convex's own shape, as 200.
    vi.stubGlobal("fetch", vi.fn(async () => Response.json({ status: "error", errorMessage: "Server Error\nCould not find public function for 'edit:listMedia'.\n" })));
    const missing = await call("convex", { kind: "query", path: "edit:listMedia" });
    expect(missing.status).toBe(200);
    expect(await missing.json()).toEqual({ status: "error", errorMessage: "Server Error\nCould not find public function for 'edit:listMedia'." });
    vi.stubGlobal("fetch", vi.fn(async () => Response.json({ status: "error", errorMessage: "Uncaught Error: no", errorData: { why: 1 } }, { status: 560 })));
    expect(await (await call("convex", { kind: "query", path: "edit:getMedia" })).json()).toEqual({ status: "error", errorMessage: "Uncaught Error: no", errorData: { why: 1 } });
    // A request Convex refused: a relay error with Convex's status.
    vi.stubGlobal("fetch", vi.fn(async () => Response.json({ code: "BadJsonBody", message: "nope" }, { status: 400 })));
    const refused = await call("convex", { kind: "query", path: "edit:getMedia" });
    expect(refused.status).toBe(400);
    expect(await refused.json()).toEqual({ error: "Convex: BadJsonBody: nope" });
  });

  /** Convex answering `edit:getProject` with `card` (null: not in the cloud), every other call with `value`; R2 with 204. */
  const cloudWith = (card: Record<string, unknown> | null, value: unknown = { ok: 1 }) => {
    const upstream = vi.fn(async (url: string, init?: RequestInit) => {
      if (url.includes("cloudflarestorage.com")) return new Response(url.includes("list-type") ? "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>" : null, { status: url.includes("list-type") ? 200 : 204 });
      const sent = JSON.parse(String(init?.body ?? "{}")) as { path?: string };
      return Response.json({ status: "success", value: sent.path === "edit:getProject" ? card : value });
    });
    vi.stubGlobal("fetch", upstream);
    const paths = () => upstream.mock.calls.map(([url, init]) => (String(url).includes("convex") ? JSON.parse(String(init?.body)).path : "r2"));
    return { upstream, paths };
  };
  const bodycam = { projectId: "p1", summary: { style: "bodycam", subtitles: false, footageOnly: false }, createdBy: { sub: "person-t", name: "T" } };

  it("calls only the edit: functions Edit uses, each as its kind", async () => {
    cloudWith(null);
    for (const [kind, path] of [["mutation", "edit:deleteMedia"], ["mutation", "edit:sweepUploads"], ["mutation", "edit:getProject"], ["query", "edit:commitProject"]]) {
      expect((await call("convex", { kind, path, args: {} })).status).toBe(403);
    }
    expect((await call("convex", { kind: "query", path: "edit:listMedia", args: {} })).status).toBe(200);
  });

  it("answers every database call with a pause while the database moves, and nothing reaches it", async () => {
    const reached = vi.fn(async () => Response.json({ status: "success", value: [] }));
    vi.stubGlobal("fetch", reached);
    const paused = await call("convex", { kind: "mutation", path: "edit:commitProject", args: { projectId: "p1", baseRev: 3 } }, { env: { ...env, CONVEX_PAUSED: "1" } });
    expect(paused.status).toBe(503);
    expect(((await paused.json()) as { error: string }).error).toContain("cloud is moving to its new home");
    expect(reached).not.toHaveBeenCalled();
  });

  it("keeps a project outside the caller's kinds of video from being read or changed", async () => {
    const { paths } = cloudWith(bodycam, [bodycam, { projectId: "p2", summary: { style: "bodycam", subtitles: true } }, { projectId: "p3", summary: { footageOnly: true } }]);
    // A subtitler: the bodycam edit is left out of the list, refused when opened, locked or saved.
    const listed = (await (await call("convex", { kind: "query", path: "edit:listProjects", args: {} }, { token: SUBS })).json()) as { value: { projectId: string }[] };
    expect(listed.value.map((card) => card.projectId)).toEqual(["p2", "p3"]);
    expect((await call("convex", { kind: "query", path: "edit:getProject", args: { projectId: "p1" } }, { token: SUBS })).status).toBe(403);
    expect((await call("convex", { kind: "mutation", path: "edit:acquireLock", args: { projectId: "p1", holder: "x", force: true } }, { token: SUBS })).status).toBe(403);
    expect((await call("convex", { kind: "mutation", path: "edit:commitProject", args: { projectId: "p1", baseRev: 3, summary: { subtitles: true } } }, { token: SUBS })).status).toBe(403);
    expect(paths().filter((path) => path !== "edit:getProject")).toEqual(["edit:listProjects"]);
    // Its review's files and cover too.
    expect((await call("r2/url", { key: "edit/reviews/p1/abc/video.mp4" }, { token: SUBS })).status).toBe(403);
    expect((await call("r2/url", { key: "edit/covers/p1.jpg", method: "PUT" }, { token: SUBS })).status).toBe(403);
    // The bodycam editor may; and anyone may start a project of their own kind.
    expect((await call("convex", { kind: "mutation", path: "edit:acquireLock", args: { projectId: "p1", holder: "x" } }, { token: EDITOR })).status).toBe(200);
    expect((await call("r2/url", { key: "edit/reviews/p1/abc/video.mp4" }, { token: EDITOR })).status).toBe(200);
    cloudWith(null);
    expect((await call("convex", { kind: "mutation", path: "edit:commitProject", args: { projectId: "p9", baseRev: 0, summary: { style: "bodycam", footageOnly: true } } }, { token: SUBS })).status).toBe(200);
    expect((await call("convex", { kind: "mutation", path: "edit:commitProject", args: { projectId: "p9", baseRev: 0, summary: { style: "courtroom" } } }, { token: EDITOR })).status).toBe(403);
  });

  it("deletes a project only for who started it, or an admin", async () => {
    cloudWith({ ...bodycam, createdBy: { sub: "someone-else" } });
    expect((await call("convex", { kind: "mutation", path: "edit:deleteProject", args: { projectId: "p1" } }, { token: EDITOR })).status).toBe(403);
    // An older project (no creator): an admin's to delete.
    cloudWith({ ...bodycam, createdBy: null });
    expect((await call("convex", { kind: "mutation", path: "edit:deleteProject", args: { projectId: "p1" } }, { token: EDITOR })).status).toBe(403);
    cloudWith(bodycam);
    expect((await call("convex", { kind: "mutation", path: "edit:deleteProject", args: { projectId: "p1" } }, { token: EDITOR })).status).toBe(200);
    const { paths } = cloudWith({ ...bodycam, createdBy: { sub: "someone-else" } });
    expect((await call("convex", { kind: "mutation", path: "edit:deleteProject", args: { projectId: "p1" } }, { token: ADMIN })).status).toBe(200);
    expect(paths()).toEqual(["edit:deleteProject"]);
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
    const owners = new TranscriptionBudget({ storage: storage as Storage }, env);
    const terminated: string[] = [];
    let found: { id: string; status(): Promise<{ status: string }>; terminate(): Promise<void> } | null = null;
    const jobs = { ...env, GOOGLE_DRIVE_CLIENT_ID: "c", GOOGLE_DRIVE_CLIENT_SECRET: "s", GOOGLE_DOCS_REFRESH_TOKEN: "r",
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
    cloudWith(null);
    for (const key of ["edit/projects/p1.json", "edit/elsewhere/x.mp4", "edit/test/a.mp4"]) {
      expect((await call("r2/url", { key, method: "PUT" })).status).toBe(403);
      expect((await call("r2/multipart/create", { key })).status).toBe(403);
    }
    // Where Edit writes, anyone signed in writes (a non-admin's pieced proxies and export archives were refused before Nov 4).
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

  it("a deleted review link's files are deleted by anyone signed in, only once Repack's review is gone (Nov 1)", async () => {
    const files = ["edit/reviews/p1/v1/edit.mp4", "edit/reviews/p1/v1/poster.jpg"];
    // The review still there: only an admin.
    cloudWith(null, { reviewId: "r1" });
    expect((await call("r2/delete", { keys: files }, { token: WRITER })).status).toBe(403);
    expect((await call("r2/list", { prefix: "edit/reviews/p1/" }, { token: WRITER })).status).toBe(403);
    // Gone: anyone signed in deletes and lists its files (Nov 6: it needed “Share for review”), nothing beyond them.
    const { paths } = cloudWith(null, null);
    expect((await call("r2/delete", { keys: files }, { token: WRITER })).status).toBe(200);
    expect(paths()).toContain("reviews:get");
    expect((await call("r2/list", { prefix: "edit/reviews/p1/" }, { token: WRITER })).status).toBe(200);
    expect((await call("r2/delete", { keys: files })).status).toBe(200);
    expect((await call("r2/delete", { keys: [...files, "edit/reviews/p2/v1/edit.mp4"] }, { token: WRITER })).status).toBe(403);
    expect((await call("r2/delete", { keys: ["edit/originals/drive/f/a.mp4"] }, { token: WRITER })).status).toBe(403);
    expect((await call("r2/list", { prefix: "edit/reviews/" }, { token: WRITER })).status).toBe(403);
  });

  it("whoever may work on a project deletes its export archives, never footage or another project's (Nov 11)", async () => {
    cloudWith(bodycam, null);
    expect((await call("r2/delete", { keys: ["edit/exports/p1/edit.mp4", "edit/exports/p1/edit (2).mp4"] })).status).toBe(200);
    // Not footage, not two projects at once, not the shared renders and results, nothing deeper.
    expect((await call("r2/delete", { keys: ["edit/exports/p1/edit.mp4", "edit/originals/drive/f/a.mp4"] })).status).toBe(403);
    expect((await call("r2/delete", { keys: ["edit/exports/p1/edit.mp4", "edit/exports/p2/edit.mp4"] })).status).toBe(403);
    expect((await call("r2/delete", { keys: ["edit/exports/playback/p1/abc.mp4"] })).status).toBe(403);
    expect((await call("r2/delete", { keys: ["edit/exports/results/x.json"] })).status).toBe(403);
    expect((await call("r2/delete", { keys: ["edit/exports/p1/deeper/edit.mp4"] })).status).toBe(403);
  });

  /** R2 for a copy: objects by key and size, each request it was sent (its method, key, query and headers). */
  const r2With = (sizes: Record<string, number>, card: Record<string, unknown> | null = bodycam) => {
    const sent: { method: string; key: string; query: URLSearchParams; headers: Record<string, string> }[] = [];
    vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
      if (!String(url).includes("cloudflarestorage.com")) return Response.json({ status: "success", value: (JSON.parse(String(init?.body ?? "{}")) as { path?: string }).path === "edit:getProject" ? card : null });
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
    const { sent, sizes } = r2With({ "edit/exports/p1/edit.mp4": 4_000_000_000 });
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
    const { sent, sizes } = r2With({ "edit/exports/p1/edit.mp4": size });
    expect((await call("r2/copy", { from: "edit/exports/p1/edit.mp4", to: "edit/reviews/p1/v1/full.mp4" })).status).toBe(200);
    const parts = sent.filter((one) => one.query.has("partNumber"));
    expect(parts.map((one) => one.headers["x-amz-copy-source-range"])).toEqual([0, 1, 2, 3, 4, 5, 6].map((n) => `bytes=${n * 1024 ** 3}-${Math.min((n + 1) * 1024 ** 3, size) - 1}`));
    expect(parts[0]!.query.get("X-Amz-SignedHeaders")).toBe("host;x-amz-copy-source;x-amz-copy-source-range");
    expect(sizes["edit/reviews/p1/v1/full.mp4"]).toBe(size);
  });

  it("copies only within one project's own exports and reviews, for who may work on it", async () => {
    r2With({ "edit/exports/p1/edit.mp4": 10, "edit/originals/drive/f/a.mp4": 10, "edit/exports/p2/edit.mp4": 10 });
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

  it("deletes what mamagi queued under edit/ and settles each, a failure settled with its error (Nov 11)", async () => {
    const settled: { id: string; error: string | null }[] = [];
    const deleted: string[] = [];
    let asked = 0;
    vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
      if (String(url).includes("cloudflarestorage.com")) {
        const key = decodeURIComponent(new URL(String(url)).pathname.split("/").slice(2).join("/"));
        if (key.endsWith("broken.mp4")) return new Response("nope", { status: 500 });
        deleted.push(key);
        return new Response(null, { status: 204 });
      }
      const sent = JSON.parse(String(init?.body)) as { path: string; args: Record<string, unknown> };
      if (sent.path === "cleanup:due") {
        expect(sent.args.prefix).toBe("edit/");
        asked += 1;
        return Response.json({ status: "success", value: asked === 1 ? [{ id: "c1", target: "edit/reviews/p1/v1/video.mp4" }, { id: "c2", target: "edit/reviews/p1/v1/broken.mp4" }, { id: "c3", target: "writer/x" }] : [] });
      }
      if (sent.path === "cleanup:settle") settled.push({ id: String(sent.args.id), error: (sent.args.error as string | null) ?? null });
      return Response.json({ status: "success", value: null });
    }));
    const env = { R2_ACCOUNT_ID: "account", R2_ACCESS_KEY_ID: "key", R2_SECRET_ACCESS_KEY: "secret", R2_BUCKET: "bucket", CONVEX_URL: "https://convex.test", CONVEX_SERVICE_TOKEN: "svc" } as unknown as Env;
    expect(await emptyCleanups(env)).toEqual({ deleted: 1, failed: 2 });
    expect(deleted).toEqual(["edit/reviews/p1/v1/video.mp4"]);
    expect(settled.map((one) => [one.id, one.error === null])).toEqual([["c1", true], ["c2", false], ["c3", false]]);
  });

  it("empties a footage folder the footage sweep queued, and refuses any other folder (Nov 15)", async () => {
    const settled: { id: string; error: string | null }[] = [];
    const deleted: string[] = [];
    const stored = ["edit/pieces/v3/drive/AAA/head.mp4", "edit/pieces/v3/drive/AAA/video/1.m4s", "edit/pieces/v3/drive/AAAB/head.mp4"];
    let asked = 0;
    vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
      if (String(url).includes("cloudflarestorage.com")) {
        const at = new URL(String(url));
        if (at.searchParams.get("list-type") === "2") {
          const prefix = at.searchParams.get("prefix") ?? "";
          const keys = stored.filter((key) => key.startsWith(prefix) && !deleted.includes(key));
          return new Response(`<ListBucketResult><IsTruncated>false</IsTruncated>${keys.map((key) => `<Contents><Key>${key}</Key><Size>1</Size></Contents>`).join("")}</ListBucketResult>`);
        }
        deleted.push(decodeURIComponent(at.pathname.split("/").slice(2).join("/")));
        return new Response(null, { status: 204 });
      }
      const sent = JSON.parse(String(init?.body)) as { path: string; args: Record<string, unknown> };
      if (sent.path === "cleanup:due") {
        asked += 1;
        return Response.json({ status: "success", value: asked === 1 ? [{ id: "c1", target: "edit/pieces/v3/drive/AAA/" }, { id: "c2", target: "edit/reviews/" }, { id: "c3", target: "edit/pieces/" }] : [] });
      }
      if (sent.path === "cleanup:settle") settled.push({ id: String(sent.args.id), error: (sent.args.error as string | null) ?? null });
      return Response.json({ status: "success", value: null });
    }));
    const env = { R2_ACCOUNT_ID: "account", R2_ACCESS_KEY_ID: "key", R2_SECRET_ACCESS_KEY: "secret", R2_BUCKET: "bucket", CONVEX_URL: "https://convex.test", CONVEX_SERVICE_TOKEN: "svc" } as unknown as Env;
    expect(await emptyCleanups(env)).toEqual({ deleted: 2, failed: 2 });
    // Only what's in that folder: not its neighbour with a longer name.
    expect(deleted.sort()).toEqual(["edit/pieces/v3/drive/AAA/head.mp4", "edit/pieces/v3/drive/AAA/video/1.m4s"]);
    expect(settled.map((one) => [one.id, one.error === null])).toEqual([["c1", true], ["c2", false], ["c3", false]]);
  });

  it("sends the footage sweep what Writer's live scripts keep in Edit's originals, and stops when one can't be read", async () => {
    const sent: Record<string, unknown>[] = [];
    let broken = false;
    vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
      if (String(url).includes("cloudflarestorage.com")) {
        if (broken) return new Response("<Error><Code>InternalError</Code></Error>", { status: 500 });
        return new Response(JSON.stringify([{ source: "drive:FILE", key: "edit/originals/drive/FILE/a.mp4", file: null }]));
      }
      const body = JSON.parse(String(init?.body)) as { path: string; args: Record<string, unknown> };
      if (body.path === "writer:listScripts") {
        return Response.json({ status: "success", value: [
          { scriptId: "s1", deletedAt: null, files: [{ name: "edit-shared.json", key: "writer/scripts/s1/files/r1/edit-shared.json" }, { name: "chat.json", key: "writer/scripts/s1/files/r1/chat.json" }] },
          { scriptId: "s2", deletedAt: 5, files: [{ name: "edit-shared.json", key: "writer/scripts/s2/files/r1/edit-shared.json" }] },
        ] });
      }
      if (body.path === "footage:sweep") {
        sent.push(body.args);
        return Response.json({ status: "success", value: { dryRun: true, projects: 0 } });
      }
      return Response.json({ status: "success", value: null });
    }));
    const env = { R2_ACCOUNT_ID: "account", R2_ACCESS_KEY_ID: "key", R2_SECRET_ACCESS_KEY: "secret", R2_BUCKET: "bucket", CONVEX_URL: "https://convex.test", CONVEX_SERVICE_TOKEN: "svc" } as unknown as Env;
    expect(await sweepFootage(env)).toEqual({ dryRun: true, projects: 0 });
    expect(sent).toEqual([{ token: "svc", writerShared: [{ scriptId: "s1", text: JSON.stringify([{ source: "drive:FILE", key: "edit/originals/drive/FILE/a.mp4", file: null }]) }] }]);
    broken = true;
    await expect(sweepFootage(env)).rejects.toThrow(/R2 500/);
    expect(sent).toHaveLength(1);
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
    const { DriveToR2 } = await import("../../../relay/src/jobs");
    const file = new Uint8Array(25).map((_, index) => index);
    const parts = new Map<number, Uint8Array>();
    const calls: string[] = [];
    let registered: unknown = null;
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
        if (method === "HEAD") return parts.size === 3 && registered === null && calls.some((call) => call.startsWith("POST") && call.includes("complete")) ? new Response(null, { headers: { "content-length": "25" } }) : new Response(null, { status: 404 });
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
      if (url.pathname === "/api/mutation") {
        registered = JSON.parse(String(init.body));
        return Response.json({ status: "success", value: null });
      }
      return new Response("unexpected", { status: 500 });
    });
    const env = { GOOGLE_DRIVE_CLIENT_ID: "c", GOOGLE_DRIVE_CLIENT_SECRET: "s", GOOGLE_DOCS_REFRESH_TOKEN: "r", R2_ACCOUNT_ID: "acct", R2_ACCESS_KEY_ID: "k", R2_SECRET_ACCESS_KEY: "x", R2_BUCKET: "b", CONVEX_URL: "https://convex.test", CONVEX_SERVICE_TOKEN: "svc" };
    const steps: string[] = [];
    const step = { do: async (name: string, config: unknown, work?: () => Promise<unknown>) => { steps.push(name); return (work ?? (config as () => Promise<unknown>))(); } };
    // The runtime constructs it with (ctx, env); its base class is the runtime's.
    const Job = DriveToR2 as unknown as new (ctx: unknown, env: unknown) => InstanceType<typeof DriveToR2>;
    const job = new Job({}, env);
    const done = await job.run({ payload: { file: "FILEabcdefgh", key: "edit/originals/drive/FILEabcdefgh/a.mp4", name: "a.mp4", size: 25, version: "v1", part: 10 } }, step as never);
    expect(done).toEqual({ key: "edit/originals/drive/FILEabcdefgh/a.mp4", size: 25, name: "a.mp4" });
    expect(steps).toEqual(["check the file", "look for a finished copy", "start the upload", "part 1 of 3", "part 2 of 3", "part 3 of 3", "verify the source version", "finish the upload", "register"]);
    expect([...parts.keys()].sort()).toEqual([1, 2, 3]);
    expect(Array.from(parts.get(3)!)).toEqual([20, 21, 22, 23, 24]);
    expect(registered).toMatchObject({ path: "edit:putMedia", args: { source: "drive:FILEabcdefgh", originalKey: "edit/originals/drive/FILEabcdefgh/a.mp4", size: 25, originalReady: true, token: "svc" } });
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
      if (url.pathname === "/drive/v3/files" && (url.searchParams.get("q") ?? "").includes("Writer scripts")) return Response.json({ files: [{ id: "writerFolder01" }] });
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
    expect((await list("name = 'Writer scripts' and mimeType = 'application/vnd.google-apps.folder' and 'root' in parents and trashed = false")).status).toBe(200);
    expect((await list("'writerFolder01' in parents and mimeType = 'application/vnd.google-apps.document' and appProperties has { key='writerScript' and value='abcdef12' }")).status).toBe(200);
    // An admin may search.
    expect((await list("name contains 'contract'", ADMIN)).status).toBe(200);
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
    expect((await docx(["writerFolder01"])).status).toBe(200);
    expect((await docx(["someOtherFolder"])).status).toBe(403);
    // The scripts' folder is the only folder made.
    const folder = (body: unknown) => ask("POST", "www.googleapis.com/drive/v3/files?fields=id", { body: JSON.stringify(body) });
    expect((await folder({ name: "Writer scripts", mimeType: "application/vnd.google-apps.folder" })).status).toBe(200);
    expect((await folder({ name: "Anything", mimeType: "application/vnd.google-apps.folder" })).status).toBe(403);
    expect((await folder({ name: "Writer scripts", mimeType: "application/vnd.google-apps.folder", parents: ["x"] })).status).toBe(403);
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
    const values = new Map<string, number>();
    type Storage = ConstructorParameters<typeof TranscriptionBudget>[0]["storage"];
    const storage: Storage = {
      get: async <T>(key: string) => values.get(key) as T | undefined,
      put: async (key: string, value: number) => { values.set(key, value); },
      transaction: <T>(callback: (store: Storage) => Promise<T>): Promise<T> => callback(storage),
      setAlarm: async () => {}, deleteAll: async () => { values.clear(); },
    };
    const budget = new TranscriptionBudget({ storage }, {} as Env);
    const reserve = (client: string, seconds: number) => budget.fetch(new Request("https://budget/isolate", { method: "POST", body: JSON.stringify({ client: client.repeat(64), seconds }) }));
    for (let turn = 0; turn < 12; turn++) expect((await reserve("a", 600)).status).toBe(200);
    expect((await reserve("a", 600)).status).toBe(429);
    for (let turn = 0; turn < 12; turn++) expect((await reserve("b", 600)).status).toBe(200);
    expect((await reserve("c", 600)).status).toBe(429);
    expect((await reserve("c", 601)).status).toBe(400);
  });
});
