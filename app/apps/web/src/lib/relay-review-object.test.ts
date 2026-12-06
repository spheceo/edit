// The review site's live pages (apps/relay/src/feedback.ts, the `Review` object) on the WebSocket Hibernation API:
// the runtime holds the sockets, their attachments, the ping it answers itself, the object's storage and its one
// alarm, and a sleep drops the object with nothing else, as hibernation does. On D1 a page gets every write pushed
// (read after the relay's notice), a lost notice is caught by the reconciliation read, a claim on screen lapses on
// time, the object wakes with its sockets and what they follow, and nothing is read while nothing happens; sockets
// end at renewal, when quiet and when their person is cut off; pings are answered asleep. On Convex (the way back)
// one subscription per value is shared, and a flip moves every value to the other store.

import { createLocalJWKSet, exportJWK, generateKeyPair, SignJWT } from "jose";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { readCutOffsWith, useKeys } from "../../../relay/src/auth";
import { Backend, forgetBackend, type BackendNamespace } from "../../../relay/src/db/backend";
import { local, type Local } from "../../../relay/src/db/local";
import { livePortCtx, type PortIdentity } from "../../../relay/src/db/port-kit";
import { answerOf } from "../../../relay/src/db/ports";
import { REVIEW_LIMITS } from "../../../relay/src/db/ports/review-rules";
import { SCHEMA } from "../../../relay/src/db/rows";
import { feedback, type FeedbackEnv, QUIET_MS, RECONCILE_MS, RENEW_EARLY_MS, Review, type ReviewState, type Runtime, SERVICE_HEADER, type Socket, type Source, SWEEP_MS } from "../../../relay/src/feedback";

const ISSUER = "https://accounts.spheceo.com";
const SERVICE = "service-token";
let RIA = "";
let revoked: { sub: string; at: number; aud: string }[] = [];

beforeAll(async () => {
  const { privateKey, publicKey } = await generateKeyPair("RS256", { extractable: true });
  useKeys(createLocalJWKSet({ keys: [{ ...(await exportJWK(publicKey)), kid: "t1", alg: "RS256" }] }));
  readCutOffsWith(async () => Response.json({ revoked }));
  RIA = await new SignJWT({ perms: [], app_id: "feedback", name: "Ria" }).setProtectedHeader({ alg: "RS256", kid: "t1" }).setIssuer(ISSUER).setAudience("feedback").setSubject("person-r").setIssuedAt().setExpirationTime("1h").sign(privateKey);
  vi.spyOn(console, "log").mockImplementation(() => {});
});
afterAll(() => {
  useKeys(null);
  readCutOffsWith(null);
  vi.restoreAllMocks();
});
afterEach(() => {
  forgetBackend();
  revoked = [];
  readCutOffsWith(async () => Response.json({ revoked }));
});

/** The backend state's object, flipped to `state` (`frozen-from-d1`: the way back's fence). */
async function backend(state: "convex" | "frozen" | "d1" | "frozen-from-d1") {
  const values = new Map<string, unknown>();
  const object = new Backend({ storage: { get: async <T,>(key: string) => structuredClone(values.get(key)) as T | undefined, put: async (key: string, value: unknown) => void values.set(key, structuredClone(value)) } });
  const flip = (from: string, to: string) => object.fetch(new Request("https://backend/flip", { method: "POST", body: JSON.stringify({ from, to, by: "person-a", at: 1000, missing: [] }) }));
  if (state !== "convex") await flip("convex", "frozen");
  if (state === "d1" || state === "frozen-from-d1") await flip("frozen", "d1");
  if (state === "frozen-from-d1") await flip("d1", "frozen");
  const namespace: BackendNamespace = { idFromName: () => "backend", get: () => object };
  /** The way back's next step (d1 → frozen, then frozen → convex), this isolate's copy forgotten. */
  const move = async (target: "frozen-from-d1" | "convex") => {
    await (target === "frozen-from-d1" ? flip("d1", "frozen") : flip("frozen", "convex"));
    forgetBackend();
  };
  return { namespace, move };
}

type Page = Socket & { open: boolean; got: Record<string, unknown>[]; closed: { code?: number; reason?: string } | null; attachment: unknown; autoAt: number | null };

