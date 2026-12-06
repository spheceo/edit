import { readdirSync, statSync } from "node:fs";
import { join } from "node:path";

import { stringify } from "../../../apps/relay/src/db/cjson";
import type { D1 } from "../../../apps/relay/src/db/d1";
import { decode, encode } from "../../../apps/relay/src/db/ids";
import { local } from "../../../apps/relay/src/db/local";
import type { Effect, PortCaller, PortCtx } from "../../../apps/relay/src/db/port-kit";
import { answerOf } from "../../../apps/relay/src/db/ports";
import { insertOf, lineOf, rowOf, SCHEMA } from "../../../apps/relay/src/db/rows";
import { needAccounts } from "../paths";

/**
 * The scenario runner (D1_REWRITE.md, "Each write's real contract"): one
 * ordered scenario, run against accounts' own Convex functions in memory
 * (convex-test, as accounts' tests run them) and against their D1 ports
 * (apps/relay/src/db/ports.ts, on a local D1), with the same clock and the
 * same made-up values on both, and every difference listed: each step's answer
 * or typed refusal, the final rows of the tables it names, and the work each
 * side set off (Convex's scheduled functions; a port's `ctx.effects`).
 *
 * A porter writes a scenario beside this file (seen.ts is the example) and
 * runs `bun scripts/d1/scenarios/run.ts <name>`: a port is done when its
 * scenarios list no difference. `differences(scenario)` is the helper a test
 * calls the same way.
 *
 * What's compared, so the two can be (they make ids and times their own way):
 * - ids: each side's ids are named by table and order of first appearance
 *   (`editSeen#1`), in the answers first and then the rows;
 * - times: `_creationTime` to the millisecond (convex-test spaces writes in
 *   one millisecond by 0.001);
 * - made-up values: both sides draw from the same seeded stream
 *   (`crypto.getRandomValues` and `randomUUID` in Convex; `ctx.random` in a
 *   port), and a port's row ids from a stream of their own, so a token one
 *   side makes is the token the other makes;
 * - the clock: each step runs at its own time (`wait` after the last, a
 *   second by default), Date.now in Convex, `ctx.now()` in a port.
 * - the service token is added for Convex (the relay's), never for a port.
 * - a signed-in person (a step's `identity`: the review site's reviewers) is
 *   Convex's `withIdentity` and a port's `ctx.identity`, the same claims.
 * - what an earlier step answered, or a seed row's id, is named in a later
 *   step's arguments as `"$3.noteId"` (step 3's answer, then its path) or
 *   `"$seed.reviews.0"`: each side gives its own (`refs`). A seed field
 *   `"$storage"` is a stored file's id on each side (`editProjects.body`).
 * - Convex runs with the deployment's settings dev and prod have (`DEPLOYMENT`),
 *   which the ports keep as constants.
 *
 * Needs the accounts repo beside this checkout, with its dependencies
 * installed (`bun install` there).
 */

export type Caller = PortCaller | null;

export type Step = {
  /** Who calls, as the relay sends it (null: no person, as the relay's own calls). */
  as: Caller;
  call: string;
  kind?: "query" | "mutation";
  args?: Record<string, unknown>;
  /** Milliseconds since the step before (1000 when not said). */
  wait?: number;
  note?: string;
  /** Who signed the call (Convex's `ctx.auth`; the review site's reviewers), with their token's claims. */
  identity?: Identity;
};

/** A signed-in person as their token says: accounts' issuer and the review site's `app_id` unless given. */
export type Identity = { subject: string; name?: string; email?: string; pictureUrl?: string; app_id?: string; issuer?: string };

const ACCOUNTS_ISSUER = "https://accounts.spheceo.com";
const identityOf = (identity: Identity) => ({ issuer: ACCOUNTS_ISSUER, app_id: "feedback", ...identity });

/** The Convex deployment's settings the functions read, as dev and prod have them (Dec 6): the ports' constants. */
export const DEPLOYMENT: Record<string, string> = { REVIEW_PAGE_SIGNIN: "required", REVIEW_SITE_URL: "https://feedback.spheceo.com" };

/** What `"$…"` arguments name, on one side: each step's outcome so far, and each seeded table's ids in order. */
type Refs = { outcomes: Outcome[]; seeds: Record<string, string[]> };

