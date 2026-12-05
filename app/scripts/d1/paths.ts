import { existsSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

/**
 * Where the D1 move's scripts find things (D1_REWRITE.md): this checkout's
 * relay, and the accounts repo beside the edit checkout (its Convex source),
 * found by walking up from here, so a worktree finds it too. Null when it
 * isn't on this machine (CI): what needs it says so and stops.
 */

export const APP = resolve(import.meta.dirname, "../..");
export const RELAY = join(APP, "apps/relay");
export const DB = join(RELAY, "src/db");

export function accountsDir(): string | null {
  for (let dir = APP; ; dir = dirname(dir)) {
    const candidate = join(dir, "accounts");
    if (existsSync(join(candidate, "convex/schema.ts"))) return candidate;
    if (dirname(dir) === dir) return null;
  }
}

export function needAccounts(): string {
  const found = accountsDir();
  if (found === null) throw new Error("The accounts repo (its convex/) isn't beside this edit checkout.");
  return found;
}