/**
 * The Workers runtime around one `Review` object: its sockets (each attachment held as the runtime holds it, at most
 * 2 KB), the auto-response it answers itself, the object's storage and alarm, and `sleep()`, which drops the object
 * so the next event builds a new one from what the runtime kept. `wakes`: how many objects were built.
 */
function runtimeOf(env: () => FeedbackEnv, start = Date.now()) {
  let now = start;
  let auto: { request: string; response: string } | null = null;
  const pages: Page[] = [];
  const stored = new Map<string, unknown>();
  let alarm: number | null = null;
  let wakes = 0;
  let object: Review | null = null;
  const state: ReviewState = {
    acceptWebSocket: (socket) => void pages.push(socket as Page),
    getWebSockets: () => pages.filter((page) => page.open),
    setWebSocketAutoResponse: (pair) => void (auto = pair as typeof auto),
    getWebSocketAutoResponseTimestamp: (socket) => ((socket as Page).autoAt === null ? null : new Date((socket as Page).autoAt!)),
    storage: {
      get: async <T,>(key: string) => structuredClone(stored.get(key)) as T | undefined,
      put: async (key, value) => void stored.set(key, structuredClone(value)),
      getAlarm: async () => alarm,
      setAlarm: async (at) => void (alarm = at),
      deleteAlarm: async () => void (alarm = null),
    },
  };
  const convex = { opened: 0, closed: 0, watches: new Map<string, { value: (value: unknown) => void; failed: (message: string) => void; stopped: boolean }>() };
  const runtime: Runtime = {
    now: () => now,
    pair() {
      const page: Page = {
        open: true,
        got: [],
        closed: null,
        attachment: null,
        autoAt: null,
        send(text) {
          if (!page.open) throw new Error("closed");
          page.got.push(JSON.parse(text) as Record<string, unknown>);
        },
        close(code, reason) {
          if (!page.open) throw new Error("closed");
          page.open = false;
          page.closed = { code, reason };
        },
        serializeAttachment(value) {
          const text = JSON.stringify(value);
          if (new TextEncoder().encode(text).length > 2048) throw new Error(`attachment of ${text.length} bytes`);
          page.attachment = JSON.parse(text);
        },
        deserializeAttachment: () => structuredClone(page.attachment),
      };
      return [page, page];
    },
    upgraded: () => new Response("upgraded"),
    autoResponse: (request, response) => ({ request, response }),
    convex(): Source {
      convex.opened++;
      return {
        watch(name, args, value, failed) {
          const watch = { value, failed, stopped: false };
          convex.watches.set(`${name}:${JSON.stringify(args)}`, watch);
          return () => void (watch.stopped = true);
        },
        close: () => void convex.closed++,
      };
    },
  };
  const awake = () => {
    if (object === null) {
      wakes++;
      object = new Review(state, env(), runtime);
    }
    return object;
  };
  const settle = async () => {
    await object?.settled();
    // Miniflare's D1 answers on its own loop.
    await new Promise((resolve) => setTimeout(resolve, 20));
    await object?.settled();
  };
  return {
    convex,
    pages,
    stored,
    alarm: () => alarm,
    wakes: () => wakes,
    now: () => now,
    /** `REVIEWS`: every link's object is this one. */
    namespace: { idFromName: (name: string) => name, get: () => ({ fetch: async (request: Request) => awake().fetch(request) }) },
    async open(link: string, viewer: { sub?: string; iat?: number; exp?: number } = {}) {
      const iat = viewer.iat ?? Math.floor(now / 1000);
      const headers = { upgrade: "websocket", "x-review-link": link, "x-review-sub": viewer.sub ?? "person-r", "x-review-iat": String(iat), "x-review-exp": String(viewer.exp ?? iat + 3600) };
      const answer = await awake().fetch(new Request("https://review/live", { headers }));
      expect(await answer.text()).toBe("upgraded");
      await settle();
      return pages.at(-1)!;
    },
    /** What a page sends: the ping the runtime answers itself never reaches the object. */
    async say(page: Page, message: Record<string, unknown>) {
      const text = JSON.stringify(message);
      if (auto !== null && text === auto.request) {
        page.got.push(JSON.parse(auto.response) as Record<string, unknown>);
        page.autoAt = now;
        return;
      }
      await awake().webSocketMessage(page, text);
      await settle();
    },
    async close(page: Page) {
      page.open = false;
      await awake().webSocketClose(page);
    },
    async notice(link: string) {
      expect((await awake().fetch(new Request("https://review/changed", { method: "POST", headers: { "x-review-link": link } }))).status).toBe(204);
      await settle();
    },
    /** Time passes: the alarm runs whenever it's due, on whatever object is awake (or a new one). */
    async advance(ms: number) {
      const end = now + ms;
      while (alarm !== null && alarm <= end) {
        now = Math.max(now, alarm);
        alarm = null;
        await awake().alarm();
        await settle();
      }
      now = end;
    },
    sleep() {
      object = null;
    },
    settle,
  };
}

