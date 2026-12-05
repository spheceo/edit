// The review site's routes on the relay (apps/relay/src/feedback.ts): its Worker's calls forwarded to Convex as the
// site (and, for a reviewer's own writes, as them), and the `Review` room that pushes a review's page and versions to
// every open page: read on subscribe, one store subscription shared, sockets ended at renewal, quiet or cut-off.
import { afterAll, afterEach, beforeAll, expect, test } from "bun:test";

import { readCutOffsWith, useKeys } from "../../relay/src/auth.ts";
import { feedback, type FeedbackEnv, type Peer, QUIET_MS, RENEW_EARLY_MS, ReviewRoom, SERVICE_HEADER, type Source, SWEEP_MS, type Viewer } from "../../relay/src/feedback.ts";

const SERVICE = "s".repeat(64);
const CONVEX = "https://example-123.convex.cloud";
const ISSUER = "https://accounts.spheceo.com";
let keys: CryptoKeyPair;

const b64 = (bytes: Uint8Array | string) => Buffer.from(bytes).toString("base64url");
async function token(claims: Record<string, unknown>): Promise<string> {
  const head = b64(JSON.stringify({ alg: "RS256", kid: "k1", typ: "JWT" }));
  const now = Math.floor(Date.now() / 1000);
  const body = b64(JSON.stringify({ iss: ISSUER, aud: "feedback", sub: "person-1", iat: now, exp: now + 3600, perms: [], ...claims }));
  const signature = await crypto.subtle.sign("RSASSA-PKCS1-v1_5", keys.privateKey, new TextEncoder().encode(`${head}.${body}`));
  return `${head}.${body}.${b64(new Uint8Array(signature))}`;
}

beforeAll(async () => {
  keys = (await crypto.subtle.generateKey({ name: "RSASSA-PKCS1-v1_5", modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: "SHA-256" }, false, ["sign", "verify"])) as CryptoKeyPair;
  useKeys(async () => keys.publicKey);
  readCutOffsWith(async () => Response.json({ revoked: [] }));
});
afterAll(() => {
  useKeys(null);
  readCutOffsWith(null);
});

const realFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = realFetch;
});

/** Convex's HTTP API, as the relay calls it: each call's URL, headers and body, answered by `answer`. */
function convex(answer: (body: { path: string; args: Record<string, unknown> }) => Response) {
  const calls: { url: string; auth: string | null; body: { path: string; args: Record<string, unknown> } }[] = [];
  globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
    const body = JSON.parse(String(init?.body)) as { path: string; args: Record<string, unknown> };
    calls.push({ url: String(input), auth: new Headers(init?.headers).get("authorization"), body });
    return answer(body);
  }) as typeof fetch;
  return calls;
}

const env = (more: Partial<FeedbackEnv> = {}): FeedbackEnv => ({ CONVEX_URL: CONVEX, CONVEX_SERVICE_TOKEN: SERVICE, ACCOUNTS_ISSUER: ISSUER, ...more });
const callOf = (body: unknown, headers: Record<string, string> = { [SERVICE_HEADER]: SERVICE }) =>
  new Request("https://relay/v1/feedback/call", { method: "POST", headers: { "content-type": "application/json", ...headers }, body: JSON.stringify(body) });
const send = (request: Request, e = env()) => feedback(request, new URL(request.url), e);

test("only the site calls: no service token, or the wrong one, is refused before Convex is asked", async () => {
  const calls = convex(() => Response.json({ status: "success", value: null }));
  expect((await send(callOf({ name: "page", args: { link: "L" } }, {}))).status).toBe(403);
  expect((await send(callOf({ name: "page", args: { link: "L" } }, { [SERVICE_HEADER]: "t".repeat(64) }))).status).toBe(403);
  expect((await send(callOf({ name: "list", args: {} }))).status).toBe(400);
  expect((await send(callOf({ name: "approve", args: {} }))).status).toBe(400);
  expect(calls).toEqual([]);
});

