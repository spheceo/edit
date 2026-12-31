// The website signs in as an Edit client: with Google through Accounts (authorization code + PKCE,
// back at /auth/callback), or with a code approved on another device. Only an opaque, host-only
// cookie reaches the browser. One object serializes code polls and rotating refresh tokens per
// browser. The object authorizes a destination but never handles a media body.

import { decodeJwt } from "jose";

import { labelOf, type Listed } from "../../relay/src/devices";

const ISSUER = "https://accounts.spheceo.com";
const RELAY = "https://edit-relay.sphe-g-personal.workers.dev";
const CALLBACK = "https://edit.spheceo.com/auth/callback";
const AWAY_MS = 10 * 60_000;
const DEVICE_GRANT = "urn:ietf:params:oauth:grant-type:device_code";
export const SESSION_SECONDS = 30 * 24 * 60 * 60;
export const MACHINE = /^[a-zA-Z0-9_-]{8,64}$/;

export interface Service {
  fetch(request: Request): Promise<Response>;
}

interface Services {
  ACCOUNTS: Service;
  RELAY: Service;
}

export interface State {
  storage: {
    get<T>(key: string): Promise<T | undefined>;
    put(key: string, value: unknown): Promise<void>;
    deleteAll(): Promise<void>;
    setAlarm(at: number): Promise<void>;
    deleteAlarm(): Promise<void>;
  };
  blockConcurrencyWhile<T>(callback: () => Promise<T>): Promise<T>;
}

interface Code {
  device: string;
  user: string;
  complete: string | null;
  interval: number;
  next: number;
  until: number;
}

// Off at Google: what must come back with it, and the page they were on.
interface Away {
  state: string;
  verifier: string;
  back: string;
  until: number;
}

// A Google sign-in that didn't work, said on the sign-in screen.
interface Refused {
  problem: string;
  until: number;
}

interface Signed {
  access: string;
  refresh: string;
  expires: number;
  until: number;
  person: { sub: string; email: string; name: string; image: string | null };
  perms: string[];
  admin: boolean;
}

type Session = Code | Away | Refused | Signed;

// The scene's sandbox has no cookie on its asset requests. Its random ticket is only
// good for one effect folder, through this login's current directory and credentials.
interface Effect {
  machine: string;
  folder: string;
}

export function json(data: unknown, status = 200): Response {
  return Response.json(data, { status, headers: { "cache-control": "private, no-store", "x-content-type-options": "nosniff" } });
}

