import { readdirSync, statSync } from "node:fs";
import { join } from "node:path";

import type { Area, Kind } from "../../../apps/relay/src/backend/index";
import { BODIES, bodyKey, receiveUpload, UPLOAD_ROUTE, type BodyStore } from "../../../apps/relay/src/db/bodies";
import { float, stringify } from "../../../apps/relay/src/db/cjson";
import type { D1 } from "../../../apps/relay/src/db/d1";
import { decode, encode } from "../../../apps/relay/src/db/ids";
import { local } from "../../../apps/relay/src/db/local";
import { creationClock } from "../../../apps/relay/src/db/machines/docs";
import { FARM } from "../../../apps/relay/src/db/machines/farm";
import { localSql } from "../../../apps/relay/src/db/machines/local-sql";
import type { MachinesSql } from "../../../apps/relay/src/db/machines/sql";
import { MachinesStore, whoOf } from "../../../apps/relay/src/db/machines/store";
import { SUPPORT } from "../../../apps/relay/src/db/machines/support";
import type { Effect, Port, PortCaller, PortCtx } from "../../../apps/relay/src/db/port-kit";
import { answerOf, PORTS } from "../../../apps/relay/src/db/ports";
import { insertOf, lineOf, rowOf, SCHEMA, tableOf as tableShape } from "../../../apps/relay/src/db/rows";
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
 * calls the same way. A file may hold several scenarios (an array); files
 * starting with `_` and files with no default export are what scenarios share.
 *
 * What's compared, so the two can be (they make ids and times their own way):
 * - ids: each side's ids are named by table and order of first appearance
 *   (`editSeen#1`), in the answers first and then the rows, in text too
 *   ("No note <id> on this project.");
 * - times: `_creationTime` to the millisecond, rows in the order they were
 *   made (convex-test spaces writes in one millisecond by 0.001; D1's rows by
 *   creation time, then rowid);
 * - made-up values: both sides draw from the same seeded stream
 *   (`crypto.getRandomValues` and `randomUUID` in Convex; `ctx.random` in a
 *   port), a port's row ids from a stream of their own, and what only D1
 *   makes (an upload URL's secret) from a third (`ctx.own`), so a token one
 *   side makes is the token the other makes;
 * - the clock: each step runs at its own time (`wait` after the last, a
 *   second by default), Date.now in Convex, `ctx.now()` in a port. Seed rows
 *   are made a second before the first step, in one transaction, a thousandth
 *   of a millisecond apart, as convex-test makes them;
 * - who's asking: the relay's `caller` argument (a step's `as`) for the
 *   functions that take one; for the farm's and remote support's (editFarm:,
 *   editSupport:), which read the sign-in (`ctx.auth`), `as` is that sign-in
 *   (convex-test's `withIdentity`) and no argument is added; a step's
 *   `identity` (the review site's reviewers) is Convex's `withIdentity` and a
 *   port's `ctx.identity`;
 * - the service token is added for Convex (the relay's, and the accounts
 *   Worker's), never for a port, nor for an internal function (`internal`);
 * - editFarm:sweep (Convex's cron) is the Machines object's alarm on D1; a
 *   kick's denial left half done (`_kicks`) at the end is a difference;
 * - Convex runs with the deployment's settings dev and prod have
 *   (`DEPLOYMENT`), which the ports keep as constants, and a scenario's `env`
 *   (Convex's `process.env`, a port's `ctx.env`).
 *
 * What a step or a seed row can name, each side its own:
 * - a seed row: `seeded(table, n)` and `"$row:<table>#<n>"` (from 1),
 *   `seedRef(table, n)` (from 1), `{ $seed: [table, n] }` and
 *   `"$seed.<table>.<n>"` (from 0);
 * - a stored file: `stored` (each its text, `seeded("_storage", n)`), `files`
 *   (by name, `"$file:<name>"`), and a seed field `"$storage"` (a file of its
 *   own): Convex's `ctx.storage`, and on D1 the `_storage` row with its bytes
 *   on a local R2 (as the loader leaves them); a `_storage` seed table is D1's
 *   row as given (a file stored on Convex);
 * - an earlier step's answer: `ref(step, …path)`, `{ $from: [step, "path"] }`
 *   and `"$<step>.<path>"` (steps from 1), or `args` as a function of
 *   `resolve` and the outcomes so far;
 * - `upload(step, text)` POSTs a body to the upload URL that step answered
 *   (Convex's storage; the relay's upload route on D1, bodies.ts);
 *   `patch(table, match, set)` is a change from outside the area, made the
 *   same way on both sides; an upload URL is compared as one, and a download
 *   link by what it downloads on its own side (`{download: <text>}`);
 * - `$gone: true` on a seed row: made, then deleted, so its id names nothing.
 *
 * And what neither side can make the same: a step's `opaque` paths (a page's
 * cursor, compared only as given or not), a scenario's `mask`, a scheduled
 * page's cursor. Table `_storage` compares the files with their bytes, and
 * every D1 row must have its bytes.
 *
 * Needs the accounts repo beside this checkout, with its dependencies
 * installed (`bun install` there).
 */

export type Caller = (PortCaller & { name?: string }) | null;

/** A signed-in person as their token says: accounts' issuer and the review site's `app_id` unless given. */
export type Identity = { subject: string; name?: string; email?: string; pictureUrl?: string; app_id?: string; issuer?: string };

type Resolve = (value: unknown) => unknown;

export type Step = {
  /** Who calls, as the relay sends it (null: no person, as the relay's own calls). */
  as: Caller;
  call: string;
  kind?: "query" | "mutation" | "action";
  /** Its arguments; or made from this side's values (`resolve`, the outcomes so far) when computed from one (a signed proof, a row an earlier step made). */
  args?: Record<string, unknown> | ((resolve: Resolve, earlier: Outcome[]) => Promise<Record<string, unknown>> | Record<string, unknown>);
  /** Milliseconds since the step before (1000 when not said). */
  wait?: number;
  note?: string;
  /** Convex's internal function (what `npx convex run` or a cron ran; on D1 the relay's own call): no service token. */
  internal?: boolean;
  /** Who signed the call (Convex's `ctx.auth`; the review site's reviewers), with their token's claims. */
  identity?: Identity;
  /** Paths in the answer that are each side's own (a cursor): compared only as given or not. */
  opaque?: string[];
  /** POST `body` to the upload URL step `from` (1-based) answered. */
  upload?: { from: number; body: string; contentType?: string };
  /** A change from outside: the row of `table` whose fields are `match` gets `set` (undefined: the field removed). */
  patch?: { table: string; match: Record<string, unknown>; set: Record<string, unknown> };
};

export type Scenario = {
  name: string;
  /** The tables whose rows are compared at the end. */
  tables: string[];
  /** The first step's time (Date.now() is never read: the same every run). */
  start?: number;
  /** Stored files there before the seeds, each one's text (`seeded("_storage", n)`, as a project's `body`). */
  stored?: string[];
  /** Stored files there before the seeds, by name (a seed row names one as `"$file:<name>"`). */
  files?: Record<string, { text: string; contentType?: string }>;
  /** Rows there before the first step, by table (Convex's fields only, and what they name of the seeds before). */
  seed?: Record<string, Record<string, unknown>[]>;
  /** What Convex reads from `process.env` and a port from `ctx.env`. */
  env?: Record<string, string>;
  /**
   * Functions of the scenario's own on each side, for what isn't a Convex function itself (the access checks, the
   * helpers other areas' mutations call): Convex modules by name (`probe` → `probe:fn`) as files, and the D1 ports of
   * the same names.
   */
  convexModules?: Record<string, string>;
  ports?: [string, Port][];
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
  /** What's wrong on this side alone (D1: a stored file's row without its bytes, or bytes without a row; a kick left half done). */
  problems?: string[];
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
const ISSUER = "https://accounts.spheceo.com";

/** The Convex deployment's settings the functions read, as dev and prod have them (Dec 6): the ports' constants. */
export const DEPLOYMENT: Record<string, string> = { REVIEW_PAGE_SIGNIN: "required", REVIEW_SITE_URL: "https://feedback.spheceo.com" };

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
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-4${h.slice(13, 16)}-${((parseInt(h.charAt(16), 16) & 3) | 8).toString(16)}${h.slice(17, 20)}-${h.slice(20, 32)}`;
};

const timesOf = (s: Scenario) => {
  let at = s.start ?? START;
  return s.steps.map((step, i) => (at += i === 0 ? 0 : (step.wait ?? 1000)));
};

const seedTime = (s: Scenario) => (s.start ?? START) - SEEDED_BEFORE;

// ---------------------------------------------------------------- what a step names

const SEEDED = "\u0000seed:";

/** A seed row's id, by table and order (1 the first), wherever a step or a later seed names it (a person's `sub`, an argument). */
export const seeded = (table: string, n: number) => `${SEEDED}${table}#${n}`;

/** A seed row's id, by its table and its place among that table's seed rows (1 first). */
export const seedRef = (table: string, n: number) => ({ $ref: table, n });

/** A value from step `step`'s answer (1-based), at `path`. */
export const ref = (step: number, ...path: string[]) => ({ $ref: [step, ...path] });

/** An upload of `body` to the URL step `from` answered. */
export const upload = (from: number, body: string, step: Partial<Step> & { as?: Caller } = {}): Step => ({ as: null, call: "(upload)", ...step, upload: { from, body, contentType: "application/json" } });

/** A change from outside the area, the same on both sides. */
export const patch = (table: string, match: Record<string, unknown>, set: Record<string, unknown>, step: Partial<Step> = {}): Step => ({ as: null, call: `(patch ${table})`, ...step, patch: { table, match, set } });

/** One side's values so far: its seed rows' ids by table, its stored files by name, and each step's raw answer. */
type Made = { seeds: Map<string, string[]>; files: Map<string, string>; raws: unknown[] };

function pathIn(value: unknown, path: string[]): unknown {
  let at = value;
  for (const part of path) at = at !== null && typeof at === "object" ? (at as Record<string, unknown>)[part] : undefined;
  return at;
}

function seedId(made: Made, table: string, index: number): string {
  const id = made.seeds.get(table)?.[index];
  if (id === undefined) throw new Error(`No seed row ${table}[${index}] before this.`);
  return id;
}

/** A value with every reference in it (see the header) as this side has it. */
function resolved(value: unknown, made: Made): unknown {
  if (typeof value === "string") {
    if (value.startsWith(SEEDED)) {
      const [table, n] = value.slice(SEEDED.length).split("#");
      return seedId(made, table!, Number(n) - 1);
    }
    if (value.startsWith("$file:")) {
      const id = made.files.get(value.slice("$file:".length));
      if (id === undefined) throw new Error(`No ${value.slice(1)} stored before it.`);
      return id;
    }
    if (value.startsWith("$row:")) {
      const [table, n] = value.slice("$row:".length).split("#");
      return seedId(made, table!, Number(n) - 1);
    }
    const named = /^\$(\d+|seed)(?:\.(.*))?$/.exec(value);
    if (named !== null) {
      const path = named[2] === undefined ? [] : named[2].split(".");
      if (named[1] === "seed") return seedId(made, path[0] ?? "", Number(path[1]));
      const found = pathIn(made.raws[Number(named[1]) - 1], path);
      // Not there on this side (the step it names was refused here): a value neither side has, so the difference shows in the answers.
      return found === undefined ? `(nothing at ${value})` : found;
    }
    return value;
  }
  if (Array.isArray(value)) return value.map((item) => resolved(item, made));
  if (value === null || typeof value !== "object") return value;
  const record = value as Record<string, unknown>;
  if (Array.isArray(record.$seed)) {
    const [table, n] = record.$seed as [string, number];
    return seedId(made, table, n);
  }
  if (Array.isArray(record.$from)) {
    const [step, path] = record.$from as [number, string];
    const raw = made.raws[step - 1];
    if (raw === undefined) throw new Error(`Step ${step} gave no answer to take ${path} from.`);
    return pathIn(raw, path.split(".").filter((part) => part !== ""));
  }
  if (Array.isArray(record.$ref)) {
    const [step, ...path] = record.$ref as [number, ...string[]];
    return pathIn(made.raws[step - 1], path);
  }
  if (typeof record.$ref === "string" && typeof record.n === "number") return seedId(made, record.$ref, record.n - 1);
  return Object.fromEntries(Object.entries(record).map(([key, item]) => [key, resolved(item, made)]));
}

/** The farm's and remote support's functions: by sign-in, not a `caller` argument (and run in the Machines store on D1). */
const MACHINE_MODULES: Record<string, Area> = { editFarm: "farm", editSupport: "support" };
const machineOf = (call: string): { area: Area; name: string } | null => {
  const [module, name] = call.split(":");
  const area = MACHINE_MODULES[module ?? ""];
  return area === undefined || name === undefined ? null : { area, name };
};

const outcomesOf = (raws: unknown[]): Outcome[] => raws.map((raw) => ({ value: raw }));

async function argsOf(step: Step, made: Made): Promise<Record<string, unknown>> {
  const given = typeof step.args === "function" ? await step.args((value) => resolved(value, made), outcomesOf(made.raws)) : (resolved(step.args ?? {}, made) as Record<string, unknown>);
  if (step.as === null || machineOf(step.call) !== null) return given;
  const { name: _name, ...caller } = step.as;
  return { ...given, caller };
}

const kindOf = (step: Step): Kind | "action" => {
  if (step.kind !== undefined) return step.kind;
  const machine = machineOf(step.call);
  if (machine !== null) return ((machine.area === "farm" ? FARM : SUPPORT)[machine.name]?.kind ?? "mutation") === "query" ? "query" : "mutation";
  return /:(list|get|count|read)/.test(step.call) ? "query" : "mutation";
};

/** The sign-in a step makes: its `identity` (the review site's), or the farm's and support's person from `as`. */
function identityOf(step: Step): Record<string, unknown> | null {
  if (step.identity !== undefined) return { issuer: ISSUER, app_id: "feedback", ...step.identity };
  if (machineOf(step.call) === null || step.as === null) return null;
  return { issuer: ISSUER, subject: step.as.sub, app_id: "edit", admin: step.as.admin, perms: step.as.perms, ...(step.as.name === undefined ? {} : { name: step.as.name }) };
}

/** Each string in an answer that `link` knows (an upload URL, a download link) as what it stands for on this side. */
async function linksIn(value: unknown, link: (url: string) => Promise<unknown> | null): Promise<unknown> {
  if (typeof value === "string") return (await link(value)) ?? value;
  if (Array.isArray(value)) return Promise.all(value.map((item) => linksIn(item, link)));
  if (value !== null && typeof value === "object") return Object.fromEntries(await Promise.all(Object.entries(value).map(async ([key, item]) => [key, await linksIn(item, link)] as const)));
  return value;
}

const UPLOAD_URL = "(an upload URL)";

/** A file's bytes as both sides are given them (a Blob's type, as the runtime writes it: Bun adds `;charset=utf-8` to a text type). */
const sentType = (contentType: string | undefined) => (contentType === undefined ? undefined : new Blob([], { type: contentType }).type || undefined);

/** Every stored file a scenario starts with, in the order they're made, and the name a seed row knows it by. */
function filesOf(s: Scenario, seed: Record<string, Record<string, unknown>[]>): { name: string; text: string; contentType?: string }[] {
  const out: { name: string; text: string; contentType?: string }[] = [];
  for (const [i, text] of (s.stored ?? []).entries()) out.push({ name: `\u0000stored#${i + 1}`, text });
  for (const [name, file] of Object.entries(s.files ?? {})) out.push({ name, ...file });
  // A seed field "$storage": a file of its own (`{}`), one per row that has it.
  let own = 0;
  for (const rows of Object.values(seed)) for (const row of rows) for (const value of Object.values(row)) if (value === "$storage") out.push({ name: `\u0000own#${++own}`, text: "{}" });
  return out;
}

/** Seed rows with each `"$storage"` field the name of its own file (filesOf's order). */
function withOwnFiles(seed: Record<string, Record<string, unknown>[]>): Record<string, Record<string, unknown>[]> {
  let own = 0;
  return Object.fromEntries(Object.entries(seed).map(([table, rows]) => [table, rows.map((row) => Object.fromEntries(Object.entries(row).map(([key, value]) => [key, value === "$storage" ? `$file:\u0000own#${++own}` : value])))]));
}

/** Where a seed file's id goes: `stored`'s as `seeded("_storage", n)`, the others by name. */
function noteFile(made: Made, name: string, id: string): void {
  if (name.startsWith("\u0000stored#")) made.seeds.set("_storage", [...(made.seeds.get("_storage") ?? []), id]);
  else made.files.set(name, id);
}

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
  const modules: Record<string, () => Promise<unknown>> = Object.fromEntries(filesUnder(convexDir).map((path) => [path, () => import(path)]));
  for (const [name, file] of Object.entries(s.convexModules ?? {})) modules[join(convexDir, `${name}.ts`)] = () => import(file);

  const realNow = Date.now;
  const realCrypto = globalThis.crypto;
  const settings = { CONVEX_SERVICE_TOKEN: SERVICE_TOKEN, ACCOUNTS_SERVICE_TOKEN: SERVICE_TOKEN, ...DEPLOYMENT, ...(s.env ?? {}) };
  const realEnv = Object.fromEntries(Object.keys(settings).map((key) => [key, process.env[key]]));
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
  Object.assign(process.env, settings);
  try {
    const t = convexTest(schema, modules);
    const made: Made = { seeds: new Map(), files: new Map(), raws: [] };
    const seed = withOwnFiles(s.seed ?? {});
    // Every seed in one transaction: convex-test moves a frozen clock on as transactions commit, and D1 writes them all at once.
    await t.run(async (ctx) => {
      for (const file of filesOf(s, s.seed ?? {})) noteFile(made, file.name, await ctx.storage.store(new Blob([file.text], file.contentType === undefined ? {} : { type: file.contentType })));
      const gone: string[] = [];
      for (const [table, rows] of Object.entries(seed)) {
        const ids: string[] = [...(made.seeds.get(table) ?? [])];
        made.seeds.set(table, ids);
        for (const { $gone, ...row } of rows) {
          // A `_storage` seed row is D1's row as given; on Convex, a file stored (its row is Convex's own).
          if (table === "_storage") {
            ids.push(await ctx.storage.store(new Blob([JSON.stringify(row, (_, value) => (typeof value === "bigint" ? String(value) : value))])));
            continue;
          }
          ids.push(await ctx.db.insert(table, resolved(row, made) as Record<string, unknown>));
          if ($gone === true) gone.push(ids[ids.length - 1]!);
        }
      }
      for (const id of gone) await ctx.db.delete(id);
    });
    const outcomes: Outcome[] = [];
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
      clock = times[i]!;
      let raw: unknown = undefined;
      try {
        if (step.upload !== undefined) {
          const url = made.raws[step.upload.from - 1];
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
          const identity = identityOf(step);
          const args = { ...(await argsOf(step, made)), ...(step.internal || machineOf(step.call) !== null ? {} : { token: SERVICE_TOKEN }) };
          const as = identity === null ? t : t.withIdentity(identity);
          const kind = kindOf(step);
          raw = (await (kind === "query" ? as.query(reference, args) : kind === "action" ? as.action(reference, args) : as.mutation(reference, args))) ?? null;
        }
        outcomes.push({ value: await linksIn(raw, link) });
      } catch (error) {
        raw = undefined;
        outcomes.push(convexRefusal(error));
      }
      made.raws.push(raw);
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
    for (const [key, value] of Object.entries(realEnv)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  }
}

type ConvexCtx = {
  db: {
    insert(table: string, row: Record<string, unknown>): Promise<string>;
    patch(id: string, fields: Record<string, unknown>): Promise<void>;
    delete(id: string): Promise<void>;
    query(table: string): { collect(): Promise<unknown[]> };
    system: { query(table: string): { collect(): Promise<unknown[]> } };
  };
  storage: { store(blob: Blob): Promise<string>; get(id: string): Promise<Blob | null> };
};
type ConvexCalls = {
  query(reference: unknown, args: Record<string, unknown>): Promise<unknown>;
  mutation(reference: unknown, args: Record<string, unknown>): Promise<unknown>;
  action(reference: unknown, args: Record<string, unknown>): Promise<unknown>;
};
type ConvexT = ConvexCalls & {
  run<T>(fn: (ctx: ConvexCtx) => Promise<T>): Promise<T>;
  withIdentity(identity: Record<string, unknown>): ConvexCalls;
};

function convexRefusal(error: unknown): Outcome {
  if (error !== null && typeof error === "object" && "data" in error) return { refused: (error as { data: unknown }).data };
  const message = error instanceof Error ? error.message : String(error);
  if (/ArgumentValidationError|[Vv]alidator error|does not match validator/.test(message)) {
    if (process.env.SCENARIO_DEBUG) console.error(message);
    return { badArgs: true };
  }
  return { crashed: message.split("\n")[0] ?? message };
}

// ---------------------------------------------------------------- D1 (the ports)

/** The ports on a fresh local D1 (and the Machines store on a SQLite of its own), the scenario run against them. */
export async function onD1(s: Scenario): Promise<Run> {
  const target = await local();
  const machines = await localSql();
  for (const [name, port] of s.ports ?? []) PORTS.set(name, port);
  try {
    const db = target.db;
    const r2 = target.r2;
    const numbers = new Map(Object.keys(SCHEMA.tables).map((name, i) => [name, name === "_storage" ? 540 : 10_001 + i]));
    await db.batch([...numbers].map(([name, number]) => db.prepare('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)').bind(name, number)));
    let clock = seedTime(s);
    const ids = stream(`${s.name}:ids`);
    const created = creationClock(() => clock);
    const store = new MachinesStore(machines, { d1: db, now: () => clock, ids, created });
    store.migrate();
    for (const [name, number] of numbers) if (SCHEMA.tables[name]?.home === "machines") machines.run('INSERT INTO "_tables" ("name", "number", "raw") VALUES (?, ?, NULL)', name, number);
    const tableOf = new Map([...numbers].map(([name, number]) => [number, name]));
    const made: Made = { seeds: new Map(), files: new Map(), raws: [] };
    // Stored files as the loader leaves Convex's: the `_storage` row (Convex's fields, D1's key) and the bytes on R2.
    for (const file of filesOf(s, s.seed ?? {})) {
      const id = encode(numbers.get("_storage")!, ids(16));
      const bytes = new TextEncoder().encode(file.text);
      const type = sentType(file.contentType) ?? "";
      const line = `{"_id":${JSON.stringify(id)},"_creationTime":${float(created())},"sha256":${JSON.stringify(await sha256(file.text))},"size":${bytes.length}${type === "" ? "" : `,"contentType":${JSON.stringify(type)}`},"internalId":${JSON.stringify(`internal-${id}`)}}`;
      const { row } = rowOf("_storage", line);
      const { sql, values } = insertOf("_storage", { ...row, key: bodyKey(id) });
      await db.prepare(sql).bind(...values).run();
      await r2.put(bodyKey(id), bytes);
      noteFile(made, file.name, id);
    }
    for (const [table, rows] of Object.entries(withOwnFiles(s.seed ?? {}))) {
      const ids_: string[] = [...(made.seeds.get(table) ?? [])];
      made.seeds.set(table, ids_);
      const shape = SCHEMA.tables[table]!;
      for (const { $gone, ...row } of rows) {
        const _id = encode(numbers.get(table)!, ids(16));
        ids_.push(_id);
        const { row: values, problems } = rowOf(table, stringify({ _id, _creationTime: created(), ...(resolved(row, made) as Record<string, unknown>) }));
        // D1's own columns (a stored file's R2 key) are the seed's to give, beside Convex's fields.
        for (const column of shape.extra) if (row[column.name] !== undefined) values[column.name] = row[column.name] as string;
        const left = problems.filter((problem) => !shape.extra.some((column) => problem.startsWith(`${column.name}:`)));
        if (left.length > 0) throw new Error(`${s.name}: a ${table} seed row doesn't fit: ${left.join(", ")}`);
        if ($gone === true) continue;
        const { sql, values: bound } = insertOf(table, values);
        if (shape.home === "machines") machines.run(sql, ...bound);
        else await db.prepare(sql).bind(...bound).run();
      }
    }
    const effects: Effect[] = [];
    const own = stream(`${s.name}:own`);
    const R2_URL = "https://r2.scenario/";
    const bodies: BodyStore = {
      put: async (key, bytes, contentType) => void (await r2.put(key, bytes, contentType === null ? {} : { httpMetadata: { contentType } })),
      delete: (keys) => r2.delete(keys),
    };
    const text = async (key: string) => {
      const object = await r2.get(key);
      return object === null ? null : new TextDecoder().decode(await object.arrayBuffer());
    };
    const ctx: PortCtx = {
      db,
      now: () => clock,
      random: stream(`${s.name}:values`),
      ids,
      own,
      origin: "https://relay.scenario",
      effects,
      files: { text, delete: (keys) => r2.delete(keys), url: async (key) => `${R2_URL}${key}` },
      bodies: { url: async (key) => `${R2_URL}${key}`, store: bodies },
      env: { ...(s.env ?? {}) },
    };
    const link = (url: string) => {
      if (url.startsWith(`${ctx.origin}${UPLOAD_ROUTE}`)) return Promise.resolve(UPLOAD_URL);
      if (!url.startsWith(R2_URL)) return null;
      return text(url.slice(R2_URL.length)).then((download) => ({ download }));
    };
    const outcomes: Outcome[] = [];
    const times = timesOf(s);
    for (const [i, step] of s.steps.entries()) {
      clock = times[i]!;
      let raw: unknown = undefined;
      try {
        if (step.upload !== undefined) {
          const url = made.raws[step.upload.from - 1];
          if (typeof url !== "string" || !url.startsWith(`${ctx.origin}${UPLOAD_ROUTE}`)) throw new Error(`step ${step.upload.from} gave no upload URL`);
          const contentType = sentType(step.upload.contentType);
          const answer = await receiveUpload(new Request(url, { method: "POST", body: step.upload.body, headers: contentType === undefined ? {} : { "content-type": contentType } }), new URL(url), db, bodies, { now: () => clock, random: own });
          const parsed = (await answer.json()) as Record<string, unknown>;
          if (answer.status !== 200) {
            outcomes.push({ refused: { status: answer.status, ...parsed } });
            made.raws.push(undefined);
            continue;
          }
          raw = parsed;
        } else if (step.patch !== undefined) {
          raw = await patchRow(db, step.patch);
        } else {
          const machine = machineOf(step.call);
          const args = await argsOf(step, made);
          let answer: { status: string; value?: unknown; errorMessage?: string; errorData?: unknown };
          if (machine !== null && step.call === "editFarm:sweep") answer = { status: "success", value: await store.alarm() };
          else if (machine !== null) answer = await store.call(machine.area, kindOf(step) as Kind, machine.name, args, step.as === null ? null : whoOf(step.as));
          else {
            const identity = identityOf(step);
            const signed: PortCtx = identity === null ? ctx : { ...ctx, identity: identity as PortCtx["identity"] };
            answer = (await answerOf(step.call, kindOf(step), signed, args, { internal: step.internal === true })) as typeof answer;
          }
          if (answer.status !== "success") {
            if (answer.errorData !== undefined) outcomes.push({ refused: answer.errorData });
            else if (answer.errorMessage?.startsWith("ArgumentValidationError")) outcomes.push({ badArgs: true });
            else outcomes.push({ crashed: answer.errorMessage ?? "" });
            made.raws.push(undefined);
            continue;
          }
          raw = answer.value ?? null;
        }
        outcomes.push({ value: await linksIn(raw, link) });
      } catch (error) {
        raw = undefined;
        outcomes.push({ crashed: error instanceof Error ? error.message : String(error) });
      }
      made.raws.push(raw);
    }
    const rows: Run["rows"] = {};
    for (const table of s.tables) {
      const sql = `SELECT * FROM "${table}" ORDER BY "_creationTime", rowid`;
      const found = SCHEMA.tables[table]!.home === "machines" ? machines.all(sql) : (await db.prepare(sql).all()).results;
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
    // Every stored file's row has its bytes on R2 (bytes may outlive their row: a body a commit replaced keeps them,
    // bodies.ts); no kick is left half done.
    const problems: string[] = [];
    const storedKeys = new Set(((await db.prepare('SELECT "key" FROM "_storage"').all<{ key: string | null }>()).results ?? []).map((row) => row.key));
    const onR2 = new Set((await r2.list({ prefix: BODIES })).objects.map((object) => object.key));
    const listed = new Set(Object.values(s.seed?._storage ?? []).map((row) => row.key));
    for (const key of storedKeys) if (key !== null && !onR2.has(key) && !listed.has(key)) problems.push(`D1: _storage row for ${key} has no bytes on R2`);
    const unfinished = machines.all('SELECT "machineId", "action" FROM "_kicks"').map((row) => `${String(row.action)} ${String(row.machineId)}`);
    if (unfinished.length > 0) problems.push(`left unfinished on D1: ${unfinished.join(", ")}`);
    return { outcomes, rows: settle(rows), effects, problems, tableOfId: (id) => tableOf.get(decode(id)?.table ?? -1) ?? null };
  } finally {
    for (const [name] of s.ports ?? []) PORTS.delete(name);
    machines.close();
    await target.dispose();
  }
}

/** A `patch` step on D1: the row matched, each field set as its column keeps it (undefined or null: none). */
async function patchRow(db: D1, change: NonNullable<Step["patch"]>): Promise<null> {
  const columns = new Map(tableShape(change.table).columns.map((column) => [column.name, column]));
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

/**
 * Rows in the order they were made (each side reads them so: Convex by creation time, which convex-test spaces by
 * 0.001 ms within a millisecond; D1 by creation time, then rowid, kept for rows made in the same instant), then
 * `_creationTime` to the millisecond.
 */
function settle(rows: Run["rows"]): Run["rows"] {
  const out: Run["rows"] = {};
  for (const [table, list] of Object.entries(rows)) out[table] = [...list].sort((a, b) => Number(a._creationTime) - Number(b._creationTime)).map((row) => ({ ...row, _creationTime: Math.floor(Number(row._creationTime)) }));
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
    // An id, or a message naming one ("No note <id> on this project.").
    if (typeof value === "string") return nameOf(value) ?? value.replace(/[0-9A-Za-z_]+/g, (word) => nameOf(word) ?? word);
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

/** An answer with its opaque fields as given or not (each side's own cursor, say). */
function masked(outcome: Outcome, opaque: string[] | undefined): Outcome {
  if (opaque === undefined || outcome === undefined || !("value" in outcome)) return outcome;
  const value = structuredClone(outcome.value) as Record<string, unknown>;
  for (const path of opaque) {
    const parts = path.split(".");
    const last = parts.pop()!;
    const parent = parts.length === 0 ? value : (pathIn(value, parts) as Record<string, unknown> | undefined);
    if (parent !== null && typeof parent === "object" && last in parent) parent[last] = parent[last] === null ? null : "(opaque)";
  }
  return { value };
}

/** Every difference between Convex's run of a scenario and its ports' (empty: the ports keep Convex's contract here). */
export async function differences(s: Scenario): Promise<string[]> {
  const mask = (run: Run): Run => (s.mask === undefined ? run : { ...run, outcomes: run.outcomes.map(s.mask) });
  const d1Run = await onD1(s);
  const convex = named(mask(await onConvex(s)));
  const d1 = named(mask(d1Run));
  const out: string[] = [...(d1Run.problems ?? [])];
  for (const [i, step] of s.steps.entries()) {
    const a = canonical(masked(convex.outcomes[i]!, step.opaque));
    const b = canonical(masked(d1.outcomes[i]!, step.opaque));
    if (a !== b) out.push(`step ${i + 1} ${step.call}${step.note ? ` (${step.note})` : ""}:\n    Convex ${a}\n    D1     ${b}`);
  }
  for (const table of s.tables) {
    const a = convex.rows[table]!.map(canonical);
    const b = d1.rows[table]!.map(canonical);
    if (a.length !== b.length) out.push(`${table}: ${a.length} rows in Convex, ${b.length} on D1`);
    for (let i = 0; i < Math.max(a.length, b.length); i++) if (a[i] !== b[i]) out.push(`${table} row ${i + 1}:\n    Convex ${a[i] ?? "(none)"}\n    D1     ${b[i] ?? "(none)"}`);
  }
  const effectsA = convex.effects.map(canonical).sort();
  const effectsB = d1.effects.map(canonical).sort();
  if (canonical(effectsA) !== canonical(effectsB)) out.push(`work set off:\n    Convex ${effectsA.join(" ") || "(none)"}\n    D1     ${effectsB.join(" ") || "(none)"}`);
  return out;
}

export type { MachinesSql };
