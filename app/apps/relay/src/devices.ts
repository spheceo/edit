// Each person's computers, reachable from anywhere (Sphe, Dec 9: sign in on the phone "and instantly be able to access
// your devices"). Every Edit signed in on a computer holds a Cloudflare named tunnel of its own, one per person and
// computer, made here on its first ask and kept: a hostname on spheceo.com whose requests come down the tunnel to that
// Edit's remote door (the server's tunnel.ts), which lets in the same person's accounts token. Nobody sees
// another's computers: a person's tunnels are kept under their own `Devices` object, and each tunnel's name and
// hostname hash their account id with the computer's.
//
//   POST   /v1/devices/tunnel    from Edit: {machine, name, port, persistent, build, guards?, kind?, model?}
//                                → {hostname, token}  (made the first time; the ingress pointed at `port` each time)
//   GET    /v1/devices           from the phone: {devices: [{machine, name, hostname, persistent, online, build,
//                                kind, model, seenAt, offlineSince}]}, `online` as Cloudflare sees the tunnel (null:
//                                unknown now)
//   GET    /v1/devices/all       for an admin: everyone's. One that isn't their own comes without its hostname, machine
//                                id and account id, unless its owner lets admins reach it (see `forAdmin`)
//   DELETE /v1/devices/<machine> forget a computer: its tunnel and hostname deleted (it asks again as Edit starts there)
//
// `kind` ("laptop" | "desktop" | "server") and `model` ("MacBookAir10,1") are what the computer says it is (the
// server's machine.ts), kept so an offline one keeps its icon on the phone; null when it never said (a build before
// Dec 9, or one that couldn't tell), and an ask without them keeps what was said before.
//
// `persistent` is the computer's host mode (Edit runs from login, its window closed or not): a computer offline that
// isn't persistent went when its window closed, one that is is asleep, off or without a network. The token runs
// `cloudflared` there; it never leaves that Edit, which keeps it in memory only.
//
// "Let admins access my computers" (accounts' src/support.ts, Dec 23) is checked by the computer itself, at its door
// (the server's support.ts). A build from before that check still lets any admin in, so its address is what's kept from
// them here: an ask says `guards: true` when its door checks, and the list of everyone's gives an admin somebody else's
// address only when that computer guards and the accounts site says its owner allows it. The hostname itself can't
// be changed to an unguessable one yet: builds before then list their own person's computers only by the hash above.
//
// Dev and prod never share a tunnel: each relay names its own (TUNNEL_PREFIX, "edit" or "edit-dev"). Needs
// TUNNELS_API_TOKEN (Account · Cloudflare Tunnel · Edit, Zone · DNS · Edit on spheceo.com) and R2_ACCOUNT_ID (the
// account the tunnels are in); without them every route answers 503.

import { allow, burstKey, issuer, type AuthEnv } from "./auth";
import { json } from "./http";

const ZONE = { id: "8421eedfb2157133b28d59871fc8428b", name: "spheceo.com" };
const API = "https://api.cloudflare.com/client/v4";
const MACHINE = /^[A-Za-z0-9_-]{8,64}$/;
/** How long Cloudflare's word on a tunnel is kept for the phone's list. */
const STATUS_MS = 10_000;

interface Namespace {
  idFromName(name: string): unknown;
  get(id: unknown): { fetch(request: Request): Promise<Response> };
}

interface Limiter {
  limit(options: { key: string }): Promise<{ success: boolean }>;
}

export interface DevicesEnv extends AuthEnv {
  /** Cloudflare's API for the tunnels and their DNS records. */
  TUNNELS_API_TOKEN?: string;
  /** The Cloudflare account (the same as R2's). */
  R2_ACCOUNT_ID?: string;
  /** What this relay's tunnels and hostnames start with: "edit" (prod), "edit-dev". */
  TUNNEL_PREFIX?: string;
  /** One `Devices` object per person (by their account id). */
  DEVICES?: Namespace;
  CLOUD_BURST?: Limiter;
}