const base64url = (bytes: Uint8Array) => btoa(String.fromCharCode(...bytes)).replace(/\+/gu, "-").replace(/\//gu, "_").replace(/=+$/u, "");
const random = () => base64url(crypto.getRandomValues(new Uint8Array(32)));

/** Only ever a page of this site, however it's written. */
function pageHere(back: unknown): string {
  try {
    const url = new URL(typeof back === "string" ? back : "/", CALLBACK);
    if (url.origin === new URL(CALLBACK).origin && !/^\/(?:api|auth)(?:\/|$)/u.test(url.pathname)) return url.pathname + url.search;
  } catch {
    // Not an address.
  }
  return "/";
}

export function account(session?: Session, problem: string | null = null) {
  const signed = session && "access" in session ? session : null;
  const code = session && "user" in session ? session : null;
  return json({
    hosted: true, accounts: ISSUER, required: true, available: true,
    signed_in: signed !== null, signing_in: code !== null,
    person: signed?.person ?? null, perms: signed?.perms ?? [], admin: signed?.admin ?? false,
    problem: session && "problem" in session ? session.problem : problem,
    device: code && {
      user_code: code.user,
      verification_uri: ISSUER + "/device",
      verification_uri_complete: code.complete ?? null,
      expires_in: Math.max(0, Math.ceil((code.until - Date.now()) / 1000)),
    },
  });
}

// Tokens come only from the bound Accounts Worker, never from request data. The relay
// verifies the signature and permissions before returning this person's directory.
function issued(body: Record<string, unknown>, previous?: Signed): Signed {
  const { access_token: access, refresh_token: refresh } = body;
  if (typeof access !== "string" || typeof refresh !== "string" || !refresh) throw new Error("Missing grant");
  const claims = decodeJwt(access);
  const { sub, iss, aud, perms, admin, exp } = claims;
  const forEdit = Array.isArray(aud) ? aud.includes("edit") : aud === "edit";
  if (iss !== ISSUER || !forEdit || typeof sub !== "string" || !sub || typeof exp !== "number" || exp * 1000 <= Date.now() || (previous && sub !== previous.person.sub)) throw new Error("Invalid grant");
  // Accounts can return the display details beside the token. Match the desktop's precedence.
  const user = body.user as Record<string, unknown> | undefined;
  const email = user?.email ?? claims.email ?? previous?.person.email;
  const name = user?.name ?? claims.name ?? previous?.person.name;
  const picture = user?.image ?? claims.picture;
  if (typeof email !== "string") throw new Error("Missing account");
  return {
    access, refresh, expires: exp * 1000, until: previous?.until ?? Date.now() + SESSION_SECONDS * 1000,
    person: { sub, email, name: typeof name === "string" ? name : email, image: typeof picture === "string" ? picture : null },
    perms: Array.isArray(perms) ? perms.filter((item): item is string => typeof item === "string") : [],
    admin: admin === true,
  };
}

async function ownDevices(rows: Listed[], sub: string) {
  const result: Listed[] = [];
  for (const row of rows) {
    if (!MACHINE.test(row.machine) || (row.sub !== undefined && row.sub !== sub)) continue;
    const expected = (await labelOf("edit", sub, row.machine)) + ".spheceo.com";
    if (row.hostname === expected) result.push(row);
  }
  return result;
}

type Row = Record<string, unknown>;
const text = (value: unknown) => (typeof value === "string" && value !== "" ? value : null);

/**
 * The person's edits and scripts as the relay lists them (only what they may see), newest first, for the page with every
 * computer offline. A test project isn't listed unless brought forth, nor a script whose edit is there, as on Home.
 */
export function workOf(edits: Row[], scripts: Row[]) {
  const listed = (row: Row) => {
    const summary = (row.summary ?? {}) as Row;
    return !row.deletedAt && ((summary.dev !== true && summary.test !== true) || summary.shown === true);
  };
  const piece = (kind: "edit" | "script", id: unknown, name: unknown, row: Row) => {
    const by = row.createdBy as Row | null | undefined;
    return {
      kind, id: String(id), name: text(name) ?? "Untitled", at: Number(row.updatedAt) || 0,
      by: text(by?.sub) && { sub: by!.sub, name: text(by!.name) ?? "" },
      // A computer signs its saves "Mac mini #3f2a9c01" (cloud_projects.rs `display_name`).
      on: text(row.updatedBy)?.replace(/ #[a-z0-9]{8,32}$/u, "") ?? null,
    };
  };
  const made = edits.filter(listed).map((row) => piece("edit", row.projectId, row.name, row));
  const names = new Set(made.map((one) => one.name.trim().toLowerCase()));
  const written = scripts.filter(listed).map((row) => piece("script", row.scriptId, row.title, row)).filter((one) => !names.has(one.name.trim().toLowerCase()));
  return [...made, ...written].sort((a, b) => b.at - a.at);
}

export class BrowserSession {
  private directory?: { expires: number; sub: string; rows: Listed[] };
  // The address of whoever is asking. Accounts limits how often each one asks, and counts a request that
  // names none (the binding adds nothing) with every other such one, so theirs goes along.
  private visitor: string | null = null;

  constructor(private state: State, private env: Services) {}

  private async post(path: string, fields: Record<string, string>) {
    return this.env.ACCOUNTS.fetch(new Request(ISSUER + path, {
      method: "POST",
      headers: { "content-type": "application/json", "user-agent": "Edit Web (edit.spheceo.com)", ...(this.visitor ? { "cf-connecting-ip": this.visitor } : {}) },
      body: JSON.stringify({ client_id: "edit", ...fields }),
      redirect: "manual",
      signal: AbortSignal.timeout(10_000),
    }));
  }

  private async keep(session: Session) {
    await this.state.storage.put("session", session);
    await this.state.storage.setAlarm(session.until);
  }

  private async clear(session?: Session) {
    this.directory = undefined;
    await this.state.storage.deleteAll();
    await this.state.storage.deleteAlarm();
    if (session && "refresh" in session) {
      await this.post("/app/revoke", { token: session.refresh }).catch(() => {});
    }
  }

  async alarm() {
    const session = await this.state.storage.get<Session>("session");
    if (session && session.until <= Date.now()) await this.clear(session);
  }

  private async start() {
    const response = await this.post("/app/device", {});
    if (!response.ok) return json({ error: "Accounts couldn’t start sign-in. Try again in a minute." }, response.status === 429 ? 429 : 502);
    const { device_code, user_code, interval, expires_in, verification_uri_complete } = await response.json();
    if (!device_code || !user_code || !(expires_in > 0)) throw new Error("Missing sign-in code");
    const pause = Math.max(1, Number(interval) || 5) * 1000;
    const complete = typeof verification_uri_complete === "string" && verification_uri_complete.startsWith(ISSUER + "/device?") ? verification_uri_complete : null;
    const code: Code = { device: device_code, user: user_code, complete, interval: pause, next: Date.now() + pause, until: Date.now() + expires_in * 1000 };
    await this.keep(code);
    return account(code);
  }

  // Where the browser goes to sign in with Google.
  private async leave(back: unknown) {
    const away: Away = { state: random(), verifier: random(), back: pageHere(back), until: Date.now() + AWAY_MS };
    await this.keep(away);
    const challenge = base64url(new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(away.verifier))));
    return json({ url: ISSUER + "/app/authorize?" + new URLSearchParams({
      client_id: "edit", redirect_uri: CALLBACK, response_type: "code", state: away.state,
      code_challenge: challenge, code_challenge_method: "S256",
    }) });
  }

  // Back from Google. Anything but the answer to this browser's own question changes nothing.
  private async arrive(session: Session | undefined, answer: URLSearchParams) {
    if (!session || !("verifier" in session) || session.until <= Date.now() || answer.get("state") !== session.state) return json({ back: "/" });
    const refuse = async (problem: string) => {
      await this.keep({ problem, until: Date.now() + AWAY_MS });
      return json({ back: session.back });
    };
    const code = answer.get("code");
    if (!code) return refuse(answer.get("error_description")?.slice(0, 300) || "Sign-in was declined.");
    // The code works once, so this sign-in is over whatever the answer.
    const response = await this.post("/app/token", { grant_type: "authorization_code", code, code_verifier: session.verifier, redirect_uri: CALLBACK }).catch(() => null);
    if (!response?.ok) {
      const status = response?.status ?? 0;
      console.error(JSON.stringify({ route: "auth/callback", accounts: status }));
      if (status === 400) return refuse("That sign-in expired. Try again.");
      return refuse(status === 429 ? "Too many sign-ins at once. Wait a minute, then try again." : "Accounts can’t be reached. Try again in a minute.");
    }
    try {
      await this.keep(issued(await response.json()));
    } catch {
      return refuse("Couldn’t finish signing in. Try again.");
    }
    return json({ back: session.back });
  }

  private async check(session: Session): Promise<Session | Response> {
    if ("verifier" in session || "problem" in session) return session;
    const renewing = "access" in session;
    if (renewing ? session.expires > Date.now() + 60_000 : session.next > Date.now()) return session;
    const answer = await this.post("/app/token", renewing
      ? { grant_type: "refresh_token", refresh_token: session.refresh }
      : { grant_type: DEVICE_GRANT, device_code: session.device });
    if (answer.status >= 500 || answer.status === 429) {
      console.error(JSON.stringify({ route: renewing ? "renew" : "device", accounts: answer.status }));
      throw new Error("Accounts unavailable");
    }
    const body = await answer.json();
    if (answer.ok) {
      const signed = issued(body, renewing ? session : undefined);
      await this.keep(signed);
      return signed;
    }
    if (!renewing && (body.error === "authorization_pending" || body.error === "slow_down")) {
      if (body.error === "slow_down") session.interval = Math.max(session.interval + 5000, (Number(body.interval) || 0) * 1000);
      session.next = Date.now() + session.interval;
      await this.state.storage.put("session", session);
      return session;
    }
    if (!["access_denied", "expired_token", "invalid_grant"].includes(body.error)) throw new Error("Accounts unavailable");
    await this.clear();
    return account(undefined, body.error === "access_denied" ? "Sign-in was declined." : "Sign in again to continue.");
  }

  private async listed(path: string, access: string): Promise<Row[]> {
    const answer = await this.env.RELAY.fetch(new Request(RELAY + "/v1/cloud/convex", {
      method: "POST", headers: { authorization: "Bearer " + access, "content-type": "application/json" },
      body: JSON.stringify({ kind: "query", path, args: {} }), signal: AbortSignal.timeout(12_000), redirect: "manual",
    }));
    const body = await answer.json() as { status?: string; value?: unknown };
    if (!answer.ok || body.status !== "success" || !Array.isArray(body.value)) throw new Error("List unavailable");
    return body.value;
  }

  private async handle(url: URL, request: Request): Promise<Response> {
    const path = url.pathname;
    const effect = path === "/effect" ? await this.state.storage.get<Effect>("effect:" + url.searchParams.get("ticket")) : undefined;
    if (path === "/effect" && !effect) return json({ error: "No such effect." }, 404);
    const session = await this.state.storage.get<Session>("session");
    if (path === "/sign-out") {
      await this.clear(session);
      return account();
    }
    if (path === "/start" && !session) return this.start();
    if (path === "/leave" && !session) return this.leave((await request.json()).back);
    if (path === "/arrive") return this.arrive(session, url.searchParams);
    if (session && session.until <= Date.now()) await this.clear(session);
    const current = session && session.until > Date.now() ? await this.check(session) : undefined;
    if (path === "/account") return current instanceof Response ? current : account(current);
    if (!current || current instanceof Response || !("access" in current)) return json({ error: "Sign in to Edit." }, 401);
    const { sub } = current.person;
    if (path === "/work") {
      const [edits, scripts] = await Promise.all([this.listed("edit:listProjects", current.access), this.listed("scripts:listScripts", current.access)]);
      return json({ work: workOf(edits, scripts) });
    }
    if (!this.directory || this.directory.expires <= Date.now() || this.directory.sub !== sub) {
      const answer = await this.env.RELAY.fetch(new Request(RELAY + "/v1/devices", {
        headers: { authorization: "Bearer " + current.access }, signal: AbortSignal.timeout(12_000), redirect: "manual",
      }));
      if (answer.status === 401 || answer.status === 403) {
        await this.clear(current);
        return json({ error: "Sign in to Edit again." }, 401);
      }
      if (!answer.ok) throw new Error("Directory unavailable");
      const rows = await ownDevices((await answer.json()).devices, sub);
      this.directory = { rows, sub, expires: Date.now() + 10_000 };
    }
    if (path === "/devices") {
      const devices = this.directory.rows.map(({ machine, name, kind, model, online, build, persistent }) => ({ machine, name, kind, model, online, build, persistent }));
      return json({ local: null, devices });
    }
    // Taken off this person's list. The relay deletes its tunnel; Edit opened there while signed in asks for a new one.
    if (path === "/forget") {
      const machine = url.searchParams.get("machine");
      if (!this.directory.rows.some((row) => row.machine === machine)) return json({ error: "This computer isn’t signed in to your account." }, 404);
      const answer = await this.env.RELAY.fetch(new Request(RELAY + "/v1/devices/" + machine, {
        method: "DELETE", headers: { authorization: "Bearer " + current.access }, signal: AbortSignal.timeout(20_000), redirect: "manual",
      }));
      this.directory = undefined;
      return answer.ok || answer.status === 404 ? json({ ok: true }) : json({ error: "Couldn’t remove that computer. Try again." }, 502);
    }
    if (path !== "/target" && !effect) return json({ error: "No such route." }, 404);
    const machine = effect?.machine ?? url.searchParams.get("machine");
    const device = this.directory.rows.find((row) => row.machine === machine);
    if (!device) return json({ error: "This computer isn’t signed in to your account." }, 404);
    if (device.online === false) return json({ error: device.name + " is offline. Open Edit on it and try again." }, 503);
    const folder = path === "/target" && url.searchParams.get("folder");
    if (folder) {
      const key = "folder:" + device.machine + folder;
      let ticket = await this.state.storage.get<string>(key);
      if (!ticket) {
        ticket = crypto.randomUUID();
        await this.state.storage.put("effect:" + ticket, { machine: device.machine, folder });
        await this.state.storage.put(key, ticket);
      }
      return json({ ticket });
    }
    // Private response for this Worker's proxy only.
    return json({ hostname: device.hostname, access: current.access, ...effect });
  }

  fetch(request: Request): Promise<Response> {
    return this.state.blockConcurrencyWhile(async () => {
      this.visitor = request.headers.get("cf-connecting-ip");
      try {
        return await this.handle(new URL(request.url), request);
      } catch {
        return json({ error: "Couldn’t reach Edit’s account or device service. Try again." }, 502);
      }
    });
  }
}
