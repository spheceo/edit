// Reviews on D1, wired into the relay (D1_REWRITE.md, step 3, the reviews area): Edit's and the review site's
// review calls answered by the ports (apps/relay/src/db/ports/reviews.ts, review-page.ts) once the backend state is
// "d1" and by Convex before it, a reviewer's write signed as their token says, every write that changed a review told
// to that link's `Review` object, the object's pages read from D1 (at once, on a notice, on its poll) and moved to the
// other store on a flip, two writes racing for one review's counters both landing (the guarded batch's retry), and a
// write landing between a call's reads making it read again, so it answers from one moment as Convex's did.
// The ports' answers against Convex's own are the scenarios' (scripts/d1/scenarios/review*.ts).

import { createLocalJWKSet, exportJWK, generateKeyPair, SignJWT } from "jose";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { readCutOffsWith, useKeys } from "../../../relay/src/auth";
import { PAUSED_MESSAGE } from "../../../relay/src/cloud";
import { Backend, forgetBackend, type BackendNamespace } from "../../../relay/src/db/backend";
import type { D1, D1Statement } from "../../../relay/src/db/d1";
import { local, type Local } from "../../../relay/src/db/local";
import { livePortCtx, type PortIdentity } from "../../../relay/src/db/port-kit";
import { answerOf } from "../../../relay/src/db/ports";
import { SCHEMA } from "../../../relay/src/db/rows";
import { d1Source, D1_POLL_MS, ReviewRoom, SERVICE_HEADER, type Clock, type Peer, type Source } from "../../../relay/src/feedback";
import relay, { type Env } from "../../../relay/src/index";

const ISSUER = "https://accounts.spheceo.com";
const SERVICE = "service-token";
let ADMIN = "";
let RIA = "";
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

function backendObject() {
  const values = new Map<string, unknown>();
  const object = new Backend({ storage: { get: async <T,>(key: string) => structuredClone(values.get(key)) as T | undefined, put: async (key: string, value: unknown) => void values.set(key, structuredClone(value)) } });
  const namespace: BackendNamespace = { idFromName: () => "backend", get: () => object };
  return { object, namespace };
}
const flip = (object: Backend, from: string, to: string) => object.fetch(new Request("https://backend/flip", { method: "POST", body: JSON.stringify({ from, to, by: "person-a", at: 1000, missing: [] }) }));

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

