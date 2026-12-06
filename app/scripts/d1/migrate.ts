import { spawnSync } from "node:child_process";
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import { DB, RELAY } from "./paths";
import { convexTables, machinesMigrationsModule, triggers, TRIGGERS_HEADER } from "./schema";

/**
 * The SQL migrations from the Drizzle schemas (D1_REWRITE.md): drizzle-kit's
 * for the tables, then, when the tables' columns changed, a custom migration
 * that drops and makes again every change-log trigger (scripts/d1/schema.ts
 * `triggers`), for D1 (src/db/migrations, `wrangler d1 migrations apply`) and
 * for the Machines object (src/db/machines-migrations, run by the object).
 *
 *   bun scripts/d1/schema.ts && bun scripts/d1/migrate.ts
 */

const kit = (...args: string[]) => {
  const run = spawnSync(join(RELAY, "node_modules/.bin/drizzle-kit"), args, { cwd: RELAY, encoding: "utf8" });
  if (run.status !== 0) throw new Error(`drizzle-kit ${args.join(" ")} failed: ${(run.stderr || run.stdout).slice(-800)}`);
  return run.stdout;
};

const { tables } = await convexTables();
for (const [home, config, dir] of [["d1", "drizzle.config.ts", "migrations"], ["machines", "drizzle.machines.config.ts", "machines-migrations"]] as const) {
  kit("generate", `--config=${config}`, "--name=tables");
  const sql = () => readdirSync(join(DB, dir)).filter((file) => file.endsWith(".sql")).sort();
  const wanted = triggers(tables, home);
  const newest = [...sql()].reverse().find((file) => readFileSync(join(DB, dir, file), "utf8").startsWith(TRIGGERS_HEADER));
  if (newest !== undefined && readFileSync(join(DB, dir, newest), "utf8") === wanted) {
    console.log(`${dir}: the change log's triggers are current.`);
    continue;
  }
  const before = new Set(sql());
  kit("generate", `--config=${config}`, "--custom", "--name=change_log");
  const made = sql().find((file) => !before.has(file));
  if (made === undefined) throw new Error(`drizzle-kit made no custom migration in ${dir}.`);
  writeFileSync(join(DB, dir, made), wanted);
  console.log(`${dir}: ${made} makes the change log's triggers.`);
}

// The Machines object applies its migrations itself, from the Worker's own code: the same files, as a module.
writeFileSync(join(DB, "machines/migrations.ts"), machinesMigrationsModule());
console.log("machines/migrations.ts: the object's migrations, as a module.");
