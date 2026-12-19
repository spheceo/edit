import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

import { convertV4MiniflareOptions, Miniflare } from "miniflare";

import type { D1 } from "./d1";

/**
 * D1 and R2 on this machine (D1_REWRITE.md): Cloudflare's own local runtime
 * (Miniflare, workerd's D1 and R2), for the loader's proof, the scenarios and
 * the tests. Node and Bun only: the Worker never imports this.
 *
 * With `persistTo` it keeps its data where `wrangler … --local --persist-to
 * <dir>` does (`<dir>/v3`, the database under its binding's name, `DB`), so
 * `npx wrangler d1 execute DB --local --persist-to <dir> --env rehearsal`
 * reads what the loader wrote; without, it's gone on `dispose()`.
 *
 * `migrate` applies a directory of migrations as `wrangler d1 migrations
 * apply` does, into its own `d1_migrations` table, so either may apply the
 * next one.
 */

export type Local = {
  db: D1;
  /** The Machines object's tables, as a database of their own. */
  machines: D1;
  r2: R2Like;
  dispose(): Promise<void>;
};

/** What the loader and the tests use of an R2 bucket (the Workers R2 binding's shape). */
export interface R2Like {
  put(key: string, value: ArrayBuffer | Uint8Array | string, options?: { httpMetadata?: { contentType?: string }; sha256?: string }): Promise<unknown>;
  get(key: string): Promise<{ arrayBuffer(): Promise<ArrayBuffer>; size: number; httpMetadata?: { contentType?: string } } | null>;
  head(key: string): Promise<{ size: number } | null>;
  delete(key: string | string[]): Promise<void>;
  list(options?: { prefix?: string; cursor?: string }): Promise<{ objects: { key: string; size: number }[]; truncated: boolean; cursor?: string }>;
}

export const MIGRATIONS = join(import.meta.dirname, "migrations");
export const MACHINES_MIGRATIONS = join(import.meta.dirname, "machines-migrations");

export async function local(options: { persistTo?: string; migrate?: boolean } = {}): Promise<Local> {
  const mf = new Miniflare(
    convertV4MiniflareOptions({
      modules: true,
      script: "export default { fetch() { return new Response(null, { status: 404 }) } }",
      compatibilityDate: "2026-09-07",
      d1Databases: { DB: "DB", MACHINES: "MACHINES" },
      r2Buckets: { R2: "R2" },
      ...(options.persistTo === undefined ? {} : { resourcePersistencePath: join(options.persistTo, "v3") }),
    }),
  );
  try {
    const db = (await mf.getD1Database("DB")) as unknown as D1;
    const machines = (await mf.getD1Database("MACHINES")) as unknown as D1;
    const r2 = (await mf.getR2Bucket("R2")) as unknown as R2Like;
    if (options.migrate !== false) {
      await migrate(db, MIGRATIONS);
      await migrate(machines, MACHINES_MIGRATIONS);
    }
    return { db, machines, r2, dispose: () => mf.dispose() };
  } catch (error) {
    await mf.dispose().catch(() => {});
    throw error;
  }
}

/**
 * The relay itself (a bundle of src/index.ts, its `cloudflare:*` imports left to workerd) with its Durable Objects on
 * SQLite and its D1, for running the objects as Cloudflare runs them (scripts/d1/bench-machines.ts).
 */
export function relayInWorkerd(bundle: string): Miniflare {
  return new Miniflare(
    convertV4MiniflareOptions({
      modules: [{ type: "ESModule", path: "index.js", contents: bundle }],
      compatibilityDate: "2026-09-07",
      durableObjects: { MACHINES: { className: "Machines", useSQLite: true } },
      d1Databases: { DB: "DB" },
    }),
  );
}

/** The migrations in `dir` not yet applied, in order, each recorded as wrangler records it. */
export async function migrate(db: D1, dir: string): Promise<string[]> {
  await db.prepare("CREATE TABLE IF NOT EXISTS d1_migrations(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT UNIQUE, applied_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP NOT NULL)").run();
  const done = new Set(((await db.prepare("SELECT name FROM d1_migrations").all<{ name: string }>()).results ?? []).map((row) => row.name));
  const applied: string[] = [];
  for (const file of readdirSync(dir).filter((name) => name.endsWith(".sql")).sort()) {
    if (done.has(file)) continue;
    const statements = readFileSync(join(dir, file), "utf8").split("--> statement-breakpoint").map((part) => part.trim()).filter((part) => part.replace(/^--.*$/gm, "").trim() !== "");
    await db.batch([...statements.map((sql) => db.prepare(sql)), db.prepare("INSERT INTO d1_migrations (name) VALUES (?)").bind(file)]);
    applied.push(file);
  }
  return applied;
}