/** A value with every `"$<step>.<path>"` and `"$seed.<table>.<i>"` in it replaced by what it names on this side. */
export function resolve(value: unknown, refs: Refs): unknown {
  if (typeof value === "string" && value.startsWith("$") && value !== "$storage") {
    const [head, ...path] = value.slice(1).split(".");
    let found: unknown;
    if (head === "seed") found = refs.seeds[path.shift() ?? ""];
    else {
      const outcome = refs.outcomes[Number(head) - 1] as { value?: unknown } | undefined;
      found = outcome !== undefined && "value" in outcome ? outcome.value : undefined;
    }
    for (const part of path) found = found !== null && typeof found === "object" ? (found as Record<string, unknown>)[part] : undefined;
    // Not there on this side (the step it names was refused here): a value neither side has, so the difference shows in the answers.
    return found === undefined ? `(nothing at ${value})` : found;
  }
  if (Array.isArray(value)) return value.map((item) => resolve(item, refs));
  if (value !== null && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, resolve(item, refs)]));
  return value;
}

export type Scenario = {
  name: string;
  /** The tables whose rows are compared at the end. */
  tables: string[];
  /** The first step's time (Date.now() is never read: the same every run). */
  start?: number;
  /** Rows there before the first step, by table (Convex's fields only). */
  seed?: Record<string, Record<string, unknown>[]>;
  steps: Step[];
};

export type Outcome = { value: unknown } | { refused: unknown } | { badArgs: true } | { crashed: string };

export type Run = {
  outcomes: Outcome[];
  /** Each compared table's rows: their fields, `_id`, and `_creationTime` to the millisecond. */
  rows: Record<string, Record<string, unknown>[]>;
  effects: Effect[];
  /** Which table each of this side's ids is in. */
  tableOfId: (id: string) => string | null;
};

const START = 1_800_000_000_000;
/**
 * Seed rows are written this long before the first step: convex-test starts a function no earlier than the
 * millisecond after the last commit, so a first step in the seeds' millisecond would run a millisecond late.
 */
const SEEDED_BEFORE = 1000;
const SERVICE_TOKEN = "scenario-service-token-".padEnd(48, "s");

/** A scenario, checked: its tables exist, its calls are named. */
export function scenario(s: Scenario): Scenario {
  for (const table of [...s.tables, ...Object.keys(s.seed ?? {})]) if (SCHEMA.tables[table] === undefined) throw new Error(`${s.name}: no table ${table}.`);
  return s;
}

/** A seeded stream of bytes (xorshift128+ over a string seed): the same values every run, on both sides. */
export function stream(seed: string): (length: number) => Uint8Array {
  let a = 0x9e3779b9;
  let b = 0x85ebca6b;
  for (const char of seed) {
    a = Math.imul(a ^ char.charCodeAt(0), 0x27d4eb2d) >>> 0;
    b = Math.imul(b ^ a, 0x165667b1) >>> 0;
  }
  return (length) => {
    const out = new Uint8Array(length);
    for (let i = 0; i < length; i++) {
      let x = a;
      const y = b;
      a = y;
      x ^= x << 23;
      x ^= x >>> 17;
      x ^= y ^ (y >>> 26);
      b = x >>> 0;
      out[i] = (a + b) & 0xff;
    }
    return out;
  };
}

