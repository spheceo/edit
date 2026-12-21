import type { D1 } from "./d1";
import { decode, encode } from "./ids";
import { docOf } from "./rows";

/**
 * What a port (ports.ts) is made of: its context, its typed refusals, and the
 * helpers every port uses to read its arguments and make new rows' ids.
 *
 * A port never reads the clock or makes up a value itself: `ctx.now()` and
 * `ctx.random()` are Date.now and crypto live, and the scenario runner's
 * controlled clock and generator in a scenario (scripts/d1/scenarios/), so
 * Convex and D1 see the same times and the same tokens.
 */

/** Where bytes go: R2 through the relay's S3 credentials live (cloud.ts), the R2 binding in tests and scripts. */
export interface BodyStore {
  put(key: string, bytes: Uint8Array<ArrayBuffer>, contentType: string | null): Promise<void>;
  delete(keys: string[]): Promise<void>;
}

export type PortCtx = {
  db: D1;
  now(): number;
  random(length: number): Uint8Array;
  /** A new row's id bytes (`newRowId`); `random` when absent. The scenarios keep them apart, so a port's tokens match Convex's, which makes its ids elsewhere. */
  ids?(length: number): Uint8Array;
  /**
   * Values only D1 makes, which Convex makes its own way (an upload URL's
   * secret, a stored body's internal id): `random` when absent. The scenarios
   * keep them off the stream both sides draw from, so a lock token one side
   * makes is still the token the other makes.
   */
  own?(length: number): Uint8Array;
  /** Where this relay is reached (an upload URL points back at it). */
  origin: string;
  /**
   * Project bodies' bytes (bodies.ts): a download link to an object (a
   * presigned GET on R2), and the store that deletes them. Absent: no link,
   * as Convex gives none for a file it doesn't have.
   */
  bodies?: { url(key: string): Promise<string>; store: BodyStore };
  /** What a port does beyond its rows (work it schedules, as Convex's `ctx.scheduler`): kept here when given, which the scenarios compare. */
  effects?: Effect[];
  /** Stored files' bytes on R2 (`_storage`'s `key`, bodies.ts), as Convex's `ctx.storage`: read, deleted, linked. Absent: the port can't reach them (it says so). */
  files?: FileStore;
  /**
   * Who signed the call, as Convex's `ctx.auth.getUserIdentity()` gave it: the reviewer whose accounts token
   * (aud "feedback") the relay checked, for the review site's own writes (feedback.ts). Absent: nobody.
   */
  identity?: PortIdentity;
  /**
   * The accounts site whose tokens this relay checks (its ACCOUNTS_ISSUER): `identity` is one of its people only when
   * issued there. Absent: accounts.spheceo.com, Convex's default. The rehearsal's relay has an accounts Worker of its
   * own (rehearsal 2, Dec 6: its reviewers' notes were refused as nobody's before this).
   */
  issuer?: string;
  /** What a write changed that someone follows live ("review:<link>"): the relay tells their objects (feedback.ts `tellReviews`). */
  notices?: Set<string>;
  /** Settings a port reads where its Convex function read `process.env` (accounts' ACCOUNTS_ACTOR_KEY and ACCOUNTS_REQUIRE_PROOF). */
  env?: Record<string, string | undefined>;
};

/** A signed-in person as Convex's `UserIdentity` names them (the token's claims: `picture` is `pictureUrl`). */
export type PortIdentity = { issuer: string; subject: string; app_id?: unknown; name?: unknown; email?: unknown; pictureUrl?: unknown; picture?: unknown };

/** A port's context live: D1, the clock, crypto, where this relay is reached, who signed (if anyone), and what its writes change for live pages. */
export const livePortCtx = (db: D1, origin: string, identity?: PortIdentity, issuer?: string): PortCtx & { notices: Set<string> } => ({
  db,
  origin,
  now: () => Date.now(),
  random: (length) => crypto.getRandomValues(new Uint8Array(length)),
  notices: new Set(),
  ...(identity === undefined ? {} : { identity }),
  ...(issuer === undefined ? {} : { issuer }),
});

/** What a port uses of R2 for `_storage`'s files: a file's text (null: not there), deleting keys (a missing one is no error), a link to read one, and whether one is there (a HEAD; absent: it can't tell, and takes it as there). */
export interface FileStore {
  text(key: string): Promise<string | null>;
  delete(keys: string[]): Promise<void>;
  url(key: string): Promise<string>;
  exists?(key: string): Promise<boolean>;
  /** The retention sweeps alone check external source availability. */
  canRestore?(source: string, size: number | undefined, savedAt: number, sha256?: string): Promise<boolean>;
}

/** Work a write sets off, as Convex schedules it: the function and its arguments. */
export type Effect = { name: string; args: Record<string, unknown> };

