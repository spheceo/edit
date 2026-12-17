/**
 * The relay's R2 sweep (apps/relay/src/r2_sweep.ts), planned from a terminal against an environment, READ ONLY: R2
 * listed and read with the S3 API, D1 read with `wrangler d1 execute` SELECTs. Nothing is written or deleted: what the
 * relay's daily run would queue (each class, its bytes and $/month, its age) is printed, and every target written to
 * `--out` (key, class, bytes, written) for a person to read before a class is switched on (`SWEEP_ON`).
 *
 *   cd ~/Documents/code/accounts && infisical run --env=prod --path=/edit-relay --silent -- \
 *     bun <repo>/app/scripts/r2-sweep.ts [--env prod|dev] [--out targets.tsv]
 */
import { spawnSync } from "node:child_process";
import { join } from "node:path";

import { S3Client } from "bun";

import { gather, LISTED, plan, planLines, type Obj } from "../apps/relay/src/r2_sweep.ts";

const arg = (name: string): string | undefined => {
  const at = process.argv.indexOf(name);
  return at === -1 ? undefined : process.argv[at + 1];
};
const environment = arg("--env") ?? "prod";
const out = arg("--out");
const env = (name: string): string => {
  const value = process.env[name];
  if (value === undefined || value === "") throw new Error(`${name} isn't set (run under infisical run)`);
  return value;
};
const s3 = new S3Client({ accessKeyId: env("R2_ACCESS_KEY_ID"), secretAccessKey: env("R2_SECRET_ACCESS_KEY"), bucket: env("R2_BUCKET"), endpoint: `https://${env("R2_ACCOUNT_ID")}.r2.cloudflarestorage.com` });
const relay = join(import.meta.dir, "..", "apps", "relay");

async function objects(): Promise<Obj[]> {
  const found: Obj[] = [];
  for (const prefix of LISTED) {
    let token: string | undefined;
    do {
      const page = await s3.list({ prefix, maxKeys: 1000, ...(token !== undefined ? { continuationToken: token } : {}) });
      for (const one of page.contents ?? []) found.push({ key: one.key, size: one.size ?? 0, at: Date.parse(String(one.lastModified ?? "")) || Date.now() });
      token = page.isTruncated === true ? page.nextContinuationToken : undefined;
    } while (token !== undefined);
  }
  return found;
}

/** A SELECT on the environment's D1 (never anything else). */
async function rows(sql: string): Promise<Record<string, unknown>[]> {
  if (!/^\s*SELECT\b/i.test(sql)) throw new Error(`read only: ${sql}`);
  // Wrangler signed in as the person (`wrangler login`), not with a token the secrets may carry (R2's has no D1 rights).
  const own = Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith("CLOUDFLARE_")));
  const run = spawnSync("npx", ["wrangler", "d1", "execute", "DB", "--remote", `--env=${environment === "prod" ? "" : environment}`, "--json", "--command", sql], { cwd: relay, encoding: "utf8", maxBuffer: 1 << 30, env: own });
  if (run.status !== 0) throw new Error(`wrangler: ${(run.stderr || run.stdout).slice(0, 500)}`);
  return (JSON.parse(run.stdout) as { results: Record<string, unknown>[] }[])[0]!.results;
}

async function text(key: string): Promise<string | null> {
  const file = s3.file(key);
  return (await file.exists()) ? file.text() : null;
}

const now = Date.now();
const swept = plan(await gather({ objects, rows, text }, now));
console.log(`R2 sweep on ${environment}, a dry run (nothing written or deleted):`);
for (const line of planLines(swept)) console.log(`  ${line}`);
for (const [name, it] of Object.entries(swept.classes)) {
  if (it.objects === 0) continue;
  console.log(`  ${name}, the biggest:`);
  for (const one of it.biggest) console.log(`    ${(one.bytes / 1e9).toFixed(2)} GB  ${one.key}`);
}
console.log(`  registry rows marked not ready with them: ${swept.registry.length}`);
if (out !== undefined) {
  await Bun.write(out, swept.targets.map((target) => `${target.key}\t${target.class}\t${target.size}\t${new Date(target.at).toISOString()}`).join("\n") + "\n");
  console.log(`  every target: ${out}`);
}
