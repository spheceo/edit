// Exercise the public handler and its session together. Accounts and the personal
// directory are service bindings. No production account or machine is touched.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { labelOf } from "../../relay/src/devices";
import { BrowserSession, handle, type Env } from "./index";
import type { State } from "./session";

const SITE = "https://edit.spheceo.com";
const ISSUER = "https://accounts.spheceo.com";
const DEVICE = "mini-12345";
const PATH = "/api/devices/" + DEVICE;
const CODE = "/api/account/device";

function memory(): State {
  const values = new Map<string, unknown>();
  return {
    storage: {
      async get<T>(key: string) { return structuredClone(values.get(key)) as T | undefined; },
      async put(key, value) { values.set(key, structuredClone(value)); },
      async deleteAll() { values.clear(); },
      async setAlarm() {},
      async deleteAlarm() {},
    },
    blockConcurrencyWhile: (run) => run(),
  };
}

async function setup() {
  let access = "";
  let refresh = "first-refresh";
  let status = 200;
  let pending = false;
  const hostname = (await labelOf("edit", "person", DEVICE)) + ".spheceo.com";
  const mini = { machine: DEVICE, name: "Mini", hostname, kind: "desktop", model: "Macmini", online: true, persistent: true, build: "test" };
  const sleeping = { ...mini, machine: "asleep-123", hostname: (await labelOf("edit", "person", "asleep-123")) + ".spheceo.com", online: false };
  const accounts = vi.fn(async (req: Request) => {
    const fields = await req.json();
    expect(fields.client_id).toBe("edit");
    if (req.url === ISSUER + "/app/device") return Response.json({ device_code: "private-code", user_code: "ABCD", verification_uri_complete: ISSUER + "/device?code=ABCD", interval: 3, expires_in: 600 });
    if (req.url === ISSUER + "/app/revoke") {
      expect(fields.token).toEqual(refresh);
      return new Response(null, { status: 204 });
    }
    expect(req.url).toBe(ISSUER + "/app/token");
    if (fields.grant_type === "refresh_token") {
      expect(fields.refresh_token).toBe(refresh);
      refresh = "rotated-refresh";
    } else {
      expect(fields.device_code).toBe("private-code");
      if (pending) return Response.json({ error: "authorization_pending" }, { status: 400 });
    }
    const claims = { iss: ISSUER, aud: "edit", exp: Date.now() / 1000 + 600, sub: "person", email: "test@example.org", admin: true, perms: ["use"] };
    access = "e30." + Buffer.from(JSON.stringify(claims)).toString("base64url") + ".test";
    return Response.json({ access_token: access, refresh_token: refresh, user: { email: "test@example.org", name: "Web user" } });
  });
  const relay = vi.fn(async (req: Request) => {
    expect(new URL(req.url).pathname).toBe("/v1/devices");
    expect(req.headers.get("authorization")).toBe("Bearer " + access);
    return Response.json({ devices: [mini, sleeping, { ...mini, machine: "badname123", hostname: "elsewhere.example" },
      { ...mini, machine: "other-123", sub: "another", hostname: (await labelOf("edit", "person", "other-123")) + ".spheceo.com" },
      { ...mini, machine: "dev-12345", hostname: (await labelOf("edit-dev", "person", "dev-12345")) + ".spheceo.com" },
    ] }, { status });
  });
  const sessions = new Map<unknown, BrowserSession>();
  const env: Env = {
    ASSETS: { fetch: async () => new Response("Edit") },
    SIGN_IN: { limit: async () => ({ success: true }) },
    SESSIONS: {
      idFromName: (id) => id,
      get: (id) => {
        if (!sessions.has(id)) sessions.set(id, new BrowserSession(memory(), { ACCOUNTS: { fetch: accounts }, RELAY: { fetch: relay } }));
        return sessions.get(id)!;
      },
    },
  };
  const send = vi.fn<typeof fetch>(async () => Response.json({ ok: true }));
  let cookie = "";
  const ask = async (path: string, init: RequestInit = {}) => {
    const headers = new Headers(init.headers);
    if (!headers.has("origin")) headers.set("origin", SITE);
    if (cookie && !headers.has("cookie")) headers.set("cookie", cookie);
    const response = await handle(new Request(SITE + path, { ...init, headers }), env, send);
    if (path === CODE && response.ok) cookie = response.headers.get("set-cookie")!.split(";")[0];
    return response;
  };
  const signIn = async () => {
    await ask(CODE, { method: "POST" });
    vi.advanceTimersByTime(3000);
    expect((await (await ask("/api/account")).json()).signed_in).toBe(true);
  };
  return { ask, env, send, relay, accounts, signIn, hostname, access: () => access, cookie: () => cookie,
    pending: (value: boolean) => { pending = value; }, directoryStatus: (value: number) => { status = value; } };
}

beforeEach(() => vi.useFakeTimers({ toFake: ["Date"] }));
afterEach(() => vi.useRealTimers());

