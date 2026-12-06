import type { D1 } from "./d1";
import { encode } from "./ids";

/**
 * What a port (ports.ts) is made of: its context, its typed refusals, and the
 * helpers every port uses to read its arguments and make new rows' ids.
 *
 * A port never reads the clock or makes up a value itself: `ctx.now()` and
 * `ctx.random()` are Date.now and crypto live, and the scenario runner's
 * controlled clock and generator in a scenario (scripts/d1/scenarios/), so
 * Convex and D1 see the same times and the same tokens.
 */

export type PortCtx = {
  db: D1;
  now(): number;
  random(length: number): Uint8Array;
  /** A new row's id bytes (`newRowId`); `random` when absent. The scenarios keep them apart, so a port's tokens match Convex's, which makes its ids elsewhere. */
  ids?(length: number): Uint8Array;
  /** Where this relay is reached (an upload URL points back at it). */
  origin: string;
  /** What a port does beyond its rows (work it schedules, as Convex's `ctx.scheduler`): kept here when given, which the scenarios compare. */
  effects?: Effect[];
  /** Stored files' bytes on R2 (`_storage`'s `key`, bodies.ts), as Convex's `ctx.storage`: read, deleted, linked. Absent: the port can't reach them (it says so). */
  files?: FileStore;
  /**
   * Who signed the call, as Convex's `ctx.auth.getUserIdentity()` gave it: the reviewer whose accounts token
   * (aud "feedback") the relay checked, for the review site's own writes (feedback.ts). Absent: nobody.
   */
  identity?: PortIdentity;
  /** What a write changed that someone follows live ("review:<link>"): the relay tells their objects (feedback.ts `tellReviews`). */
  notices?: Set<string>;
};

/** A signed-in person as Convex's `UserIdentity` names them (the token's claims: `picture` is `pictureUrl`). */
export type PortIdentity = { issuer: string; subject: string; app_id?: unknown; name?: unknown; email?: unknown; pictureUrl?: unknown; picture?: unknown };

/** A port's context live: D1, the clock, crypto, where this relay is reached, who signed (if anyone), and what its writes change for live pages. */
export const livePortCtx = (db: D1, origin: string, identity?: PortIdentity): PortCtx & { notices: Set<string> } => ({
  db,
  origin,
  now: () => Date.now(),
  random: (length) => crypto.getRandomValues(new Uint8Array(length)),
  notices: new Set(),
  ...(identity === undefined ? {} : { identity }),
});

/** What a port uses of R2 for `_storage`'s files: a file's text (null: not there), deleting keys (a missing one is no error), a link to read one. */
export interface FileStore {
  text(key: string): Promise<string | null>;
  delete(keys: string[]): Promise<void>;
  url(key: string): Promise<string>;
}

/** Work a write sets off, as Convex schedules it: the function and its arguments. */
export type Effect = { name: string; args: Record<string, unknown> };

/**
 * One Convex function on D1. `internal`: an `internalQuery`/`internalMutation`/`internalAction`, which Convex's HTTP
 * API never runs (`answerOf` refuses it as Convex does); the relay's own jobs and the scenarios call it.
 */
export type Port = { kind: "query" | "mutation" | "action"; internal?: true; run(ctx: PortCtx, args: Record<string, unknown>): Promise<unknown> };

/** The person the relay verified, as Convex's `callerArg` (access.ts). */
export type PortCaller = { sub: string; admin: boolean; perms: string[] };

/**
 * A port's typed refusal: Convex's `ConvexError` with its `data` (`{code,
 * message, …}`: `conflict`, `locked`, `missing_body`, `invalid`, `forbidden`…),
 * which Edit reads as `errorData` (ports.ts `answerOf`).
 */
export class PortError extends Error {
  constructor(readonly data: { code: string; message: string } & Record<string, unknown>) {
    super(data.message);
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
export function arg(args: Record<string, unknown>, name: string, type: "boolean", optional: true): boolean | undefined;
export function arg(args: Record<string, unknown>, name: string, type: "string" | "number" | "boolean", optional = false): unknown {
  const value = args[name];
  if (value === undefined && optional) return undefined;
  if (typeof value !== type) throw new ArgsError(`Value does not match validator. Path: .${name}`);
  return value;
}

/** The caller the relay sent, as Convex's `callerArg` reads it (absent: none). */
export function callerOf(args: Record<string, unknown>): PortCaller | undefined {
  const caller = args.caller;
  if (caller === undefined) return undefined;
  if (typeof caller !== "object" || caller === null) throw new ArgsError("Value does not match validator. Path: .caller");
  const { sub, admin, perms } = caller as Record<string, unknown>;
  if (typeof sub !== "string" || typeof admin !== "boolean" || !Array.isArray(perms) || perms.some((perm) => typeof perm !== "string")) throw new ArgsError("Value does not match validator. Path: .caller");
  return { sub, admin, perms: perms as string[] };
}

const tableNumbers = new WeakMap<D1, Map<string, number>>();

/** A table's Convex number from `_tables` (the loader's copy of Convex's), read once per database; null when it has none. */
export async function tableNumber(db: D1, table: string): Promise<number | null> {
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