test("a read goes to Convex as the site: its token added, the caller's own dropped, no person", async () => {
  const page = { access: "open", title: "T", notes: [] };
  const calls = convex(() => Response.json({ status: "success", value: page }));
  const answer = await send(callOf({ name: "page", args: { link: "L", token: "sent" } }));
  expect(answer.status).toBe(200);
  expect(await answer.json()).toEqual({ status: "success", value: page });
  expect(calls).toEqual([{ url: `${CONVEX}/api/query`, auth: null, body: { path: "reviewPage:page", args: { link: "L", token: SERVICE }, format: "json" } as never }]);
});

test("a reviewer's write needs their feedback token, which Convex is given to write as them", async () => {
  const calls = convex(() => Response.json({ status: "success", value: { id: "n1" } }));
  expect((await send(callOf({ name: "note", args: { link: "L", text: "hi" } }))).status).toBe(401);
  const edit = await token({ aud: "edit" });
  expect((await send(callOf({ name: "note", args: { link: "L", text: "hi" } }, { [SERVICE_HEADER]: SERVICE, authorization: `Bearer ${edit}` }))).status).toBe(401);
  expect(calls).toEqual([]);
  const mine = await token({});
  const answer = await send(callOf({ name: "note", args: { link: "L", text: "hi" } }, { [SERVICE_HEADER]: SERVICE, authorization: `Bearer ${mine}` }));
  expect(await answer.json()).toEqual({ status: "success", value: { id: "n1" } });
  expect(calls[0]).toMatchObject({ url: `${CONVEX}/api/mutation`, auth: `Bearer ${mine}`, body: { path: "reviewPage:note", args: { link: "L", text: "hi", token: SERVICE } } });
});

test("someone accounts cut off is refused, though their token hasn't run out", async () => {
  const mine = await token({});
  readCutOffsWith(async () => Response.json({ revoked: [{ sub: "person-1", at: Date.now() + 1000, aud: "feedback" }] }));
  try {
    const calls = convex(() => Response.json({ status: "success", value: null }));
    expect((await send(callOf({ name: "check", args: {} }, { [SERVICE_HEADER]: SERVICE, authorization: `Bearer ${mine}` }))).status).toBe(401);
    expect(calls).toEqual([]);
  } finally {
    readCutOffsWith(async () => Response.json({ revoked: [] }));
  }
});

test("Convex's refusal comes back in its own shape, its data intact; anything else is the relay's 502", async () => {
  convex(() => Response.json({ status: "error", errorMessage: "closed ", errorData: { code: "closed", message: "This review is closed." } }, { status: 560 }));
  expect(await (await send(callOf({ name: "page", args: { link: "L" } }))).json()).toEqual({ status: "error", errorMessage: "closed", errorData: { code: "closed", message: "This review is closed." } });
  convex(() => new Response("Bad gateway", { status: 502 }));
  const failed = await send(callOf({ name: "page", args: { link: "L" } }));
  expect(failed.status).toBe(502);
  expect(await failed.json()).toEqual({ error: "Convex: Bad gateway" });
  expect((await send(callOf({ name: "page", args: { link: "L" } }), env({ CONVEX_PAUSED: "1" }))).status).toBe(503);
});

// Convex refuses an argument a function doesn't take by quoting every argument back, the relay's token among them
// (relay-old-clients.test.ts): never passed on to the site, which shows its errors to reviewers.
test("Convex's refusal never carries the relay's token on", async () => {
  convex((body) => Response.json({ status: "error", errorMessage: `ArgumentValidationError: Object contains extra field \`x\` that is not in the validator.\nObject: {link: "L", token: "${String(body.args.token)}", x: 1}` }, { status: 400 }));
  const said = JSON.stringify(await (await send(callOf({ name: "page", args: { link: "L", x: 1 } }))).json());
  expect(said).toContain("[the relay's token]");
  expect(said).not.toContain(SERVICE);
  convex((body) => new Response(`upstream said ${String(body.args.token)}`, { status: 502 }));
  expect(JSON.stringify(await (await send(callOf({ name: "page", args: { link: "L" } }))).json())).not.toContain(SERVICE);
});

