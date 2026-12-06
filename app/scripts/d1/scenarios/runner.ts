import { readdirSync, statSync } from "node:fs";
import { join } from "node:path";

import type { Area, Kind } from "../../../apps/relay/src/backend/index";
import { stringify } from "../../../apps/relay/src/db/cjson";
import { decode, encode } from "../../../apps/relay/src/db/ids";
import { local } from "../../../apps/relay/src/db/local";
import { creationClock } from "../../../apps/relay/src/db/machines/docs";
import { FARM } from "../../../apps/relay/src/db/machines/farm";
import { localSql } from "../../../apps/relay/src/db/machines/local-sql";
import type { MachinesSql } from "../../../apps/relay/src/db/machines/sql";
import { MachinesStore, whoOf } from "../../../apps/relay/src/db/machines/store";
import { SUPPORT } from "../../../apps/relay/src/db/machines/support";
import type { Effect, PortCaller, PortCtx } from "../../../apps/relay/src/db/port-kit";
import { answerOf } from "../../../apps/relay/src/db/ports";
import { insertOf, lineOf, rowOf, SCHEMA } from "../../../apps/relay/src/db/rows";
import { needAccounts } from "../paths";

/**
 * The scenario runner (D1_REWRITE.md, "Each write's real contract"): one
 * ordered scenario, run against accounts' own Convex functions in memory
 * (convex-test, as accounts' tests run them) and against their D1 ports
 * (apps/relay/src/db/ports.ts, on a local D1; the farm's and remote support's
 * in the Machines object's store, db/machines/store.ts, on a SQLite of its own
 * beside that D1), with the same clock and the same made-up values on both,
 * and every difference listed: each step's answer or typed refusal, the final
 * rows of the tables it names, and the work each side set off (Convex's
 * scheduled functions; a port's `ctx.effects`).
 *
 * A porter writes a scenario beside this file (seen.ts is the example) and
 * runs `bun scripts/d1/scenarios/run.ts <name>`: a port is done when its
 * scenarios list no difference. `differences(scenario)` is the helper a test
 * calls the same way. A file may hold several scenarios (an array).
 *
 * What's compared, so the two can be (they make ids and times their own way):
 * - ids: each side's ids are named by table and order of first appearance
 *   (`editSeen#1`), in the answers first and then the rows;
 * - times: `_creationTime` to the millisecond, rows in the order they were
 *   made (convex-test spaces writes in one millisecond by 0.001, and so does
 *   the Machines store);
 * - made-up values: both sides draw from the same seeded stream
 *   (`crypto.getRandomValues` and `randomUUID` in Convex; `ctx.random` in a
 *   port), and a port's row ids from a stream of their own, so a token one
 *   side makes is the token the other makes;
 * - the clock: each step runs at its own time (`wait` after the last, a
 *   second by default), Date.now in Convex, `ctx.now()` in a port.
 * - who's asking: the relay's `caller` argument for the functions that take
 *   one; for the farm's and remote support's (editFarm:, editSupport:), which
 *   read the person's sign-in (`ctx.auth`), the step's `as` is that sign-in
 *   (convex-test's `withIdentity`), and no argument is added.
 * - the service token is added for Convex (the relay's), never for a port.
 * - editFarm:sweep (Convex's cron) is the Machines object's alarm on D1; a
 *   kick's denial left half done (`_kicks`) at the end is a difference.
 *
 * Needs the accounts repo beside this checkout, with its dependencies
 * installed (`bun install` there).
 */

export type Caller = (PortCaller & { name?: string }) | null;

export type Step = {
  /** Who calls, as the relay sends it (null: no person, as the relay's own calls). */
  as: Caller;
  call: string;
  kind?: "query" | "mutation";
  args?: Record<string, unknown>;
  /** Milliseconds since the step before (1000 when not said). */
  wait?: number;
  note?: string;
};