/**
 * One Convex function on D1. `internal`: an `internalQuery`/`internalMutation`/`internalAction`, which Convex's HTTP
 * API never runs (`answerOf` refuses it as Convex does); the relay's own jobs and the scenarios call it.
 */
export type Port = { kind: "query" | "mutation" | "action"; internal?: boolean; run(ctx: PortCtx, args: Record<string, unknown>): Promise<unknown> };

/** The person the relay verified, as Convex's `callerArg` (access.ts). */
export type PortCaller = { sub: string; admin: boolean; perms: string[] };

/**
 * A port's typed refusal: Convex's `ConvexError` with its `data` (`{code,
 * message, …}`: `conflict`, `locked`, `missing_body`, `invalid`, `forbidden`…),
 * which Edit reads as `errorData` (ports.ts `answerOf`).
 */
export type Refusal = { code: string; message: string } & Record<string, unknown>;

export class PortError<D extends Refusal | string = Refusal> extends Error {
  /** A string (`PortError<string>`) for a function that refuses with a bare `ConvexError("…")`, as Convex sends it on. */
  constructor(readonly data: D) {
    super(typeof data === "string" ? data : (data as Refusal).message);
  }
}

/** Convex's `fail(code, message, extra)` in edit.ts. */
export const fail = (code: string, message: string, extra: Record<string, string | number | null> = {}) => new PortError({ code, message, ...extra });

/** Arguments that don't fit the function's validator: Convex's ArgumentValidationError (no `errorData`). */
export class ArgsError extends Error {}

/** Checks an argument's type as Convex's validator would (`optional`: may be absent). */
export function arg(args: Record<string, unknown>, name: string, type: "string"): string;
export function arg(args: Record<string, unknown>, name: string, type: "string", optional: true): string | undefined;
export function arg(args: Record<string, unknown>, name: string, type: "number"): number;
export function arg(args: Record<string, unknown>, name: string, type: "number", optional: true): number | undefined;
export function arg(args: Record<string, unknown>, name: string, type: "boolean"): boolean;
export function arg(args: Record<string, unknown>, name: string, type: "boolean", optional: true): boolean | undefined;
export function arg(args: Record<string, unknown>, name: string, type: "string" | "number" | "boolean", optional = false): unknown {
  const value = args[name];
  if (value === undefined && optional) return undefined;
  if (typeof value !== type) throw new ArgsError(`Value does not match validator. Path: .${name}`);
  return value;
}

/** Refuses an argument the function doesn't take, as Convex's validator does (Edit sees only that the arguments were bad). */
export function only(args: Record<string, unknown>, names: readonly string[]): void {
  for (const name of Object.keys(args)) if (args[name] !== undefined && !names.includes(name)) throw new ArgsError(`Object contains extra field \`${name}\` that is not in the validator.`);
}

/** An argument that must be there, whatever it is (`v.any()`: null is a value, absent isn't). */
export function anyArg(args: Record<string, unknown>, name: string): unknown {
  if (args[name] === undefined) throw new ArgsError(`Object is missing the required field \`${name}\`.`);
  return args[name];
}

/** An id of `table` (`v.id(table)`): one that decodes, under that table's number. */
export async function idArg(ctx: PortCtx, args: Record<string, unknown>, name: string, table: string): Promise<string> {
  const value = arg(args, name, "string");
  const decoded = decode(value);
  if (decoded === null || decoded.table !== (await tableNumber(ctx, table))) throw new ArgsError(`Value does not match validator. Path: .${name}. Validator: v.id("${table}")`);
  return value;
}

/** The caller the relay sent, as Convex's `callerArg` reads it (absent: none). */
export function callerOf(args: Record<string, unknown>): PortCaller | undefined {
  const caller = args.caller;
  if (caller === undefined) return undefined;
  if (typeof caller !== "object" || caller === null) throw new ArgsError("Value does not match validator. Path: .caller");
  const { sub, admin, perms } = caller as Record<string, unknown>;
  if (typeof sub !== "string" || typeof admin !== "boolean" || !Array.isArray(perms) || perms.some((perm) => typeof perm !== "string")) throw new ArgsError("Value does not match validator. Path: .caller");
  only(caller as Record<string, unknown>, ["sub", "admin", "perms"]);
  return { sub, admin, perms: perms as string[] };
}

const tableNumbers = new WeakMap<D1, Map<string, number>>();

/** A table's Convex number from `_tables` (the loader's copy of Convex's), read once per database; null when it has none. */
export async function tableNumber(from: D1 | PortCtx, table: string): Promise<number | null> {
  const given = "db" in from ? from.db : from;
  // Kept per database, not per wrapper (topics.ts `recording` wraps each write's).
  const db = (given as { base?: D1 }).base ?? given;
  let numbers = tableNumbers.get(db);
  if (numbers === undefined) tableNumbers.set(db, (numbers = new Map()));
  const known = numbers.get(table);
  if (known !== undefined) return known;
  const row = await db.prepare('SELECT "number" FROM "_tables" WHERE "name" = ?').bind(table).first<{ number: number }>();
  if (row === null) return null;
  numbers.set(table, row.number);
  return row.number;
}