test("a live socket is the site's and a signed-in reviewer's, handed to the link's own object with who they are", async () => {
  const seen: { name: string; headers: Headers }[] = [];
  const REVIEWS = {
    idFromName: (name: string) => name,
    get: (id: unknown) => ({
      fetch: async (request: Request) => {
        seen.push({ name: String(id), headers: request.headers });
        return new Response("upgraded");
      },
    }),
  };
  const mine = await token({});
  const liveOf = (headers: Record<string, string>) => new Request("https://relay/v1/feedback/live?link=Link-1", { headers });
  const e = env({ REVIEWS });
  expect((await send(liveOf({ [SERVICE_HEADER]: SERVICE, authorization: `Bearer ${mine}` }), e)).status).toBe(426);
  expect((await send(liveOf({ upgrade: "websocket", authorization: `Bearer ${mine}` }), e)).status).toBe(403);
  expect((await send(liveOf({ upgrade: "websocket", [SERVICE_HEADER]: SERVICE }), e)).status).toBe(401);
  expect(seen).toEqual([]);
  expect(await (await send(liveOf({ upgrade: "websocket", [SERVICE_HEADER]: SERVICE, authorization: `Bearer ${mine}`, cookie: "a=b" }), e)).text()).toBe("upgraded");
  expect(seen).toHaveLength(1);
  const { name, headers } = seen[0]!;
  expect(name).toBe("Link-1");
  expect(headers.get("x-review-link")).toBe("Link-1");
  expect(headers.get("x-review-sub")).toBe("person-1");
  expect(Number(headers.get("x-review-exp"))).toBeGreaterThan(Date.now() / 1000);
  expect(headers.get("upgrade")).toBe("websocket");
  expect(headers.get("authorization")).toBeNull();
  expect(headers.get(SERVICE_HEADER)).toBeNull();
  expect(headers.get("cookie")).toBeNull();
});

// ---- the room ----

/** A store whose values the test sets: each watch's callbacks, and how many were opened and stopped. */
function store() {
  const watches = new Map<string, { value: (value: unknown) => void; failed: (message: string) => void; stopped: boolean }>();
  let opened = 0;
  let closed = 0;
  const source = (): Source => {
    opened++;
    return {
      watch(name, args, value, failed) {
        const key = `${name}:${JSON.stringify(args)}`;
        const watch = { value, failed, stopped: false };
        watches.set(key, watch);
        return () => {
          watch.stopped = true;
        };
      },
      close() {
        closed++;
      },
    };
  };
  return { watches, source, counts: () => ({ opened, closed }) };
}

function peer() {
  const sent: Record<string, unknown>[] = [];
  const closed: { code: number; reason: string }[] = [];
  const it: Peer & { sent: typeof sent; closed: typeof closed; dead: boolean } = {
    sent,
    closed,
    dead: false,
    send(text) {
      if (it.dead) throw new Error("gone");
      sent.push(JSON.parse(text) as Record<string, unknown>);
    },
    close(code, reason) {
      closed.push({ code, reason });
    },
  };
  return it;
}

/** A clock the test moves: timers run when `advance` passes them. */
function clock(start = 1_000_000) {
  let now = start;
  let next = 0;
  const timers = new Map<number, { at: number; every: number | null; run: () => void }>();
  return {
    now: () => now,
    after: (ms: number, run: () => void) => (timers.set(++next, { at: now + ms, every: null, run }), next),
    cancel: (timer: unknown) => void timers.delete(timer as number),
    every: (ms: number, run: () => void) => (timers.set(++next, { at: now + ms, every: ms, run }), next),
    stop: (timer: unknown) => void timers.delete(timer as number),
    async advance(ms: number) {
      const end = now + ms;
      for (;;) {
        const due = [...timers.entries()].filter(([, timer]) => timer.at <= end).sort((a, b) => a[1].at - b[1].at)[0];
        if (due === undefined) break;
        const [id, timer] = due;
        now = timer.at;
        if (timer.every === null) timers.delete(id);
        else timer.at += timer.every;
        timer.run();
        await Promise.resolve();
      }
      now = end;
    },
    pending: () => timers.size,
  };
}

