// Reviews on D1, wired into the relay (D1_REWRITE.md, step 3, the reviews area): Edit's and the review site's
// review calls answered by the ports (apps/relay/src/db/ports/reviews.ts, review-page.ts) once the backend state is
// "d1" and by Convex before it, a reviewer's write signed as their token says, every write that changed a review told
// to that link's `Review` object (its pages: relay-review-object.test.ts), the site's reads from D1 while frozen on the
// way back, two writes racing for one review's counters both landing (the guarded batch's retry), and a
// write landing between a call's reads making it read again, so it answers from one moment as Convex's did.
// The ports' answers against Convex's own are the scenarios' (scripts/d1/scenarios/review*.ts).

import { createLocalJWKSet, exportJWK, generateKeyPair, SignJWT } from "jose";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { readCutOffsWith, useKeys } from "../../../relay/src/auth";
import type { D1, D1Statement } from "../../../relay/src/db/d1";
import { local, type Local } from "../../../relay/src/db/local";
import { livePortCtx, type PortIdentity } from "../../../relay/src/db/port-kit";
import { answerOf } from "../../../relay/src/db/ports";
import { SCHEMA } from "../../../relay/src/db/rows";
import { SERVICE_HEADER } from "../../../relay/src/feedback";
import relay, { type Env } from "../../../relay/src/index";
import { SCRIPT_KEYS } from "../../../relay/src/script_names";

const ISSUER = "https://accounts.spheceo.com";
const SERVICE = "service-token";
let ADMIN = "";
let RIA = "";
/** Sam's channel is given to them; Ida works on another's. */
let SAM = "";
let IDA = "";
let EDIT_AUD_RIA = "";
/** Ria signed in at a rehearsal's own accounts Worker, the issuer its relay checks (ACCOUNTS_ISSUER). */
const REHEARSAL = "https://accounts-rehearsal.example.workers.dev";
let REHEARSAL_RIA = "";
beforeAll(async () => {
  const { privateKey, publicKey } = await generateKeyPair("RS256", { extractable: true });
  useKeys(createLocalJWKSet({ keys: [{ ...(await exportJWK(publicKey)), kid: "t1", alg: "RS256" }] }));
  readCutOffsWith(async () => Response.json({ at: Date.now(), revoked: [] }));
  const sign = (claims: Record<string, unknown>, sub: string, audience: string) => new SignJWT(claims).setProtectedHeader({ alg: "RS256", kid: "t1" }).setIssuer(ISSUER).setAudience(audience).setSubject(sub).setIssuedAt().setExpirationTime("1h").sign(privateKey);
  ADMIN = await sign({ perms: ["use"], admin: true }, "person-a", "edit");
  SAM = await sign({ perms: ["use", "channel.sam"], name: "Sam" }, "person-s", "edit");
  IDA = await sign({ perms: ["use", "channel.other"], name: "Ida" }, "person-i", "edit");
  RIA = await sign({ perms: [], app_id: "feedback", name: "Ria  Reviewer", email: "ria@example.com", picture: "https://photos.example/ria.png" }, "person-r", "feedback");
  // A feedback token without the review site's app id: Convex's identity check refuses it, and so does the port.
  EDIT_AUD_RIA = await sign({ perms: [] }, "person-r", "feedback");
  REHEARSAL_RIA = await new SignJWT({ perms: [], app_id: "feedback", name: "Ria" }).setProtectedHeader({ alg: "RS256", kid: "t1" }).setIssuer(REHEARSAL).setAudience("feedback").setSubject("person-r").setIssuedAt().setExpirationTime("1h").sign(privateKey);
  vi.spyOn(console, "log").mockImplementation(() => {});
});
afterAll(() => {
  useKeys(null);
  readCutOffsWith(null);
  vi.restoreAllMocks();
});

/** The `Review` objects, as the relay tells them: each notice's link and route. */
function reviewObjects() {
  const told: { link: string | null; path: string; method: string }[] = [];
  const namespace = {
    idFromName: (name: string) => name,
    get: () => ({
      fetch: async (request: Request) => {
        told.push({ link: request.headers.get("x-review-link"), path: new URL(request.url).pathname, method: request.method });
        return new Response(null, { status: 204 });
      },
    }),
  };
  return { told, namespace };
}

