import { stringify } from "../cjson";
import type { D1, D1Statement } from "../d1";
import { ArgsError } from "../port-kit";
import { columnsOf, insertOf, lineOf, rowOf, tableOf } from "../rows";

/**
 * What the ports use beyond port-kit.ts: Convex's argument validators, rows
 * read as Convex documents and written from them, and transactions as Convex
 * runs a mutation.
 *
 * - **Arguments** (`validate`): checked before anything else, as Convex does,
 *   extra fields refused too (Convex's "Object contains extra field"), with
 *   `ArgsError`, which the relay answers as Convex's ArgumentValidationError.
 * - **Rows**: `docOf` reads a row as the document Convex would hand the
 *   function (`lineOf`: numbers by their type, JSON fields parsed, optional
 *   ones absent); `insertDoc` and `setOf` write one back (rows.ts `rowOf`).
 * - **Transactions**: Convex runs a mutation as one serializable transaction
 *   and retries it when what it read changed. A port reads, then writes in one
 *   `batch()` whose first statement is a `guard`: the condition the write was
 *   planned on (a row unchanged, one still absent, a table's change-log
 *   version). If it no longer holds, the guard fails the batch, so D1 rolls
 *   every statement back, and `retried` runs the port again from its reads, as
 *   Convex would (a retry may then refuse, as Convex's retry would).
 */

// ---------------------------------------------------------------- arguments

export type Validator = { optional?: true; check(value: unknown): boolean };

const of = (check: (value: unknown) => boolean): Validator => ({ check });
const plain = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);

/** Convex's `v`, as far as these functions use it. */
export const v = {
  string: () => of((value) => typeof value === "string"),
  number: () => of((value) => typeof value === "number"),
  boolean: () => of((value) => typeof value === "boolean"),
  null: () => of((value) => value === null),
  literal: (literal: string | number | boolean) => of((value) => value === literal),
  union: (...members: Validator[]) => of((value) => members.some((member) => member.check(value))),
  array: (item: Validator) => of((value) => Array.isArray(value) && value.every((one) => item.check(one))),
  object: (fields: Record<string, Validator>) => of((value) => plain(value) && fits(value, fields)),
  optional: (inner: Validator): Validator => ({ optional: true, check: inner.check }),
};

function fits(value: Record<string, unknown>, fields: Record<string, Validator>): boolean {
  for (const key of Object.keys(value)) if (value[key] !== undefined && fields[key] === undefined) return false;
  for (const [key, field] of Object.entries(fields)) {
    const given = value[key];
    if (given === undefined ? field.optional !== true : !field.check(given)) return false;
  }
  return true;
}

/** Convex's `callerArg` (access.ts): who the relay verified, when it says. */
export const callerArg = v.optional(v.object({ sub: v.string(), admin: v.boolean(), perms: v.array(v.string()) }));

/** Convex's `creatorFields` (creator.ts): the signed-in person the relay stamps a row with. */
export const creatorFields = v.object({ sub: v.string(), name: v.string(), email: v.optional(v.string()), picture: v.optional(v.string()) });

/** The arguments, checked against the function's validator (Convex's `token` aside: the relay adds it, a port never sees it). */
export function validate(args: Record<string, unknown>, fields: Record<string, Validator>): void {
  if (!fits(args, fields)) throw new ArgsError(`Value does not match validator: ${JSON.stringify(Object.keys(args))}`);
}

// ---------------------------------------------------------------- creators (convex/creator.ts)

export type Creator = { sub: string; name: string; email?: string; picture?: string };

/** A creator as stored: each part within reason, absent parts left out. */
export const keptCreator = (actor: Creator): Creator => ({
  sub: actor.sub.slice(0, 200),
  name: actor.name.slice(0, 200),
  ...(actor.email ? { email: actor.email.slice(0, 254) } : {}),
  ...(actor.picture ? { picture: actor.picture.slice(0, 2000) } : {}),
});

/** A creator as every client's list may see it: no email. */
export const shownCreator = (creator: Creator | undefined | null) => (creator ? { sub: creator.sub, name: creator.name, picture: creator.picture ?? null } : null);

// ---------------------------------------------------------------- rows as documents

export type Doc = Record<string, unknown> & { _id: string; _creationTime: number };

/** A row of `table` as Convex's document. */
export const docOf = <T = Doc>(table: string, row: Record<string, unknown>): T => JSON.parse(lineOf(table, row)) as T;

/** Rows of `table`, each as Convex's document. */
export const docsOf = <T = Doc>(table: string, rows: Record<string, unknown>[]): T[] => rows.map((row) => docOf<T>(table, row));

/** The statement inserting a document (its `_id` and `_creationTime` included); with `where`, only when that holds (`INSERT … SELECT … WHERE`). */
export function insertDoc(db: D1, table: string, doc: Doc, where?: string, ...whereValues: unknown[]): D1Statement {
  const { row, problems } = rowOf(table, stringify(doc));
  if (problems.length > 0) throw new Error(`A ${table} row wouldn't fit: ${problems.join(", ")}`);
  const { sql, values } = insertOf(table, row);
  if (where === undefined) return db.prepare(sql).bind(...values);
  return db.prepare(`${sql.replace(/ VALUES \((.*)\)$/, " SELECT $1")} WHERE ${where}`).bind(...values, ...whereValues);
}

/** `SET` for a patch of `table` (undefined clears a field, as Convex's patch does): its text and values. */
export function setOf(table: string, fields: Record<string, unknown>): { sql: string; values: unknown[] } {
  const columns = new Map(columnsOf(tableOf(table)).map((column) => [column.name, column]));
  const parts: string[] = [];
  const values: unknown[] = [];
  for (const [name, value] of Object.entries(fields)) {
    const column = columns.get(name);
    if (column === undefined || name.startsWith("_")) throw new Error(`${table} has no field ${name}.`);
    parts.push(`"${name}" = ?`);
    values.push(value === undefined || value === null ? (column.kind === "json" && value === null ? "null" : null) : column.kind === "json" ? stringify(value) : column.kind === "boolean" ? (value ? 1 : 0) : value);
  }
  return { sql: parts.join(", "), values };
}

// ---------------------------------------------------------------- transactions

const STALE = "stale: what this write was planned on changed";

/** A batch's first statement: fails the batch (D1 rolls it all back) unless `condition` still holds. */
export const guard = (db: D1, condition: string, ...values: unknown[]): D1Statement => db.prepare(`SELECT CASE WHEN (${condition}) THEN 1 ELSE json('${STALE}') END`).bind(...values);

/** A table's version: the newest change-log entry of any of its rows (null for one never written). */
export const versionSql = (table: string) => `(SELECT max("seq") FROM "_changes" WHERE "tbl" = '${table}')`;

/** One row's version in the change log (null: never written since the log began). */
export const rowVersionSql = '(SELECT max("seq") FROM "_changes" WHERE "tbl" = ? AND "rowId" = ?)';

export const isStale = (error: unknown) => error instanceof Error && /malformed JSON/.test(error.message);

/** Runs `work` (reads, then a guarded batch) again while its guard found what it read had changed, as Convex retries a mutation. */
export async function retried<T>(work: () => Promise<T>, attempts = 8): Promise<T> {
  for (let attempt = 1; ; attempt++) {
    try {
      return await work();
    } catch (error) {
      if (!isStale(error) || attempt >= attempts) throw error;
    }
  }
}
