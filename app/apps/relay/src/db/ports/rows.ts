import { stringify } from "../cjson";
import type { D1, D1Statement } from "../d1";
import { checkArgs, type Shape } from "../validate";
import { checkedPort, type Handler, type Port } from "../port-kit";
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

/** These ports include the submitted field names in their validation errors. */
const fieldError = (args: Record<string, unknown>) => `Value does not match validator: ${JSON.stringify(Object.keys(args))}`;

export function rowPort<S extends Shape>(kind: Port["kind"], shape: S, run: Handler<S>): Port {
  return checkedPort(kind, shape, run, fieldError);
}

export function validate<S extends Shape>(args: Record<string, unknown>, shape: S) {
  return checkArgs(args, shape, fieldError);
}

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
