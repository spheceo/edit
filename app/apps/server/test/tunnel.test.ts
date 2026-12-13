// This computer reached from afar (tunnel.ts, and the relay's devices.ts): each person's computers get tunnels of their
// own and nobody else's; the door lets in only the person signed in here; one Edit per computer and relay holds the
// tunnel, prod's before dev's before any other.
import { afterEach, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

import { Devices, labelOf, type DevicesEnv } from "../../relay/src/devices.ts";
import * as accounts from "../src/accounts.ts";
import { holder } from "../src/awake.ts";
import { linuxKind, linuxModel, macKind } from "../src/machine.ts";
import { door, holdLock, lockFile, rankOf, resetForTests, trustForTests } from "../src/tunnel.ts";

// The door test signs a person in; every file after this one in the same run must start signed out again.
afterEach(() => {
  resetForTests();
  accounts.resetForTests();
});

/** Cloudflare's API as the relay uses it, in memory: tunnels, their ingress, DNS records, and calls made. */
function fakeCloudflare() {
  const tunnels = new Map<string, { id: string; name: string; status: string; ingress: unknown; deleted: boolean }>();
  const dns = new Map<string, { id: string; name: string; content: string; proxied: boolean }>();
  const calls: string[] = [];
  let next = 1;
  const ok = (result: unknown) => Response.json({ success: true, result, errors: [] });
  const fail = (status: number, message: string) => Response.json({ success: false, result: null, errors: [{ code: 1, message }] }, { status });
  const fetcher = (async (input: string | URL | Request, init?: RequestInit) => {
    const url = new URL(String(input));
    const method = init?.method ?? "GET";
    const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
    const route = url.pathname.replace("/client/v4", "");
    calls.push(`${method} ${route.replace(/\/accounts\/[^/]+/u, "/accounts/A").replace(/\/zones\/[^/]+/u, "/zones/Z")}`);
    let found: RegExpExecArray | null;
    if (method === "GET" && /\/cfd_tunnel$/u.test(route)) return ok([...tunnels.values()].filter((one) => !one.deleted && one.name === url.searchParams.get("name")));
    if (method === "POST" && /\/cfd_tunnel$/u.test(route)) {
      const id = `tunnel-${next++}`;
      tunnels.set(id, { id, name: String(body.name), status: "inactive", ingress: null, deleted: false });
      return ok({ id, name: body.name });
    }
    if ((found = /\/cfd_tunnel\/([^/]+)\/configurations$/u.exec(route)) && method === "PUT") {
      tunnels.get(found[1]!)!.ingress = (body.config as { ingress: unknown }).ingress;
      return ok({});
    }
    if ((found = /\/cfd_tunnel\/([^/]+)\/token$/u.exec(route))) return tunnels.get(found[1]!)?.deleted === false ? ok(`token-of-${found[1]}`) : fail(404, "Tunnel not found");
    if ((found = /\/cfd_tunnel\/([^/]+)\/connections$/u.exec(route)) && method === "DELETE") return ok(null);
    if ((found = /\/cfd_tunnel\/([^/]+)$/u.exec(route))) {
      const one = tunnels.get(found[1]!);
      if (one === undefined || one.deleted) return fail(404, "Tunnel not found");
      if (method === "DELETE") {
        one.deleted = true;
        return ok(one);
      }
      return ok(one);
    }
    if (/\/dns_records$/u.test(route) && method === "GET") return ok([...dns.values()].filter((one) => one.name === url.searchParams.get("name")));
    if (/\/dns_records$/u.test(route) && method === "POST") {
      const id = `dns-${next++}`;
      dns.set(id, { id, name: String(body.name), content: String(body.content), proxied: body.proxied === true });
      return ok({ id });
    }
    if ((found = /\/dns_records\/([^/]+)$/u.exec(route))) {
      if (method === "DELETE") dns.delete(found[1]!);
      else dns.set(found[1]!, { id: found[1]!, name: String(body.name), content: String(body.content), proxied: body.proxied === true });
      return ok({ id: found[1] });
    }
    return fail(404, `no fake for ${method} ${route}`);
  }) as typeof fetch;
  return { tunnels, dns, calls, fetcher };
}

function memoryStorage() {
  const kept = new Map<string, unknown>();
  return {
    kept,
    get: async <T>(key: string) => kept.get(key) as T | undefined,
    put: async (key: string, value: unknown) => void kept.set(key, structuredClone(value)),
    delete: async (key: string) => kept.delete(key),
    list: async <T>({ prefix }: { prefix: string }) => new Map([...kept].filter(([key]) => key.startsWith(prefix))) as Map<string, T>,
  };
}

const ENV: DevicesEnv = { TUNNELS_API_TOKEN: "cf-token", R2_ACCOUNT_ID: "account", TUNNEL_PREFIX: "edit-test" };

function personDevices(cf: ReturnType<typeof fakeCloudflare>) {
  const storage = memoryStorage();
  let now = 1_000;
  const devices = new Devices({ storage }, ENV, cf.fetcher, () => now);
  const ask = async (sub: string, method: string, at: string, body?: unknown) => {
    const answer = await devices.fetch(new Request(`https://devices${at}`, { method, headers: { "x-edit-sub": sub }, ...(body === undefined ? {} : { body: JSON.stringify(body) }) }));
    return { status: answer.status, body: (await answer.json()) as Record<string, unknown> };
  };
  return { storage, devices, ask, tick: (ms: number) => (now += ms) };
}

test("a computer's first ask makes its tunnel, points it at the door and names it on spheceo.com; later asks reuse it", async () => {
  const cf = fakeCloudflare();
  const person = personDevices(cf);
  const first = await person.ask("sub-a", "POST", "/tunnel", { machine: "machine-0001", name: "Sphe's MacBook", port: 50123, persistent: false, build: "nightly-130" });
  expect(first.status).toBe(200);
  const label = await labelOf("edit-test", "sub-a", "machine-0001");
  expect(first.body).toEqual({ hostname: `${label}.spheceo.com`, token: "token-of-tunnel-1" });
  const tunnel = cf.tunnels.get("tunnel-1")!;
  expect(tunnel.name).toBe(label);
  expect(tunnel.ingress).toEqual([{ hostname: `${label}.spheceo.com`, service: "http://127.0.0.1:50123", originRequest: {} }, { service: "http_status:404" }]);
  expect([...cf.dns.values()]).toEqual([{ id: "dns-2", name: `${label}.spheceo.com`, content: "tunnel-1.cfargotunnel.com", proxied: true }]);

  // Started again on the same door: no new tunnel, no change at Cloudflare, only its token.
  cf.calls.length = 0;
  const again = await person.ask("sub-a", "POST", "/tunnel", { machine: "machine-0001", name: "Sphe's MacBook", port: 50123, persistent: true });
  expect(again.body.hostname).toBe(first.body.hostname);
  expect(cf.calls).toEqual(["GET /accounts/A/cfd_tunnel/tunnel-1/token"]);
  // A new door's port: the ingress follows it.
  await person.ask("sub-a", "POST", "/tunnel", { machine: "machine-0001", name: "Sphe's MacBook", port: 50999, persistent: true });
  expect((tunnel.ingress as { service: string }[])[0]!.service).toBe("http://127.0.0.1:50999");
  expect(cf.tunnels.size).toBe(1);
});

test("each computer of a person gets its own tunnel, a lost record finds its tunnel by name, and two people's never meet", async () => {
  const cf = fakeCloudflare();
  const person = personDevices(cf);
  for (const machine of ["machine-0001", "machine-0002", "machine-0003"]) await person.ask("sub-a", "POST", "/tunnel", { machine, name: machine, port: 4000 });
  expect(cf.tunnels.size).toBe(3);
  // The object's storage lost (or an answer lost on the way back): the tunnel is found by its name, not made twice.
  const lost = personDevices(cf);
  await lost.ask("sub-a", "POST", "/tunnel", { machine: "machine-0001", name: "again", port: 4000 });
  expect(cf.tunnels.size).toBe(3);
  // Another person on the same computer: a tunnel and hostname of their own.
  const other = personDevices(cf);
  const theirs = await other.ask("sub-b", "POST", "/tunnel", { machine: "machine-0001", name: "machine-0001", port: 4000 });
  expect(cf.tunnels.size).toBe(4);
  expect(theirs.body.hostname).not.toBe((await person.ask("sub-a", "POST", "/tunnel", { machine: "machine-0001", name: "x", port: 4000 })).body.hostname);
  expect(await labelOf("edit", "sub-a", "machine-0001")).not.toBe(await labelOf("edit-dev", "sub-a", "machine-0001"));
});

test("the phone's list says which computers answer, which stay on, and forgetting one deletes its tunnel and name", async () => {
  const cf = fakeCloudflare();
  const person = personDevices(cf);
  await person.ask("sub-a", "POST", "/tunnel", { machine: "machine-desk", name: "Desk", port: 4000, persistent: true });
  person.tick(1_000);
  await person.ask("sub-a", "POST", "/tunnel", { machine: "machine-laptop", name: "Laptop", port: 4000, persistent: false });
  cf.tunnels.get("tunnel-1")!.status = "healthy";
  Object.assign(cf.tunnels.get("tunnel-3")!, { status: "down", conns_inactive_at: "2026-12-09T10:00:00Z" });
  const listed = (await person.ask("sub-a", "GET", "/list")).body.devices as Record<string, unknown>[];
  expect(listed.map((one) => [one.name, one.online, one.persistent, one.offlineSince])).toEqual([
    ["Desk", true, true, null],
    ["Laptop", false, false, Date.parse("2026-12-09T10:00:00Z")],
  ]);
  expect(listed.every((one) => !("token" in one) && !("tunnel" in one))).toBe(true);

  const forgotten = await person.ask("sub-a", "DELETE", "/forget?machine=machine-laptop");
  expect(forgotten.status).toBe(200);
  expect(cf.tunnels.get("tunnel-3")!.deleted).toBe(true);
  expect([...cf.dns.values()].map((one) => one.content)).toEqual(["tunnel-1.cfargotunnel.com"]);
  expect(((await person.ask("sub-a", "GET", "/list")).body.devices as unknown[]).length).toBe(1);
  expect((await person.ask("sub-a", "DELETE", "/forget?machine=machine-laptop")).status).toBe(404);
});

test("each computer says what it is, kept for when it's offline: an ask without it (an older Edit) keeps what was said, and a made-up kind isn't taken", async () => {
  const person = personDevices(fakeCloudflare());
  await person.ask("sub-a", "POST", "/tunnel", { machine: "machine-air", name: "Air", port: 4000, kind: "laptop", model: "MacBookAir10,1" });
  person.tick(1_000);
  await person.ask("sub-a", "POST", "/tunnel", { machine: "machine-old", name: "Old", port: 4000 });
  const kinds = async () => ((await person.ask("sub-a", "GET", "/list")).body.devices as Record<string, unknown>[]).map((one) => [one.name, one.kind, one.model]);
  expect(await kinds()).toEqual(expect.arrayContaining([["Air", "laptop", "MacBookAir10,1"], ["Old", null, null]]));
  person.tick(1_000);
  await person.ask("sub-a", "POST", "/tunnel", { machine: "machine-air", name: "Air", port: 4000 });
  await person.ask("sub-a", "POST", "/tunnel", { machine: "machine-old", name: "Old", port: 4000, kind: "toaster", model: "  " });
  expect(await kinds()).toEqual(expect.arrayContaining([["Air", "laptop", "MacBookAir10,1"], ["Old", null, null]]));
});

test("what a computer is: a MacBook or a Mac with a battery a laptop; Linux by its chassis, a virtual or screenless one a server", () => {
  expect(macKind("MacBookPro18,3", null)).toBe("laptop");
  // Apple Silicon since the M2 names laptops and desktops alike: the battery tells.
  expect(macKind("Mac14,2", true)).toBe("laptop");
  expect(macKind("Mac14,3", false)).toBe("desktop");
  expect(macKind("Macmini9,1", null)).toBe("desktop");
  expect(macKind(null, null)).toBeNull();
  expect(linuxKind(10, false, true)).toBe("laptop");
  expect(linuxKind(3, false, true)).toBe("desktop");
  expect(linuxKind(23, false, true)).toBe("server");
  expect(linuxKind(1, true, true)).toBe("server");
  expect(linuxKind(3, false, false)).toBe("server");
  expect(linuxKind(null, false, null)).toBeNull();
  expect(linuxModel("MS-7C91")).toBe("MS-7C91");
  expect(linuxModel("To Be Filled By O.E.M.")).toBeNull();
  expect(linuxModel("System Product Name")).toBeNull();
});

test("a computer's ask is checked: its id and the door's port", async () => {
  const person = personDevices(fakeCloudflare());
  expect((await person.ask("sub-a", "POST", "/tunnel", { machine: "no", port: 4000 })).status).toBe(400);
  expect((await person.ask("sub-a", "POST", "/tunnel", { machine: "machine-0001", port: 70000 })).status).toBe(400);
  expect((await person.ask("", "GET", "/list")).status).toBe(400);
});

test("the door lets in only the person signed in here: no token, a bad one or someone else's is refused", async () => {
  accounts.signedInForTests(["use"]);
  const knock = (headers: Record<string, string>, at = "/api/projects", method = "GET") => door(new Request(`http://127.0.0.1:1${at}`, { method, headers }));
  expect((await knock({}))!.status).toBe(401);
  expect((await knock({ authorization: "Bearer not.a.token" }))!.status).toBe(401);
  trustForTests("someone-elses", "person-other");
  expect((await knock({ authorization: "Bearer someone-elses" }))!.status).toBe(403);
  trustForTests("mine", "person-test");
  // Let in: answered by the server's own routes.
  expect(await knock({ authorization: "Bearer mine" })).toBeNull();
  const hello = (await knock({ authorization: "Bearer mine" }, "/remote/hello"))!;
  expect(hello.status).toBe(200);
  const said = (await hello.json()) as { person: string; kind: unknown; model: unknown };
  expect(said.person).toBe("test@example.com");
  // What this computer is, for the phone's icon: one of the three, or null when it can't tell.
  expect([null, "laptop", "desktop", "server"] as unknown[]).toContain(said.kind);
  expect("model" in said).toBe(true);

  // A web view's session: made with the token, then its cookie alone lets it in; a made-up one doesn't.
  const made = (await knock({ authorization: "Bearer mine" }, "/remote/session", "POST"))!;
  const cookie = made.headers.get("set-cookie") ?? "";
  expect(cookie).toContain("HttpOnly");
  expect(cookie).toContain("Secure");
  const session = cookie.split(";")[0]!;
  expect(await knock({ cookie: session })).toBeNull();
  expect((await knock({ cookie: "edit_remote=made-up" }))!.status).toBe(401);
  // A session can't make another.
  expect((await knock({ cookie: session }, "/remote/session", "POST"))!.status).toBe(401);
  // A non-admin owner cannot hit admin-only endpoints.
  expect((await knock({ authorization: "Bearer mine" }, "/remote/diagnostics"))!.status).toBe(403);
  expect((await knock({ authorization: "Bearer mine" }, "/remote/admin", "POST"))!.status).toBe(403);
  // An admin on another account can reach this computer through the tunnel (both API routes and /remote/*).
  trustForTests("admin-tok", "person-admin", true);
  expect(await knock({ authorization: "Bearer admin-tok" })).toBeNull();
  expect((await knock({ authorization: "Bearer admin-tok" }, "/remote/hello"))!.status).toBe(200);
});

test("one Edit per computer and relay holds the tunnel: prod's before dev's before any other, and a gone holder's is taken", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "edit-tunnel-lock-"));
  const file = path.join(dir, "lock.json");
  const home = os.homedir();
  expect(rankOf(path.join(home, ".edit"), path.join(home, ".edit"))).toBe(2);
  expect(rankOf(path.join(home, ".edit-dev"), path.join(home, ".edit"))).toBe(1);
  expect(rankOf(path.join(home, ".edit-trials"), path.join(home, ".edit"))).toBe(0);
  const living = new Set([101, 102]);
  const alive = (pid: number) => living.has(pid);
  // A trial server's (rank 0) first, then dev's comes: dev takes it, and the trial's can't take it back.
  expect(holdLock(path.join(home, ".edit-trials"), file, 101, alive)).toBe(true);
  expect(holdLock(path.join(home, ".edit-dev"), file, 102, alive)).toBe(true);
  expect(holdLock(path.join(home, ".edit-trials"), file, 101, alive)).toBe(false);
  // Another dev server (same rank) waits for the one holding it, until it's gone.
  expect(holdLock(path.join(home, ".edit-dev"), file, 103, alive)).toBe(false);
  living.delete(102);
  expect(holdLock(path.join(home, ".edit-dev"), file, 103, alive)).toBe(true);
  // Dev and prod lock apart: each relay its own file.
  expect(lockFile("https://edit-relay.example", "/u")).not.toBe(lockFile("https://edit-relay-dev.example", "/u"));
  fs.rmSync(dir, { recursive: true, force: true });
});

test("host mode keeps a Mac awake on power only, and work keeps it awake on battery too", () => {
  expect(holder("x", "work", "darwin")?.slice(0, 3)).toEqual(["/usr/bin/caffeinate", "-i", "-s"]);
  expect(holder("x", "reachable", "darwin")?.slice(0, 3)).toEqual(["/usr/bin/caffeinate", "-s", "-w"]);
  expect(holder("x", "reachable", "linux", true)?.[1]).toBe("--what=idle");
  expect(holder("x", "work", "linux", false)).toBeNull();
});
