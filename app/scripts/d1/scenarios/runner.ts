import { readdirSync, statSync } from "node:fs";
import { join } from "node:path";

import { receiveUpload, UPLOAD_ROUTE, type BodyStore } from "../../../apps/relay/src/db/bodies";
import { stringify } from "../../../apps/relay/src/db/cjson";
import type { D1 } from "../../../apps/relay/src/db/d1";
import { decode, encode } from "../../../apps/relay/src/db/ids";
import { local } from "../../../apps/relay/src/db/local";
import type { Effect, PortCaller, PortCtx } from "../../../apps/relay/src/db/port-kit";
import { answerOf } from "../../../apps/relay/src/db/ports";
import { insertOf, lineOf, rowOf, SCHEMA, tableOf } from "../../../apps/relay/src/db/rows";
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
 *   nor for an internal function (`internal`, the relay's own work on D1).
 *
 * Project bodies (D1_REWRITE.md, "Project bodies"):
 * - `upload(step, text)` POSTs a body to the upload URL that step answered:
 *   Convex's storage (`ctx.storage.store`, as its upload URL does), and the
 *   relay's upload route on D1 (bodies.ts `receiveUpload`), each answering
 *   `{storageId}`;
 * - `ref(step, …path)` is a value from an earlier step's answer, each side's
 *   own (a storage id is a different string on each);
 * - an upload URL is compared as one, and a download link (`bodyUrl`) by what
 *   it downloads on its own side: `{download: <text>}`, so a scenario proves
 *   which body each side serves;
 * - `_storage` among the tables compares the stored files with their bytes
 *   (D1's rows, its bytes on R2), not their internal ids.
 *
 * `patch(table, match, set)` is a change from outside the area being ported
 * (the footage sweep marking a project), made the same way on both sides.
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
  /** Convex's internal function (no service token; on D1 the relay's own call). */
  internal?: boolean;
  /** POST `body` to the upload URL step `from` (1-based) answered. */
  upload?: { from: number; body: string; contentType?: string };
  /** A change from outside: the row of `table` whose fields are `match` gets `set` (undefined: the field removed). */
  patch?: { table: string; match: Record<string, unknown>; set: Record<string, unknown> };
};

/** A value from step `step`'s answer (1-based), at `path`: each side's own. */
export const ref = (step: number, ...path: string[]) => ({ $ref: [step, ...path] });

/** An upload of `body` to the URL step `from` answered. */
export const upload = (from: number, body: string, step: Partial<Step> & { as?: Caller } = {}): Step => ({ as: null, call: "(upload)", ...step, upload: { from, body, contentType: "application/json" } });

/** A change from outside the area, the same on both sides. */
export const patch = (table: string, match: Record<string, unknown>, set: Record<string, unknown>, step: Partial<Step> = {}): Step => ({ as: null, call: `(patch ${table})`, ...step, patch: { table, match, set } });

/** `args` with each `ref` replaced by this side's value. */
function resolved(args: Record<string, unknown>, raws: unknown[]): Record<string, unknown> {
  const one = (value: unknown): unknown => {
    if (Array.isArray(value)) return value.map(one);
    if (value !== null && typeof value === "object") {
      const at = (value as { $ref?: unknown }).$ref;
      if (Array.isArray(at)) {
        const [step, ...path] = at as [number, ...string[]];
        return path.reduce<unknown>((got, key) => (got !== null && typeof got === "object" ? (got as Record<string, unknown>)[key] : undefined), raws[step - 1]);
      }
      return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, one(item)]));
    }
    return value;
  };
  return one(args) as Record<string, unknown>;
}

/** Each string in an answer that `link` knows (an upload URL, a download link) as what it stands for on this side. */
async function linksIn(value: unknown, link: (url: string) => Promise<unknown> | null): Promise<unknown> {
  if (typeof value === "string") return (await link(value)) ?? value;
  if (Array.isArray(value)) return Promise.all(value.map((item) => linksIn(item, link)));
  if (value !== null && typeof value === "object") return Object.fromEntries(await Promise.all(Object.entries(value).map(async ([key, item]) => [key, await linksIn(item, link)] as const)));
  return value;
}