const uuidOf = (bytes: Uint8Array) => {
  const h = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-4${h.slice(13, 16)}-${((parseInt(h[16], 16) & 3) | 8).toString(16)}${h.slice(17, 20)}-${h.slice(20, 32)}`;
};

const timesOf = (s: Scenario) => {
  let at = s.start ?? START;
  return s.steps.map((step, i) => (at += i === 0 ? 0 : (step.wait ?? 1000)));
};

const argsOf = (step: Step, refs: Refs) => ({ ...(resolve(step.args ?? {}, refs) as Record<string, unknown>), ...(step.as === null ? {} : { caller: step.as }) });

const kindOf = (step: Step) => step.kind ?? (/:(list|get|count|read)/.test(step.call) ? "query" : "mutation");

// ---------------------------------------------------------------- Convex (convex-test)

function filesUnder(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) return filesUnder(path);
    return /\.(ts|js)$/.test(name) && !name.endsWith(".d.ts") ? [path] : [];
  });
}

/** accounts' Convex functions in memory, the scenario run against them. */
export async function onConvex(s: Scenario): Promise<Run> {
  const accounts = needAccounts();
  const convexDir = join(accounts, "convex");
  const from = (specifier: string) => import.meta.resolve(specifier, `file://${convexDir}/`);
  const { convexTest } = (await import(from("convex-test"))) as { convexTest: (schema: unknown, modules: Record<string, () => Promise<unknown>>) => ConvexT };
  const { makeFunctionReference } = (await import(from("convex/server"))) as { makeFunctionReference: (name: string) => unknown };
  const schema = ((await import(join(convexDir, "schema.ts"))) as { default: unknown }).default;
  const modules = Object.fromEntries(filesUnder(convexDir).map((path) => [path, () => import(path)]));

  const realNow = Date.now;
  const realCrypto = globalThis.crypto;
  const realToken = process.env.CONVEX_SERVICE_TOKEN;
  let clock = (s.start ?? START) - SEEDED_BEFORE;
  const values = stream(`${s.name}:values`);
  Date.now = () => clock;
  globalThis.crypto = {
    subtle: realCrypto.subtle,
    getRandomValues: <T extends ArrayBufferView | null>(array: T) => {
      if (array !== null) new Uint8Array(array.buffer, array.byteOffset, array.byteLength).set(values(array.byteLength));
      return array;
    },
    randomUUID: () => uuidOf(values(16)) as `${string}-${string}-${string}-${string}-${string}`,
  } as Crypto;
  process.env.CONVEX_SERVICE_TOKEN = SERVICE_TOKEN;
  const realDeployment = Object.fromEntries(Object.keys(DEPLOYMENT).map((name) => [name, process.env[name]]));
  Object.assign(process.env, DEPLOYMENT);
  try {
    const t = convexTest(schema, modules);
    // Every seed in one commit: convex-test moves each later commit a millisecond on, and D1 writes them all at once.
    const seeds: Refs["seeds"] = {};
    await t.run(async (ctx) => {
      for (const [table, rows] of Object.entries(s.seed ?? {})) {
        seeds[table] = [];
        for (const row of rows) {
          const stored = Object.values(row).includes("$storage") ? await ctx.storage.store(new Blob(["{}"])) : null;
          const fields = Object.fromEntries(Object.entries(resolve(row, { outcomes: [], seeds }) as Record<string, unknown>).map(([key, value]) => [key, value === "$storage" ? stored : value]));
          seeds[table].push(await ctx.db.insert(table, fields));
        }
      }
    });
    const outcomes: Outcome[] = [];
    const times = timesOf(s);
    for (const [i, step] of s.steps.entries()) {
      clock = times[i];
      const reference = makeFunctionReference(step.call);
      const args = { ...argsOf(step, { outcomes, seeds }), token: SERVICE_TOKEN };
      const as = step.identity === undefined ? t : t.withIdentity(identityOf(step.identity));
      try {
        outcomes.push({ value: (await (kindOf(step) === "query" ? as.query(reference, args) : as.mutation(reference, args))) ?? null });
      } catch (error) {
        outcomes.push(convexRefusal(error));
      }
    }
    const rows: Run["rows"] = {};
    for (const table of s.tables) rows[table] = (await t.run((ctx) => ctx.db.query(table).collect())) as Record<string, unknown>[];
    const scheduled = (await t.run((ctx) => ctx.db.system.query("_scheduled_functions").collect())) as { name: string; args: Record<string, unknown>[] }[];
    const effects = scheduled.map((one) => {
      const { token: _token, ...args } = one.args[0] ?? {};
      return { name: one.name.replace(/\.js$/, "").replace(/\.ts$/, ""), args };
    });
    // convex-test's ids are a counter and the table's name (not Convex's format).
    const names = Object.keys(SCHEMA.tables).sort((a, b) => b.length - a.length);
    return { outcomes, rows: settle(rows), effects, tableOfId: (id) => (/^\d+[A-Za-z_]+$/.test(id) ? (names.find((name) => id.endsWith(name) && /^\d+$/.test(id.slice(0, -name.length))) ?? null) : null) };
  } finally {
    Date.now = realNow;
    globalThis.crypto = realCrypto;
    if (realToken === undefined) delete process.env.CONVEX_SERVICE_TOKEN;
    else process.env.CONVEX_SERVICE_TOKEN = realToken;
    for (const [name, value] of Object.entries(realDeployment)) {
      if (value === undefined) delete process.env[name];
      else process.env[name] = value;
    }
  }
}

