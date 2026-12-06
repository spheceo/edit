import { join } from "node:path";

import { onConvex, type Scenario } from "../runner";

/**
 * Prints what Convex answered at each step of a scenario, so a porter sees
 * the scenario tests what it means to (a step both sides refuse the same
 * wrong way passes too):
 *
 *   bun scripts/d1/scenarios/cast/show.ts ideas
 */

const name = process.argv[2];
if (name === undefined) throw new Error("Name a scenario: bun scripts/d1/scenarios/cast/show.ts <name>");
const s = ((await import(join(import.meta.dirname, "..", `${name}.ts`))) as { default: Scenario }).default;
const run = await onConvex(s);
for (const [i, step] of s.steps.entries()) {
  const text = JSON.stringify(run.outcomes[i]);
  console.log(`${i + 1}. ${step.call}${step.note ? ` (${step.note})` : ""}: ${text.length > 240 ? `${text.slice(0, 240)}…` : text}`);
}
