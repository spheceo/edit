// Everyone's computers as the relay tells an admin of them (apps/relay/src/devices.ts): somebody else's has an address
// only while its owner lets admins in and its Edit checks that itself.

import { createLocalJWKSet, exportJWK, generateKeyPair, SignJWT, type JWK } from "jose";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import { readCutOffsWith, useKeys } from "../../../relay/src/auth";
import { Devices, devicesRoute, forAdmin, type DevicesEnv, type Listed } from "../../../relay/src/devices";

const ISSUER = "https://accounts.example.test";
const API = "https://relay.example.test";
let key: CryptoKey;
let jwk: JWK;

beforeAll(async () => {
  const pair = await generateKeyPair("RS256", { extractable: true });
  key = pair.privateKey;
  jwk = { ...(await exportJWK(pair.publicKey)), kid: "k1", alg: "RS256", use: "sig" };
});

const token = (sub: string, admin = false) =>
  new SignJWT({ perms: ["use"], admin, email: `${sub}@example.test` }).setProtectedHeader({ alg: "RS256", kid: "k1" }).setIssuer(ISSUER).setAudience("edit").setSubject(sub).setIssuedAt().setExpirationTime("10m").sign(key);

function memory() {
  const kept = new Map<string, unknown>();
  return {
    get: async <T,>(name: string) => structuredClone(kept.get(name)) as T | undefined,
    put: async (name: string, value: unknown) => void kept.set(name, structuredClone(value)),
    delete: async (name: string) => kept.delete(name),
    list: async <T,>({ prefix }: { prefix: string }) => new Map([...kept].filter(([name]) => name.startsWith(prefix))) as Map<string, T>,
  };
}

/** Cloudflare's API as the tunnels need it: every tunnel is up. */
const cloudflare = (async (input: string | URL | Request, init?: RequestInit) => {
  const path = new URL(String(input)).pathname;
  const ok = (result: unknown) => Response.json({ success: true, result });
  if (path.endsWith("/token")) return ok("a-token");
  if (path.endsWith("/cfd_tunnel")) return init?.method === "POST" ? ok({ id: `t-${JSON.parse(String(init.body)).name}` }) : ok([]);
  if (path.includes("/cfd_tunnel/")) return ok({ id: "t", name: "t", status: "healthy" });
  return ok([]);
}) as typeof fetch;

let env: DevicesEnv;
/** What the accounts site answers `GET /app/support`. */
let support: () => Response | Promise<Response>;

beforeEach(() => {
  useKeys(createLocalJWKSet({ keys: [jwk] }));
  readCutOffsWith(async () => Response.json({ revoked: [] }));
  vi.spyOn(console, "log").mockImplementation(() => {});
  const objects = new Map<string, Devices>();
  env = {
    ACCOUNTS_ISSUER: ISSUER,
    TUNNELS_API_TOKEN: "t",
    R2_ACCOUNT_ID: "a",
    DEVICES: {
      idFromName: (name) => name,
      get: (id) => {
        const name = String(id);
        if (!objects.has(name)) objects.set(name, new Devices({ storage: memory() }, env, cloudflare));
        return objects.get(name)!;
      },
    },
  };
  support = () => Response.json({ people: { "p-on": true, "p-old": true, "p-off": false, "p-admin2": true } });
  vi.stubGlobal("fetch", async (input: string | URL | Request) => {
    if (String(input) === `${ISSUER}/app/support`) return support();
    throw new Error(`not expected: ${String(input)}`);
  });
});
afterEach(() => {
  useKeys(null);
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const ask = async (path: string, sub: string, admin: boolean, body?: unknown) => {
  const url = new URL(path, API);
  const answer = await devicesRoute(new Request(url, { method: body === undefined ? "GET" : "POST", headers: { authorization: `Bearer ${await token(sub, admin)}` }, ...(body === undefined ? {} : { body: JSON.stringify(body) }) }), url, env);
  return { status: answer.status, body: (await answer.json()) as { devices: Record<string, unknown>[]; hostname?: string } };
};
const starts = (sub: string, guards?: boolean) => ask("/v1/devices/tunnel", sub, false, { machine: `machine-${sub}`, name: `${sub} Mac`, port: 4000, persistent: false, build: "nightly-1", ...(guards === undefined ? {} : { guards }) });
const everyones = async () => new Map((await ask("/v1/devices/all", "p-boss", true)).body.devices.map((one) => [one.name, one]));

describe("everyone's computers", () => {
  it("come with an address only when their owner lets admins in and their Edit checks it", async () => {
    for (const sub of ["p-boss", "p-off", "p-on", "p-new", "p-admin2"]) expect((await starts(sub, true)).status).toBe(200);
    await starts("p-old");
    const all = await everyones();
    expect([...all].map(([name, one]) => [name, one.support, typeof one.hostname]).sort()).toEqual([
      ["p-admin2 Mac", "on", "string"],
      ["p-boss Mac", "own", "string"],
      ["p-new Mac", "off", "undefined"],
      ["p-off Mac", "off", "undefined"],
      ["p-old Mac", "old", "undefined"],
      ["p-on Mac", "on", "string"],
    ]);
    // Nor anything its address is made from, nor when it was last used.
    for (const name of ["p-off Mac", "p-old Mac", "p-new Mac"]) for (const field of ["machine", "sub", "seenAt", "offlineSince"]) expect(all.get(name)).not.toHaveProperty(field);
  });

  it("have no address but the admin's own when the accounts site can't say who allows it", async () => {
    await starts("p-boss", true);
    await starts("p-on", true);
    for (const broken of [() => Response.json({ error: "no" }, { status: 500 }), () => Response.json({ people: [true] }), () => Promise.reject(new Error("offline")), () => new Response("<html>")]) {
      support = broken;
      const all = await everyones();
      expect(all.get("p-on Mac")).toMatchObject({ support: "unknown" });
      expect(all.get("p-on Mac")).not.toHaveProperty("hostname");
      expect(all.get("p-boss Mac")).toHaveProperty("hostname");
    }
  });

  it("are an admin's to list, and a person's own keep their address as before", async () => {
    await starts("p-off", true);
    expect((await ask("/v1/devices/all", "p-off", false)).status).toBe(403);
    expect((await ask("/v1/devices", "p-off", false)).body.devices).toMatchObject([{ machine: "machine-p-off", hostname: expect.stringMatching(/^edit-[0-9a-f]{16}\.spheceo\.com$/u), online: true }]);
  });

  it("aren't let through by a name every object has", () => {
    const row = { machine: "m", name: "Mac", hostname: "h", guards: true, sub: "constructor" } as Listed;
    expect(forAdmin([row, { ...row, sub: undefined }], "p-boss", {}).map((one) => one.support)).toEqual(["off", "off"]);
  });
});