const UPLOAD_URL = "(an upload URL)";

/** An upload's content type as both sides are sent it: as a Blob says it (Bun adds the charset), which is what Convex's storage keeps. */
const sentType = (contentType: string | undefined) => (contentType === undefined ? undefined : new Blob([], { type: contentType }).type || undefined);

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

const argsOf = (step: Step) => ({ ...(step.args ?? {}), ...(step.as === null ? {} : { caller: step.as }) });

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
    // Every seed row in one transaction: convex-test moves each commit past the last by a nanosecond and a
    // transaction's clock up to the next millisecond, so a third seeded table would be made a millisecond late.
    await t.run(async (ctx) => {
      for (const [table, rows] of Object.entries(s.seed ?? {})) for (const row of rows) await ctx.db.insert(table, row);
    });
    const outcomes: Outcome[] = [];
    const raws: unknown[] = [];
    const times = timesOf(s);
    const STORAGE_URL = "https://some-deployment.convex.cloud/api/storage/";
    // convex-test's file link is its sha256 (base64); what it downloads is the file with that hash.
    const link = (url: string) => {
      if (url.startsWith(`${STORAGE_URL}upload?`)) return Promise.resolve(UPLOAD_URL);
      if (!url.startsWith(STORAGE_URL)) return null;
      const sha = url.slice(STORAGE_URL.length);
      return t.run(async (ctx) => {
        const file = ((await ctx.db.system.query("_storage").collect()) as { _id: string; sha256: string }[]).find((one) => one.sha256 === sha);
        const blob = file === undefined ? null : await ctx.storage.get(file._id);
        return { download: blob === null ? null : await blob.text() };
      });
    };
    for (const [i, step] of s.steps.entries()) {
      clock = times[i];
      let raw: unknown = undefined;
      try {
        if (step.upload !== undefined) {
          const url = raws[step.upload.from - 1];
          if (typeof url !== "string" || !url.startsWith(`${STORAGE_URL}upload?`)) throw new Error(`step ${step.upload.from} gave no upload URL`);
          const { body } = step.upload;
          const contentType = sentType(step.upload.contentType);
          raw = { storageId: await t.run((ctx) => ctx.storage.store(new Blob([body], contentType === undefined ? {} : { type: contentType }))) };
        } else if (step.patch !== undefined) {
          const { table, match, set } = step.patch;
          raw = await t.run(async (ctx) => {
            const row = ((await ctx.db.query(table).collect()) as Record<string, unknown>[]).find((one) => Object.entries(match).every(([key, value]) => one[key] === value));
            if (row === undefined) throw new Error(`no ${table} row ${JSON.stringify(match)}`);
            await ctx.db.patch(row._id as string, set);
            return null;
          });
        } else {
          const reference = makeFunctionReference(step.call);
          const args = { ...resolved(argsOf(step), raws), ...(step.internal ? {} : { token: SERVICE_TOKEN }) };
          raw = (await (kindOf(step) === "query" ? t.query(reference, args) : t.mutation(reference, args))) ?? null;
        }
        outcomes.push({ value: await linksIn(raw, link) });
      } catch (error) {
        outcomes.push(convexRefusal(error));
      }
      raws.push(raw);
    }
    const rows: Run["rows"] = {};
    for (const table of s.tables) {
      if (table !== "_storage") {
        rows[table] = (await t.run((ctx) => ctx.db.query(table).collect())) as Record<string, unknown>[];
        continue;
      }
      rows[table] = await t.run(async (ctx) => {
        const files = (await ctx.db.system.query("_storage").collect()) as Record<string, unknown>[];
        return Promise.all(
          files.map(async (file) => {
            const blob = await ctx.storage.get(file._id as string);
            return { ...file, bytes: blob === null ? null : await blob.text() };
          }),
        );
      });
    }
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
  db: { insert(table: string, row: Record<string, unknown>): Promise<string>; patch(id: string, fields: Record<string, unknown>): Promise<void>; query(table: string): { collect(): Promise<unknown[]> }; system: { query(table: string): { collect(): Promise<unknown[]> } } };
  storage: { store(blob: Blob): Promise<string>; get(id: string): Promise<Blob | null> };
};
type ConvexT = {
  run<T>(fn: (ctx: ConvexCtx) => Promise<T>): Promise<T>;
  query(reference: unknown, args: Record<string, unknown>): Promise<unknown>;
  mutation(reference: unknown, args: Record<string, unknown>): Promise<unknown>;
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
    for (const [table, rows] of Object.entries(s.seed ?? {})) {
      const home = homeOf(target, table);
      for (const row of rows) {
        const { row: values, problems } = rowOf(table, stringify({ _id: encode(numbers.get(table)!, ids(16)), _creationTime: clock, ...row }));
        if (problems.length > 0) throw new Error(`${s.name}: a ${table} seed row doesn't fit: ${problems.join(", ")}`);
        const { sql, values: bound } = insertOf(table, values);
        await home.prepare(sql).bind(...bound).run();
      }
    }
    const effects: Effect[] = [];
    const own = stream(`${s.name}:own`);
    const R2_URL = "https://r2.scenario/";
    const store: BodyStore = {
      put: async (key, bytes, contentType) => void (await target.r2.put(key, bytes, contentType === null ? {} : { httpMetadata: { contentType } })),
      delete: (keys) => target.r2.delete(keys),
    };
    const ctx: PortCtx = { db, now: () => clock, random: stream(`${s.name}:values`), ids, own, origin: "https://relay.scenario", effects, bodies: { url: async (key) => `${R2_URL}${key}`, store } };
    const text = async (key: string) => {
      const object = await target.r2.get(key);
      return object === null ? null : new TextDecoder().decode(await object.arrayBuffer());
    };
    const link = (url: string) => {
      if (url.startsWith(`${ctx.origin}${UPLOAD_ROUTE}`)) return Promise.resolve(UPLOAD_URL);
      if (!url.startsWith(R2_URL)) return null;
      return text(url.slice(R2_URL.length)).then((download) => ({ download }));
    };
    const outcomes: Outcome[] = [];
    const raws: unknown[] = [];
    const times = timesOf(s);
    for (const [i, step] of s.steps.entries()) {
      clock = times[i];
      let raw: unknown = undefined;
      try {
        if (step.upload !== undefined) {
          const url = raws[step.upload.from - 1];
          if (typeof url !== "string" || !url.startsWith(`${ctx.origin}${UPLOAD_ROUTE}`)) throw new Error(`step ${step.upload.from} gave no upload URL`);
          const { body } = step.upload;
          const contentType = sentType(step.upload.contentType);
          const answer = await receiveUpload(new Request(url, { method: "POST", body, headers: contentType === undefined ? {} : { "content-type": contentType } }), new URL(url), db, store, { now: () => clock, random: own });
          const parsed = (await answer.json()) as Record<string, unknown>;
          if (answer.status !== 200) {
            outcomes.push({ refused: { status: answer.status, ...parsed } });
            raws.push(undefined);
            continue;
          }
          raw = parsed;
        } else if (step.patch !== undefined) {
          raw = await patchRow(db, step.patch);
        } else {
          const answer = (await answerOf(step.call, kindOf(step), ctx, resolved(argsOf(step), raws), step.internal === true)) as { status: string; value?: unknown; errorMessage?: string; errorData?: unknown };
          if (answer.status !== "success") {
            if (answer.errorData !== undefined) outcomes.push({ refused: answer.errorData });
            else if (answer.errorMessage?.startsWith("ArgumentValidationError")) outcomes.push({ badArgs: true });
            else outcomes.push({ crashed: answer.errorMessage ?? "" });
            raws.push(undefined);
            continue;
          }
          raw = answer.value ?? null;
        }
        outcomes.push({ value: await linksIn(raw, link) });
      } catch (error) {
        outcomes.push({ crashed: error instanceof Error ? error.message : String(error) });
      }
      raws.push(raw);
    }
    const rows: Run["rows"] = {};
    for (const table of s.tables) {
      const found = (await homeOf(target, table).prepare(`SELECT * FROM "${table}"`).all()).results;
      if (table !== "_storage") {
        rows[table] = found.map((row) => JSON.parse(lineOf(table, row)) as Record<string, unknown>);
        continue;
      }
      // The stored files as Convex has them (no internal id), with their bytes on R2.
      rows[table] = await Promise.all(
        (found as { _id: string; _creationTime: number; sha256: string; size: number; contentType: string | null; key: string }[]).map(async (file) => ({
          _id: file._id,
          _creationTime: file._creationTime,
          sha256: file.sha256,
          size: file.size,
          ...(file.contentType === null ? {} : { contentType: file.contentType }),
          bytes: await text(file.key),
        })),
      );
    }
    return { outcomes, rows: settle(rows), effects, tableOfId: (id) => tableOf.get(decode(id)?.table ?? -1) ?? null };
  } finally {
    await target.dispose();
  }
}

