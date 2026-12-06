import { spawn, spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

import type { D1, D1Result, D1Statement } from "../../apps/relay/src/db/d1";
import { local, type R2Like } from "../../apps/relay/src/db/local";
import { machinesD1, overRelay } from "../../apps/relay/src/db/machines/remote";
import { needAccounts, RELAY } from "./paths";

/**
 * A deployed environment's D1 and R2 as the loader's target (load.ts `--to dev`, switch.ts), over Cloudflare's API
 * with wrangler's own sign-in (`npx wrangler login`; its token is read from wrangler's config here, never printed or
 * kept): D1's `/query` (a batch is one call, one transaction, as the binding's) and R2's objects. Prod's D1 is filled
 * only by switch.ts, at the switch, never by load.ts.
 *
 * The Machines object's tables go through the relay's admin route (db/machines/remote.ts `overRelay`), which needs an
 * admin's Edit token; without one they're loaded into a local database of their own, so the diff still covers them,
 * and the object itself is left as it is.
 *
 * Each environment's places, as constants (wrangler.toml's ids, accounts' wrangler.jsonc): its D1, its bucket (prod's
 * is the relay's R2_BUCKET in Infisical prod `/edit-relay`, read when asked, never kept), its relay and accounts site,
 * and the Convex deployment it copies from (the rehearsal copies dev's: D1_REWRITE.md's rehearsal).
 */

const ACCOUNT = "35d80c36340e42d8b93b21833d4f5d49";
const DATABASES = { dev: "d5c4efa3-4ce0-4d9b-8fac-e08433547033", rehearsal: "0bf8d1af-b9f3-43f7-b397-321d3c4fb61d", prod: "4cf80689-e2c6-405a-9742-7b9c181e4173" } as const;
// The rehearsal shares dev's bucket (its relay has dev's R2 key, which reaches edit-dev alone: push-secrets.ts).
const BUCKETS: Record<RemoteEnvironment, string | null> = { dev: "edit-dev", rehearsal: "edit-dev", prod: null };
export type RemoteEnvironment = keyof typeof DATABASES;
export const RELAYS: Record<RemoteEnvironment, string> = {
  dev: "https://edit-relay-dev.sphe-g-personal.workers.dev",
  rehearsal: "https://edit-relay-rehearsal.sphe-g-personal.workers.dev",
  prod: "https://edit-relay.sphe-g-personal.workers.dev",
};
export const ACCOUNTS_SITES: Record<RemoteEnvironment, string> = {
  dev: "https://accounts.spheceo.com",
  rehearsal: "https://accounts-rehearsal.sphe-g-personal.workers.dev",
  prod: "https://accounts.spheceo.com",
};
/** The Convex deployment each environment's switch copies from (snapshot.ts DEPLOYMENTS). */
export const SOURCES: Record<RemoteEnvironment, "dev" | "prod"> = { dev: "dev", rehearsal: "dev", prod: "prod" };

export function bucketOf(environment: RemoteEnvironment): string {
  const given = BUCKETS[environment];
  if (given !== null) return given;
  const read = spawnSync("infisical", ["secrets", "get", "R2_BUCKET", "--env=prod", "--path=/edit-relay", "--plain", "--silent"], { cwd: needAccounts(), encoding: "utf8" });
  const name = read.stdout.trim();
  if (read.status !== 0 || !/^[a-z0-9][a-z0-9-]{2,62}$/.test(name)) throw new Error("Couldn't read prod's bucket name from Infisical prod /edit-relay.");
  return name;
}
const API = `https://api.cloudflare.com/client/v4/accounts/${ACCOUNT}`;

/**
 * wrangler's OAuth token, as data: read from its config with when it runs out, and read again once it has (asking
 * wrangler who's signed in renews a token that ran out). It lasts an hour, and a pre-copy or a switch outlasts it
 * (rehearsal 1, Dec 6: the pre-copy's diff refused at 401 the second it ran out), so every call asks for it.
 */
let held: { token: string; until: number } | null = null;
const readWrangler = (): { token: string; until: number } => {
  const config = readFileSync(join(homedir(), ".config/.wrangler/config/default.toml"), "utf8");
  const token = /^oauth_token\s*=\s*"([^"]+)"/m.exec(config)?.[1];
  if (token === undefined) throw new Error("No wrangler token in its config: npx wrangler login.");
  const until = Date.parse(/^expiration_time\s*=\s*"([^"]+)"/m.exec(config)?.[1] ?? "") || Date.now() + 60_000;
  return { token, until };
};
let renewing: Promise<void> | null = null;
async function renewWrangler(): Promise<void> {
  // One renewal for every call that found the token run out (a CLI's, so sharing the one in flight is safe here).
  renewing ??= askWrangler().finally(() => (renewing = null));
  return renewing;
}
async function askWrangler(): Promise<void> {
  // Ended by wrangler's own answer, or by its 60 s.
  const who = await new Promise<number | null>((done) => {
    const child = spawn("npx", ["wrangler", "whoami"], { cwd: RELAY, stdio: "ignore", timeout: 60_000 });
    child.on("close", done);
    child.on("error", () => done(null));
  });
  if (who !== 0) throw new Error("wrangler isn't signed in (npx wrangler login).");
  held = readWrangler();
}
/** The token for this call: renewed when it has run out (or `stale`: Cloudflare just refused it). */
export async function wranglerToken(stale = false): Promise<string> {
  if (held === null || stale || held.until - Date.now() < 10_000) {
    if (held !== null && !stale) {
      // wrangler renews only a token past its time: wait the seconds left (ended by that time, 10 s at most).
      const left = held.until - Date.now();
      if (left > 0) await new Promise((done) => setTimeout(done, left + 1000));
    }
    await renewWrangler();
  }
  return held!.token;
}