/** A new Convex id in `table` (ids.ts), its number from `_tables`. */
export async function newRowId(ctx: PortCtx, table: string): Promise<string> {
  const number = await tableNumber(ctx.db, table);
  if (number === null) throw new Error(`D1 has no table number for ${table}: load a snapshot first (scripts/d1/load.ts).`);
  return encode(number, (ctx.ids ?? ctx.random)(16));
}

/** Convex's `ctx.db.normalizeId(table, id)`: the id when it's one of `table`'s, else null. */
export async function normalizeId(ctx: PortCtx, table: string, id: string): Promise<string | null> {
  const decoded = decode(id);
  return decoded !== null && decoded.table === (await tableNumber(ctx, table)) ? id : null;
}

/**
 * A Convex argument validator (`v.string()`, `v.object({…})`…), as the
 * function's `args` declares it: `checkArgs` refuses what Convex refuses
 * before the handler runs (a missing field, a wrong type, a field it doesn't
 * take), with an `ArgsError`, so a port answers bad arguments as Convex does
 * whatever its handler would have said. `token` is the relay's to Convex and
 * never reaches a port, so a port's shape leaves it out.
 */
export type Validator = { optional: boolean; ok(value: unknown): boolean };

const plain = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);
const fits = (given: Record<string, unknown>, shape: Record<string, Validator>) =>
  Object.keys(given).every((key) => given[key] === undefined || Object.hasOwn(shape, key)) &&
  Object.entries(shape).every(([key, check]) => (given[key] === undefined ? check.optional : check.ok(given[key])));
const required = (ok: (value: unknown) => boolean): Validator => ({ optional: false, ok });

export const v = {
  string: required((value) => typeof value === "string"),
  number: required((value) => typeof value === "number"),
  boolean: required((value) => typeof value === "boolean"),
  any: required(() => true),
  literal: (...values: string[]) => required((value) => typeof value === "string" && values.includes(value)),
  array: (item: Validator) => required((value) => Array.isArray(value) && value.every((one) => one !== undefined && item.ok(one))),
  object: (shape: Record<string, Validator>) => required((value) => plain(value) && fits(value, shape)),
  optional: (inner: Validator): Validator => ({ optional: true, ok: inner.ok }),
};

/** Convex's `callerArg` (access.ts): who the relay verified, or absent. */
export const CALLER = v.optional(v.object({ sub: v.string, admin: v.boolean, perms: v.array(v.string) }));

/** Refuses arguments that don't fit `shape`, as Convex's validator does before its handler runs. */
export function checkArgs(args: Record<string, unknown>, shape: Record<string, Validator>): void {
  if (!fits(args, shape)) throw new ArgsError("Value does not match validator.");
}

/** A write that found its row changed under it (Convex would have retried the whole mutation): `retried` runs it again. */
export const AGAIN = Symbol("again");

/**
 * Runs a mutation's reads and its guarded writes until they land, as Convex
 * re-runs a mutation whose reads changed before it committed: each attempt
 * reads afresh, and returns `AGAIN` when its write's guard (`WHERE rev = ?`,
 * `NOT EXISTS`) matched nothing, so a write never lands on a row it didn't
 * read. Bounded: a row that keeps changing is an error the caller retries.
 */
export async function retried<T>(attempt: () => Promise<T | typeof AGAIN>): Promise<T> {
  for (let i = 0; i < 8; i++) {
    const out = await attempt();
    if (out !== AGAIN) return out;
  }
  throw new Error("The row kept changing while this was written; try again.");
}

/** Whether a statement's result changed a row (D1's count includes the change log's: none or some, d1.ts). */
export const changed = (result: { meta: { changes: number } }) => result.meta.changes > 0;

export type Doc = Record<string, unknown> & { _id: string; _creationTime: number };

/** Convex's `.withIndex(…, q.eq(key, value)).unique()`: the one document of `table` whose `key` is `value`, or null; two are an error, as there. */
export async function uniqueBy(ctx: PortCtx, table: string, key: string, value: unknown): Promise<Doc | null> {
  const found = (await ctx.db.prepare(`SELECT * FROM "${table}" WHERE "${key}" = ? ORDER BY "_creationTime", "_id" LIMIT 2`).bind(value).all()).results;
  if (found.length > 1) throw new Error(`unique() query returned more than one result from table ${table}`);
  return found.length === 0 ? null : (docOf(table, found[0]!) as Doc);
}

/** Documents of `table` as a port reads them (rows.ts `docOf`). */
export async function docsOf(ctx: PortCtx, table: string, sql: string, ...values: unknown[]): Promise<Doc[]> {
  return (await ctx.db.prepare(sql).bind(...values).all()).results.map((row) => docOf(table, row) as Doc);
}
