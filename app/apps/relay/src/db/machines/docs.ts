import { stringify } from "../cjson";
import { encode } from "../ids";
import { columnsOf, tableOf, type Column } from "../rows";
import type { MachinesSql, SqlValue } from "./sql";

/**
 * Convex's `ctx.db` as the Machines object's ports use it (D1_REWRITE.md, "Each write's real contract"), over its
 * SQLite (sql.ts), so each port reads as the Convex function it ports, line for line, and keeps its contract:
 *
 * - a document is a row as Convex gives it: an optional field that's absent is left out, JSON fields parsed,
 *   booleans as booleans, `_id` a Convex id of its table (ids.ts, the table's number from `_tables`);
 * - `patch` changes the fields it names, and a field named with `undefined` is removed, as Convex's does; `insert`
 *   leaves out what's `undefined`;
 * - an index read is the index's order: its fields, then `_creationTime`, ascending or not, an absent value first
 *   (SQLite's NULLs sort first, as Convex's `undefined` does), and a range's `lt`/`lte` take absent values too, as
 *   Convex's do (undefined is below every number);
 * - `_creationTime` is the clock's now, or a thousandth of a millisecond after the last one made when that's not
 *   earlier (as Convex and convex-test keep them apart within a millisecond).
 *
 * What a live read depends on is kept as Convex keeps a query's read set (`tracked`): each index read as its table
 * and the leading fields it named equal (a range or a whole-table read as the table alone), each `get` as its `_id`.
 * Every row written while `watching` is kept as it was and as it is (`written`), so the store (store.ts) reads again
 * only the live reads a commit could have changed, not every one after every write.
 */

export type Doc = Record<string, unknown> & { _id: string; _creationTime: number };

export type Range = { gt?: SqlValue; gte?: SqlValue; lt?: SqlValue; lte?: SqlValue };

export type IndexRead = {
  /** The index's leading fields, equal to these (an `undefined` matches an absent field). */
  eq?: unknown[];
  /** The next field's range. */
  range?: Range;
  order?: "asc" | "desc";
  /** Fields that must equal these too (Convex's `.filter`, applied before `take`). */
  where?: Record<string, SqlValue>;
  take?: number;
};

const sqlOf = (column: Column, value: unknown): SqlValue => {
  if (value === undefined || value === null) return column.kind === "json" && value === null ? "null" : null;
  if (column.kind === "json") return stringify(value);
  if (column.kind === "boolean") return value === true ? 1 : 0;
  return value as SqlValue;
};

/** One read of a live query: rows of `table` whose `fields` equal `values` (no fields: any row of it). */
export type ReadKey = { table: string; fields: string[]; values: SqlValue[] };
/** One row written: as it was (null: inserted) and as it is (null: deleted), as SQLite holds it. */
export type Written = { table: string; before: Record<string, SqlValue> | null; after: Record<string, SqlValue> | null };

/** Whether `written` could change what `read` read (a row on either side of the write within the read). */
export function touches(read: ReadKey, written: Written): boolean {
  if (read.table !== written.table) return false;
  const within = (row: Record<string, SqlValue> | null) => row !== null && read.fields.every((field, i) => (row[field] ?? null) === read.values[i]);
  return within(written.before) || within(written.after);
}

/** An index's equal value as SQLite compares it (null: absent; a value that isn't a column's: undefined, read as any). */
const keyOf = (value: unknown): SqlValue | undefined => {
  if (value === undefined || value === null) return null;
  if (typeof value === "boolean") return value ? 1 : 0;
  if (typeof value === "string" || typeof value === "number") return value;
  return undefined;
};

export class Docs {
  private readonly numbers = new Map<string, number>();
  /** The reads of the live query running now (null: none is). */
  private reads: ReadKey[] | null = null;
  /** Rows the live queries read (what a flush of them cost, store.ts). */
  rowsRead = 0;
  /** Rows written since the store last took them, while anything is watched. */
  watching = false;
  written: Written[] = [];