describe("Edit's web client", () => {
  it("serves the UI, keeps each sign-in private, throttles polls and rotates the grant", async () => {
    const { ask, accounts, pending } = await setup();
    expect(await (await ask("/p/abc")).text()).toBe("Edit");
    expect((await ask("/api/devices")).status).toBe(401);
    const started = await ask(CODE, { method: "POST" });
    expect(started.headers.get("set-cookie")).toMatch(/^__Host-edit_web=.+; Path=\/; HttpOnly; Secure; SameSite=Lax;/u);
    const text = await started.text();
    expect(text).toContain("ABCD");
    expect(JSON.parse(text).device.verification_uri_complete).toBe(ISSUER + "/device?code=ABCD");
    expect(text).not.toContain("private-code");
    expect((await (await ask("/api/account")).json()).signing_in).toBe(true);
    expect(accounts).toHaveBeenCalledTimes(1);
    pending(true);
    vi.advanceTimersByTime(3000);
    expect((await ask("/api/devices")).status).toBe(401);
    pending(false);
    vi.advanceTimersByTime(3000);
    const signed = await (await ask("/api/account")).json();
    expect(signed).toMatchObject({ hosted: true, signed_in: true, person: { sub: "person", name: "Web user" } });
    expect(JSON.stringify(signed)).not.toMatch(/refresh|access_token|private-code/u);
    expect((await ask("/api/devices", { headers: { cookie: "someone=else" } })).status).toBe(401);
    vi.advanceTimersByTime(550_000);
    expect((await ask("/api/devices")).ok).toBe(true);
    expect(accounts).toHaveBeenCalledTimes(4);
    const out = await ask("/api/account/sign-out", { method: "POST" });
    expect(out.headers.get("set-cookie")).toContain("Max-Age=0");
    expect(accounts).toHaveBeenCalledTimes(5);
    expect((await ask(PATH + "/api/projects")).status).toBe(401);
  });

  it("allows only the owner's production devices, even for an admin", async () => {
    const { ask, relay, send, signIn } = await setup();
    await signIn();
    const directory = await (await ask("/api/devices")).json();
    expect(directory.local).toBeNull();
    expect(directory.devices.map((d: { machine: string }) => d.machine)).toEqual([DEVICE, "asleep-123"]);
    expect(JSON.stringify(directory)).not.toMatch(/hostname|refresh|access_token|\.spheceo\.com/u);
    for (const id of ["badname123", "other-123", "dev-12345", "unknown-1", "elsewhere.example"]) {
      expect((await ask("/api/devices/" + id + "/api/projects")).status).toBe(404);
    }
    expect((await ask("/api/devices/asleep-123/api/projects", { method: "POST" })).status).toBe(503);
    for (const route of ["/remote/admin", "/api/account", "/api/host/mode", "/api/update", "/api/devices/other-123/api/projects"]) {
      expect((await ask(PATH + route)).status).toBe(404);
    }
    expect(relay).toHaveBeenCalledTimes(1);
    expect(send).not.toHaveBeenCalled();
  });

  it("checks origin on mutations and WebSockets and limits public sign-ins", async () => {
    const { ask, signIn, env, send } = await setup();
    await signIn();
    const unsafe: RequestInit[] = [
      { method: "POST", headers: { origin: "https://elsewhere.example" } },
      { headers: { origin: "https://elsewhere.example", upgrade: "websocket" } },
      { headers: { origin: SITE, "sec-fetch-site": "same-site" } },
    ];
    for (const init of unsafe) expect((await ask(PATH + "/api/ws", init)).status).toBe(403);
    expect((await handle(new Request(SITE + CODE, { method: "POST" }), env)).status).toBe(403);
    env.SIGN_IN.limit = async () => ({ success: false });
    expect((await ask(CODE, { method: "POST" })).status).toBe(429);
    expect(send).not.toHaveBeenCalled();
  });

  it("streams ranges and uploads, strips credentials and never follows a redirect", async () => {
    const { ask, signIn, send, hostname, access } = await setup();
    await signIn();
    send.mockResolvedValueOnce(new Response("part", { status: 206, headers: {
      "content-range": "bytes 0-3/100", "set-cookie": "local=value", "access-control-allow-origin": "*",
    } }));
    const answer = await ask(PATH + "/api/projects/p/media/a/proxy?v=1", { headers: { range: "bytes=0-3", authorization: "other" } });
    expect(answer.status).toBe(206);
    expect(answer.headers.get("content-range")).toBe("bytes 0-3/100");
    expect(answer.headers.get("set-cookie")).toBeNull();
    expect(answer.headers.get("access-control-allow-origin")).toBeNull();
    expect(await answer.text()).toBe("part");
    const [url, init] = send.mock.calls[0];
    expect(url).toBe("https://" + hostname + "/api/projects/p/media/a/proxy?v=1");
    const headers = new Headers(init?.headers);
    expect(headers.get("authorization")).toBe("Bearer " + access());
    expect(headers.get("cookie")).toBeNull();
    expect(headers.get("range")).toBe("bytes=0-3");
    expect(headers.get("x-edit-from-afar")).toBe("1");
    expect(headers.get("x-edit-device")).toBe(DEVICE);
    await ask(PATH + "/api/projects/p/upload?name=one.png", { method: "POST", body: "a file" });
    expect(await new Response(send.mock.calls[1][1]?.body).text()).toBe("a file");
    send.mockResolvedValueOnce(Response.redirect("https://elsewhere.example"));
    expect((await ask(PATH + "/api/projects")).status).toBe(502);
    expect(send.mock.calls[2][1]?.redirect).toBe("manual");
    expect(send).toHaveBeenCalledTimes(3);
  });

  it("stops routing when the directory revokes access", async () => {
    const { ask, signIn, send, directoryStatus } = await setup();
    await signIn();
    expect((await ask(PATH + "/api/projects")).ok).toBe(true);
    vi.advanceTimersByTime(11_000);
    directoryStatus(403);
    expect((await ask(PATH + "/api/projects")).status).toBe(401);
    expect((await (await ask("/api/account")).json()).signed_in).toBe(false);
    expect(send).toHaveBeenCalledTimes(1);
  });
});