type Call = { sql: string; params: unknown[] };
type Answer = { results: Record<string, unknown>[]; success: boolean; meta: { changes: number; last_row_id: number } };

const sqlValue = (value: unknown): unknown => {
  if (value === undefined) return null;
  if (typeof value === "boolean") return value ? 1 : 0;
  if (typeof value === "bigint") return Number(value);
  return value;
};

class Statement implements D1Statement {
  constructor(
    private readonly send: (calls: Call[]) => Promise<Answer[]>,
    readonly call: Call,
  ) {}
  bind(...values: unknown[]): D1Statement {
    return new Statement(this.send, { sql: this.call.sql, params: values.map(sqlValue) });
  }
  private async one(): Promise<Answer> {
    const [answer] = await this.send([this.call]);
    if (answer === undefined) throw new Error("D1 didn't answer the statement.");
    return answer;
  }
  async first<T = Record<string, unknown>>(column?: string): Promise<T | null> {
    const row = (await this.one()).results[0];
    if (row === undefined) return null;
    return (column === undefined ? row : row[column]) as T;
  }
  async all<T = Record<string, unknown>>(): Promise<D1Result<T>> {
    const answer = await this.one();
    return { results: answer.results as T[], success: true, meta: answer.meta };
  }
  run<T = Record<string, unknown>>(): Promise<D1Result<T>> {
    return this.all<T>();
  }
  async raw<T = unknown[]>(): Promise<T[]> {
    return (await this.one()).results.map((row) => Object.values(row)) as T[];
  }
}

export function remoteD1(environment: RemoteEnvironment): D1 {
  const send = async (calls: Call[]): Promise<Answer[]> => {
    let stale = false;
    for (let attempt = 1; ; attempt++) {
      const response = await fetch(`${API}/d1/database/${DATABASES[environment]}/query`, {
        method: "POST",
        headers: { authorization: `Bearer ${await wranglerToken(stale)}`, "content-type": "application/json" },
        body: JSON.stringify(calls.length === 1 ? calls[0] : { batch: calls }),
      });
      const body = (await response.json().catch(() => null)) as { success?: boolean; result?: Answer[]; errors?: { message: string }[] } | null;
      if (response.ok && body?.success === true && body.result !== undefined) return body.result;
      // The token ran out between its read and this call: renewed, once.
      if (response.status === 401 && !stale) {
        stale = true;
        continue;
      }
      // Busy or briefly unreachable: tried again, five times at most, a second more each time.
      if ((response.status === 429 || response.status >= 500) && attempt < 5) {
        await new Promise((done) => setTimeout(done, attempt * 1000));
        continue;
      }
      throw new Error(`D1 refused the statements (${response.status}): ${body?.errors?.map((error) => error.message).join("; ") ?? "no answer"}`);
    }
  };
  return {
    prepare: (sql) => new Statement(send, { sql, params: [] }),
    batch: async <T,>(statements: D1Statement[]) =>
      (await send(statements.map((statement) => (statement as Statement).call))).map((answer) => ({ results: answer.results as T[], success: true, meta: answer.meta })),
    exec: (sql) => send([{ sql, params: [] }]),
  };
}