describe("reviews on D1, through the relay", () => {
  let d1: Local;
  beforeAll(async () => {
    d1 = await local();
    const numbers = Object.keys(SCHEMA.tables).map((name, i) => [name, name === "_storage" ? 540 : 10_001 + i] as const);
    await d1.db.batch(numbers.map(([name, number]) => d1.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, number)));
  }, 60_000);
  afterAll(() => d1?.dispose());
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  const withState = async (_state?: string) => {
    const reviews = reviewObjects();
    const env = { CONVEX_SERVICE_TOKEN: SERVICE, DB: d1.db, REVIEWS: reviews.namespace } as unknown as Env;
    return { env, told: reviews.told };
  };
  const editCall = (env: Env, kind: string, path: string, args: Record<string, unknown>) =>
    relay.fetch(new Request("https://relay.test/v1/cloud/convex", { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${ADMIN}` }, body: JSON.stringify({ kind, path, args }) }), env);
  const siteCall = (env: Env, name: string, args: Record<string, unknown>, reviewer?: string) =>
    relay.fetch(new Request("https://relay.test/v1/feedback/call", { method: "POST", headers: { "content-type": "application/json", [SERVICE_HEADER]: SERVICE, ...(reviewer ? { authorization: `Bearer ${reviewer}` } : {}) }, body: JSON.stringify({ name, args }) }), env);
  const publish = (env: Env, sourceId: string) => editCall(env, "mutation", "reviews:publish", { sourceId, title: "Cut", kind: "video", key: `edit/reviews/${sourceId}/v1/video.mp4`, meta: { fps: 30 } });

  it("on d1, Edit's review calls answer from D1, never Convex, and each write tells its link's open pages", async () => {
    const upstream = vi.fn();
    vi.stubGlobal("fetch", upstream);
    const { env, told } = await withState("d1");
    const shared = (await (await publish(env, "p-d1")).json()) as { status: string; value: { token: string; version: number; url: string } };
    expect(shared.status).toBe("success");
    expect(shared.value).toMatchObject({ version: 1, url: `https://feedback.spheceo.com/r/${shared.value.token}` });
    expect(told).toEqual([{ link: shared.value.token, path: "/changed", method: "POST" }]);
    const noted = (await (await editCall(env, "mutation", "reviews:note", { sourceId: "p-d1", version: 1, text: "The intro drags" })).json()) as { status: string; value: { noteId: string } };
    expect(noted.status).toBe("success");
    expect(told).toHaveLength(2);
    const got = (await (await editCall(env, "query", "reviews:get", { sourceId: "p-d1" })).json()) as { status: string; value: { open: number; notes: { noteId: string; text: string }[] } };
    expect(got.value).toMatchObject({ open: 1, notes: [{ noteId: noted.value.noteId, text: "The intro drags" }] });
    // A read tells nobody; a refusal neither.
    expect(await (await editCall(env, "mutation", "reviews:note", { sourceId: "p-none", version: 1, text: "x" })).json()).toMatchObject({ status: "error", errorData: { code: "missing" } });
    expect(told).toHaveLength(2);
    expect(upstream).not.toHaveBeenCalled();
  });

  it("on d1, Script mode's review calls are under the scripts' app on D1, whatever app the caller names, and tell the link's pages", async () => {
    const upstream = vi.fn();
    vi.stubGlobal("fetch", upstream);
    const { env, told } = await withState("d1");
    const scriptCall = (kind: string, path: string, args: Record<string, unknown>) =>
      relay.fetch(new Request("https://relay.test/v1/cloud/scripts/convex", { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${ADMIN}` }, body: JSON.stringify({ kind, path, args }) }), env);
    const shared = (await (await scriptCall("mutation", "reviews:publish", { app: "edit", sourceId: "s-d1", title: "Script", kind: "script", key: `${SCRIPT_KEYS}reviews/s-d1/v1/script.json`, meta: { blocks: [] } })).json()) as { status: string; value: { token: string } };
    expect(shared.status).toBe("success");
    expect(told).toEqual([{ link: shared.value.token, path: "/changed", method: "POST" }]);
    expect(await (await scriptCall("query", "reviews:get", { sourceId: "s-d1" })).json()).toMatchObject({ status: "success", value: { sourceId: "s-d1", token: shared.value.token } });
    expect(upstream).not.toHaveBeenCalled();
  });

  it("on d1, the review site's calls are the reviewPage ports, a reviewer's note signed as their token says", async () => {
    const upstream = vi.fn();
    vi.stubGlobal("fetch", upstream);
    const { env, told } = await withState("d1");
    const { value: shared } = (await (await publish(env, "p-site")).json()) as { value: { token: string } };
    told.length = 0;
    const note = (await (await siteCall(env, "note", { link: shared.token, text: "Cut the swearing", anchor: { kind: "time", ms: 2000 } }, RIA)).json()) as { status: string; value: { id: string } };
    expect(note.status).toBe("success");
    expect(told).toEqual([{ link: shared.token, path: "/changed", method: "POST" }]);
    // Not the site's app id on the token: told to sign in, as Convex tells them.
    expect(await (await siteCall(env, "note", { link: shared.token, text: "Again", anchor: { kind: "time", ms: 1 } }, EDIT_AUD_RIA)).json()).toMatchObject({ status: "error", errorData: { code: "signin" } });
    const page = (await (await siteCall(env, "page", { link: shared.token })).json()) as { status: string; value: { notes: { id: string; author: string; person?: string; image?: string }[] } };
    expect(page.value.notes).toEqual([expect.objectContaining({ id: note.value.id, author: "Ria Reviewer", image: "https://photos.example/ria.png" })]);
    expect(await (await siteCall(env, "page", { link: "no-such-link-anywhere" })).json()).toEqual({ status: "success", value: null });
    expect(told).toHaveLength(1);
    expect(upstream).not.toHaveBeenCalled();
  });

  it("a reviewer's note keeps what it draws and the timeline's blocks it's about, for the page and for Edit, and refuses what isn't one", async () => {
    vi.stubGlobal("fetch", vi.fn());
    const { env } = await withState("d1");
    const { value: shared } = (await (await editCall(env, "mutation", "reviews:publish", { sourceId: "p-marks", title: "Cut", kind: "video", key: "edit/reviews/p-marks/v1/video.mp4", meta: { fps: 30, durationMs: 60_000 } })).json()) as { value: { token: string } };
    const marks = [{ shape: "arrow", color: "red", x: 0.6, y: 0.3, w: -0.2, h: 0.1 }, { shape: "circle", color: "yellow", x: 0.2, y: 0.4, w: 0.2, h: 0.2 }];
    const layers = [{ row: "graphics", name: "Speed: 62 in a 45", startMs: 23_000, endMs: 27_500 }, { row: "sfx", name: "", startMs: 24_000, endMs: 24_500 }];
    const send = async (extra: Record<string, unknown>) => (await (await siteCall(env, "note", { link: shared.token, text: "This one", anchor: { kind: "time", ms: 23_000, endMs: 27_500 }, ...extra }, RIA)).json()) as { status: string; errorData?: { code: string } };
    expect((await send({ marks, layers })).status).toBe("success");
    const page = (await (await siteCall(env, "page", { link: shared.token })).json()) as { value: { notes: unknown[] } };
    expect(page.value.notes).toEqual([expect.objectContaining({ marks, layers })]);
    const got = (await (await editCall(env, "query", "reviews:get", { sourceId: "p-marks" })).json()) as { value: { notes: unknown[] } };
    expect(got.value.notes).toEqual([expect.objectContaining({ marks, layers })]);
    // The change log's row has them too (migration 0010's triggers).
    const logged = await d1.db.prepare(`SELECT json_extract("row", '$.layers') AS "layers" FROM "_changes" WHERE "tbl" = 'reviewNotes' AND json_extract("row", '$.sourceId') = 'p-marks' ORDER BY "seq" DESC LIMIT 1`).first<{ layers: string }>();
    expect(JSON.parse(logged!.layers)).toEqual(layers);
    for (const wrong of [
      { marks: [] },
      { marks: [{ ...marks[0], x: 0.1 }] },
      { marks: [{ ...marks[1], w: -0.1 }] },
      { marks: [{ ...marks[1], color: "purple" }] },
      { marks: Array.from({ length: 13 }, () => marks[1]) },
      { layers: [{ ...layers[0], row: "tracks" }] },
      { layers: [{ ...layers[0], endMs: 90_000 }] },
      { layers: [{ ...layers[0], endMs: 1 }] },
    ])
      expect(await send(wrong)).toMatchObject({ status: "error", errorData: { code: "invalid" } });
  });

  it("a thumbnail is shared and commented on by drawing on it: its own app and folder, for who may work on that thumbnail", async () => {
    vi.stubGlobal("fetch", vi.fn());
    const { env, told } = await withState("d1");
    const ideas = (token: string, kind: string, path: string, args: Record<string, unknown>) =>
      relay.fetch(new Request("https://relay.test/v1/ideas/convex", { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${token}` }, body: JSON.stringify({ kind, path, args }) }), env);
    const say = async (response: Response) => (await response.json()) as { status: string; value: Record<string, unknown>; errorData?: { code: string } };
    expect((await say(await ideas(ADMIN, "mutation", "thumbnails:commit", { thumbId: "t-one", baseRev: 0, body: { id: "t-one" }, summary: { title: "One", channel: "sam" }, workspace: "interrogation", by: "Sphe" }))).status).toBe("success");
    const share = (token: string, key: string) => ideas(token, "mutation", "reviews:publish", { app: "edit", sourceId: "t-one", title: "One", kind: "image", key, meta: {} });
    // Only the thumbnail's own review folder, and only someone given its channel.
    expect(await say(await share(ADMIN, "edit/reviews/t-one/v1.png"))).toMatchObject({ status: "error", errorData: { code: "invalid" } });
    expect((await share(IDA, "edit/thumbnails/t-one/review/a.png")).status).toBe(403);
    const shared = await say(await share(SAM, "edit/thumbnails/t-one/review/a.png"));
    expect(shared).toMatchObject({ status: "success", value: { version: 1 } });
    const link = shared.value.token as string;
    expect(told.at(-1)).toEqual({ link, path: "/changed", method: "POST" });
    const page = async () => ((await (await siteCall(env, "page", { link })).json()) as { value: { app: string; versions: unknown[]; notes: { id: string }[] } }).value;
    expect(await page()).toMatchObject({ app: "thumbnails", versions: [{ n: 1, kind: "image", meta: {} }] });
    const marks = [{ shape: "square", color: "white", x: 0.1, y: 0.1, w: 0.3, h: 0.3 }];
    const note = async (extra: Record<string, unknown>) => (await (await siteCall(env, "note", { link, text: "Bigger", ...extra }, RIA)).json()) as { status: string; value: { id: string } };
    const drawn = await note({ marks });
    expect(drawn.status).toBe("success");
    expect((await note({ general: true })).status).toBe("success");
    // Neither drawn nor about the whole of it; at a time; on a timeline it hasn't got.
    for (const wrong of [{}, { marks, anchor: { kind: "time", ms: 1 } }, { marks, layers: [{ row: "music", name: "", startMs: 0, endMs: 1 }] }]) expect((await note(wrong)).status).toBe("error");
    expect(await say(await ideas(SAM, "query", "reviews:get", { sourceId: "t-one" }))).toMatchObject({ value: { open: 2, notes: [{ noteId: drawn.value.id, marks }, { general: true }] } });
    expect((await say(await ideas(SAM, "mutation", "reviews:reply", { noteId: drawn.value.id, text: "On it", author: "Claude" }))).status).toBe("success");
    expect((await say(await ideas(SAM, "mutation", "reviews:resolve", { noteId: drawn.value.id, version: 2, changedRanges: null, fixSummary: "Bigger" }))).status).toBe("success");
    expect((await page()).notes.find((one) => one.id === drawn.value.id)).toMatchObject({ status: "done", doneInVersion: 2 });
    // The thumbnail's versions its link shows are said on the newest: the page reads just that of them.
    const pictures = [{ name: "V1", n: 1, was: [1] }];
    expect((await say(await ideas(SAM, "mutation", "reviews:setMeta", { sourceId: "t-one", version: 1, meta: { pictures: [{ ...pictures[0], more: "x" }, { n: 2 }] } }))).status).toBe("success");
    expect((await page()).versions).toEqual([expect.objectContaining({ n: 1, meta: { pictures } })]);
    expect((await ideas(IDA, "mutation", "reviews:setMeta", { sourceId: "t-one", version: 1, meta: { pictures } })).status).toBe(403);
  });

  it("a relay with its own accounts site (a rehearsal's) takes its reviewers' notes as theirs, and only its own", async () => {
    vi.stubGlobal("fetch", vi.fn());
    const { env } = await withState("d1");
    const { value: shared } = (await (await publish(env, "p-rehearsal")).json()) as { value: { token: string } };
    const own = { ...env, ACCOUNTS_ISSUER: REHEARSAL } as Env;
    const note = (await (await siteCall(own, "note", { link: shared.token, text: "From the rehearsal", general: true }, REHEARSAL_RIA)).json()) as { status: string; value: { id: string } };
    expect(note.status).toBe("success");
    // accounts.spheceo.com's token isn't this relay's: refused before the port.
    expect((await siteCall(own, "note", { link: shared.token, text: "Elsewhere", general: true }, RIA)).status).toBe(401);
    // The port itself: an identity from another issuer than the relay's is nobody's.
    const elsewhere: PortIdentity = { issuer: ISSUER, subject: "person-r", app_id: "feedback", name: "Ria" };
    await expect(answerOf("reviewPage:note", "mutation", { ...livePortCtx(d1.db, "", elsewhere, REHEARSAL) }, { link: shared.token, text: "No", general: true })).resolves.toMatchObject({ status: "error", errorData: { code: "signin" } });
  });

  it("switches the picture, poster and export details together and protects newer feedback", async () => {
    const sourceId = "p-replace";
    const folder = "edit/reviews/" + sourceId + "/";
    const write = (name: string, args: Record<string, unknown>) =>
      answerOf("reviews:" + name, "mutation", livePortCtx(d1.db, ""), { app: "edit", sourceId, ...args });
    const files = (id: string) => ({ key: folder + id + "/video.mp4", posterKey: folder + id + "/poster.jpg" });
    const read = () => d1.db.prepare('SELECT "key", "posterKey" FROM "reviewVersions" WHERE "key" LIKE ?').bind(folder + "%").all();
    const old = files("v1"), next = files("v2");
    const first = await write("publish", { title: "Cut", kind: "video", ...old, meta: { timeline: "v1" } });
    const replace = (id: string, previous: string, targets = files(id)) => write("setMeta", {
      version: 1, replacement: { ...targets, previous },
      meta: { share: id, timeline: id, downloadFolder: folder + id, made: "a1b2c3", exportRev: 884, fullKey: null },
    });
    expect((await replace("v2", "v1", { ...next, posterKey: "edit/reviews/elsewhere/poster.jpg" })).status).toBe("error");
    expect((await read()).results).toEqual([old]);
    const switched = await replace("v2", "v1");
    expect(switched.value).toMatchObject({ reviewId: (first.value as { reviewId: string }).reviewId, version: 1 });
    expect((await read()).results).toEqual([next]);
    const dropped = await d1.db.prepare('SELECT target FROM cleanup WHERE target LIKE ?').bind(folder + "%").all<{ target: string }>();
    expect(dropped.results.map(x => x.target).sort()).toEqual([old.posterKey, old.key]);
    const fullKey = folder + "v2/full.mp4";
    await write("setMeta", { version: 1, meta: { fullKey } });
    expect((await replace("v2", "v1")).status).toBe("success");
    const review = await answerOf("reviews:get", "query", livePortCtx(d1.db, ""), { app: "edit", sourceId });
    expect(review.value).toMatchObject({ versions: [{ meta: { fullKey, made: "a1b2c3", exportRev: 884 } }] });
    expect((await replace("v3", "v1")).status).toBe("error");
    const link = (first.value as { token: string }).token;
    const { env } = await withState("d1");
    const note = await siteCall(env, "note", { link, text: "At the cut", anchor: {kind:"time",ms:1} }, RIA);
    expect(await note.json()).toMatchObject({ status: "success" });
    expect((await replace("v3", "v2")).value).toEqual({ needsVersion: true });
    expect((await read()).results).toEqual([next]);
  });

  it("retains the reviewed cut on a repeat export and adds a version after the render changes", async () => {
    const sourceId = "p-same-render";
    const root = "edit/reviews/" + sourceId + "/";
    const share = (timeline: string, render: string) => answerOf("reviews:publish", "mutation", livePortCtx(d1.db, ""), {
      app: "edit", sourceId, title: "Cut", kind: "video", key: root + timeline + "/video.mp4",
      meta: { timeline, render, made: "same-edit", downloadFolder: root + timeline, exportRev: 7 },
    });
    expect((await share("one", "same")).value).toMatchObject({ version: 1 });
    expect((await share("two", "same")).value).toMatchObject({ version: 1, unchangedFolder: "one", exportRev: 7 });
    expect((await share("three", "different watermark")).value).toMatchObject({ version: 2 });
  });

  it("keeps concurrent language downloads and ignores old uploads after replacement", async () => {
    const sourceId = "p-downloads";
    const ctx = livePortCtx(d1.db, "");
    const version = { app: "edit", sourceId, version: 1 };
    const set = (meta: unknown) => answerOf("reviews:setMeta", "mutation", livePortCtx(d1.db, ""), { ...version, meta });
    const read = async () => {
      const got = await answerOf("reviews:get", "query", ctx, { app: "edit", sourceId });
      return (got.value as { versions: { meta: unknown }[] }).versions[0]!.meta;
    };
    const prefix = "edit/reviews/p-downloads/v1";
    const langs = (folder: string, done: string[]) => ["es", "de"].map((code) => ({
      code, key: `${folder}/${code}/video.mp4`, ...(done.includes(code) ? { fullKey: `${folder}/${code}/full.mp4` } : {}),
    }));
    await answerOf("reviews:publish", "mutation", ctx, { app: "edit", sourceId, title: "Cut", kind: "video", key: `${prefix}/video.mp4`, meta: { languages: langs(prefix, []) } });
    await Promise.all(["es", "de"].map((code) => set({ languages: langs(prefix, [code]) })));
    expect(await read()).toMatchObject({ languages: langs(prefix, ["es", "de"]) });
    const folder = `${prefix}/new`;
    const replacement = { share: "new", downloadFolder: folder, fullKey: null, fullUpload: null, languages: langs(folder, []) };
    await set(replacement);
    await set({ fullKey: `${prefix}/full.mp4`, fullUpload: null });
    await set({ fullUpload: { folder: prefix, sent: 456 } });
    await set({ languages: langs(prefix, ["es"]) });
    expect(await read()).toEqual(replacement);
    const failed = { folder, at: 42, failed: "offline" };
    await set({ fullUpload: failed });
    await set({ fullUpload: { folder, at: 41, sent: 12 } });
    expect(await read()).toMatchObject({ fullUpload: failed });
    await set({ fullUpload: { folder, at: 43, sent: 30 } });
    expect(await read()).toMatchObject({ fullUpload: { sent: 30 } });
    await set({ fullKey: `${folder}/full.mp4`, fullUpload: null });
    await set({ fullUpload: { folder, sent: 789 } });
    expect(await read()).toMatchObject({ fullKey: `${folder}/full.mp4`, fullUpload: null });
  });

  it("two notes racing for one review both land: one guarded batch loses, runs again, and the counters hold", async () => {
    const ctx = livePortCtx(d1.db, "");
    await answerOf("reviews:publish", "mutation", ctx, { app: "edit", sourceId: "p-race", title: "Cut", kind: "video", key: "edit/reviews/p-race/v1/video.mp4", meta: null });
    const notes = await Promise.all(Array.from({ length: 4 }, (_, i) => answerOf("reviews:note", "mutation", livePortCtx(d1.db, ""), { app: "edit", sourceId: "p-race", version: 1, text: `Note ${i}` })));
    expect(notes.map((one) => one.status)).toEqual(["success", "success", "success", "success"]);
    const got = (await answerOf("reviews:get", "query", ctx, { app: "edit", sourceId: "p-race" })).value as { open: number; notes: { seq?: number }[] };
    expect(got).toMatchObject({ open: 4 });
    expect(got.notes).toHaveLength(4);
    const seqs = (await d1.db.prepare('SELECT "seq" FROM "reviewNotes" WHERE "sourceId" = ? ORDER BY "seq"').bind("p-race").all<{ seq: number }>()).results.map((row) => row.seq);
    expect(new Set(seqs).size).toBe(4);
    const counter = await d1.db.prepare('SELECT "seq" FROM "reviewSeq" WHERE "app" = ?').bind("edit").first<{ seq: number }>();
    expect(counter?.seq).toBe(Math.max(...seqs));
    const review = await d1.db.prepare('SELECT "noteCount", "openCount" FROM "reviews" WHERE "sourceId" = ?').bind("p-race").first<{ noteCount: number; openCount: number }>();
    expect(review).toEqual({ noteCount: 4, openCount: 4 });
  }, 15_000);
  /**
   * D1 with another write landing right after the first read whose SQL starts with `prefix` (as a Mac's write lands
   * between two of a call's reads); `landed` says it did.
   */
  function between(prefix: string, write: () => Promise<unknown>) {
    const state = { landed: false };
    const after = async <T,>(read: Promise<T>) => {
      const value = await read;
      if (!state.landed) {
        state.landed = true;
        await write();
      }
      return value;
    };
    // A watched statement in a batch (the ports read in batches, docs.ts) is the batch's statement, unwrapped.
    const inner = new WeakMap<D1Statement, D1Statement>();
    const watched = (statement: D1Statement): D1Statement => {
      const one: D1Statement = {
        bind: (...values) => watched(statement.bind(...values)),
        first: (column) => after(statement.first(column)),
        all: () => after(statement.all()),
        run: () => statement.run(),
        raw: () => statement.raw(),
      };
      inner.set(one, statement);
      return one;
    };
    const db: D1 = {
      prepare: (sql) => (sql.startsWith(prefix) ? watched(d1.db.prepare(sql)) : d1.db.prepare(sql)),
      batch: ((statements: D1Statement[]) => {
        const read = d1.db.batch(statements.map((one) => inner.get(one) ?? one));
        return statements.some((one) => inner.has(one)) ? after(read) : read;
      }) as D1["batch"],
      exec: (sql) => d1.db.exec(sql),
    };
    return { db, state };
  }

  it("a read answers from one moment: a note landing between its reads has it read again, the review's counts with it", async () => {
    const ctx = livePortCtx(d1.db, "");
    const { value: shared } = (await answerOf("reviews:publish", "mutation", ctx, { app: "edit", sourceId: "p-moment", title: "Cut", kind: "video", key: "edit/reviews/p-moment/v1/video.mp4", meta: null })) as { value: { token: string } };
    // reviews:get reads the review, its versions and its notes in one batch: one moment, before the note.
    const first = between('SELECT * FROM "reviews"', () => answerOf("reviews:note", "mutation", livePortCtx(d1.db, ""), { app: "edit", sourceId: "p-moment", version: 1, text: "Between" }));
    const got = (await answerOf("reviews:get", "query", livePortCtx(first.db, ""), { app: "edit", sourceId: "p-moment" })) as { value: { open: number; notes: { text: string }[] } };
    expect(first.state.landed).toBe(true);
    expect(got.value.open).toBe(0);
    expect(got.value.notes).toEqual([]);
    const after = (await answerOf("reviews:get", "query", livePortCtx(d1.db, ""), { app: "edit", sourceId: "p-moment" })) as { value: { open: number; notes: { text: string }[] } };
    expect(after.value.open).toBe(1);
    expect(after.value.notes.map((note) => note.text)).toEqual(["Between"]);
    // A read in more than one batch (the review, then its version) is read again when what it read changed between.
    const second = between('SELECT * FROM "reviews"', () => answerOf("reviews:setAccess", "mutation", livePortCtx(d1.db, ""), { app: "edit", sourceId: "p-moment", access: "closed" }));
    const version = await answerOf("reviewPage:version", "query", livePortCtx(second.db, ""), { link: shared.token, version: 1 });
    expect(second.state.landed).toBe(true);
    expect(version).toEqual({ status: "success", value: null });
  }, 15_000);

  it("a refusal decided on what changed while it read is decided again on what's there now", async () => {
    const ctx = livePortCtx(d1.db, "");
    const edit = { app: "edit", sourceId: "p-refuse" };
    await answerOf("reviews:publish", "mutation", ctx, { ...edit, title: "Cut", kind: "video", key: "edit/reviews/p-refuse/v1/video.mp4", meta: null });
    const { value: noted } = (await answerOf("reviews:note", "mutation", ctx, { ...edit, version: 1, text: "Fix it" })) as { value: { noteId: string } };
    await answerOf("reviews:resolve", "mutation", ctx, { app: "edit", noteId: noted.noteId, version: 1, fixSummary: "Fixed", changedRanges: null });
    await answerOf("reviews:setAccess", "mutation", ctx, { ...edit, access: "closed" });
    // The link opens again just as the check reads it closed: read again, it's open, and the check lands.
    const { db, state } = between('SELECT * FROM "reviews" WHERE "_id"', () => answerOf("reviews:setAccess", "mutation", livePortCtx(d1.db, ""), { ...edit, access: "open" }));
    const checked = await answerOf("reviews:check", "mutation", livePortCtx(db, ""), { app: "edit", noteId: noted.noteId, author: "Sphe", verdict: "confirmed" });
    expect(state.landed).toBe(true);
    expect(checked).toMatchObject({ status: "success", value: { status: "done" } });
  }, 15_000);
});
