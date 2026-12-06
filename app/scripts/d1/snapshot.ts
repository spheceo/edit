import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";

import { SCHEMA } from "../../apps/relay/src/db/rows";
import { needAccounts } from "./paths";
import { CONVEX_ONLY } from "./schema";

/**
 * A Convex snapshot export (D1_REWRITE.md, "Proving the new backend"): one
 * consistent snapshot of every table and every stored file, as `npx convex
 * export --include-file-storage` writes it, read line by line, each line kept
 * as exported (accounts' scripts/mamagi-copy.ts: never parsed and written
 * again).
 *
 * `exportOf` only reads a deployment. Its deploy key comes from Infisical
 * (Platform, `/mamagi`, the environment's), never an argument, and the
 * command refuses to run if the key isn't that deployment's.
 */

export const DEPLOYMENTS = { dev: "determined-heron-867", prod: "unique-shrimp-228" } as const;
export type Environment = keyof typeof DEPLOYMENTS;

export type Snapshot = {
  dir: string;
  /** Each table's lines, by table name (every table in convex-schema.json; none exported: none). */
  tables: Map<string, string[]>;
  /** `_tables`: the exported lines. */
  numbers: string[];
  /** `_storage`: each file's line, and where its bytes are. */
  files: { line: string; id: string; blob: string }[];
};

const run = (command: string, args: string[], cwd: string) => {
  const done = spawnSync(command, args, { cwd, encoding: "utf8", env: { ...process.env, UNZIP_DISABLE_ZIPBOMB_DETECTION: "TRUE" } });
  // Convex and Infisical print names and URLs; anything long and token-like is hidden all the same.
  const safe = (text: string) => text.replace(/[A-Za-z0-9_+/=|:-]{40,}/g, "[hidden]").trim();
  if (done.status !== 0) throw new Error(`${command} ${args[0]} … failed (${done.status}): ${safe(done.stderr || done.stdout).slice(-600)}`);
  return done.stdout;
};

/** Exports `environment`'s deployment (read only) into `dir`/snapshot, files included, and reads it. */
export function exportOf(environment: Environment, dir: string): Snapshot {
  const deployment = DEPLOYMENTS[environment];
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  const zip = join(dir, `${deployment}.zip`);
  run(
    "infisical",
    [
      "run", `--env=${environment}`, "--path=/mamagi", "--silent", "--",
      "sh", "-c", `case "$CONVEX_DEPLOY_KEY" in *:${deployment}\\|*) exec npx convex export --include-file-storage --path "$0" ;; *) echo "wrong deploy key" >&2; exit 1 ;; esac`,
      zip,
    ],
    needAccounts(),
  );
  const out = join(dir, "snapshot");
  rmSync(out, { recursive: true, force: true });
  mkdirSync(out, { mode: 0o700 });
  run("unzip", ["-q", zip, "-d", out], dir);
  rmSync(zip);
  return readSnapshot(out);
}

/** A command with `environment`'s deploy key, refused unless the key is that deployment's (as `exportOf`). */
function withDeployKey(environment: Environment, command: string, args: string[]): string {
  const deployment = DEPLOYMENTS[environment];
  return run(
    "infisical",
    ["run", `--env=${environment}`, "--path=/mamagi", "--silent", "--", "sh", "-c", `case "$CONVEX_DEPLOY_KEY" in *:${deployment}\\|*) exec ${command} ;; *) echo "wrong deploy key" >&2; exit 1 ;; esac`, ...args],
    needAccounts(),
  );
}

/** One of the deployment's functions, as `npx convex run` runs it (internal ones too): its answer, parsed. */
export function convexRun(environment: Environment, fn: string, args: Record<string, unknown> = {}): unknown {
  const out = withDeployKey(environment, 'npx convex run "$0" "$1"', [fn, JSON.stringify(args)]).trim();
  return JSON.parse(out.slice(out.search(/[[{"0-9tfn-]/)));
}

/** An export zip (reverse.ts `writeImport`) into the deployment, replacing every table: the way back, never a guess. */
export function convexImport(environment: Environment, zip: string): void {
  withDeployKey(environment, 'npx convex import --replace-all -y "$0"', [zip]);
}

const lines = (path: string) => (existsSync(path) ? readFileSync(path, "utf8").split("\n").filter((line) => line !== "") : []);

/** An unzipped snapshot export. */
export function readSnapshot(dir: string): Snapshot {
  const tables = new Map<string, string[]>();
  for (const name of Object.keys(SCHEMA.tables)) if (name !== "_storage") tables.set(name, lines(join(dir, name, "documents.jsonl")));
  const blobs = existsSync(join(dir, "_storage")) ? readdirSync(join(dir, "_storage")) : [];
  const files = lines(join(dir, "_storage", "documents.jsonl")).map((line) => {
    const id = (JSON.parse(line) as { _id: string })._id;
    const blob = blobs.find((name) => name === id || name.startsWith(`${id}.`));
    if (blob === undefined) throw new Error(`The snapshot has no bytes for stored file ${id}.`);
    return { line, id, blob: join(dir, "_storage", blob) };
  });
  const exported = readdirSync(dir).filter((name) => existsSync(join(dir, name, "documents.jsonl")));
  // The switch's fence is Convex's own (schema.ts CONVEX_ONLY): read past, never loaded.
  const unknown = exported.filter((name) => name !== "_tables" && name !== "_storage" && !tables.has(name) && !CONVEX_ONLY.has(name));
  if (unknown.length > 0) throw new Error(`The snapshot has tables convex-schema.json doesn't: ${unknown.join(", ")} (run scripts/d1/schema.ts).`);
  return { dir, tables, numbers: lines(join(dir, "_tables", "documents.jsonl")), files };
}

/** Base64 SHA-256, as a snapshot's `_storage` keeps it. */
export async function sha256(bytes: ArrayBuffer | Uint8Array): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes instanceof Uint8Array ? new Uint8Array(bytes) : new Uint8Array(bytes)));
  return Buffer.from(digest).toString("base64");
}