const viewer = (at: number, more: Partial<Viewer> = {}): Viewer => ({ sub: "person-1", iat: Math.floor(at / 1000), exp: Math.floor(at / 1000) + 3600, ...more });
const sub = (id: string, name: string, version?: number) => JSON.stringify({ type: "sub", id, name, ...(version === undefined ? {} : { version }) });

test("one store watch per query, however many pages follow it; a page joining later reads the latest at once", () => {
  const s = store();
  const time = clock();
  const room = new ReviewRoom("L", s.source, async () => true, time);
  const a = peer();
  const b = peer();
  room.join(a, viewer(time.now()));
  room.message(a, sub("page", "page"));
  expect(a.sent).toEqual([]);
  s.watches.get('page:{"link":"L"}')!.value({ access: "open", notes: [] });
  expect(a.sent).toEqual([{ type: "value", id: "page", value: { access: "open", notes: [] } }]);
  room.join(b, viewer(time.now()));
  room.message(b, sub("page", "page"));
  expect(b.sent).toEqual([{ type: "value", id: "page", value: { access: "open", notes: [] } }]);
  expect(s.counts()).toEqual({ opened: 1, closed: 0 });
  expect(s.watches.size).toBe(1);
  // A change reaches both; the same value again reaches nobody.
  s.watches.get('page:{"link":"L"}')!.value({ access: "open", notes: [{ id: "n1" }] });
  s.watches.get('page:{"link":"L"}')!.value({ access: "open", notes: [{ id: "n1" }] });
  expect(a.sent).toHaveLength(2);
  expect(b.sent).toHaveLength(2);
  // A version is its own watch, of that version only.
  room.message(a, sub("v", "version", 2));
  expect([...s.watches.keys()]).toEqual(['page:{"link":"L"}', 'version:{"link":"L","version":2}']);
  room.message(a, sub("bad", "media"));
  room.message(a, sub("bad2", "version", 0));
  expect(a.sent.slice(-2).map((m) => m.type)).toEqual(["error", "error"]);
});

test("the last page to leave stops the watches and the store's connection, and the sweeper with them", () => {
  const s = store();
  const time = clock();
  const room = new ReviewRoom("L", s.source, async () => true, time);
  const a = peer();
  room.join(a, viewer(time.now()));
  room.message(a, sub("page", "page"));
  room.message(a, sub("v", "version", 1));
  room.message(a, JSON.stringify({ type: "unsub", id: "v" }));
  expect(s.watches.get('version:{"link":"L","version":1}')!.stopped).toBe(true);
  expect(s.watches.get('page:{"link":"L"}')!.stopped).toBe(false);
  room.leave(a);
  expect(s.watches.get('page:{"link":"L"}')!.stopped).toBe(true);
  expect(s.counts()).toEqual({ opened: 1, closed: 1 });
  expect(time.pending()).toBe(0);
  expect(room.size).toBe(0);
});

test("a notice lost on a dead socket: the page is dropped, and reconnecting reads what it missed", () => {
  const s = store();
  const time = clock();
  const room = new ReviewRoom("L", s.source, async () => true, time);
  const a = peer();
  const keep = peer();
  room.join(keep, viewer(time.now()));
  room.message(keep, sub("page", "page"));
  room.join(a, viewer(time.now()));
  room.message(a, sub("page", "page"));
  s.watches.get('page:{"link":"L"}')!.value({ notes: [] });
  a.dead = true;
  s.watches.get('page:{"link":"L"}')!.value({ notes: [{ id: "written" }] });
  expect(room.size).toBe(1);
  const again = peer();
  room.join(again, viewer(time.now()));
  room.message(again, sub("page", "page"));
  expect(again.sent).toEqual([{ type: "value", id: "page", value: { notes: [{ id: "written" }] } }]);
  // The connection that stayed open had it all along.
  expect(keep.sent.at(-1)).toEqual({ type: "value", id: "page", value: { notes: [{ id: "written" }] } });
});