const sub = (id: string, name: string, version?: number) => ({ type: "sub", id, name, ...(version === undefined ? {} : { version }) });
const values = (page: Page, id = "page") => page.got.filter((message) => message.type === "value" && message.id === id).map((message) => message.value as { notes?: { text: string; working?: unknown }[] } | null);
const texts = (page: Page) => values(page).map((value) => value?.notes?.map((note) => note.text));

describe("the Review object on D1", () => {
  let d1: Local;
  beforeAll(async () => {
    d1 = await local();
    const numbers = Object.keys(SCHEMA.tables).map((name, i) => [name, name === "_storage" ? 540 : 10_001 + i] as const);
    await d1.db.batch(numbers.map(([name, number]) => d1.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, number)));
  }, 60_000);
  afterAll(() => d1?.dispose());

  const ria: PortIdentity = { issuer: ISSUER, subject: "person-r", app_id: "feedback", name: "Ria" };
  /** A review published from Edit, as D1 has it: its link. */
  const published = async (sourceId: string) =>
    ((await answerOf("reviews:publish", "mutation", livePortCtx(d1.db, ""), { app: "edit", sourceId, title: "Cut", kind: "video", key: `edit/reviews/${sourceId}/v1/video.mp4`, meta: { fps: 30 } })).value as { token: string }).token;
  /** A note written straight to D1: no notice reaches the object (a lost one). */
  const quietNote = (link: string, text: string) => answerOf("reviewPage:note", "mutation", { ...livePortCtx(d1.db, ""), identity: ria }, { link, text, general: true });
  const setup = async (state: "d1" | "frozen-from-d1" = "d1") => {
    const { namespace: BACKEND, move } = await backend(state);
    let env: FeedbackEnv;
    const runtime = runtimeOf(() => env);
    env = { CONVEX_URL: "https://example.convex.cloud", CONVEX_SERVICE_TOKEN: SERVICE, ACCOUNTS_ISSUER: ISSUER, BACKEND, DB: d1.db, REVIEWS: runtime.namespace };
    return { runtime, env, move };
  };

  it("a reviewer's note through the relay is pushed to every open page, once; a notice that changed nothing sends nothing", async () => {
    const { runtime, env } = await setup();
    const link = await published("o-push");
    const a = await runtime.open(link);
    const b = await runtime.open(link, { sub: "person-b" });
    await runtime.say(a, sub("page", "page"));
    await runtime.say(b, sub("page", "page"));
    expect(texts(a)).toEqual([[]]);
    expect(texts(b)).toEqual([[]]);
    const call = new Request("https://relay/v1/feedback/call", { method: "POST", headers: { "content-type": "application/json", [SERVICE_HEADER]: SERVICE, authorization: `Bearer ${RIA}` }, body: JSON.stringify({ name: "note", args: { link, text: "Cut the swearing", general: true } }) });
    expect(await (await feedback(call, new URL(call.url), env)).json()).toMatchObject({ status: "success" });
    await runtime.settle();
    expect(texts(a)).toEqual([[], ["Cut the swearing"]]);
    expect(texts(b)).toEqual([[], ["Cut the swearing"]]);
    await runtime.notice(link);
    expect(a.got).toHaveLength(2);
    expect(convexUnused(runtime)).toBe(true);
  });

  it("a notice lost on the way is caught by the reconciliation read; between, the alarm reads nothing", async () => {
    const { runtime } = await setup();
    const link = await published("o-lost");
    const page = await runtime.open(link);
    await runtime.say(page, sub("page", "page"));
    await quietNote(link, "Never told");
    // The sweeps come and go (cut-offs, quiet) without a read.
    await runtime.say(page, { type: "ping" });
    await runtime.advance(SWEEP_MS);
    await runtime.say(page, { type: "ping" });
    await runtime.advance(SWEEP_MS);
    expect(texts(page)).toEqual([[]]);
    for (let at = 2 * SWEEP_MS; at < RECONCILE_MS; at += SWEEP_MS) {
      await runtime.say(page, { type: "ping" });
      await runtime.advance(SWEEP_MS);
    }
    expect(texts(page)).toEqual([[], ["Never told"]]);
    expect(page.open).toBe(true);
  });

  it("the object sleeps between events and wakes with its sockets and what they follow; only news is sent", async () => {
    const { runtime } = await setup();
    const link = await published("o-sleep");
    const page = await runtime.open(link);
    await runtime.say(page, sub("page", "page"));
    await runtime.say(page, sub("v1", "version", 1));
    expect(values(page, "v1")).toHaveLength(1);
    runtime.sleep();
    // A write's notice wakes it: both read again from what the socket carried, only the page (which changed) sent.
    await quietNote(link, "After the sleep");
    await runtime.notice(link);
    expect(runtime.wakes()).toBe(2);
    expect(texts(page)).toEqual([[], ["After the sleep"]]);
    expect(values(page, "v1")).toHaveLength(1);
    // A page joining the sleeping room is read for at once; the first page hears nothing new.
    runtime.sleep();
    const later = await runtime.open(link, { sub: "person-b" });
    await runtime.say(later, sub("page", "page"));
    expect(texts(later).at(-1)).toEqual(["After the sleep"]);
    expect(texts(page)).toHaveLength(2);
    // What it let go of before a sleep stays let go: the version is no longer sent.
    await runtime.say(page, { type: "unsub", id: "v1" });
    runtime.sleep();
    await answerOf("reviews:publish", "mutation", livePortCtx(d1.db, ""), { app: "edit", sourceId: "o-sleep", title: "Cut", kind: "video", key: "edit/reviews/o-sleep/v2/video.mp4", meta: { fps: 30 } });
    await runtime.notice(link);
    expect(values(page, "v1")).toHaveLength(1);
    expect(page.attachment).toMatchObject({ l: link, v: { sub: "person-r" }, s: [["page", "page", expect.any(String)]] });
    // Everyone gone: no alarm left to wake it.
    await runtime.close(page);
    await runtime.close(later);
    expect(runtime.alarm()).toBeNull();
  });

  it("a claim on screen lapses on time: the alarm comes when it does and the page shows it lapsed", async () => {
    const { runtime } = await setup();
    const link = await published("o-claim");
    const noted = await answerOf("reviews:note", "mutation", livePortCtx(d1.db, ""), { app: "edit", sourceId: "o-claim", version: 1, text: "Too long" });
    const noteId = (noted.value as { noteId: string }).noteId;
    // Claimed so that it lapses in a second and a half.
    const at = Date.now() - REVIEW_LIMITS.claimMs + 1_500;
    expect((await answerOf("reviews:claim", "mutation", { ...livePortCtx(d1.db, ""), now: () => at }, { app: "edit", noteIds: [noteId], by: "Edit", manual: true })).value).toEqual({ claimed: [noteId] });
    const page = await runtime.open(link);
    await runtime.say(page, sub("page", "page"));
    expect(values(page)[0]?.notes?.[0]?.working).toMatchObject({ by: "Edit" });
    const until = at + REVIEW_LIMITS.claimMs;
    expect(runtime.alarm()).toBe(until);
    runtime.sleep();
    await new Promise((resolve) => setTimeout(resolve, Math.max(0, until - Date.now() + 50)));
    await runtime.advance(until - runtime.now());
    expect(values(page).at(-1)?.notes?.[0]?.working).toBeNull();
  });

  it("a person cut off is closed at the next sweep, asleep or not; the others stay", async () => {
    const { runtime } = await setup();
    const link = await published("o-cut");
    const kept = await runtime.open(link);
    const cut = await runtime.open(link, { sub: "person-x" });
    await runtime.say(kept, sub("page", "page"));
    await runtime.say(cut, sub("page", "page"));
    runtime.sleep();
    revoked = [{ sub: "person-x", at: runtime.now() + 1_000, aud: "feedback" }];
    readCutOffsWith(async () => Response.json({ revoked }));
    await runtime.advance(SWEEP_MS);
    expect(cut.closed).toEqual({ code: 4003, reason: "signed out" });
    expect(kept.open).toBe(true);
    // A notice reaches the one left only.
    await quietNote(link, "Still here");
    await runtime.notice(link);
    expect(texts(kept).at(-1)).toEqual(["Still here"]);
    expect(texts(cut)).toEqual([[]]);
  });

  it("frozen on the way back (d1 → frozen), the pages still read D1, never Convex; back on Convex, every value moves there", async () => {
    const { runtime, move } = await setup();
    const link = await published("o-back");
    const page = await runtime.open(link);
    await runtime.say(page, sub("page", "page"));
    await move("frozen-from-d1");
    await quietNote(link, "Written before the fence");
    await runtime.notice(link);
    expect(texts(page).at(-1)).toEqual(["Written before the fence"]);
    expect(convexUnused(runtime)).toBe(true);
    await move("convex");
    await runtime.advance(SWEEP_MS);
    expect(runtime.convex.opened).toBe(1);
    runtime.convex.watches.get(`page:${JSON.stringify({ link })}`)!.value({ access: "open", notes: [{ text: "From Convex" }] });
    expect(texts(page).at(-1)).toEqual(["From Convex"]);
  });
});