  constructor(
    readonly sql: MachinesSql,
    /** Bytes for a new row's id (16 at a time). */
    private readonly idBytes: (length: number) => Uint8Array,
    /** A new row's `_creationTime`. */
    readonly created: () => number,
  ) {}

  private number(table: string): number {
    let number = this.numbers.get(table);
    if (number === undefined) {
      const row = this.sql.all('SELECT "number" FROM "_tables" WHERE "name" = ?', table)[0];
      if (row === undefined) throw new Error(`The Machines object has no table number for ${table}: load a snapshot into it first.`);
      this.numbers.set(table, (number = Number(row.number)));
    }
    return number;
  }

  /** A row as Convex gives the document. */
  docOf(table: string, row: Record<string, unknown>): Doc {
    const schema = tableOf(table);
    const doc: Record<string, unknown> = {};
    for (const column of columnsOf(schema)) {
      if (schema.extra.includes(column)) continue;
      const value = row[column.name];
      if (value === null || value === undefined) {
        if (schema.fields[column.name]?.optional) continue;
        doc[column.name] = null;
        continue;
      }
      doc[column.name] = column.kind === "json" ? JSON.parse(String(value)) : column.kind === "boolean" ? value === 1 || value === true : value;
    }
    return doc as Doc;
  }

  private columns(table: string): Map<string, Column> {
    return new Map(columnsOf(tableOf(table)).map((column) => [column.name, column]));
  }

  /** `fn`, a live query, run with what it reads kept. */
  tracked<T>(fn: () => T): { value: T; reads: ReadKey[] } {
    const outer = this.reads;
    const reads: ReadKey[] = [];
    this.reads = reads;
    try {
      return { value: fn(), reads };
    } finally {
      this.reads = outer;
    }
  }

  private read(table: string, fields: string[], values: unknown[]): void {
    if (this.reads === null) return;
    const keys = values.map(keyOf);
    const known = keys.findIndex((key) => key === undefined);
    const upTo = known === -1 ? keys.length : known;
    this.reads.push({ table, fields: fields.slice(0, upTo), values: keys.slice(0, upTo) as SqlValue[] });
  }

  private rowAt(table: string, id: string): Record<string, SqlValue> | null {
    return (this.sql.all(`SELECT * FROM "${table}" WHERE "_id" = ?`, id)[0] as Record<string, SqlValue> | undefined) ?? null;
  }

  get(table: string, id: string): Doc | null {
    this.read(table, ["_id"], [id]);
    const row = this.sql.all(`SELECT * FROM "${table}" WHERE "_id" = ?`, id)[0];
    return row === undefined ? null : this.docOf(table, row);
  }

  /** Documents by index `index` (convex-schema.json's name), in its order. */
  index(table: string, index: string, read: IndexRead = {}): Doc[] {
    const fields = tableOf(table).indexes.find((one) => one.name === index)?.fields;
    if (fields === undefined) throw new Error(`${table} has no index ${index}.`);
    const where: string[] = [];
    const values: SqlValue[] = [];
    const eq = read.eq ?? [];
    this.read(table, fields, eq);
    eq.forEach((value, i) => {
      if (value === undefined || value === null) where.push(`"${fields[i]}" IS NULL`);
      else {
        where.push(`"${fields[i]}" = ?`);
        values.push(value as SqlValue);
      }
    });
    if (read.range !== undefined) {
      const field = fields[eq.length];
      if (field === undefined) throw new Error(`${table}.${index} has no field after ${eq.length}.`);
      const { gt, gte, lt, lte } = read.range;
      const add = (clause: string, value: SqlValue) => {
        where.push(clause);
        values.push(value);
      };
      if (gt !== undefined) add(`"${field}" > ?`, gt);
      if (gte !== undefined) add(`"${field}" >= ?`, gte);
      // Convex's undefined is below every value: a range up to a value takes the absent ones too.
      if (lt !== undefined) add(`("${field}" IS NULL OR "${field}" < ?)`, lt);
      if (lte !== undefined) add(`("${field}" IS NULL OR "${field}" <= ?)`, lte);
      if ((gt !== undefined || gte !== undefined) && lt === undefined && lte === undefined) where.push(`"${field}" IS NOT NULL`);
    }
    for (const [field, value] of Object.entries(read.where ?? {})) {
      if (value === null) where.push(`"${field}" IS NULL`);
      else {
        where.push(`"${field}" = ?`);
        values.push(value);
      }
    }
    const direction = read.order === "desc" ? "DESC" : "ASC";
    const order = [...fields, "_creationTime", "_id"].map((field) => `"${field}" ${direction}`).join(", ");
    const limit = read.take === undefined ? "" : ` LIMIT ${Math.max(0, Math.floor(read.take))}`;
    const rows = this.sql.all(`SELECT * FROM "${table}"${where.length > 0 ? ` WHERE ${where.join(" AND ")}` : ""} ORDER BY ${order}${limit}`, ...values);
    if (this.reads !== null) this.rowsRead += rows.length;
    return rows.map((row) => this.docOf(table, row));
  }