export type Scenario = {
  name: string;
  /** The tables whose rows are compared at the end. */
  tables: string[];
  /** The first step's time (Date.now() is never read: the same every run). */
  start?: number;
  /** Rows there before the first step, by table (Convex's fields only; `ref` names an earlier seed row's id). */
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
  /** What this side left unfinished (the Machines object's kicks not yet in step with D1). */
  unfinished?: string[];
};

const START = 1_800_000_000_000;
const SERVICE_TOKEN = "scenario-service-token-".padEnd(48, "s");
const ISSUER = "https://accounts.spheceo.com";

/** A seed row's id, by its table and its place among that table's seed rows (1 first). */
export const ref = (table: string, n: number) => ({ $ref: table, n });
const isRef = (value: unknown): value is { $ref: string; n: number } => typeof value === "object" && value !== null && "$ref" in value;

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

/** The farm's and remote support's functions: by sign-in, not a `caller` argument (and run in the Machines store on D1). */
const MACHINE_MODULES: Record<string, Area> = { editFarm: "farm", editSupport: "support" };
const machineOf = (call: string): { area: Area; name: string } | null => {
  const [module, name] = call.split(":");
  const area = MACHINE_MODULES[module ?? ""];
  return area === undefined || name === undefined ? null : { area, name };
};

const argsOf = (step: Step) => {
  const { name: _name, ...caller } = step.as ?? { name: undefined };
  return { ...(step.args ?? {}), ...(step.as === null || machineOf(step.call) !== null ? {} : { caller }) };
};

const kindOf = (step: Step): Kind => {
  if (step.kind !== undefined) return step.kind;
  const machine = machineOf(step.call);
  if (machine !== null) return ((machine.area === "farm" ? FARM : SUPPORT)[machine.name]?.kind ?? "mutation") === "query" ? "query" : "mutation";
  return /:(list|get|count|read)/.test(step.call) ? "query" : "mutation";
};

/** The sign-in convex-test pretends a step made (editSupport.ts `person` reads it). */
const identityOf = (as: NonNullable<Caller>) => ({ issuer: ISSUER, subject: as.sub, app_id: "edit", admin: as.admin, perms: as.perms, ...(as.name === undefined ? {} : { name: as.name }) });

// ---------------------------------------------------------------- Convex (convex-test)

function filesUnder(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) return filesUnder(path);
    return /\.(ts|js)$/.test(name) && !name.endsWith(".d.ts") ? [path] : [];
  });
}

