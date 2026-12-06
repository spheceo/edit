// The review site's routes on the relay (apps/relay/src/feedback.ts): its Worker's calls forwarded to Convex as the
// site (and, for a reviewer's own writes, as them), and its live sockets handed to the review's `Review` object (whose
// pages are apps/web/src/lib/relay-review-object.test.ts's).
import { afterAll, afterEach, beforeAll, expect, test } from "bun:test";

import { readCutOffsWith, useKeys } from "../../relay/src/auth.ts";
import { feedback, type FeedbackEnv, SERVICE_HEADER } from "../../relay/src/feedback.ts";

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