export type Kind = "laptop" | "desktop" | "server";
const KINDS: readonly string[] = ["laptop", "desktop", "server"];

/** A computer as its person's `Devices` keeps it. */
export interface Device {
  machine: string;
  name: string;
  tunnel: string;
  hostname: string;
  port: number;
  persistent: boolean;
  build: string | null;
  kind?: Kind | null;
  model?: string | null;
  /** When its Edit last asked for the tunnel (it does as it starts, and when host mode changes). */
  seenAt: number;
  createdAt: number;
  /** Its door checks whether its owner lets an admin in. */
  guards?: boolean;
  sub?: string;
  email?: string | null;
}

/** A computer as the phone is told of it. */
export interface Listed {
  machine: string;
  name: string;
  hostname: string;
  persistent: boolean;
  build: string | null;
  kind: Kind | null;
  model: string | null;
  online: boolean | null;
  seenAt: number;
  offlineSince: number | null;
  guards?: boolean;
  /** Present in GET /v1/devices/all for admins. */
  sub?: string;
  email?: string | null;
}

/** Whether the admin asking may reach a computer: "off" (its owner doesn't allow it), "old" (its Edit is from before it could check), "unknown" (the accounts site couldn't be asked). */
export type Reach = "own" | "on" | "off" | "old" | "unknown";

/** A computer in the list of everyone's: one the admin can't reach has no address, and nothing its address is made from. */
export type ForAdmin = Pick<Listed, "name" | "build" | "kind" | "model" | "online" | "persistent" | "email"> & Partial<Listed> & { support: Reach };

/** Everyone's computers as one admin is told of them. `allowed`: who lets admins in, by account id (null: couldn't be read, so nobody does). */
export function forAdmin(rows: Listed[], admin: string, allowed: Record<string, unknown> | null): ForAdmin[] {
  return rows.map((row): ForAdmin => {
    if (row.sub === admin) return { ...row, support: "own" };
    const { name, build, kind, model, online, persistent, email } = row;
    const support: Reach = allowed === null ? "unknown" : row.sub === undefined || !Object.hasOwn(allowed, row.sub) || allowed[row.sub] !== true ? "off" : row.guards === true ? "on" : "old";
    if (support !== "on") return { name, build, kind, model, online, persistent, email, support };
    return { name, build, kind, model, online, persistent, email, machine: row.machine, hostname: row.hostname, support };
  });
}

