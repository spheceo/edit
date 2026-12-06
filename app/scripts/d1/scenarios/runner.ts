import { readdirSync, statSync } from "node:fs";
import { join } from "node:path";

import { stringify } from "../../../apps/relay/src/db/cjson";
import type { D1 } from "../../../apps/relay/src/db/d1";
import { decode, encode } from "../../../apps/relay/src/db/ids";
import { local } from "../../../apps/relay/src/db/local";
import type { Effect, Port, PortCaller, PortCtx } from "../../../apps/relay/src/db/port-kit";
import { answerOf, PORTS } from "../../../apps/relay/src/db/ports";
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
 * - the service token is added for Convex (the relay's, and the accounts
 *   Worker's), never for a port;
 * - a step's argument (or a seed's field) can name a row made earlier, each
 *   side its own: `{ $seed: [table, n] }` (the nth seed row of a table, from
 *   0), `{ $from: [step, "path"] }` (a field of an earlier step's answer,
 *   steps from 1); a step's `opaque` fields (a page's cursor) are each side's
 *   own, compared only as given or not;
 * - a scenario's `env` is what Convex reads from `process.env` and a port from
 *   `ctx.env` (accounts' ACCOUNTS_ACTOR_KEY);
 * - seed rows are made a second before the first step, a thousandth of a
 *   millisecond apart, as convex-test makes them.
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
  /** Its arguments; or made from this side's ids (`resolve` a `$seed` or `$from`), for what's computed from one (a signed proof). */
  args?: Record<string, unknown> | ((resolve: (value: unknown) => unknown) => Promise<Record<string, unknown>> | Record<string, unknown>);
  /** Milliseconds since the step before (1000 when not said). */
  wait?: number;
  note?: string;
  /** Paths in the answer that are each side's own (a cursor): compared only as given or not. */
  opaque?: string[];
};