test("a socket ends a minute before its token (to renew), when it goes quiet, or when its person is cut off", async () => {
  const s = store();
  const time = clock();
  let allowed = true;
  const room = new ReviewRoom("L", s.source, async () => allowed, time);
  const renewing = peer();
  room.join(renewing, viewer(time.now(), { exp: Math.floor(time.now() / 1000) + 100 }));
  const quiet = peer();
  room.join(quiet, viewer(time.now()));
  const talking = peer();
  room.join(talking, viewer(time.now()));
  await time.advance(100_000 - RENEW_EARLY_MS - 1);
  expect(renewing.closed).toEqual([]);
  await time.advance(1);
  expect(renewing.closed).toEqual([{ code: 4001, reason: "renew" }]);
  for (let at = 0; at < QUIET_MS + SWEEP_MS; at += 20_000) {
    room.message(talking, JSON.stringify({ type: "ping" }));
    await time.advance(20_000);
  }
  expect(quiet.closed).toEqual([{ code: 4000, reason: "quiet" }]);
  expect(talking.closed).toEqual([]);
  expect(talking.sent[0]).toEqual({ type: "pong" });
  allowed = false;
  room.message(talking, JSON.stringify({ type: "ping" }));
  await time.advance(SWEEP_MS);
  expect(talking.closed).toEqual([{ code: 4003, reason: "signed out" }]);
  expect(room.size).toBe(0);
  expect(time.pending()).toBe(0);
});

test("the store's failure reaches the page; a later value clears it", () => {
  const s = store();
  const time = clock();
  const room = new ReviewRoom("L", s.source, async () => true, time);
  const a = peer();
  room.join(a, viewer(time.now()));
  room.message(a, sub("page", "page"));
  s.watches.get('page:{"link":"L"}')!.failed("Convex is down");
  expect(a.sent).toEqual([{ type: "error", id: "page", message: "Convex is down" }]);
  const b = peer();
  room.join(b, viewer(time.now()));
  room.message(b, sub("page", "page"));
  expect(b.sent).toEqual([{ type: "error", id: "page", message: "Convex is down" }]);
  s.watches.get('page:{"link":"L"}')!.value(null);
  expect(a.sent.at(-1)).toEqual({ type: "value", id: "page", value: null });
});

test("a page follows each thing once, and only so many things", () => {
  const s = store();
  const time = clock();
  const room = new ReviewRoom("L", s.source, async () => true, time);
  const a = peer();
  room.join(a, viewer(time.now()));
  room.message(a, sub("first", "page"));
  room.message(a, sub("second", "page"));
  s.watches.get('page:{"link":"L"}')!.value({ notes: [] });
  // The same thing under a new id: the new id takes over the one watch, the old one hears nothing more.
  expect(a.sent).toEqual([{ type: "value", id: "second", value: { notes: [] } }]);
  expect(s.watches.get('page:{"link":"L"}')!.stopped).toBe(false);
  // Asked again under the same id: read again, at once.
  room.message(a, sub("second", "page"));
  expect(a.sent.at(-1)).toEqual({ type: "value", id: "second", value: { notes: [] } });
  room.message(a, JSON.stringify({ type: "unsub", id: "first" }));
  expect(s.watches.get('page:{"link":"L"}')!.stopped).toBe(false);
  for (let n = 1; n <= 10; n++) room.message(a, sub(`v${n}`, "version", n));
  expect([...s.watches.values()].filter((watch) => !watch.stopped)).toHaveLength(8);
  expect(a.sent.at(-1)).toEqual({ type: "error", id: "v10", message: "Too many things followed on one page." });
});
