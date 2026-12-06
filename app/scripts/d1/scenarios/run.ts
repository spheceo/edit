import { readdirSync } from "node:fs";
import { join } from "node:path";

import { differences, type Scenario } from "./runner";

/**
 * Runs the scenarios (runner.ts) against Convex and the D1 ports and lists
 * every difference; exit 1 if there is one.
 *
 *   bun scripts/d1/scenarios/run.ts            every scenario here
 *   bun scripts/d1/scenarios/run.ts seen …     the ones named
 */

const here = import.meta.dirname;
const named = process.argv.slice(2);
const files = readdirSync(here).filter((name) => name.endsWith(".ts") && !name.startsWith("_") && name !== "runner.ts" && name !== "run.ts" && (named.length === 0 || named.includes(name.slice(0, -3))));
if (files.length === 0) throw new Error(`No scenario called ${named.join(", ")}.`);

let failed = 0;
for (const file of files.sort()) {
  const given = ((await import(join(here, file))) as { default: Scenario | Scenario[] }).default;
  for (const s of Array.isArray(given) ? given : [given]) {
    const found = await differences(s);
    if (found.length === 0) console.log(`${s.name}: the same on Convex and D1 (${s.steps.length} steps, ${s.tables.join(", ")})`);
    else {
      failed++;
      console.log(`${s.name}: ${found.length} difference${found.length === 1 ? "" : "s"}\n  ${found.join("\n  ")}`);
    }
  }
}
if (failed > 0) process.exitCode = 1;
