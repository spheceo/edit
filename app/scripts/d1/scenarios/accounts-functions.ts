import { readdirSync } from "node:fs";
import { join } from "node:path";

import { ACCOUNTS_FUNCTIONS } from "../../../apps/relay/src/db/accounts-functions";
import { PORTS } from "../../../apps/relay/src/db/ports";
import { SCHEMA } from "../../../apps/relay/src/db/rows";
import { needAccounts } from "../paths";
import type { Check } from "./run";
import type { Scenario } from "./runner";

/**
 * The accounts area is complete only if nothing is left out: every function
 * accounts' convex/accounts.ts exports is in the backend gate's list
 * (accounts-functions.ts) and nothing else is, each has a port of
 * its kind, each is called by an accounts scenario here (`--show` lists
 * which), and every table of convex/accountsSchema.ts is D1's with the same
 * fields and indexes.
 */

type Registered = ((...args: never[]) => unknown) & { isQuery?: boolean; isMutation?: boolean; isAction?: boolean };
type Exported = { indexes: { indexDescriptor: string; fields: string[] }[]; documentType: { value: Record<string, unknown> } };

const check: Check = {
  name: "accounts-functions",
  async check() {
    const convexDir = join(needAccounts(), "convex");
    const module = (await import(join(convexDir, "accounts.ts"))) as Record<string, Registered>;
    const { accountsTables } = (await import(join(convexDir, "accountsSchema.ts"))) as { accountsTables: Record<string, { export(): Exported }> };
    const found: string[] = [];
    const registered = Object.entries(module).filter(([, value]) => typeof value === "function" && (value.isQuery || value.isMutation || value.isAction));
    const functions = new Map(registered.map(([name, value]) => [`accounts:${name}`, value.isQuery ? "query" : value.isMutation ? "mutation" : "action"]));
    const listed = new Set(ACCOUNTS_FUNCTIONS);
    for (const name of functions.keys()) if (!listed.has(name)) found.push(`${name}: in accounts.ts, not in the gate's list`);
    for (const name of listed) if (!functions.has(name)) found.push(`${name}: in the gate's list, not in accounts.ts`);
    for (const [name, kind] of functions) {
      const port = PORTS.get(name);
      if (port === undefined) found.push(`${name}: no port`);
      else if (port.kind !== kind) found.push(`${name}: a ${kind} in Convex, a ${port.kind} port`);
    }

    const calledBy = new Map<string, string[]>();
    const here = import.meta.dirname;
    for (const file of readdirSync(here).filter((name) => name.startsWith("accounts-") && name.endsWith(".ts") && name !== "accounts-functions.ts").sort()) {
      const s = ((await import(join(here, file))) as { default: Scenario | Check }).default;
      if ("check" in s) continue;
      for (const step of s.steps) calledBy.set(step.call, [...new Set([...(calledBy.get(step.call) ?? []), s.name])]);
    }
    for (const name of functions.keys()) if (!calledBy.has(name)) found.push(`${name}: no scenario calls it`);
    if (process.argv.includes("--show")) for (const name of [...functions.keys()].sort()) console.log(`  ${name} (${functions.get(name)}): ${(calledBy.get(name) ?? []).join(", ")}`);

    for (const [table, defined] of Object.entries(accountsTables)) {
      const ours = SCHEMA.tables[table] as unknown as { fields: Record<string, unknown>; indexes: { name: string; fields: string[] }[] } | undefined;
      if (ours === undefined) {
        found.push(`${table}: not in D1's schema`);
        continue;
      }
      const theirs = defined.export();
      if (JSON.stringify(sorted(theirs.documentType.value)) !== JSON.stringify(sorted(ours.fields))) found.push(`${table}: its fields differ from D1's`);
      const indexes = (list: { name: string; fields: string[] }[]) => JSON.stringify(list.map((index) => [index.name, index.fields.filter((field) => field !== "_creationTime")]).sort());
      if (indexes(theirs.indexes.map((index) => ({ name: index.indexDescriptor, fields: index.fields }))) !== indexes(ours.indexes)) found.push(`${table}: its indexes differ from D1's`);
    }
    return found;
  },
};

function sorted(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(sorted);
  if (value === null || typeof value !== "object") return value;
  return Object.fromEntries(Object.entries(value).sort(([a], [b]) => a.localeCompare(b)).map(([key, inner]) => [key, sorted(inner)]));
}

export default check;