/** Seed rows with their `ref`s made the ids this side gave the rows they name. */
function resolved(row: Record<string, unknown>, ids: Map<string, string[]>): Record<string, unknown> {
  return Object.fromEntries(
    Object.entries(row).map(([key, value]) => {
      if (!isRef(value)) return [key, value];
      const id = ids.get(value.$ref)?.[value.n - 1];
      if (id === undefined) throw new Error(`No seed row ${value.$ref} #${value.n} before this one.`);
      return [key, id];
    }),
  );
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
  let clock = s.start ?? START;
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
  try {
    const t = convexTest(schema, modules);
    // One transaction: convex-test pins a transaction's time to at least the last commit's, rounded up to the next
    // millisecond, so a third transaction in one millisecond would run a millisecond late.
    const seeded = new Map<string, string[]>();
    await t.run(async (ctx) => {
      for (const [table, rows] of Object.entries(s.seed ?? {})) {
        for (const row of rows) seeded.set(table, [...(seeded.get(table) ?? []), await ctx.db.insert(table, resolved(row, seeded))]);
      }
    });
    const outcomes: Outcome[] = [];
    const times = timesOf(s);
    for (const [i, step] of s.steps.entries()) {
      clock = times[i];
      const reference = makeFunctionReference(step.call);
      const signedIn = machineOf(step.call) !== null;
      const args = signedIn ? argsOf(step) : { ...argsOf(step), token: SERVICE_TOKEN };
      const as = signedIn && step.as !== null ? t.withIdentity(identityOf(step.as)) : t;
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
  }
}

type ConvexCtx = { db: { insert(table: string, row: Record<string, unknown>): Promise<string>; query(table: string): { collect(): Promise<unknown[]> }; system: { query(table: string): { collect(): Promise<unknown[]> } } } };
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

/** The ports on a fresh local D1 (and the Machines store on a SQLite of its own), the scenario run against them. */
export async function onD1(s: Scenario): Promise<Run> {
  const target = await local();
  const machines = await localSql();
  try {
    const db = target.db;
    const numbers = new Map(Object.keys(SCHEMA.tables).map((name, i) => [name, name === "_storage" ? 540 : 10_001 + i]));
    await db.batch([...numbers].map(([name, number]) => db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, number)));
    let clock = s.start ?? START;
    const ids = stream(`${s.name}:ids`);
    const created = creationClock(() => clock);
    const store = new MachinesStore(machines, { d1: db, now: () => clock, ids, created });
    store.migrate();
    for (const [name, number] of numbers) if (SCHEMA.tables[name]?.home === "machines") machines.run('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)', name, number);
    const tableOf = new Map([...numbers].map(([name, number]) => [number, name]));
    const seeded = new Map<string, string[]>();
    for (const [table, rows] of Object.entries(s.seed ?? {})) {
      for (const row of rows) {
        const id = encode(numbers.get(table)!, ids(16));
        const { row: values, problems } = rowOf(table, stringify({ _id: id, _creationTime: created(), ...resolved(row, seeded) }));
        if (problems.length > 0) throw new Error(`${s.name}: a ${table} seed row doesn't fit: ${problems.join(", ")}`);
        const { sql, values: bound } = insertOf(table, values);
        if (SCHEMA.tables[table].home === "machines") machines.run(sql, ...bound);
        else await db.prepare(sql).bind(...bound).run();
        seeded.set(table, [...(seeded.get(table) ?? []), id]);
      }
    }
    const effects: Effect[] = [];
    const ctx: PortCtx = { db, now: () => clock, random: stream(`${s.name}:values`), ids, origin: "https://relay.scenario", effects };
    const outcomes: Outcome[] = [];
    const times = timesOf(s);
    for (const [i, step] of s.steps.entries()) {
      clock = times[i];
      try {
        const machine = machineOf(step.call);
        let answer: { status: string; value?: unknown; errorMessage?: string; errorData?: unknown };
        if (machine !== null && step.call === "editFarm:sweep") answer = { status: "success", value: await store.alarm() };
        else if (machine !== null) answer = await store.call(machine.area, kindOf(step), machine.name, step.args ?? {}, step.as === null ? null : whoOf(step.as));
        else answer = (await answerOf(step.call, kindOf(step), ctx, argsOf(step))) as typeof answer;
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
      const found = SCHEMA.tables[table].home === "machines" ? machines.all(`SELECT * FROM "${table}"`) : (await db.prepare(`SELECT * FROM "${table}"`).all()).results;
      rows[table] = found.map((row) => JSON.parse(lineOf(table, row)) as Record<string, unknown>);
    }
    const unfinished = machines.all('SELECT "machineId", "action" FROM "_kicks"').map((row) => `${String(row.action)} ${String(row.machineId)}`);
    return { outcomes, rows: settle(rows), effects, tableOfId: (id) => tableOf.get(decode(id)?.table ?? -1) ?? null, unfinished };
  } finally {
    machines.close();
    await target.dispose();
  }
}

/** Rows in the order they were made, `_creationTime` to the millisecond. */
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

/** Every difference between Convex's run of a scenario and its ports' (empty: the ports keep Convex's contract here). */
export async function differences(s: Scenario): Promise<string[]> {
  const convexRun = await onConvex(s);
  const d1Run = await onD1(s);
  const convex = named(convexRun);
  const d1 = named(d1Run);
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
  if ((d1Run.unfinished ?? []).length > 0) out.push(`left unfinished on D1: ${d1Run.unfinished!.join(", ")}`);
  return out;
}

export type { MachinesSql };
