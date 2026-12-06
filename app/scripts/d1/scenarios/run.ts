import { readdirSync } from "node:fs";
import { join } from "node:path";

import { differences, onConvex, type Scenario } from "./runner";

/**
 * Runs the scenarios (runner.ts) against Convex and the D1 ports and lists
 * every difference; exit 1 if there is one.
 *
 *   bun scripts/d1/scenarios/run.ts                  every scenario here
 *   bun scripts/d1/scenarios/run.ts seen …           the files named (a file may hold several)
 *   bun scripts/d1/scenarios/run.ts --show seen …    and what Convex answered each step, to check a scenario
 *                                                    tests what it says (a refusal where an answer was meant)
 *
 * A file's default export is a scenario, a list of them, or a check of its
 * own (`{name, check}`, for what isn't a Convex function: the access checks,
 * the helpers other areas call), which answers its differences the same way.
 * A file starting with `_`, or with no default export, is what scenarios share.
 */

export type Check = { name: string; check(): Promise<string[]> };

const here = import.meta.dirname;
const show = process.argv.includes("--show");
const named = process.argv.slice(2).filter((arg) => arg !== "--show");
const files = readdirSync(here).filter((name) => name.endsWith(".ts") && !name.startsWith("_") && name !== "runner.ts" && name !== "run.ts" && (named.length === 0 || named.includes(name.slice(0, -3))));
if (files.length === 0) throw new Error(`No scenario called ${named.join(", ")}.`);

const report = (name: string, found: string[], same: string): void => {
  if (found.length === 0) console.log(`${name}: ${same}`);
  else {
    failed++;
    console.log(`${name}: ${found.length} difference${found.length === 1 ? "" : "s"}\n  ${found.join("\n  ")}`);
  }
};

let failed = 0;
for (const file of files.sort()) {
  const given = ((await import(join(here, file))) as { default?: Scenario | Scenario[] | Check }).default;
  if (given === undefined) continue;
  for (const s of Array.isArray(given) ? given : [given]) {
    if ("check" in s) {
      report(s.name, await s.check(), "nothing differs");
      continue;
    }
    if (show) {
      const { outcomes } = await onConvex(s);
      for (const [i, step] of s.steps.entries()) console.log(`  ${i + 1} ${step.call}${step.note ? ` (${step.note})` : ""}: ${JSON.stringify(outcomes[i]).slice(0, 400)}`);
    }
    report(s.name, await differences(s), `the same on Convex and D1 (${s.steps.length} steps, ${s.tables.join(", ")})`);
  }
}
if (failed > 0) process.exitCode = 1;