type ConvexCtx = {
  db: { insert(table: string, row: Record<string, unknown>): Promise<string>; query(table: string): { collect(): Promise<unknown[]> }; system: { query(table: string): { collect(): Promise<unknown[]> } } };
  storage: { store(blob: Blob): Promise<string> };
};
type ConvexCalls = {
  query(reference: unknown, args: Record<string, unknown>): Promise<unknown>;
  mutation(reference: unknown, args: Record<string, unknown>): Promise<unknown>;
};
type ConvexT = ConvexCalls & {
  run<T>(fn: (ctx: ConvexCtx) => Promise<T>): Promise<T>;
  withIdentity(identity: Record<string, unknown>): ConvexCalls;
};

function convexRefusal(error: unknown): Outcome {
  if (error !== null && typeof error === "object" && "data" in error) return { refused: (error as { data: unknown }).data };
  const message = error instanceof Error ? error.message : String(error);
  if (/ArgumentValidationError|[Vv]alidator error|does not match validator/.test(message)) return { badArgs: true };
  return { crashed: message.split("\n")[0] };
}

// ---------------------------------------------------------------- D1 (the ports)

/** The ports on a fresh local D1, the scenario run against them. */
export async function onD1(s: Scenario): Promise<Run> {
  const target = await local();
  try {
    const db = target.db;
    const numbers = new Map(Object.keys(SCHEMA.tables).map((name, i) => [name, name === "_storage" ? 540 : 10_001 + i]));
    await db.batch([...numbers].map(([name, number]) => db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, number)));
    const tableOf = new Map([...numbers].map(([name, number]) => [number, name]));
    let clock = (s.start ?? START) - SEEDED_BEFORE;
    const ids = stream(`${s.name}:ids`);
    const seeds: Refs["seeds"] = {};
    // As convex-test spaces one commit's inserts: each a microsecond after the last.
    let made = 0;
    for (const [table, rows] of Object.entries(s.seed ?? {})) {
      const home = homeOf(target, table);
      seeds[table] = [];
      for (const row of rows) {
        const id = encode(numbers.get(table)!, ids(16));
        const fields = Object.fromEntries(Object.entries(resolve(row, { outcomes: [], seeds }) as Record<string, unknown>).map(([key, value]) => [key, value === "$storage" ? encode(numbers.get("_storage")!, ids(16)) : value]));
        const { row: values, problems } = rowOf(table, stringify({ _id: id, _creationTime: clock + made++ * 0.001, ...fields }));
        if (problems.length > 0) throw new Error(`${s.name}: a ${table} seed row doesn't fit: ${problems.join(", ")}`);
        const { sql, values: bound } = insertOf(table, values);
        await home.prepare(sql).bind(...bound).run();
        seeds[table].push(id);
      }
    }
    const effects: Effect[] = [];
    const ctx: PortCtx = { db, now: () => clock, random: stream(`${s.name}:values`), ids, origin: "https://relay.scenario", effects };
    const outcomes: Outcome[] = [];
    const times = timesOf(s);
    for (const [i, step] of s.steps.entries()) {
      clock = times[i];
      try {
        const signed: PortCtx = step.identity === undefined ? ctx : { ...ctx, identity: identityOf(step.identity) };
        const answer = (await answerOf(step.call, kindOf(step), signed, argsOf(step, { outcomes, seeds }))) as { status: string; value?: unknown; errorMessage?: string; errorData?: unknown };
        if (answer.status === "success") outcomes.push({ value: answer.value ?? null });
        else if (answer.errorData !== undefined) outcomes.push({ refused: answer.errorData });
        else if (answer.errorMessage?.startsWith("ArgumentValidationError")) outcomes.push({ badArgs: true });
        else outcomes.push({ crashed: answer.errorMessage ?? "" });
      } catch (error) {
        outcomes.push({ crashed: error instanceof Error ? error.message : String(error) });
      }
    }
    const rows: Run["rows"] = {};
    for (const table of s.tables) {
      const found = (await homeOf(target, table).prepare(`SELECT * FROM "${table}"`).all()).results;
      rows[table] = found.map((row) => JSON.parse(lineOf(table, row)) as Record<string, unknown>);
    }
    return { outcomes, rows: settle(rows), effects, tableOfId: (id) => tableOf.get(decode(id)?.table ?? -1) ?? null };
  } finally {
    await target.dispose();
  }
}

