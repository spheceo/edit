import { readdirSync, statSync } from "node:fs";
import { join } from "node:path";

import { BODIES, bodyKey } from "../../../apps/relay/src/db/bodies";
import { float, stringify } from "../../../apps/relay/src/db/cjson";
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
 * - the service token is added for Convex (the relay's), never for a port,
 *   nor for an internal function (`internal`, which takes none);
 * - an id an earlier step was given back (a note's, a cleanup row's): a step's
 *   `args` may be a function of the outcomes so far, each side's own;
 * - stored files (`files`, a project's body): Convex's `ctx.storage` and, on
 *   D1, `_storage` rows with their bytes on a local R2 (`ctx.files`), named in
 *   seed rows as `"$file:<name>"`; table `_storage` compares their metadata,
 *   and every D1 row must have its bytes and every body its row;
 * - a seed row's id in another seed row: `"$row:<table>#<n>"` (its nth row,
 *   from 1), each side's own;
 * - rows in the order they were made (Convex's creation order; D1's rowid);
 * - `mask`: what neither side can make the same (a file's link), shown alike.
 *
 * Needs the accounts repo beside this checkout, with its dependencies
 * installed (`bun install` there).
 */

export type Caller = PortCaller | null;

export type Step = {
  /** Who calls, as the relay sends it (null: no person, as the relay's own calls). */
  as: Caller;
  call: string;
  kind?: "query" | "mutation" | "action";
  /** Its arguments; a function of the outcomes so far (each side's own) when it names what an earlier step made. */
  args?: Record<string, unknown> | ((earlier: Outcome[]) => Record<string, unknown>);
  /** An internal function (no service token; the relay's own jobs call it, never a client). */
  internal?: true;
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
  /** Stored files there before the first step, by name (a seed row names one as `"$file:<name>"`). */
  files?: Record<string, { text: string; contentType?: string }>;
  /** Rows there before the first step, by table (Convex's fields only). */
  seed?: Record<string, Record<string, unknown>[]>;
  steps: Step[];
  /** Each outcome as compared, on both sides: for what neither can make the same (a file's link). */
  mask?: (outcome: Outcome) => Outcome;
};

export type Outcome = { value: unknown } | { refused: unknown } | { badArgs: true } | { crashed: string };

export type Run = {
  outcomes: Outcome[];
  /** Each compared table's rows: their fields, `_id`, and `_creationTime` to the millisecond. */
  rows: Record<string, Record<string, unknown>[]>;
  effects: Effect[];
  /** What's wrong on this side alone (D1: a stored file's row without its bytes, or bytes without a row). */
  problems?: string[];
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

const argsOf = (step: Step, earlier: Outcome[]) => ({ ...(typeof step.args === "function" ? step.args(earlier) : (step.args ?? {})), ...(step.as === null ? {} : { caller: step.as }) });

const kindOf = (step: Step) => step.kind ?? (/:(list|get|count|read)/.test(step.call) ? "query" : "mutation");

/**
 * A seed row with each `"$file:<name>"` the id that side gave the file, and each `"$row:<table>#<n>"` the id of the
 * table's `n`th seed row (seeded before it: tables seed in the order `seed` lists them).
 */
function withFiles(value: unknown, files: Map<string, string>): unknown {
  if (typeof value === "string" && (value.startsWith("$file:") || value.startsWith("$row:"))) {
    const id = files.get(value.slice(1));
    if (id === undefined) throw new Error(`No ${value.slice(1)} seeded before it.`);
    return id;
  }
  if (Array.isArray(value)) return value.map((item) => withFiles(item, files));
  if (value !== null && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, withFiles(item, files)]));
  return value;
}

/** A scenario's file as stored (a Blob's type, as the runtime writes it: Bun adds `;charset=utf-8` to a text type). */
const blobOf = (file: { text: string; contentType?: string }) => new Blob([file.text], file.contentType === undefined ? {} : { type: file.contentType });

const sha256 = async (text: string) => btoa(String.fromCharCode(...new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)))));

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
    // One transaction: convex-test moves its clock on a millisecond after each commit while Date.now stands still.
    await t.run(async (ctx) => {
      const files = new Map<string, string>();
      for (const [name, file] of Object.entries(s.files ?? {})) files.set(`file:${name}`, await ctx.storage.store(blobOf(file)));
      for (const [table, rows] of Object.entries(s.seed ?? {})) for (const [i, row] of rows.entries()) files.set(`row:${table}#${i + 1}`, await ctx.db.insert(table, withFiles(row, files) as Record<string, unknown>));
    });
    const outcomes: Outcome[] = [];
    const times = timesOf(s);
    for (const [i, step] of s.steps.entries()) {
      clock = times[i];
      const reference = makeFunctionReference(step.call);
      try {
        const args = { ...argsOf(step, outcomes), ...(step.internal ? {} : { token: SERVICE_TOKEN }) };
        const kind = kindOf(step);
        outcomes.push({ value: (await (kind === "query" ? t.query(reference, args) : kind === "action" ? t.action(reference, args) : t.mutation(reference, args))) ?? null });
      } catch (error) {
        outcomes.push(convexRefusal(error));
      }
    }
    const rows: Run["rows"] = {};
    for (const table of s.tables) rows[table] = (await t.run((ctx) => (table === "_storage" ? ctx.db.system.query(table) : ctx.db.query(table)).collect())) as Record<string, unknown>[];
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