  /** Convex's `.unique()`: the one document, null for none, and a crash for more than one. */
  unique(table: string, index: string, eq: unknown[]): Doc | null {
    const found = this.index(table, index, { eq, take: 2 });
    if (found.length > 1) throw new Error(`unique() query returned more than one result from ${table}.${index}`);
    return found[0] ?? null;
  }

  /** The whole table in creation order (`ctx.db.query(table).take(n)`). */
  all(table: string, take: number, order: "asc" | "desc" = "asc"): Doc[] {
    const direction = order === "desc" ? "DESC" : "ASC";
    this.read(table, [], []);
    return this.sql.all(`SELECT * FROM "${table}" ORDER BY "_creationTime" ${direction}, "_id" ${direction} LIMIT ${Math.floor(take)}`).map((row) => this.docOf(table, row));
  }

  insert(table: string, fields: Record<string, unknown>): string {
    const columns = this.columns(table);
    const id = encode(this.number(table), this.idBytes(16));
    const names = ["_id", "_creationTime"];
    const values: SqlValue[] = [id, this.created()];
    for (const [name, value] of Object.entries(fields)) {
      if (value === undefined) continue;
      const column = columns.get(name);
      if (column === undefined || name.startsWith("_")) throw new Error(`${table} has no field ${name}.`);
      names.push(name);
      values.push(sqlOf(column, value));
    }
    this.sql.run(`INSERT INTO "${table}" (${names.map((name) => `"${name}"`).join(", ")}) VALUES (${names.map(() => "?").join(", ")})`, ...values);
    if (this.watching) this.written.push({ table, before: null, after: Object.fromEntries(names.map((name, i) => [name, values[i] ?? null])) });
    return id;
  }

  patch(table: string, id: string, fields: Record<string, unknown>): void {
    const columns = this.columns(table);
    const sets: string[] = [];
    const values: SqlValue[] = [];
    for (const [name, value] of Object.entries(fields)) {
      if (name === "_id" || name === "_creationTime") continue;
      const column = columns.get(name);
      if (column === undefined) throw new Error(`${table} has no field ${name}.`);
      sets.push(`"${name}" = ?`);
      values.push(sqlOf(column, value));
    }
    if (sets.length === 0) return;
    const before = this.watching ? this.rowAt(table, id) : null;
    this.sql.run(`UPDATE "${table}" SET ${sets.join(", ")} WHERE "_id" = ?`, ...values, id);
    if (before !== null) {
      const after = { ...before };
      sets.forEach((set, i) => (after[set.slice(1, set.indexOf('"', 1))] = values[i] ?? null));
      this.written.push({ table, before, after });
    }
  }

  delete(table: string, id: string): void {
    const before = this.watching ? this.rowAt(table, id) : null;
    if (before !== null) this.written.push({ table, before, after: null });
    this.sql.run(`DELETE FROM "${table}" WHERE "_id" = ?`, id);
  }
}

/** A clock for `_creationTime` as Convex keeps them: now, or just after the last one when now isn't later. */
export function creationClock(now: () => number): () => number {
  let last = 0;
  return () => {
    const at = now();
    last = at <= last ? last + 0.001 : at;
    return last;
  };
}
