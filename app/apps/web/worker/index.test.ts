// Exercise the public handler and its session together. Accounts and the personal
// directory are service bindings. No production account or machine is touched.
import { createHash } from "node:crypto";

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { labelOf } from "../../relay/src/devices";
import { BrowserSession, handle, type Env } from "./index";
import type { State } from "./session";

const SITE = "https://edit.spheceo.com";
const ISSUER = "https://accounts.spheceo.com";
const DEVICE = "mini-12345";
const PATH = "/api/devices/" + DEVICE;
const CODE = "/api/account/device";
const GOOGLE = "/api/account/sign-in";
const VISITOR = "203.0.113.9";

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
  let challenge = "";
  let exchange: number | "unreachable" | null = null;
  const visitors: (string | null)[] = [];
  const hostname = (await labelOf("edit", "person", DEVICE)) + ".spheceo.com";
  const mini = { machine: DEVICE, name: "Mini", hostname, kind: "desktop", model: "Macmini", online: true, persistent: true, build: "test" };
  const sleeping = { ...mini, machine: "asleep-123", hostname: (await labelOf("edit", "person", "asleep-123")) + ".spheceo.com", online: false };
  const accounts = vi.fn(async (req: Request) => {
    const fields = await req.json();
    visitors.push(req.headers.get("cf-connecting-ip"));
    expect(fields.client_id).toBe("edit");
    if (req.url === ISSUER + "/app/device") return Response.json({ device_code: "private-code", user_code: "ABCD", verification_uri_complete: ISSUER + "/device?code=ABCD", interval: 3, expires_in: 600 });
    if (req.url === ISSUER + "/app/revoke") {
      expect(fields.token).toEqual(refresh);
      return new Response(null, { status: 204 });
    }
    expect(req.url).toBe(ISSUER + "/app/token");
    if (fields.grant_type === "authorization_code") {
      if (exchange === "unreachable") throw new TypeError("fetch failed");
      if (exchange) return Response.json({ error: "temporarily_unavailable" }, { status: exchange });
      if (fields.code !== "google-code") return Response.json({ error: "invalid_grant" }, { status: 400 });
      expect(fields.redirect_uri).toBe(SITE + "/auth/callback");
      expect(createHash("sha256").update(fields.code_verifier).digest("base64url")).toBe(challenge);
    } else if (fields.grant_type === "refresh_token") {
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
    expect(req.headers.get("authorization")).toBe("Bearer " + access);
    if (req.method === "DELETE") return Response.json({ forgotten: true });
    if (new URL(req.url).pathname === "/v1/cloud/convex") {
      const { kind, path } = await req.json();
      expect(kind).toBe("query");
      const by = { sub: "person", name: "Web user" };
      return Response.json({ status: "success", value: path === "edit:listProjects" ? [
        { projectId: "one", name: "A case", updatedAt: 20, updatedBy: "Mac mini #3f2a9c01", createdBy: by, summary: {}, lock: { token: "private" } },
        { projectId: "test", name: "A trial", updatedAt: 90, updatedBy: "Mac mini", createdBy: by, summary: { dev: true } },
      ] : [
        { scriptId: "two", title: "Another case", updatedAt: 30, updatedBy: "PC", createdBy: null, summary: null },
        { scriptId: "its-own", title: "a case ", updatedAt: 40, updatedBy: "PC", createdBy: by, summary: {} },
        { scriptId: "gone", title: "Deleted", updatedAt: 50, deletedAt: 60, updatedBy: "PC", createdBy: by, summary: {} },
      ] });
    }
    expect(new URL(req.url).pathname).toBe("/v1/devices");
    return Response.json({ devices: [mini, sleeping, { ...mini, machine: "badname123", hostname: "elsewhere.example" },
      { ...mini, machine: "other-123", sub: "another", hostname: (await labelOf("edit", "person", "other-123")) + ".spheceo.com" },
      { ...mini, machine: "dev-12345", hostname: (await labelOf("edit-dev", "person", "dev-12345")) + ".spheceo.com" },
    ] }, { status });
  });
  const sessions = new Map<unknown, BrowserSession>();
  const ids = new Map<string, string>();
  const env: Env = {
    ASSETS: { fetch: async () => new Response("Edit") },
    RELAY: { fetch: relay },
    SIGN_IN: { limit: async () => ({ success: true }) },
    SESSIONS: {
      idFromName: (name) => {
        if (!ids.has(name)) ids.set(name, ids.size.toString(16).padStart(64, "0"));
        return ids.get(name);
      },
      idFromString: (id) => id,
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
    headers.set("cf-connecting-ip", VISITOR);
    if (cookie && !headers.has("cookie")) headers.set("cookie", cookie);
    const response = await handle(new Request(SITE + path, { ...init, headers }), env, send);
    if ((path === CODE || path === GOOGLE) && response.ok) cookie = response.headers.get("set-cookie")!.split(";")[0];
    return response;
  };
  const signIn = async () => {
    await ask(CODE, { method: "POST" });
    vi.advanceTimersByTime(3000);
    expect((await (await ask("/api/account")).json()).signed_in).toBe(true);
  };
  // Continue with Google, up to where the browser leaves for Accounts; `comeBack` is Accounts sending it back.
  const leave = async (back?: string) => {
    const answer = await ask(GOOGLE, { method: "POST", body: JSON.stringify({ back }) });
    const url = new URL((await answer.json()).url);
    challenge = url.searchParams.get("code_challenge")!;
    return url;
  };
  const comeBack = (fields: Record<string, string>, headers: Record<string, string> = { cookie }) =>
    handle(new Request(SITE + "/auth/callback?" + new URLSearchParams(fields), { headers: { "sec-fetch-site": "cross-site", "cf-connecting-ip": VISITOR, ...headers } }), env, send);
  return { ask, leave, comeBack, env, send, relay, accounts, signIn, hostname, sleeping, access: () => access, cookie: () => cookie,
    visitors, exchange: (value: typeof exchange) => { exchange = value; }, pending: (value: boolean) => { pending = value; }, directoryStatus: (value: number) => { status = value; } };
}

beforeEach(() => vi.useFakeTimers({ toFake: ["Date"] }));
afterEach(() => vi.useRealTimers());

describe("Edit's web client", () => {
  it("serves the UI, keeps each sign-in private, throttles polls and rotates the grant", async () => {
    const { ask, accounts, pending, visitors } = await setup();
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
    // The code, its polls, the renewal and the sign-out each count against the person, not the whole website.
    expect(visitors).toEqual(Array(5).fill(VISITOR));
    expect((await ask(PATH + "/api/projects")).status).toBe(401);
  });

  // Sphe, Dec 22: a code was the only way in here.
  it("signs in with Google and comes back to the page it left, keeping the grant to itself", async () => {
    const { ask, leave, comeBack, cookie } = await setup();
    const url = await leave("/p/abc?machine=" + DEVICE);
    expect(url.origin + url.pathname).toBe(ISSUER + "/app/authorize");
    expect(Object.fromEntries(url.searchParams)).toMatchObject({ client_id: "edit", redirect_uri: SITE + "/auth/callback", response_type: "code", code_challenge_method: "S256" });
    const waiting = await (await ask("/api/account")).json();
    expect(waiting).toMatchObject({ signed_in: false, signing_in: false, device: null, problem: null });
    expect(JSON.stringify(waiting)).not.toContain(url.searchParams.get("state"));
    expect((await ask("/api/devices")).status).toBe(401);
    const state = url.searchParams.get("state")!;
    // Another browser, or another sign-in's answer, changes nothing here.
    for (const [fields, headers] of [
      [{ code: "google-code", state }, { cookie: "" }],
      [{ code: "google-code", state }, { cookie: "__Host-edit_web=" + crypto.randomUUID() }],
      [{ code: "google-code", state: "not-it" }, { cookie: cookie() }],
    ] as [Record<string, string>, Record<string, string>][]) {
      expect((await comeBack(fields, headers)).headers.get("location")).toBe("/");
      expect((await (await ask("/api/account")).json()).signed_in).toBe(false);
    }
    const back = await comeBack({ code: "google-code", state });
    expect([back.status, back.headers.get("location")]).toEqual([303, "/p/abc?machine=" + DEVICE]);
    expect((await (await ask("/api/account")).json())).toMatchObject({ signed_in: true, person: { sub: "person" } });
    expect((await ask("/api/devices")).ok).toBe(true);
    // The address opened again is no second sign-in, and no sign-out.
    expect((await comeBack({ code: "google-code", state })).headers.get("location")).toBe("/");
    expect((await (await ask("/api/account")).json()).signed_in).toBe(true);
  });

  it("says why Google's sign-in didn't work, and never leaves the site afterwards", async () => {
    const { ask, leave, comeBack } = await setup();
    const problem = async () => (await (await ask("/api/account")).json()).problem;
    const denied = (await leave()).searchParams.get("state")!;
    await comeBack({ error: "access_denied", error_description: "Ask an admin for access to Edit.", state: denied });
    expect(await problem()).toBe("Ask an admin for access to Edit.");
    const bad = (await leave()).searchParams.get("state")!;
    await comeBack({ code: "stale", state: bad });
    expect(await problem()).toBe("That sign-in expired. Try again.");
    const late = (await leave()).searchParams.get("state")!;
    vi.advanceTimersByTime(11 * 60_000);
    await comeBack({ code: "google-code", state: late });
    expect((await (await ask("/api/account")).json()).signed_in).toBe(false);
    for (const elsewhere of ["https://elsewhere.example/", "//elsewhere.example", "/\\elsewhere.example", "javascript:alert(1)", "/api/account"]) {
      const state = (await leave(elsewhere)).searchParams.get("state")!;
      expect((await comeBack({ code: "google-code", state })).headers.get("location"), elsewhere).toBe("/");
    }
  });

  // Sphe, Dec 31: accounts refusing a burst read as a sign-in that didn't work, and nothing said which.
  it("says whether accounts was busy or away, and keeps what it answered in the log", async () => {
    const { ask, leave, comeBack, exchange, visitors } = await setup();
    const log = vi.spyOn(console, "error").mockImplementation(() => {});
    for (const [answer, says] of [
      [429, "Too many sign-ins at once. Wait a minute, then try again."],
      [500, "Accounts can’t be reached. Try again in a minute."],
      ["unreachable", "Accounts can’t be reached. Try again in a minute."],
    ] as const) {
      exchange(answer);
      const state = (await leave("/p/abc")).searchParams.get("state")!;
      expect((await comeBack({ code: "google-code", state })).headers.get("location")).toBe("/p/abc");
      expect(await (await ask("/api/account")).json()).toMatchObject({ signed_in: false, problem: says });
      expect(log).toHaveBeenLastCalledWith(JSON.stringify({ route: "auth/callback", accounts: answer === "unreachable" ? 0 : answer }));
    }
    expect(visitors).toEqual(Array(3).fill(VISITOR));
    log.mockRestore();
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
    for (const route of ["/remote/admin", "/api/account", "/api/host/mode", "/api/device-effects/a/scene.html", "/api/devices/other-123/api/projects"]) {
      expect((await ask(PATH + route)).status).toBe(404);
    }
    expect(relay).toHaveBeenCalledTimes(1);
    expect(send).not.toHaveBeenCalled();
  });

  it("lists the person's work from the cloud with no computer asked, and only what the list shows", async () => {
    const { ask, send, signIn } = await setup();
    expect((await ask("/api/work")).status).toBe(401);
    await signIn();
    expect(await (await ask("/api/work")).json()).toEqual({ work: [
      { id: "two", kind: "script", name: "Another case", by: null, on: "PC", at: 30 },
      { id: "one", kind: "edit", name: "A case", by: { sub: "person", name: "Web user" }, on: "Mac mini", at: 20 },
    ] });
    expect(send).not.toHaveBeenCalled();
  });

  it("removes only the person's own computer, and reads the list again after", async () => {
    const { ask, relay, send, signIn } = await setup();
    const remove = (id: string, init: RequestInit = {}) => ask("/api/devices/" + id, { method: "DELETE", ...init });
    expect((await remove("asleep-123")).status).toBe(401);
    await signIn();
    expect((await remove("asleep-123", { headers: { origin: "https://elsewhere.example" } })).status).toBe(403);
    for (const id of ["other-123", "badname123", "unknown-1"]) expect((await remove(id)).status).toBe(404);
    expect(relay.mock.calls.every(([req]) => req.method === "GET")).toBe(true);
    expect((await remove("asleep-123")).ok).toBe(true);
    expect(relay.mock.calls.at(-1)![0].url).toMatch(/\/v1\/devices\/asleep-123$/u);
    await ask("/api/devices");
    expect(relay.mock.calls.at(-1)![0].method).toBe("GET");
    expect(send).not.toHaveBeenCalled();
  });

  it("keeps two tabs on their own computers when one tunnel goes down", async () => {
    const { ask, signIn, send, hostname, sleeping } = await setup();
    sleeping.online = true;
    await signIn();
    const other = "/api/devices/" + sleeping.machine;
    const post = (computer: string) => ask(computer + "/api/projects", { method: "POST", body: "{}" });
    const destinations = () => send.mock.calls.map(([url, init]) => [url, new Headers(init?.headers).get("x-edit-device")]);
    await Promise.all([post(PATH), post(other)]);
    const mini = ["https://" + hostname + "/api/projects", DEVICE];
    const laptop = ["https://" + sleeping.hostname + "/api/projects", sleeping.machine];
    expect(destinations()).toEqual(expect.arrayContaining([mini, laptop]));
    expect(send).toHaveBeenCalledTimes(2);
    send.mockClear();
    send.mockResolvedValueOnce(new Response(null, { status: 530 }));
    expect((await post(PATH)).status).toBe(502);
    expect(destinations()).toEqual([mini]);
    expect((await post(other)).ok).toBe(true);
    expect(destinations()).toEqual([mini, laptop]);
  });

  it("lets a sandbox read just its own remote assets without a cookie, until sign-out", async () => {
    const { ask, env, signIn, send, hostname, access, cookie } = await setup();
    const root = "/api/effects/0123456789abcdef0123456789abcdef/project/lower-third/";
    const scene = PATH + root + "scene.html?v=25";
    const sandbox = (path: string, init: RequestInit = {}) => handle(new Request(SITE + path, {
      headers: { origin: "null", "sec-fetch-site": "cross-site" }, ...init,
    }), env, send);
    expect((await ask(scene)).status).toBe(401);
    await signIn();
    expect((await ask(scene, { headers: { origin: "null" } })).status).toBe(403);
    const open = await ask(scene);
    expect(open.status).toBe(307);
    const location = open.headers.get("location")!;
    expect(location).toMatch(/^\/api\/device-effects\/[a-f0-9]{64}\/[a-f0-9-]{36}\/scene\.html\?v=25$/u);
    expect(location).not.toContain(cookie().split("=")[1]);
    expect(location).not.toContain("0123456789abcdef");
    expect((await ask(scene)).headers.get("location")).toBe(location);
    const folder = location.slice(0, location.lastIndexOf("/") + 1);
    const policy = "sandbox allow-scripts; default-src 'none'; script-src https://" + hostname + root;
    send.mockResolvedValueOnce(new Response("<html>", { headers: { "content-security-policy": policy } }));
    const frame = await sandbox(location);
    expect(frame.headers.get("access-control-allow-origin")).toBeNull();
    expect(frame.headers.get("referrer-policy")).toBe("no-referrer");
    const csp = frame.headers.get("content-security-policy");
    expect(csp).toContain("sandbox allow-scripts; default-src 'none'");
    expect(csp).toContain("script-src 'unsafe-inline' 'unsafe-eval' " + SITE + folder);
    expect(csp).toContain("connect-src " + SITE + folder + ";");
    expect(csp).toContain("frame-ancestors 'self'");
    expect(csp).not.toContain(hostname);
    expect(send.mock.calls[0][0]).toBe("https://" + hostname + root + "scene.html?v=25");
    for (const file of ["title%20card.js", "edit-fonts/face.woff2", "edit-map/v1/3dtiles/tile.json?query=a%2Fb"]) {
      send.mockResolvedValueOnce(new Response("asset", { headers: {
        "content-security-policy": policy, "access-control-allow-origin": "null", "set-cookie": "bad=1",
      } }));
      const result = await sandbox(folder + file, file.endsWith(".js") ? { headers: { "sec-fetch-site": "cross-site" } } : {});
      expect(await result.text()).toBe("asset");
      expect(result.headers.get("access-control-allow-origin")).toBe("null");
      expect(result.headers.has("set-cookie")).toBe(false);
      const [url, init] = send.mock.calls.at(-1)!;
      expect(url).toBe("https://" + hostname + root + file);
      const headers = new Headers(init?.headers);
      expect(headers.get("authorization")).toBe("Bearer " + access());
      expect(headers.get("x-edit-device")).toBe(DEVICE);
      expect(headers.has("origin")).toBe(false);
    }
    expect((await sandbox(folder + "unprotected")).status).toBe(404);
    send.mockClear();
    expect((await sandbox(PATH + "/api/projects")).status).toBe(403);
    for (const bad of ["../other", "..%2Fapi%2Fprojects", "a%5Cb", "a//b", "%00"]) {
      expect((await sandbox(folder + bad)).status).toBe(404);
    }
    const blocked: RequestInit[] = [{ method: "POST" }, { headers: { origin: "https://elsewhere.example" } }, { headers: { upgrade: "websocket" } }];
    for (const init of blocked) {
      expect((await sandbox(location, init)).status).toBe(404);
    }
    expect((await sandbox(location.replace(/[0-9a-f-]{36}\/scene/u, crypto.randomUUID() + "/scene"))).status).toBe(404);
    await ask("/api/account/sign-out", { method: "POST" });
    expect((await sandbox(location)).status).toBe(404);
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
    expect((await ask(GOOGLE, { method: "POST" })).status).toBe(429);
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

  it("hands on a redirect to a cloud-only export or a YouTube picture, and no other", async () => {
    const { ask, signIn, send } = await setup();
    await signIn();
    const redirect = (location: string, status = 302) => send.mockResolvedValueOnce(new Response(null, { status, headers: { location, "set-cookie": "local=value" } }));
    for (const location of ["https://account.r2.cloudflarestorage.com/bucket/edit/exports/p/a.mp4?X-Amz-Signature=1", "https://i.ytimg.com/vi/a/hq720.jpg"]) {
      redirect(location);
      const answer = await ask(PATH + "/api/projects/p/exports/file?path=a.mp4", { headers: { range: "bytes=0-3" } });
      expect(answer.status).toBe(302);
      expect(answer.headers.get("location")).toBe(location);
      expect(answer.headers.get("cache-control")).toBe("private, no-store");
      expect(answer.headers.get("referrer-policy")).toBe("no-referrer");
      expect(answer.headers.get("set-cookie")).toBeNull();
    }
    for (const location of [
      "http://i.ytimg.com/vi/a.jpg", "https://i.ytimg.com.elsewhere.example/a", "https://i.ytimg.com:8443/a", "https://person@i.ytimg.com/a",
      "https://r2.cloudflarestorage.com.elsewhere.example/a", "/api/projects", "//elsewhere.example/a", "",
    ]) {
      redirect(location);
      expect((await ask(PATH + "/api/projects/p/exports/file?path=a.mp4")).status, location).toBe(502);
    }
    redirect("https://i.ytimg.com/vi/a.jpg", 307);
    expect((await ask(PATH + "/api/projects/p/upload", { method: "POST", body: "a file" })).status).toBe(502);
    redirect("https://i.ytimg.com/vi/a.jpg");
    expect((await ask(PATH + "/api/projects/p/upload", { method: "POST", body: "a file" })).status).toBe(502);
  });

  it("lets the browser keep a computer's pictures, and nothing else, until sign-out", async () => {
    const { ask, signIn, send } = await setup();
    await signIn();
    const kept = async (type: string, cache?: string, init: RequestInit & { status?: number } = {}) => {
      send.mockResolvedValueOnce(new Response("x", { status: init.status ?? 200, headers: { "content-type": type, ...(cache ? { "cache-control": cache } : {}) } }));
      return (await ask(PATH + "/api/thumbnails/t/images/i", init)).headers.get("cache-control");
    };
    expect(await kept("image/png", "private, max-age=86400")).toBe("private, max-age=86400");
    for (const [type, cache, init] of [
      ["image/png"], ["image/png", "public, max-age=86400"], ["image/png", "no-cache"], ["application/json", "private, max-age=86400"],
      ["image/png", "private, max-age=86400", { status: 404 }], ["image/png", "private, max-age=86400", { method: "POST" }],
    ] as [string, string?, (RequestInit & { status?: number })?][]) expect(await kept(type, cache, init)).toBe("private, no-store");
    expect((await ask("/api/account/sign-out", { method: "POST" })).headers.get("clear-site-data")).toBe('"cache"');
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

it("hands Edit's MCP server to the relay, without the browser's sign-in", async () => {
  const asked: Request[] = [];
  const env = { RELAY: { fetch: async (request: Request) => (asked.push(request), Response.json({ ok: true })) }, ASSETS: { fetch: async () => new Response("Edit") } } as unknown as Env;
  const ask = (path: string, init: RequestInit = {}) => handle(new Request(SITE + path, init), env);
  await ask("/mcp", { method: "POST", body: "{}", headers: { authorization: "Bearer bot", cookie: "__Host-edit_web=x", origin: "https://chatgpt.com" } });
  await ask("/.well-known/oauth-protected-resource/mcp");
  await ask("/files/00000000000000aa/ticket/clip.mp4", { headers: { range: "bytes=0-1" } });
  await ask("/webhook/abc", { method: "POST", body: "k" });
  expect(asked.map((one) => new URL(one.url).pathname)).toEqual(["/mcp", "/.well-known/oauth-protected-resource/mcp", "/files/00000000000000aa/ticket/clip.mp4", "/webhook/abc"]);
  expect([asked[0].method, asked[0].headers.get("authorization"), asked[0].headers.get("cookie")]).toEqual(["POST", "Bearer bot", null]);
  expect(await (await ask("/mcp-notes")).text()).toBe("Edit");
});
