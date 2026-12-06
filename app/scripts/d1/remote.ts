import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

import type { D1, D1Result, D1Statement } from "../../apps/relay/src/db/d1";
import { local, type R2Like } from "../../apps/relay/src/db/local";
import { RELAY } from "./paths";

/**
 * A deployed environment's D1 and R2 as the loader's target (load.ts `--to dev`), over Cloudflare's API with
 * wrangler's own sign-in (`npx wrangler login`; its token is read from wrangler's config here, never printed or
 * kept): D1's `/query` (a batch is one call, one transaction, as the binding's) and R2's objects. Dev only: prod's
 * D1 is filled at the switch, never by hand.
 *
 * The Machines object's tables go through the relay's admin route (db/machines/remote.ts `overRelay`), which needs an
 * admin's Edit token; without one they're loaded into a local database of their own, so the diff still covers them,
 * and the object itself is left as it is.
 */

const ACCOUNT = "35d80c36340e42d8b93b21833d4f5d49";
const DATABASES = { dev: "d5c4efa3-4ce0-4d9b-8fac-e08433547033" } as const;
const BUCKETS = { dev: "edit-dev" } as const;
export type RemoteEnvironment = keyof typeof DATABASES;
const API = `https://api.cloudflare.com/client/v4/accounts/${ACCOUNT}`;

/** wrangler's OAuth token, refreshed by asking wrangler who's signed in first. */
function wranglerToken(): string {
  const who = spawnSync("npx", ["wrangler", "whoami"], { cwd: RELAY, encoding: "utf8" });
  if (who.status !== 0) throw new Error("wrangler isn't signed in (npx wrangler login).");
  const config = readFileSync(join(homedir(), ".config/.wrangler/config/default.toml"), "utf8");
  const token = /^oauth_token\s*=\s*"([^"]+)"/m.exec(config)?.[1];
  if (token === undefined) throw new Error("No wrangler token in its config: npx wrangler login.");
  return token;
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

export function remoteD1(environment: RemoteEnvironment, token = wranglerToken()): D1 {
  const send = async (calls: Call[]): Promise<Answer[]> => {
    for (let attempt = 1; ; attempt++) {
      const response = await fetch(`${API}/d1/database/${DATABASES[environment]}/query`, {
        method: "POST",
        headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
        body: JSON.stringify(calls.length === 1 ? calls[0] : { batch: calls }),
      });
      const body = (await response.json().catch(() => null)) as { success?: boolean; result?: Answer[]; errors?: { message: string }[] } | null;
      if (response.ok && body?.success === true && body.result !== undefined) return body.result;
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

export function remoteR2(environment: RemoteEnvironment, token = wranglerToken()): R2Like {
  const object = (key: string) => `${API}/r2/buckets/${BUCKETS[environment]}/objects/${key.split("/").map(encodeURIComponent).join("/")}`;
  const headers = { authorization: `Bearer ${token}` };
  const get = async (key: string) => {
    const response = await fetch(object(key), { headers });
    if (response.status === 404) return null;
    if (!response.ok) throw new Error(`R2 GET ${key}: ${response.status}`);
    const bytes = await response.arrayBuffer();
    const contentType = response.headers.get("content-type") ?? undefined;
    return { arrayBuffer: async () => bytes, size: bytes.byteLength, httpMetadata: { contentType } };
  };
  return {
    async put(key, value, options) {
      const response = await fetch(object(key), { method: "PUT", headers: { ...headers, ...(options?.httpMetadata?.contentType === undefined ? {} : { "content-type": options.httpMetadata.contentType }) }, body: value as BodyInit });
      if (!response.ok) throw new Error(`R2 PUT ${key}: ${response.status}`);
    },
    get,
    async head(key) {
      const found = await get(key);
      return found === null ? null : { size: found.size };
    },
    async delete(keys) {
      for (const key of Array.isArray(keys) ? keys : [keys]) {
        const response = await fetch(object(key), { method: "DELETE", headers });
        if (!response.ok && response.status !== 404) throw new Error(`R2 DELETE ${key}: ${response.status}`);
      }
    },
    list: () => Promise.reject(new Error("Listing a deployed bucket isn't needed by the loader.")),
  };
}

/** The loader's target in a deployed environment: its D1 and R2, the Machines object's tables locally (see above). */
export async function remoteTarget(environment: RemoteEnvironment): Promise<{ db: D1; machines: D1; r2: R2Like; dispose(): Promise<void> }> {
  const token = wranglerToken();
  const machines = await local();
  return { db: remoteD1(environment, token), machines: machines.machines, r2: remoteR2(environment, token), dispose: () => machines.dispose() };
}
