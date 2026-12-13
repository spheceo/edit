// The review site's routes on the relay (apps/relay/src/feedback.ts): its Worker's calls answered from D1
// (and, for a reviewer's own writes, signed as them), and its live sockets handed to the review's `Review` object
// (whose pages are apps/web/src/lib/relay-review-object.test.ts's).
import { afterAll, beforeAll, expect, test } from "bun:test";

import { readCutOffsWith, useKeys } from "../../relay/src/auth.ts";
import { local, type Local } from "../../relay/src/db/local.ts";
import { livePortCtx } from "../../relay/src/db/port-kit.ts";
import { answerOf } from "../../relay/src/db/ports.ts";
import { SCHEMA } from "../../relay/src/db/rows.ts";
import { feedback, type FeedbackEnv, SERVICE_HEADER } from "../../relay/src/feedback.ts";

const SERVICE = "s".repeat(64);
const ISSUER = "https://accounts.spheceo.com";
const NUMBERS = new Map(Object.keys(SCHEMA.tables).map((name, i) => [name, name === "_storage" ? 540 : 10_001 + i]));
let keys: CryptoKeyPair;
let d1: Local;
let link = "";

const b64 = (bytes: Uint8Array | string) => Buffer.from(bytes).toString("base64url");
async function token(claims: Record<string, unknown>): Promise<string> {
  const head = b64(JSON.stringify({ alg: "RS256", kid: "k1", typ: "JWT" }));
  const now = Math.floor(Date.now() / 1000);
  const body = b64(JSON.stringify({ iss: ISSUER, aud: "feedback", app_id: "feedback", name: "Ria", sub: "person-1", iat: now, exp: now + 3600, perms: [], ...claims }));
  const signature = await crypto.subtle.sign("RSASSA-PKCS1-v1_5", keys.privateKey, new TextEncoder().encode(`${head}.${body}`));
  return `${head}.${body}.${b64(new Uint8Array(signature))}`;
}

beforeAll(async () => {
  d1 = await local();
  await d1.db.batch([...NUMBERS].map(([name, number]) => d1.db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, number)));
  const published = (await answerOf("reviews:publish", "mutation", livePortCtx(d1.db, "https://relay"), { app: "edit", sourceId: "p1", title: "T", kind: "video", key: "edit/reviews/p1/v1/video.mp4", meta: {}, by: "s" })) as { value: { token: string } };
  link = published.value.token;
  keys = (await crypto.subtle.generateKey({ name: "RSASSA-PKCS1-v1_5", modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: "SHA-256" }, false, ["sign", "verify"])) as CryptoKeyPair;
  useKeys(async () => keys.publicKey);
  readCutOffsWith(async () => Response.json({ revoked: [] }));
}, 60_000);
afterAll(async () => {
  useKeys(null);
  readCutOffsWith(null);
  await d1?.dispose();
});

const env = (more: Partial<FeedbackEnv> = {}): FeedbackEnv => ({ DB: d1.db, CONVEX_SERVICE_TOKEN: SERVICE, ACCOUNTS_ISSUER: ISSUER, ...more });
const callOf = (body: unknown, headers: Record<string, string> = { [SERVICE_HEADER]: SERVICE }) =>
  new Request("https://relay/v1/feedback/call", { method: "POST", headers: { "content-type": "application/json", ...headers }, body: JSON.stringify(body) });
const send = (request: Request, e = env()) => feedback(request, new URL(request.url), e);

test("only the site calls: no service token, or the wrong one, is refused", async () => {
  expect((await send(callOf({ name: "page", args: { link } }, {}))).status).toBe(403);
  expect((await send(callOf({ name: "page", args: { link } }, { [SERVICE_HEADER]: "t".repeat(64) }))).status).toBe(403);
  expect((await send(callOf({ name: "list", args: {} }))).status).toBe(400);
  expect((await send(callOf({ name: "approve", args: {} }))).status).toBe(400);
  expect((await send(callOf({ name: "page", args: { link } }), env({ DB: undefined }))).status).toBe(503);
});

test("a read answers from D1 as the site, no person needed", async () => {
  const answer = await send(callOf({ name: "page", args: { link, token: "sent" } }));
  expect(answer.status).toBe(200);
  expect(await answer.json()).toMatchObject({ status: "success", value: { access: "open", title: "T", notes: [] } });
});

test("a reviewer's write needs their feedback token, which signs the note in D1 as them", async () => {
  expect((await send(callOf({ name: "note", args: { link, text: "hi", general: true } }))).status).toBe(401);
  const edit = await token({ aud: "edit" });
  expect((await send(callOf({ name: "note", args: { link, text: "hi", general: true } }, { [SERVICE_HEADER]: SERVICE, authorization: `Bearer ${edit}` }))).status).toBe(401);
  const mine = await token({});
  const answer = await send(callOf({ name: "note", args: { link, text: "hi", general: true } }, { [SERVICE_HEADER]: SERVICE, authorization: `Bearer ${mine}` }));
  expect(answer.status).toBe(200);
  expect(await answer.json()).toMatchObject({ status: "success", value: { id: expect.any(String) } });
});

test("someone accounts cut off is refused, though their token hasn't run out", async () => {
  const mine = await token({});
  readCutOffsWith(async () => Response.json({ revoked: [{ sub: "person-1", at: Date.now() + 1000, aud: "feedback" }] }));
  try {
    expect((await send(callOf({ name: "check", args: {} }, { [SERVICE_HEADER]: SERVICE, authorization: `Bearer ${mine}` }))).status).toBe(401);
  } finally {
    readCutOffsWith(async () => Response.json({ revoked: [] }));
  }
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