const convexUnused = (runtime: ReturnType<typeof runtimeOf>) => runtime.convex.opened === 0;

describe("the Review object's sockets", () => {
  const setup = (start = 1_000_000) => {
    let env: FeedbackEnv;
    const runtime = runtimeOf(() => env, start);
    // No backend state: Convex, as before the switch (and on the way back).
    env = { CONVEX_URL: "https://example.convex.cloud", CONVEX_SERVICE_TOKEN: SERVICE, ACCOUNTS_ISSUER: ISSUER, REVIEWS: runtime.namespace };
    return runtime;
  };
  const PAGE = 'page:{"link":"L"}';

  it("pings are answered by the runtime, the object asleep; a page that only pings isn't quiet", async () => {
    const runtime = setup();
    const page = await runtime.open("L");
    for (let at = 0; at < 2 * QUIET_MS; at += 25_000) {
      runtime.sleep();
      const wakes = runtime.wakes();
      await runtime.say(page, { type: "ping" });
      expect(runtime.wakes()).toBe(wakes);
      await runtime.advance(25_000);
    }
    expect(page.got.filter((message) => message.type === "pong").length).toBeGreaterThan(5);
    expect(page.open).toBe(true);
  });

  it("a socket ends a minute before its token (to renew) and when it goes quiet, asleep or not", async () => {
    const runtime = setup();
    const renewing = await runtime.open("L", { exp: Math.floor(runtime.now() / 1000) + 100 });
    const quiet = await runtime.open("L");
    const talking = await runtime.open("L");
    runtime.sleep();
    await runtime.advance(100_000 - RENEW_EARLY_MS - 1);
    expect(renewing.closed).toBeNull();
    await runtime.advance(1);
    expect(renewing.closed).toEqual({ code: 4001, reason: "renew" });
    for (let at = 0; at < QUIET_MS + SWEEP_MS; at += 20_000) {
      await runtime.say(talking, { type: "ping" });
      runtime.sleep();
      await runtime.advance(20_000);
    }
    expect(quiet.closed).toEqual({ code: 4000, reason: "quiet" });
    expect(talking.open).toBe(true);
    await runtime.close(talking);
    expect(runtime.alarm()).toBeNull();
  });

  it("one subscription per value, however many pages follow it; a page joining later reads the latest at once", async () => {
    const runtime = setup();
    const a = await runtime.open("L");
    const b = await runtime.open("L");
    await runtime.say(a, sub("page", "page"));
    expect(a.got).toEqual([]);
    runtime.convex.watches.get(PAGE)!.value({ access: "open", notes: [] });
    expect(a.got).toEqual([{ type: "value", id: "page", value: { access: "open", notes: [] } }]);
    await runtime.say(b, sub("page", "page"));
    expect(b.got).toEqual([{ type: "value", id: "page", value: { access: "open", notes: [] } }]);
    expect(runtime.convex.opened).toBe(1);
    expect(runtime.convex.watches.size).toBe(1);
    // A change reaches both; the same value again reaches nobody.
    runtime.convex.watches.get(PAGE)!.value({ access: "open", notes: [{ id: "n1" }] });
    runtime.convex.watches.get(PAGE)!.value({ access: "open", notes: [{ id: "n1" }] });
    expect(a.got).toHaveLength(2);
    expect(b.got).toHaveLength(2);
    // A version is its own subscription, of that version only; nothing else can be followed.
    await runtime.say(a, sub("v", "version", 2));
    expect([...runtime.convex.watches.keys()]).toEqual([PAGE, 'version:{"link":"L","version":2}']);
    await runtime.say(a, sub("bad", "media"));
    await runtime.say(a, sub("bad2", "version", 0));
    expect(a.got.slice(-2).map((message) => message.type)).toEqual(["error", "error"]);
  });

  it("woken on Convex, the subscriptions open again from the sockets; the last page to leave closes them and the alarm", async () => {
    const runtime = setup();
    const a = await runtime.open("L");
    await runtime.say(a, sub("page", "page"));
    await runtime.say(a, sub("v", "version", 1));
    runtime.convex.watches.get(PAGE)!.value({ notes: [] });
    runtime.sleep();
    await runtime.say(a, { type: "unsub", id: "v" });
    expect(runtime.convex.opened).toBe(2);
    expect(runtime.convex.watches.get('version:{"link":"L","version":1}')!.stopped).toBe(true);
    // Woken, the value is read again; the page had it already, so it isn't sent again.
    runtime.convex.watches.get(PAGE)!.value({ notes: [] });
    expect(a.got).toHaveLength(1);
    await runtime.close(a);
    expect(runtime.convex.watches.get(PAGE)!.stopped).toBe(true);
    expect(runtime.convex.closed).toBe(1);
    expect(runtime.alarm()).toBeNull();
  });

  it("a page gone without a close is dropped, and reconnecting reads what it missed", async () => {
    const runtime = setup();
    const keep = await runtime.open("L");
    const gone = await runtime.open("L");
    await runtime.say(keep, sub("page", "page"));
    await runtime.say(gone, sub("page", "page"));
    runtime.convex.watches.get(PAGE)!.value({ notes: [] });
    gone.open = false;
    gone.send = () => {
      throw new Error("gone");
    };
    runtime.convex.watches.get(PAGE)!.value({ notes: [{ id: "written" }] });
    await runtime.settle();
    const again = await runtime.open("L");
    await runtime.say(again, sub("page", "page"));
    expect(again.got).toEqual([{ type: "value", id: "page", value: { notes: [{ id: "written" }] } }]);
    expect(keep.got.at(-1)).toEqual({ type: "value", id: "page", value: { notes: [{ id: "written" }] } });
  });

  it("the store's failure reaches the page; a later value clears it", async () => {
    const runtime = setup();
    const a = await runtime.open("L");
    await runtime.say(a, sub("page", "page"));
    runtime.convex.watches.get(PAGE)!.failed("Convex is down");
    expect(a.got).toEqual([{ type: "error", id: "page", message: "Convex is down" }]);
    const b = await runtime.open("L");
    await runtime.say(b, sub("page", "page"));
    expect(b.got).toEqual([{ type: "error", id: "page", message: "Convex is down" }]);
    runtime.convex.watches.get(PAGE)!.value(null);
    expect(a.got.at(-1)).toEqual({ type: "value", id: "page", value: null });
  });

  it("a page follows each thing once, and only so many things, all of it within its attachment", async () => {
    const runtime = setup();
    const a = await runtime.open("L".repeat(200));
    const page = `page:${JSON.stringify({ link: "L".repeat(200) })}`;
    await runtime.say(a, sub("first", "page"));
    await runtime.say(a, sub("second", "page"));
    runtime.convex.watches.get(page)!.value({ notes: [] });
    // The same thing under a new id: the new id takes over the one subscription, the old one hears nothing more.
    expect(a.got).toEqual([{ type: "value", id: "second", value: { notes: [] } }]);
    // Asked again under the same id: sent again, at once.
    await runtime.say(a, sub("second", "page"));
    expect(a.got.at(-1)).toEqual({ type: "value", id: "second", value: { notes: [] } });
    await runtime.say(a, { type: "unsub", id: "first" });
    expect(runtime.convex.watches.get(page)!.stopped).toBe(false);
    for (let n = 1; n <= 10; n++) await runtime.say(a, sub(`v${"x".repeat(97)}${n}`, "version", n));
    expect([...runtime.convex.watches.values()].filter((watch) => !watch.stopped)).toHaveLength(8);
    expect(a.got.at(-1)).toMatchObject({ type: "error", message: "Too many things followed on one page." });
    expect(a.open).toBe(true);
  });
});