const homeOf = (target: { db: D1; machines: D1 }, table: string) => (SCHEMA.tables[table].home === "machines" ? target.machines : target.db);

/** A `patch` step on D1: the row matched, each field set as its column keeps it (undefined or null: none). */
async function patchRow(db: D1, change: NonNullable<Step["patch"]>): Promise<null> {
  const columns = new Map(tableOf(change.table).columns.map((column) => [column.name, column]));
  const value = (name: string, given: unknown) => {
    const column = columns.get(name);
    if (column === undefined) throw new Error(`${change.table} has no field ${name}`);
    if (given === undefined || given === null) return null;
    return column.kind === "json" ? stringify(given) : column.kind === "boolean" ? (given ? 1 : 0) : given;
  };
  const sets = Object.keys(change.set);
  const wheres = Object.keys(change.match);
  const done = await db
    .prepare(`UPDATE "${change.table}" SET ${sets.map((name) => `"${name}" = ?`).join(", ")} WHERE ${wheres.map((name) => `"${name}" = ?`).join(" AND ")}`)
    .bind(...sets.map((name) => value(name, change.set[name])), ...wheres.map((name) => value(name, change.match[name])))
    .run();
  if (done.meta.changes === 0) throw new Error(`no ${change.table} row ${JSON.stringify(change.match)}`);
  return null;
}

/** Rows in the order they were made, `_creationTime` to the millisecond. */
function settle(rows: Run["rows"]): Run["rows"] {
  const out: Run["rows"] = {};
  for (const [table, list] of Object.entries(rows)) {
    out[table] = list
      .map((row) => ({ ...row, _creationTime: Math.floor(Number(row._creationTime)) }))
      // Ties (seed rows share a millisecond) by their fields, never their ids, which each side makes its own way.
      .sort((a, b) => (a._creationTime as number) - (b._creationTime as number) || canonical({ ...a, _id: undefined }).localeCompare(canonical({ ...b, _id: undefined })));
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
  // A page's cursor is each store's own opaque text (Convex's paginate, a port's): compared as one.
  const cursorless = (effect: Effect): Effect => {
    const opts = effect.args.paginationOpts;
    return opts !== null && typeof opts === "object" && typeof (opts as { cursor?: unknown }).cursor === "string" ? { ...effect, args: { ...effect.args, paginationOpts: { ...opts, cursor: "(a cursor)" } } } : effect;
  };
  return { outcomes, rows, effects: run.effects.map((effect) => label(cursorless(effect)) as Effect) };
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