export type Scenario = {
  name: string;
  /** The tables whose rows are compared at the end. */
  tables: string[];
  /** The first step's time (Date.now() is never read: the same every run). */
  start?: number;
  /** Rows there before the first step, by table (Convex's fields only; `$gone: true`: made, then deleted, so its id names nothing; `_storage`: D1's row, a file stored on Convex). */
  seed?: Record<string, Record<string, unknown>[]>;
  /** What Convex reads from `process.env` and a port from `ctx.env`. */
  env?: Record<string, string>;
  /**
   * Functions of the scenario's own on each side, for what isn't a Convex
   * function itself (the access checks, the helpers other areas' mutations
   * call): Convex modules by name (`probe` → `probe:fn`) as files, and the
   * D1 ports of the same names.
   */
  convexModules?: Record<string, string>;
  ports?: [string, Port][];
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

/** One side's ids so far: its seed rows' and its answers, for `$seed` and `$from`. */
type Made = { seeds: Map<string, string[]>; outcomes: Outcome[] };

function pathIn(value: unknown, path: string): unknown {
  let at = value;
  for (const part of path.split(".").filter((p) => p !== "")) at = at !== null && typeof at === "object" ? (at as Record<string, unknown>)[part] : undefined;
  return at;
}

/** A step's arguments (or a seed row) with each `$seed` and `$from` as this side has it. */
function resolved(value: unknown, made: Made): unknown {
  if (Array.isArray(value)) return value.map((item) => resolved(item, made));
  if (value === null || typeof value !== "object") return value;
  const record = value as Record<string, unknown>;
  if (Array.isArray(record.$seed)) {
    const [table, n] = record.$seed as [string, number];
    const id = made.seeds.get(table)?.[n];
    if (id === undefined) throw new Error(`No seed row ${table}[${n}].`);
    return id;
  }
  if (Array.isArray(record.$from)) {
    const [step, path] = record.$from as [number, string];
    const outcome = made.outcomes[step - 1];
    if (outcome === undefined || !("value" in outcome)) throw new Error(`Step ${step} gave no answer to take ${path} from.`);
    return pathIn(outcome.value, path);
  }
  return Object.fromEntries(Object.entries(record).map(([key, item]) => [key, resolved(item, made)]));
}

async function argsOf(step: Step, made: Made): Promise<Record<string, unknown>> {
  const given = typeof step.args === "function" ? await step.args((value) => resolved(value, made)) : (resolved(step.args ?? {}, made) as Record<string, unknown>);
  return { ...given, ...(step.as === null ? {} : { caller: step.as }) };
}

const seedTime = (s: Scenario) => (s.start ?? START) - 1000;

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
  const modules: Record<string, () => Promise<unknown>> = Object.fromEntries(filesUnder(convexDir).map((path) => [path, () => import(path)]));
  for (const [name, file] of Object.entries(s.convexModules ?? {})) modules[join(convexDir, `${name}.ts`)] = () => import(file);

  const realNow = Date.now;
  const realCrypto = globalThis.crypto;
  const realToken = process.env.CONVEX_SERVICE_TOKEN;
  const realEnv = Object.fromEntries(["ACCOUNTS_SERVICE_TOKEN", ...Object.keys(s.env ?? {})].map((key) => [key, process.env[key]]));
  let clock = seedTime(s);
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
  process.env.ACCOUNTS_SERVICE_TOKEN = SERVICE_TOKEN;
  for (const [key, value] of Object.entries(s.env ?? {})) process.env[key] = value;
  try {
    const t = convexTest(schema, modules);
    const outcomes: Outcome[] = [];
    const made: Made = { seeds: new Map(), outcomes };
    // One transaction, so convex-test's clock doesn't move between tables (it moves a millisecond per commit when frozen).
    await t.run(async (ctx) => {
      const gone: string[] = [];
      for (const [table, rows] of Object.entries(s.seed ?? {})) {
        const ids: string[] = [];
        made.seeds.set(table, ids);
        for (const { $gone, ...row } of rows) {
          // A stored file is made by storing it (its row is Convex's own); D1's is the row given.
          if (table === "_storage") {
            ids.push(await ctx.storage.store(new Blob([JSON.stringify(row, (_, value) => (typeof value === "bigint" ? String(value) : value))])));
            continue;
          }
          ids.push(await ctx.db.insert(table, resolved(row, made) as Record<string, unknown>));
          if ($gone === true) gone.push(ids[ids.length - 1]);
        }
      }
      for (const id of gone) await ctx.db.delete(id);
    });
    const times = timesOf(s);
    for (const [i, step] of s.steps.entries()) {
      clock = times[i];
      const reference = makeFunctionReference(step.call);
      const args = { ...(await argsOf(step, made)), token: SERVICE_TOKEN };
      try {
        outcomes.push({ value: (await (kindOf(step) === "query" ? t.query(reference, args) : t.mutation(reference, args))) ?? null });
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
    for (const [key, value] of Object.entries(realEnv)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  }
}

type ConvexCtx = { storage: { store(blob: Blob): Promise<string> }; db: { insert(table: string, row: Record<string, unknown>): Promise<string>; delete(id: string): Promise<void>; query(table: string): { collect(): Promise<unknown[]> }; system: { query(table: string): { collect(): Promise<unknown[]> } } } };
type ConvexT = {
  run<T>(fn: (ctx: ConvexCtx) => Promise<T>): Promise<T>;
  query(reference: unknown, args: Record<string, unknown>): Promise<unknown>;
  mutation(reference: unknown, args: Record<string, unknown>): Promise<unknown>;
};

function convexRefusal(error: unknown): Outcome {
  if (error !== null && typeof error === "object" && "data" in error) return { refused: (error as { data: unknown }).data };
  const message = error instanceof Error ? error.message : String(error);
  if (/ArgumentValidationError|[Vv]alidator error|does not match validator/.test(message)) {
    if (process.env.SCENARIO_DEBUG) console.error(message);
    return { badArgs: true };
  }
  return { crashed: message.split("\n")[0] };
}

// ---------------------------------------------------------------- D1 (the ports)

/** The ports on a fresh local D1, the scenario run against them. */
export async function onD1(s: Scenario): Promise<Run> {
  const target = await local();
  for (const [name, port] of s.ports ?? []) PORTS.set(name, port);
  try {
    const db = target.db;
    const numbers = new Map(Object.keys(SCHEMA.tables).map((name, i) => [name, name === "_storage" ? 540 : 10_001 + i]));
    await db.batch([...numbers].map(([name, number]) => db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, number)));
    const tableOf = new Map([...numbers].map(([name, number]) => [number, name]));
    let clock = s.start ?? START;
    const ids = stream(`${s.name}:ids`);
    const outcomes: Outcome[] = [];
    const made: Made = { seeds: new Map(), outcomes };
    let seededAt = 0;
    for (const [table, rows] of Object.entries(s.seed ?? {})) {
      const home = homeOf(target, table);
      const made_: string[] = [];
      made.seeds.set(table, made_);
      for (const { $gone, ...row } of rows) {
        const _id = encode(numbers.get(table)!, ids(16));
        made_.push(_id);
        const { row: values, problems } = rowOf(table, stringify({ _id, _creationTime: (seededAt = seededAt === 0 ? seedTime(s) : seededAt + 0.001), ...(resolved(row, made) as Record<string, unknown>) }));
        // D1's own columns (a stored file's R2 key) are the seed's to give, beside Convex's fields.
        for (const column of SCHEMA.tables[table].extra) {
          if (row[column.name] !== undefined) values[column.name] = row[column.name] as string;
        }
        const left = problems.filter((problem) => !SCHEMA.tables[table].extra.some((column) => problem.startsWith(`${column.name}:`)));
        if (left.length > 0) throw new Error(`${s.name}: a ${table} seed row doesn't fit: ${left.join(", ")}`);
        if ($gone === true) continue;
        const { sql, values: bound } = insertOf(table, values);
        await home.prepare(sql).bind(...bound).run();
      }
    }
    const effects: Effect[] = [];
    const ctx: PortCtx = { db, now: () => clock, random: stream(`${s.name}:values`), ids, origin: "https://relay.scenario", effects, env: { ...(s.env ?? {}) } };
    const times = timesOf(s);
    for (const [i, step] of s.steps.entries()) {
      clock = times[i];
      try {
        const answer = (await answerOf(step.call, kindOf(step), ctx, await argsOf(step, made))) as { status: string; value?: unknown; errorMessage?: string; errorData?: unknown };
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
    for (const [name] of s.ports ?? []) PORTS.delete(name);
    await target.dispose();
  }
}

const homeOf = (target: { db: D1; machines: D1 }, table: string) => (SCHEMA.tables[table].home === "machines" ? target.machines : target.db);

/** Rows in the order they were made (each side's own times), then `_creationTime` to the millisecond. */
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
  const label = (value: unknown): unknown => {
    if (typeof value === "string") {
      const table = run.tableOfId(value);
      if (table === null) return value;
      let name = labels.get(value);
      if (name === undefined) {
        const n = (counts.get(table) ?? 0) + 1;
        counts.set(table, n);
        labels.set(value, (name = `${table}#${n}`));
      }
      return name;
    }
    if (Array.isArray(value)) return value.map(label);
    if (value !== null && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, label(item)]));
    return value;
  };
  const outcomes = run.outcomes.map((outcome) => label(outcome) as Outcome);
  const rows = Object.fromEntries(Object.entries(run.rows).map(([table, list]) => [table, list.map((row) => label(row) as Record<string, unknown>)]));
  return { outcomes, rows, effects: run.effects.map((effect) => label(effect) as Effect) };
}

/** An answer with its opaque fields as given or not (each side's own cursor, say). */
function masked(outcome: Outcome, opaque: string[] | undefined): Outcome {
  if (opaque === undefined || outcome === undefined || !("value" in outcome)) return outcome;
  const value = structuredClone(outcome.value) as Record<string, unknown>;
  for (const path of opaque) {
    const parts = path.split(".");
    const last = parts.pop()!;
    const parent = parts.length === 0 ? value : (pathIn(value, parts.join(".")) as Record<string, unknown> | undefined);
    if (parent !== null && typeof parent === "object" && last in parent) parent[last] = parent[last] === null ? null : "(opaque)";
  }
  return { value };
}

/** Every difference between Convex's run of a scenario and its ports' (empty: the ports keep Convex's contract here). */
export async function differences(s: Scenario): Promise<string[]> {
  const convex = named(await onConvex(s));
  const d1 = named(await onD1(s));
  const out: string[] = [];
  for (const [i, step] of s.steps.entries()) {
    const a = canonical(masked(convex.outcomes[i], step.opaque));
    const b = canonical(masked(d1.outcomes[i], step.opaque));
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