/** Who lets admins reach their computers, from the accounts site as the admin asking; null when it couldn't be read. */
async function whoAllows(request: Request, env: DevicesEnv): Promise<Record<string, unknown> | null> {
  try {
    const answer = await fetch(`${issuer(env)}/app/support`, { headers: { authorization: request.headers.get("authorization") ?? "" }, signal: AbortSignal.timeout(8_000), redirect: "manual" });
    const people = answer.ok ? ((await answer.json()) as { people?: unknown }).people : null;
    return typeof people === "object" && people !== null && !Array.isArray(people) ? (people as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

export async function devicesRoute(request: Request, url: URL, env: DevicesEnv): Promise<Response> {
  const route = url.pathname.slice("/v1/".length);
  const found = await allow(request, env, "use", route);
  if (found instanceof Response) return found;
  if (found.kind !== "person") return json(401, { error: "Sign in to Edit." });
  if (env.DEVICES === undefined || cloudflareOf(env) === null) return json(503, { error: "Reaching computers from afar isn't set up on this relay yet." });
  if (env.CLOUD_BURST !== undefined && !(await env.CLOUD_BURST.limit({ key: `devices:${burstKey(request, found)}` })).success) return json(429, { error: "Too many requests at once; try again in a minute." });
  const headers = {
    "x-edit-sub": found.sub,
    ...(found.email ? { "x-edit-email": found.email } : {}),
    "content-type": "application/json",
  };
  if (url.pathname === "/v1/devices/all") {
    if (request.method !== "GET") return json(405, { error: "GET /v1/devices/all" });
    if (!found.admin) return json(403, { error: "Admins only." });
    const team = env.DEVICES.get(env.DEVICES.idFromName("__team__"));
    const [answer, allowed] = await Promise.all([team.fetch(new Request("https://devices/list", { headers })), whoAllows(request, env)]);
    if (!answer.ok) return answer;
    return json(200, { devices: forAdmin(((await answer.json()) as { devices: Listed[] }).devices, found.sub, allowed) });
  }
  const person = env.DEVICES.get(env.DEVICES.idFromName(found.sub));
  if (url.pathname === "/v1/devices/tunnel") {
    if (request.method !== "POST") return json(405, { error: "POST JSON to /v1/devices/tunnel" });
    let body: unknown;
    try {
      body = await request.json();
    } catch {
      return json(400, { error: "Send a JSON object." });
    }
    return person.fetch(new Request("https://devices/tunnel", { method: "POST", headers, body: JSON.stringify(body) }));
  }
  if (url.pathname === "/v1/devices") {
    if (request.method !== "GET") return json(405, { error: "GET /v1/devices" });
    return person.fetch(new Request("https://devices/list", { headers }));
  }
  const machine = url.pathname.slice("/v1/devices/".length);
  if (url.pathname.startsWith("/v1/devices/") && MACHINE.test(machine)) {
    if (request.method !== "DELETE") return json(405, { error: "DELETE /v1/devices/<machine>" });
    return person.fetch(new Request(`https://devices/forget?machine=${machine}`, { method: "DELETE", headers }));
  }
  return json(404, { error: "not found" });
}

// ---- Cloudflare's API ----------

export interface Cloudflare {
  account: string;
  token: string;
  prefix: string;
  fetch: typeof fetch;
}

/** Workers' own fetch, called as a plain function: kept as `cf.fetch` and called as a method, it throws "Illegal invocation". */
const workersFetch = ((input: string | URL | Request, init?: RequestInit) => fetch(input, init)) as typeof fetch;

export function cloudflareOf(env: DevicesEnv, fetcher: typeof fetch = workersFetch): Cloudflare | null {
  if (!env.TUNNELS_API_TOKEN || !env.R2_ACCOUNT_ID) return null;
  return { account: env.R2_ACCOUNT_ID, token: env.TUNNELS_API_TOKEN, prefix: env.TUNNEL_PREFIX || "edit", fetch: fetcher };
}

class CloudflareError extends Error {
  constructor(
    message: string,
    readonly codes: number[],
  ) {
    super(message);
  }
}

async function call<T>(cf: Cloudflare, method: string, path: string, body?: unknown): Promise<T> {
  const response = await cf.fetch(`${API}${path}`, {
    method,
    headers: { authorization: `Bearer ${cf.token}`, ...(body === undefined ? {} : { "content-type": "application/json" }) },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
  let parsed: { success?: boolean; result?: unknown; errors?: { code?: number; message?: string }[] };
  try {
    parsed = (await response.json()) as typeof parsed;
  } catch {
    throw new CloudflareError(`Cloudflare answered ${response.status} to ${method} ${path.replace(/\/accounts\/[^/]+/u, "/accounts/…")}`, []);
  }
  if (!response.ok || parsed.success !== true) {
    const errors = parsed.errors ?? [];
    throw new CloudflareError(`Cloudflare: ${errors.map((one) => one.message).join("; ") || `HTTP ${response.status}`}`, errors.map((one) => one.code ?? 0));
  }
  return parsed.result as T;
}

/** The tunnel's name and its hostname's first label, the same for one person on one computer, and only them. */
export async function labelOf(prefix: string, sub: string, machine: string): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(`${prefix}:${sub}:${machine}`)));
  return `${prefix}-${[...digest.slice(0, 8)].map((byte) => byte.toString(16).padStart(2, "0")).join("")}`;
}

interface TunnelRow {
  id: string;
  name: string;
  status?: string;
  conns_inactive_at?: string | null;
}

async function tunnelNamed(cf: Cloudflare, name: string): Promise<TunnelRow | null> {
  const rows = await call<TunnelRow[]>(cf, "GET", `/accounts/${cf.account}/cfd_tunnel?name=${encodeURIComponent(name)}&is_deleted=false`);
  return rows.find((row) => row.name === name) ?? null;
}

/** The person's tunnel for the computer: found by its name, or made (a lost answer to an earlier make is found, not made twice). */
async function tunnelFor(cf: Cloudflare, name: string): Promise<string> {
  const found = await tunnelNamed(cf, name);
  if (found !== null) return found.id;
  const secret = new Uint8Array(32);
  crypto.getRandomValues(secret);
  try {
    const made = await call<TunnelRow>(cf, "POST", `/accounts/${cf.account}/cfd_tunnel`, { name, config_src: "cloudflare", tunnel_secret: btoa(String.fromCharCode(...secret)) });
    return made.id;
  } catch (error) {
    const again = await tunnelNamed(cf, name);
    if (again !== null) return again.id;
    throw error;
  }
}

/** Requests for `hostname` go to the remote door on `port`; anything else the tunnel is asked answers 404. */
async function pointAt(cf: Cloudflare, tunnel: string, hostname: string, port: number): Promise<void> {
  await call(cf, "PUT", `/accounts/${cf.account}/cfd_tunnel/${tunnel}/configurations`, {
    config: { ingress: [{ hostname, service: `http://127.0.0.1:${port}`, originRequest: {} }, { service: "http_status:404" }] },
  });
}

interface DnsRow {
  id: string;
  content: string;
  proxied?: boolean;
}

async function dnsFor(cf: Cloudflare, hostname: string, tunnel: string): Promise<void> {
  const target = `${tunnel}.cfargotunnel.com`;
  const rows = await call<DnsRow[]>(cf, "GET", `/zones/${ZONE.id}/dns_records?type=CNAME&name=${encodeURIComponent(hostname)}`);
  const row = rows[0];
  if (row !== undefined && row.content === target && row.proxied === true) return;
  const record = { type: "CNAME", name: hostname, content: target, proxied: true, comment: "Edit: a computer reached from afar (relay devices.ts)" };
  if (row !== undefined) await call(cf, "PATCH", `/zones/${ZONE.id}/dns_records/${row.id}`, record);
  else await call(cf, "POST", `/zones/${ZONE.id}/dns_records`, record);
}

async function forgetTunnel(cf: Cloudflare, tunnel: string, hostname: string): Promise<void> {
  const rows = await call<DnsRow[]>(cf, "GET", `/zones/${ZONE.id}/dns_records?type=CNAME&name=${encodeURIComponent(hostname)}`);
  for (const row of rows) await call(cf, "DELETE", `/zones/${ZONE.id}/dns_records/${row.id}`);
  // A tunnel with connectors on it isn't deleted: they're let go first (a running Edit asks again and gets a new one).
  await call(cf, "DELETE", `/accounts/${cf.account}/cfd_tunnel/${tunnel}/connections`).catch(() => undefined);
  await call(cf, "DELETE", `/accounts/${cf.account}/cfd_tunnel/${tunnel}`).catch((error: unknown) => {
    // Gone already: what forgetting wanted.
    if (!(error instanceof CloudflareError && /not found|does not exist/iu.test(error.message))) throw error;
  });
}

// ---- One person's computers ----------

interface Storage {
  get<T>(key: string): Promise<T | undefined>;
  put(key: string, value: unknown): Promise<void>;
  delete(key: string): Promise<boolean>;
  list<T>(options: { prefix: string }): Promise<Map<string, T>>;
}

const KEY = "device:";

function text(value: unknown, most: number): string | null {
  return typeof value === "string" && value.trim() !== "" ? value.trim().slice(0, most) : null;
}

export class Devices {
  /** One make or change at a time per computer (two Edits starting at once ask together). */
  private queue = new Map<string, Promise<unknown>>();
  private statuses = new Map<string, { at: number; row: TunnelRow | null }>();

  constructor(
    private state: { storage: Storage },
    private env: DevicesEnv,
    private fetcher: typeof fetch = workersFetch,
    private now: () => number = Date.now,
  ) {}

  async fetch(request: Request): Promise<Response> {
    const sub = request.headers.get("x-edit-sub") ?? "";
    const cf = cloudflareOf(this.env, this.fetcher);
    if (sub === "" || cf === null) return json(400, { error: "Through the relay's /v1/devices only." });
    const url = new URL(request.url);
    try {
      if (url.pathname === "/tunnel" && request.method === "POST") return await this.tunnel(cf, sub, request.headers.get("x-edit-email"), (await request.json()) as Record<string, unknown>);
      if (url.pathname === "/list") return json(200, { devices: await this.list(cf) });
      if (url.pathname === "/forget" && request.method === "DELETE") return await this.forget(cf, sub, url.searchParams.get("machine") ?? "");
      if (url.pathname === "/index-put" && request.method === "POST") {
        const device = (await request.json()) as Device;
        await this.state.storage.put(`${KEY}${device.sub ?? sub}:${device.machine}`, device);
        return json(200, { ok: true });
      }
      if (url.pathname === "/index-del" && request.method === "DELETE") {
        const target = url.searchParams.get("key") ?? "";
        if (target !== "") await this.state.storage.delete(`${KEY}${target}`);
        return json(200, { ok: true });
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      console.error(`devices: ${message}`);
      return json(502, { error: message });
    }
    return json(404, { error: "not found" });
  }

  private async tunnel(cf: Cloudflare, sub: string, email: string | null, body: Record<string, unknown>): Promise<Response> {
    const machine = typeof body.machine === "string" && MACHINE.test(body.machine) ? body.machine : null;
    const port = typeof body.port === "number" && Number.isInteger(body.port) && body.port > 0 && body.port < 65536 ? body.port : null;
    if (machine === null) return json(400, { error: "machine is 8 to 64 letters, digits, - or _." });
    if (port === null) return json(400, { error: "port is the remote door's port on the computer." });
    return this.serial(machine, async () => {
      const kept = (await this.state.storage.get<Device>(KEY + machine)) ?? null;
      const label = await labelOf(cf.prefix, sub, machine);
      const hostname = `${label}.${ZONE.name}`;
      const tunnel = kept?.tunnel ?? (await tunnelFor(cf, label));
      if (kept === null || kept.port !== port || kept.hostname !== hostname) {
        await pointAt(cf, tunnel, hostname, port);
        await dnsFor(cf, hostname, tunnel);
      }
      let token: string;
      try {
        token = await call<string>(cf, "GET", `/accounts/${cf.account}/cfd_tunnel/${tunnel}/token`);
      } catch (error) {
        // The kept tunnel was deleted at Cloudflare (by hand, say): made again from scratch on the next ask.
        if (kept !== null) await this.state.storage.delete(KEY + machine);
        throw error;
      }
      const now = this.now();
      const device: Device = {
        machine,
        name: text(body.name, 80) ?? kept?.name ?? machine,
        tunnel,
        hostname,
        port,
        persistent: body.persistent === true,
        build: text(body.build, 40) ?? kept?.build ?? null,
        kind: typeof body.kind === "string" && KINDS.includes(body.kind) ? (body.kind as Kind) : (kept?.kind ?? null),
        model: text(body.model, 80) ?? kept?.model ?? null,
        seenAt: now,
        createdAt: kept?.createdAt ?? now,
        guards: body.guards === true,
        sub,
        email: email ?? kept?.email ?? null,
      };
      await this.state.storage.put(KEY + machine, device);
      this.statuses.delete(tunnel);
      if (this.env.DEVICES !== undefined) {
        await this.env.DEVICES.get(this.env.DEVICES.idFromName("__team__"))
          .fetch(new Request("https://devices/index-put", { method: "POST", headers: { "x-edit-sub": sub, "content-type": "application/json" }, body: JSON.stringify(device) }))
          .catch(() => undefined);
      }
      return json(200, { hostname, token });
    });
  }

  private async list(cf: Cloudflare): Promise<Listed[]> {
    const kept = [...(await this.state.storage.list<Device>({ prefix: KEY })).values()];
    const seen = await Promise.all(kept.map((device) => this.statusOf(cf, device.tunnel)));
    return kept
      .map((device, at): Listed => {
        const row = seen[at];
        const online = row === undefined ? null : row === null ? false : row.status === "healthy" || row.status === "degraded";
        const inactive = row?.conns_inactive_at ? Date.parse(row.conns_inactive_at) : NaN;
        return {
          machine: device.machine,
          name: device.name,
          hostname: device.hostname,
          persistent: device.persistent,
          build: device.build,
          kind: device.kind ?? null,
          model: device.model ?? null,
          online,
          seenAt: device.seenAt,
          offlineSince: online === false && Number.isFinite(inactive) ? inactive : null,
          guards: device.guards === true,
          ...(device.sub ? { sub: device.sub } : {}),
          ...(device.email !== undefined ? { email: device.email } : {}),
        };
      })
      .sort((a, b) => Number(b.online === true) - Number(a.online === true) || b.seenAt - a.seenAt);
  }

  /** Cloudflare's word on a tunnel (null: it's gone there), or undefined when it couldn't be asked. */
  private async statusOf(cf: Cloudflare, tunnel: string): Promise<TunnelRow | null | undefined> {
    const cached = this.statuses.get(tunnel);
    if (cached !== undefined && this.now() - cached.at < STATUS_MS) return cached.row;
    try {
      const row = await call<TunnelRow>(cf, "GET", `/accounts/${cf.account}/cfd_tunnel/${tunnel}`).catch((error: unknown) => {
        if (error instanceof CloudflareError && /not found|does not exist/iu.test(error.message)) return null;
        throw error;
      });
      this.statuses.set(tunnel, { at: this.now(), row });
      return row;
    } catch (error) {
      console.error(`devices: reading tunnel ${tunnel}: ${error instanceof Error ? error.message : String(error)}`);
      return undefined;
    }
  }

  private async forget(cf: Cloudflare, sub: string, machine: string): Promise<Response> {
    if (!MACHINE.test(machine)) return json(400, { error: "machine is 8 to 64 letters, digits, - or _." });
    return this.serial(machine, async () => {
      const kept = await this.state.storage.get<Device>(KEY + machine);
      if (kept === undefined) return json(404, { error: "No such computer." });
      await forgetTunnel(cf, kept.tunnel, kept.hostname);
      await this.state.storage.delete(KEY + machine);
      this.statuses.delete(kept.tunnel);
      if (this.env.DEVICES !== undefined) {
        await this.env.DEVICES.get(this.env.DEVICES.idFromName("__team__"))
          .fetch(new Request(`https://devices/index-del?key=${encodeURIComponent(`${sub}:${machine}`)}`, { method: "DELETE", headers: { "x-edit-sub": sub } }))
          .catch(() => undefined);
      }
      return json(200, { forgotten: machine });
    });
  }

  private serial<T>(machine: string, work: () => Promise<T>): Promise<T> {
    const before = this.queue.get(machine) ?? Promise.resolve();
    const next = before.catch(() => undefined).then(work);
    this.queue.set(machine, next);
    void next.finally(() => {
      if (this.queue.get(machine) === next) this.queue.delete(machine);
    }).catch(() => undefined);
    return next;
  }
}
