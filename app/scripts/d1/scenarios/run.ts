import { readdirSync } from "node:fs";
import { join } from "node:path";

import { differences, onConvex, type Scenario } from "./runner";

/**
 * Runs the scenarios (runner.ts) against Convex and the D1 ports and lists
 * every difference; exit 1 if there is one.
 *
 *   bun scripts/d1/scenarios/run.ts                  every scenario here
 *   bun scripts/d1/scenarios/run.ts seen …           the ones named
 *   bun scripts/d1/scenarios/run.ts --show seen …    and what Convex answered each step, to check a scenario
 *                                                    tests what it says (a refusal where an answer was meant)
 */

const here = import.meta.dirname;
const show = process.argv.includes("--show");
const named = process.argv.slice(2).filter((arg) => arg !== "--show");
const files = readdirSync(here).filter((name) => name.endsWith(".ts") && name !== "runner.ts" && name !== "run.ts" && (named.length === 0 || named.includes(name.slice(0, -3))));
if (files.length === 0) throw new Error(`No scenario called ${named.join(", ")}.`);

let failed = 0;
for (const file of files.sort()) {
  const s = ((await import(join(here, file))) as { default?: Scenario }).default;
  // A file of what scenarios share (reviews-people.ts) isn't one.
  if (s === undefined) continue;
  if (show) {
    const { outcomes } = await onConvex(s);
    for (const [i, step] of s.steps.entries()) console.log(`  ${i + 1} ${step.call}${step.note ? ` (${step.note})` : ""}: ${JSON.stringify(outcomes[i]).slice(0, 400)}`);
  }
  const found = await differences(s);
  if (found.length === 0) console.log(`${s.name}: the same on Convex and D1 (${s.steps.length} steps, ${s.tables.join(", ")})`);
  else {
    failed++;
    console.log(`${s.name}: ${found.length} difference${found.length === 1 ? "" : "s"}\n  ${found.join("\n  ")}`);
  }
}
if (failed > 0) process.exitCode = 1;