const homeOf = (target: { db: D1; machines: D1 }, table: string) => (SCHEMA.tables[table].home === "machines" ? target.machines : target.db);

/**
 * Rows in the order they were made (rows one write makes in the same millisecond are a microsecond apart on both
 * sides, so they keep their order), then `_creationTime` to the millisecond.
 */
function settle(rows: Run["rows"]): Run["rows"] {
  const out: Run["rows"] = {};
  for (const [table, list] of Object.entries(rows)) {
    out[table] = [...list]
      .sort((a, b) => Number(a._creationTime) - Number(b._creationTime) || canonical(a).localeCompare(canonical(b)))
      .map((row) => ({ ...row, _creationTime: Math.floor(Number(row._creationTime)) }));
  }
  return out;
}

// ---------------------------------------------------------------- comparing

/** JSON with keys in order, so two values compare as text. */
function canonical(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonical).join(",")}]`;
  if (value !== null && typeof value === "object") {
    return `{${Object.keys(value)
      .sort()
      .filter((key) => (value as Record<string, unknown>)[key] !== undefined)
      .map((key) => `${JSON.stringify(key)}:${canonical((value as Record<string, unknown>)[key])}`)
      .join(",")}}`;
  }
  if (typeof value === "bigint") return `${value}n`;
  return JSON.stringify(value) ?? "undefined";
}

/** Every id of a side named by table and first appearance (answers, then rows in order, then effects). */
function named(run: Run): { outcomes: Outcome[]; rows: Run["rows"]; effects: Effect[] } {
  const labels = new Map<string, string>();
  const counts = new Map<string, number>();
  const nameOf = (id: string): string | null => {
    const table = run.tableOfId(id);
    if (table === null) return null;
    let name = labels.get(id);
    if (name === undefined) {
      const n = (counts.get(table) ?? 0) + 1;
      counts.set(table, n);
      labels.set(id, (name = `${table}#${n}`));
    }
    return name;
  };
  const label = (value: unknown): unknown => {
    if (typeof value === "string") {
      // An id, or a message naming one ("Note <id> has no time to move.").
      return nameOf(value) ?? value.replace(/[0-9A-Za-z_]{16,}/g, (word) => nameOf(word) ?? word);
    }
    if (Array.isArray(value)) return value.map(label);
    if (value !== null && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, label(item)]));
    return value;
  };
  const outcomes = run.outcomes.map((outcome) => label(outcome) as Outcome);
  const rows = Object.fromEntries(Object.entries(run.rows).map(([table, list]) => [table, list.map((row) => label(row) as Record<string, unknown>)]));
  return { outcomes, rows, effects: run.effects.map((effect) => label(effect) as Effect) };
}

/** Every difference between Convex's run of a scenario and its ports' (empty: the ports keep Convex's contract here). */
export async function differences(s: Scenario): Promise<string[]> {
  const convex = named(await onConvex(s));
  const d1 = named(await onD1(s));
  const out: string[] = [];
  for (const [i, step] of s.steps.entries()) {
    const a = canonical(convex.outcomes[i]);
    const b = canonical(d1.outcomes[i]);
    if (a !== b) out.push(`step ${i + 1} ${step.call}${step.note ? ` (${step.note})` : ""}:\n    Convex ${a}\n    D1     ${b}`);
  }
  for (const table of s.tables) {
    const a = convex.rows[table].map(canonical);
    const b = d1.rows[table].map(canonical);
    if (a.length !== b.length) out.push(`${table}: ${a.length} rows in Convex, ${b.length} on D1`);
    for (let i = 0; i < Math.max(a.length, b.length); i++) if (a[i] !== b[i]) out.push(`${table} row ${i + 1}:\n    Convex ${a[i] ?? "(none)"}\n    D1     ${b[i] ?? "(none)"}`);
  }
  const effectsA = convex.effects.map(canonical).sort();
  const effectsB = d1.effects.map(canonical).sort();
  if (canonical(effectsA) !== canonical(effectsB)) out.push(`work set off:\n    Convex ${effectsA.join(" ") || "(none)"}\n    D1     ${effectsB.join(" ") || "(none)"}`);
  return out;
}