export function remoteR2(environment: RemoteEnvironment): R2Like {
  const bucket = bucketOf(environment);
  const object = (key: string) => `${API}/r2/buckets/${bucket}/objects/${key.split("/").map(encodeURIComponent).join("/")}`;
  // One call, with a token renewed once if Cloudflare says it ran out between its read and this call.
  const call = async (key: string, init: { method?: string; headers?: Record<string, string>; body?: unknown } = {}): Promise<Response> => {
    const send = async (stale: boolean) => fetch(object(key), { ...init, headers: { ...init.headers, authorization: `Bearer ${await wranglerToken(stale)}` }, body: init.body as never });
    const first = await send(false);
    return first.status === 401 ? send(true) : first;
  };
  const get = async (key: string) => {
    const response = await call(key);
    if (response.status === 404) return null;
    if (!response.ok) throw new Error(`R2 GET ${key}: ${response.status}`);
    const bytes = await response.arrayBuffer();
    const contentType = response.headers.get("content-type") ?? undefined;
    return { arrayBuffer: async () => bytes, size: bytes.byteLength, httpMetadata: { contentType } };
  };
  return {
    async put(key, value, options) {
      const response = await call(key, { method: "PUT", headers: options?.httpMetadata?.contentType === undefined ? {} : { "content-type": options.httpMetadata.contentType }, body: value });
      if (!response.ok) throw new Error(`R2 PUT ${key}: ${response.status}`);
    },
    get,
    // Cloudflare's API answers HEAD on an object 405 (rehearsal 1, Dec 6: the switch's diff called off at it): the size
    // comes from a listing of the key as a prefix, its exact key looked for.
    async head(key) {
      const send = async (stale: boolean) => fetch(`${API}/r2/buckets/${bucket}/objects?${new URLSearchParams({ prefix: key, per_page: "20" })}`, { headers: { authorization: `Bearer ${await wranglerToken(stale)}` } });
      let response = await send(false);
      if (response.status === 401) response = await send(true);
      const body = (await response.json().catch(() => null)) as { success?: boolean; result?: { key: string; size: number }[] } | null;
      if (!response.ok || body?.success !== true) throw new Error(`R2 list ${key}: ${response.status}`);
      const found = (body.result ?? []).find((one) => one.key === key);
      return found === undefined ? null : { size: found.size };
    },
    async delete(keys) {
      for (const key of Array.isArray(keys) ? keys : [keys]) {
        const response = await call(key, { method: "DELETE" });
        if (!response.ok && response.status !== 404) throw new Error(`R2 DELETE ${key}: ${response.status}`);
      }
    },
    // A page of keys under a prefix, with their sizes: the switch's diff asks once for every body's size this way
    // (rehearsal 1, Dec 6: a HEAD-by-listing for each of 264 bodies took 137 s of a 191 s freeze).
    async list(options = {}) {
      const query = new URLSearchParams({ per_page: "1000", ...(options.prefix === undefined ? {} : { prefix: options.prefix }), ...(options.cursor === undefined ? {} : { cursor: options.cursor }) });
      const send = async (stale: boolean) => fetch(`${API}/r2/buckets/${bucket}/objects?${query}`, { headers: { authorization: `Bearer ${await wranglerToken(stale)}` } });
      let response = await send(false);
      if (response.status === 401) response = await send(true);
      const body = (await response.json().catch(() => null)) as { success?: boolean; result?: { key: string; size: number }[]; result_info?: { cursor?: string; is_truncated?: boolean | string } } | null;
      if (!response.ok || body?.success !== true) throw new Error(`R2 list ${options.prefix ?? ""}: ${response.status}`);
      const truncated = body.result_info?.is_truncated === true || body.result_info?.is_truncated === "true";
      return { objects: (body.result ?? []).map((one) => ({ key: one.key, size: one.size })), truncated, ...(truncated && body.result_info?.cursor ? { cursor: body.result_info.cursor } : {}) };
    },
  };
}

/**
 * The loader's target in a deployed environment: its D1 and R2, and the Machines object's tables through its relay as
 * the admin whose Edit token `admin` gives (fresh on each call: a switch outlasts a token), or locally without one
 * (see above).
 */
export async function remoteTarget(environment: RemoteEnvironment, admin?: () => Promise<string>): Promise<{ db: D1; machines: D1; r2: R2Like; dispose(): Promise<void> }> {
  await wranglerToken();
  if (admin !== undefined) {
    const machines = machinesD1(async (statements) => overRelay(RELAYS[environment], await admin())(statements));
    return { db: remoteD1(environment), machines, r2: remoteR2(environment), dispose: async () => {} };
  }
  const machines = await local();
  return { db: remoteD1(environment), machines: machines.machines, r2: remoteR2(environment), dispose: () => machines.dispose() };
}