/** Lets the D1 reads a source started run (Miniflare answers on its own loop). */
const settle = () => new Promise((resolve) => setTimeout(resolve, 150));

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
    forgetBackend();
  });

  const withState = async (state: "convex" | "frozen" | "d1" | "frozen-from-d1") => {
    const { object, namespace } = backendObject();
    if (state !== "convex") await flip(object, "convex", "frozen");
    if (state === "d1" || state === "frozen-from-d1") await flip(object, "frozen", "d1");
    if (state === "frozen-from-d1") await flip(object, "d1", "frozen");
    const reviews = reviewObjects();
    const env = { CONVEX_URL: "https://example.convex.cloud/", CONVEX_SERVICE_TOKEN: SERVICE, BACKEND: namespace, DB: d1.db, REVIEWS: reviews.namespace } as unknown as Env;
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

  it("on d1, Script mode's review calls are Writer's on D1, whatever app the caller names, and tell the link's pages", async () => {
    const upstream = vi.fn();
    vi.stubGlobal("fetch", upstream);
    const { env, told } = await withState("d1");
    const writerCall = (kind: string, path: string, args: Record<string, unknown>) =>
      relay.fetch(new Request("https://relay.test/v1/cloud/writer/convex", { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${ADMIN}` }, body: JSON.stringify({ kind, path, args }) }), env);
    const shared = (await (await writerCall("mutation", "reviews:publish", { app: "edit", sourceId: "s-d1", title: "Script", kind: "script", key: "writer/reviews/s-d1/v1/script.json", meta: { blocks: [] } })).json()) as { status: string; value: { token: string } };
    expect(shared.status).toBe("success");
    expect(told).toEqual([{ link: shared.value.token, path: "/changed", method: "POST" }]);
    expect(await (await writerCall("query", "reviews:get", { sourceId: "s-d1" })).json()).toMatchObject({ status: "success", value: { sourceId: "s-d1", token: shared.value.token } });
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

  it("while frozen, the site's writes wait and its reads still come from Convex; while convex, all of it is Convex's", async () => {
    const upstream = vi.fn(async () => Response.json({ status: "success", value: { access: "open", notes: [] } }));
    vi.stubGlobal("fetch", upstream);
    const frozen = await withState("frozen");
    const write = await siteCall(frozen.env, "note", { link: "L", text: "hi", general: true }, RIA);
    expect(write.status).toBe(503);
    expect(await (await editCall(frozen.env, "mutation", "reviews:note", { sourceId: "p1", version: 1, text: "x" })).json()).toEqual({ error: PAUSED_MESSAGE });
    expect(upstream).not.toHaveBeenCalled();
    expect(await (await siteCall(frozen.env, "page", { link: "L" })).json()).toEqual({ status: "success", value: { access: "open", notes: [] } });
    expect(upstream).toHaveBeenCalledTimes(1);
    forgetBackend();
    const convex = await withState("convex");
    expect((await siteCall(convex.env, "note", { link: "L", text: "hi", general: true }, RIA)).status).toBe(200);
    expect(upstream).toHaveBeenCalledTimes(2);
    expect(convex.told).toEqual([]);
  });

  it("frozen on the way back (d1 → frozen), the site's reads come from D1, never Convex, and its writes wait", async () => {
    const upstream = vi.fn(async () => Response.json({ status: "success", value: { access: "open", title: "Convex's", notes: [] } }));
    vi.stubGlobal("fetch", upstream);
    const d1State = await withState("d1");
    const { value: shared } = (await (await publish(d1State.env, "p-way-back")).json()) as { value: { token: string } };
    forgetBackend();
    const { env } = await withState("frozen-from-d1");
    expect(await (await siteCall(env, "page", { link: shared.token })).json()).toMatchObject({ status: "success", value: { access: "open", title: "Cut" } });
    expect(await (await siteCall(env, "version", { link: shared.token, version: 1 })).json()).toMatchObject({ status: "success" });
    expect((await siteCall(env, "note", { link: shared.token, text: "hi", general: true }, RIA)).status).toBe(503);
    expect(upstream).not.toHaveBeenCalled();
  });

  it("the Review object's pages read from D1: at once, again on each notice, on the poll, never two reads of one watch at once", async () => {
    const ctx = livePortCtx(d1.db, "");
    const { token: link } = (await answerOf("reviews:publish", "mutation", ctx, { app: "edit", sourceId: "p-live", title: "Cut", kind: "video", key: "edit/reviews/p-live/v1/video.mp4", meta: null })).value as { token: string };
    const timers: (() => void)[] = [];
    const clock: Clock = { now: () => Date.now(), after: () => 0, cancel: () => {}, every: (ms, run) => (ms === D1_POLL_MS ? timers.push(run) : 0), stop: (timer) => void (typeof timer === "number" && timer > 0 && (timers[timer - 1] = () => {})) };
    let reads = 0;
    let open = 0;
    const read = async (name: string, args: Record<string, unknown>) => {
      reads++;
      open++;
      expect(open).toBe(1);
      try {
        return await answerOf(`reviewPage:${name}`, "query", livePortCtx(d1.db, ""), args);
      } finally {
        open--;
      }
    };
    const room = new ReviewRoom(link, () => d1Source(read, clock), async () => true, clock);
    const sent: string[] = [];
    const peer: Peer = { send: (text) => void sent.push(text), close: () => {} };
    room.join(peer, { sub: "person-r", iat: 0, exp: Math.floor(Date.now() / 1000) + 3600 });
    room.message(peer, JSON.stringify({ type: "sub", id: "p", name: "page" }));
    await settle();
    const values = () => sent.filter((text) => text.startsWith('{"type":"value"')).map((text) => JSON.parse(text) as { value: { notes: unknown[] } });
    expect(values().map((one) => one.value.notes.length)).toEqual([0]);
    const identity: PortIdentity = { issuer: ISSUER, subject: "person-r", app_id: "feedback", name: "Ria" };
    await answerOf("reviewPage:note", "mutation", { ...livePortCtx(d1.db, ""), identity }, { link, text: "Too long", general: true });
    // Told three times while reading: one more read after, not three at once.
    room.reread();
    room.reread();
    room.reread();
    await settle();
    expect(values().map((one) => one.value.notes.length)).toEqual([0, 1]);
    expect(reads).toBeLessThanOrEqual(3);
    // The poll reads again; nothing changed, so nothing is sent.
    const before = reads;
    for (const run of timers) run();
    await settle();
    expect(reads).toBe(before + 1);
    expect(values()).toHaveLength(2);
    // The last page gone: the watch and its poll stop.
    room.leave(peer);
    for (const run of timers) run();
    await settle();
    expect(reads).toBe(before + 1);
  });

  it("a flip moves the open pages' watches to the other store's source", () => {
    const opened: { name: string; closed: boolean; watched: string[] }[] = [];
    const sourceOf = (name: string): Source => {
      const made = { name, closed: false, watched: [] as string[] };
      opened.push(made);
      return { watch: (what, _args, value) => (made.watched.push(what), value({ from: name }), () => {}), close: () => void (made.closed = true) };
    };
    let store = "d1";
    const room = new ReviewRoom("L", () => sourceOf(store), async () => true);
    const sent: string[] = [];
    const peer: Peer = { send: (text) => void sent.push(text), close: () => {} };
    room.join(peer, { sub: "s", iat: 0, exp: Math.floor(Date.now() / 1000) + 3600 });
    room.message(peer, JSON.stringify({ type: "sub", id: "p", name: "page" }));
    room.message(peer, JSON.stringify({ type: "sub", id: "v", name: "version", version: 2 }));
    store = "convex";
    room.reopen();
    expect(opened.map((one) => [one.name, one.closed, one.watched])).toEqual([["d1", true, ["page", "version"]], ["convex", false, ["page", "version"]]]);
    expect(sent.filter((text) => text.includes('"from":"convex"'))).toHaveLength(2);
    room.leave(peer);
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
  });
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
  });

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
  });
});