type ConvexCtx = {
  db: { insert(table: string, row: Record<string, unknown>): Promise<string>; query(table: string): { collect(): Promise<unknown[]> }; system: { query(table: string): { collect(): Promise<unknown[]> } } };
  storage: { store(blob: Blob): Promise<string> };
};
type ConvexT = {
  run<T>(fn: (ctx: ConvexCtx) => Promise<T>): Promise<T>;
  query(reference: unknown, args: Record<string, unknown>): Promise<unknown>;
  mutation(reference: unknown, args: Record<string, unknown>): Promise<unknown>;
  action(reference: unknown, args: Record<string, unknown>): Promise<unknown>;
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
    let clock = s.start ?? START;
    const ids = stream(`${s.name}:ids`);
    // Stored files as the loader leaves Convex's: the `_storage` row (Convex's fields, D1's key) and the bytes on R2.
    const files = new Map<string, string>();
    for (const [name, file] of Object.entries(s.files ?? {})) {
      const id = encode(numbers.get("_storage")!, ids(16));
      const bytes = new TextEncoder().encode(file.text);
      const type = blobOf(file).type;
      const line = `{"_id":${JSON.stringify(id)},"_creationTime":${float(clock)},"sha256":${JSON.stringify(await sha256(file.text))},"size":${bytes.length}${type === "" ? "" : `,"contentType":${JSON.stringify(type)}`},"internalId":${JSON.stringify(`internal-${name}`)}}`;
      const { row } = rowOf("_storage", line);
      const { sql, values } = insertOf("_storage", { ...row, key: bodyKey(id) });
      await db.prepare(sql).bind(...values).run();
      await target.r2.put(bodyKey(id), bytes);
      files.set(`file:${name}`, id);
    }
    for (const [table, rows] of Object.entries(s.seed ?? {})) {
      const home = homeOf(target, table);
      for (const [i, row] of rows.entries()) {
        const id = encode(numbers.get(table)!, ids(16));
        files.set(`row:${table}#${i + 1}`, id);
        const { row: values, problems } = rowOf(table, stringify({ _id: id, _creationTime: clock, ...(withFiles(row, files) as Record<string, unknown>) }));
        if (problems.length > 0) throw new Error(`${s.name}: a ${table} seed row doesn't fit: ${problems.join(", ")}`);
        const { sql, values: bound } = insertOf(table, values);
        await home.prepare(sql).bind(...bound).run();
      }
    }
    const effects: Effect[] = [];
    const r2 = target.r2;
    const ctx: PortCtx = {
      db,
      now: () => clock,
      random: stream(`${s.name}:values`),
      ids,
      origin: "https://relay.scenario",
      effects,
      files: {
        text: async (key) => {
          const found = await r2.get(key);
          return found === null ? null : new TextDecoder().decode(await found.arrayBuffer());
        },
        delete: (keys) => r2.delete(keys),
        url: async (key) => `https://r2.scenario/${key}`,
      },
    };
    const outcomes: Outcome[] = [];
    const times = timesOf(s);
    for (const [i, step] of s.steps.entries()) {
      clock = times[i];
      try {
        const answer = (await answerOf(step.call, kindOf(step), ctx, argsOf(step, outcomes), { internal: true })) as { status: string; value?: unknown; errorMessage?: string; errorData?: unknown };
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
      const found = (await homeOf(target, table).prepare(`SELECT * FROM "${table}" ORDER BY "_creationTime", rowid`).all()).results;
      // `internalId` is the loader's copy of Convex's own, which convex-test doesn't make.
      rows[table] = found.map((row) => {
        const doc = JSON.parse(lineOf(table, row)) as Record<string, unknown>;
        if (table === "_storage") delete doc.internalId;
        return doc;
      });
    }
    // Every stored file's row has its bytes on R2, and every body on R2 its row.
    const problems: string[] = [];
    const stored = new Set(((await db.prepare('SELECT "key" FROM "_storage"').all<{ key: string | null }>()).results ?? []).map((row) => row.key));
    const onR2 = new Set((await r2.list({ prefix: BODIES })).objects.map((object) => object.key));
    for (const key of stored) if (key !== null && !onR2.has(key)) problems.push(`D1: _storage row for ${key} has no bytes on R2`);
    for (const key of onR2) if (!stored.has(key)) problems.push(`D1: ${key} is on R2 with no _storage row`);
    return { outcomes, rows: settle(rows), effects, problems, tableOfId: (id) => tableOf.get(decode(id)?.table ?? -1) ?? null };
  } finally {
    await target.dispose();
  }
}

const homeOf = (target: { db: D1; machines: D1 }, table: string) => (SCHEMA.tables[table].home === "machines" ? target.machines : target.db);

/**
 * Rows in the order they were made (each side reads them so: Convex by creation time, which convex-test spaces by
 * 0.001 ms within a millisecond; D1 by creation time, then rowid), `_creationTime` to the millisecond.
 */
function settle(rows: Run["rows"]): Run["rows"] {
  const out: Run["rows"] = {};
  for (const [table, list] of Object.entries(rows)) out[table] = list.map((row) => ({ ...row, _creationTime: Math.floor(Number(row._creationTime)) }));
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
      // A message naming an id (Convex's "No note <id> on this project."): the ids already named, by their names.
      if (table === null) return [...labels].reduce((text, [id, name]) => (text.includes(id) ? text.split(id).join(name) : text), value);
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
  const mask = (run: Run): Run => (s.mask === undefined ? run : { ...run, outcomes: run.outcomes.map(s.mask) });
  const onD1Run = await onD1(s);
  const convex = named(mask(await onConvex(s)));
  const d1 = named(mask(onD1Run));
  const out: string[] = [...(onD1Run.problems ?? [])];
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
