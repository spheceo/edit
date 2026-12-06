import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

import { accountsDir, DB } from "./paths";

/**
 * The accounts Worker's copy of the relay's D1 code (D1_REWRITE.md: the
 * accounts Worker and the relay share one D1 per environment): the ports of
 * accounts' functions, the transaction they run in, rows, ids, Convex-JSON,
 * the backend state, and (for its tests) the local D1 and the migrations,
 * copied as they are into accounts' src/d1/. The relay's are the ones to
 * change; this writes accounts' again, and `--check` lists any file that
 * differs (scenarios/accounts-vendored.ts runs it with the scenarios).
 *
 *   bun scripts/d1/vendor-accounts.ts           write accounts/src/d1
 *   bun scripts/d1/vendor-accounts.ts --check   only say what differs
 */

const CODE = ["backend.ts", "cjson.ts", "d1.ts", "ids.ts", "local.ts", "port-kit.ts", "rows.ts", "guarded.ts", "ports/accounts.ts"];
const sql = (dir: string) => readdirSync(join(DB, dir)).filter((name) => name.endsWith(".sql")).map((name) => `${dir}/${name}`);

const header = (path: string) => `// Copied from edit's app/apps/relay/src/db/${path} by app/scripts/d1/vendor-accounts.ts: change it there, never here.\n`;

/** Every vendored file, by its path under src/d1, as it should be. */
export function vendored(): Map<string, string> {
  const files = new Map<string, string>();
  for (const path of CODE) files.set(path, header(path) + readFileSync(join(DB, path), "utf8"));
  files.set("convex-schema.json", readFileSync(join(DB, "convex-schema.json"), "utf8"));
  for (const path of [...sql("migrations"), ...sql("machines-migrations")]) files.set(path, readFileSync(join(DB, path), "utf8"));
  return files;
}

const listed = (dir: string, under = ""): string[] =>
  existsSync(dir) ? readdirSync(dir, { withFileTypes: true }).flatMap((entry) => (entry.isDirectory() ? listed(join(dir, entry.name), `${under}${entry.name}/`) : [`${under}${entry.name}`])) : [];

/** What differs between accounts' src/d1 and the relay's; null without the accounts repo here. */
export function drift(): string[] | null {
  const accounts = accountsDir();
  if (accounts === null) return null;
  const target = join(accounts, "src/d1");
  const want = vendored();
  const found: string[] = [];
  for (const [path, text] of want) {
    const there = join(target, path);
    if (!existsSync(there)) found.push(`${path}: not in accounts`);
    else if (readFileSync(there, "utf8") !== text) found.push(`${path}: differs from the relay's`);
  }
  for (const path of listed(target)) if (!want.has(path)) found.push(`${path}: in accounts only`);
  return found;
}

if (import.meta.main) {
  const accounts = accountsDir();
  if (accounts === null) {
    console.log("No accounts repo beside this checkout: nothing to vendor.");
    process.exit(0);
  }
  if (process.argv.includes("--check")) {
    const found = drift()!;
    console.log(found.length === 0 ? "accounts/src/d1 is the relay's." : found.join("\n"));
    process.exit(found.length === 0 ? 0 : 1);
  }
  const target = join(accounts, "src/d1");
  rmSync(target, { recursive: true, force: true });
  for (const [path, text] of vendored()) {
    mkdirSync(dirname(join(target, path)), { recursive: true });
    writeFileSync(join(target, path), text);
  }
  console.log(`Wrote ${vendored().size} files to ${target}.`);
}
