import { stringify } from "./cjson";
import type { D1, D1Statement } from "./d1";
import { newRowId, type Port, type PortCtx } from "./port-kit";
import { parse, type Parsed, type Shape } from "./validate";
import { columnsOf, insertOf, lineOf, rowOf, tableOf, type Sql } from "./rows";

/**
 * A Convex function's transaction on D1 (D1_REWRITE.md, "Each write's real
 * contract"), for ports whose Convex code reads, decides and writes across
 * many rows (a channel added with its adder's grant, a group made with its
 * teaching moved, a library item's next version): the port is written as the
 * Convex function is, line for line, against `Tx`, Convex's `ctx.db` with the
 * same reads (by index, in index order, then `_creationTime`), and its writes
 * seen by its own later reads, as in a Convex mutation.
 *
 * What makes it one transaction: every write is held until the function
 * returns, then sent as one `batch()` (D1 runs a batch as one transaction, and
 * the change log's triggers append each row in it). The batch's first
 * statements are the guards: one for every read, a fingerprint of exactly the
 * rows it found. If any read would now find something else, its guard inserts
 * a row that breaks `_guard`'s `stale_read` check, so the whole batch rolls
 * back and nothing is written, and the function runs again from the start on
 * what's there now (Convex retries a mutation that lost a race the same way).
 * The guard is never table-wide: a save of one library item doesn't cost a
 * save of another its run. A function that throws (a typed refusal) writes
 * nothing, as in Convex.
 *
 * As in a Convex function, the clock stands still for each run of it
 * (`ctx.now()` is the time it started), and the work it sets off
 * (`ctx.effects`) counts only from the run whose batch went in.
 *
 * `read` is the same for a query: no writes, no guard.
 */

export type Doc = Record<string, unknown> & { _id: string; _creationTime: number };

type Change = { table: string; doc: Doc | null; existed: boolean };

/** How a query reads: an index (by name, or its fields) whose fields equal these (a prefix of it), the next one past a value, newest first, at most `take`. */
export type Range = { index?: string | string[]; eq?: Record<string, unknown>; gt?: [string, number]; desc?: boolean; take?: number };

const TRIES = 8;
/** Rows one DELETE names (D1 binds at most 100 values to a statement). */
const DELETES = 100;
const STALE = "stale_read";

type Guard = { sql: string; values: Sql[]; fp: string };

const docOf = (table: string, row: Record<string, unknown>) => JSON.parse(lineOf(table, row)) as Doc;

/** The columns as a fingerprint reads them: REALs to 17 significant digits, so any change of a double shows. */
function fingerprintColumns(table: string): string {
  return columnsOf(tableOf(table))
    .map((column) => (column.kind === "real" ? `CASE typeof("${column.name}") WHEN 'real' THEN printf('%!.17g', "${column.name}") ELSE "${column.name}" END` : `"${column.name}"`))
    .join(", ");
}

function compare(a: unknown, b: unknown): number {
  if (a === b) return 0;
  if (a === undefined) return -1;
  if (b === undefined) return 1;
  if (a === null) return -1;
  if (b === null) return 1;
  return (a as number | string) < (b as number | string) ? -1 : 1;
}

export class Tx {
  private readonly changes = new Map<string, Change>();
  private readonly fetched = new Map<string, Doc | null>();
  private readonly cached = new Map<string, Doc[]>();
  /** A fingerprint of every read made of the database, in the order made. */
  private readonly guards: Guard[] = [];
  private lastCreated = 0;

  constructor(
    readonly ctx: PortCtx,
    readonly writable: boolean,
  ) {}

  private get db(): D1 {
    return this.ctx.db;
  }

  /** Rows from D1 for a read, and (in a mutation) its fingerprint, both in one round trip. */
  private async fetchRows(table: string, sql: string, values: Sql[]): Promise<Doc[]> {
    if (!this.writable) return (await this.db.prepare(sql).bind(...values).all()).results.map((row) => docOf(table, row));
    const fpSql = `SELECT json_group_array(json_array(${fingerprintColumns(table)})) AS "fp" FROM (${sql})`;
    const [rows, fp] = await this.db.batch([this.db.prepare(sql).bind(...values), this.db.prepare(fpSql).bind(...values)]);
    this.guards.push({ sql: fpSql, values, fp: String((fp?.results[0] as { fp?: unknown } | undefined)?.fp ?? "[]") });
    return (rows?.results ?? []).map((row) => docOf(table, row));
  }

  /** A row by its id, as this transaction has it (null: none, or deleted). */
  async get(table: string, id: string): Promise<Doc | null> {
    const change = this.changes.get(id);
    if (change !== undefined) return change.table === table && change.doc !== null ? { ...change.doc } : null;
    const key = `${table}\u0000${id}`;
    if (!this.fetched.has(key)) {
      const rows = await this.fetchRows(table, `SELECT * FROM "${table}" WHERE "_id" = ?`, [id]);
      this.fetched.set(key, rows[0] ?? null);
    }
    const doc = this.fetched.get(key)!;
    return doc === null ? null : { ...doc };
  }

  /** Rows in index order (`_creationTime` last; the table's own order with no index), this transaction's writes included. */
  async query(table: string, range: Range = {}): Promise<Doc[]> {
    const fields = range.index === undefined ? [] : Array.isArray(range.index) ? range.index : this.indexFields(table, range.index);
    const eq = Object.entries(range.eq ?? {});
    for (const [i, [field]] of eq.entries()) if (fields[i] !== field) throw new Error(`${table}.${range.index}: ${field} isn't its next field.`);
    if (range.gt !== undefined && fields[eq.length] !== range.gt[0]) throw new Error(`${table}.${range.index}: ${range.gt[0]} isn't its next field.`);
    const cacheKey = `${table}\u0000${JSON.stringify(range)}`;
    let rows = this.cached.get(cacheKey);
    if (rows === undefined) {
      const where = [...eq.map(([field]) => `"${field}" = ?`), ...(range.gt === undefined ? [] : [`"${range.gt[0]}" > ?`])];
      const order = [...fields, "_creationTime", "_id"].map((field) => `"${field}" ${range.desc ? "DESC" : "ASC"}`).join(", ");
      const touched = [...this.changes.values()].filter((change) => change.table === table).length;
      const limit = range.take === undefined ? "" : ` LIMIT ${range.take + touched}`;
      const sql = `SELECT * FROM "${table}"${where.length > 0 ? ` WHERE ${where.join(" AND ")}` : ""} ORDER BY ${order}${limit}`;
      const values = [...eq.map(([, value]) => value), ...(range.gt === undefined ? [] : [range.gt[1]])] as Sql[];
      rows = await this.fetchRows(table, sql, values);
      for (const row of rows) {
        const key = `${table}\u0000${row._id}`;
        if (!this.fetched.has(key)) this.fetched.set(key, row);
      }
      this.cached.set(cacheKey, rows);
    }
    const matches = (doc: Doc) => eq.every(([field, value]) => doc[field] === value) && (range.gt === undefined || (typeof doc[range.gt[0]] === "number" && (doc[range.gt[0]] as number) > range.gt[1]));
    const merged = rows.filter((doc) => !this.changes.has(doc._id));
    for (const [id, change] of this.changes) if (change.table === table && change.doc !== null && matches(change.doc)) merged.push({ ...change.doc, _id: id });
    const ordered = [...fields, "_creationTime", "_id"];
    merged.sort((a, b) => {
      for (const field of ordered) {
        const c = compare(a[field], b[field]);
        if (c !== 0) return range.desc ? -c : c;
      }
      return 0;
    });
    return (range.take === undefined ? merged : merged.slice(0, range.take)).map((doc) => ({ ...doc }));
  }

  /** Convex's `.unique()`: the one row, null for none, and a crash for more. */
  async unique(table: string, range: Range): Promise<Doc | null> {
    const rows = await this.query(table, range);
    if (rows.length > 1) throw new Error(`unique() query returned more than one result from table ${table}`);
    return rows[0] ?? null;
  }

  /** Convex's `.first()`. */
  async first(table: string, range: Range): Promise<Doc | null> {
    return (await this.query(table, { ...range, take: 1 }))[0] ?? null;
  }

  private indexFields(table: string, index: string): string[] {
    const found = tableOf(table).indexes.find((one) => one.name === index);
    if (found === undefined) throw new Error(`${table} has no index ${index}.`);
    return found.fields;
  }

  private write(table: string, id: string, doc: Doc | null, existed: boolean) {
    if (!this.writable) throw new Error("A query doesn't write.");
    const had = this.changes.get(id);
    this.changes.set(id, { table, doc, existed: had?.existed ?? existed });
    for (const key of this.cached.keys()) if (key.startsWith(`${table}\u0000`)) this.cached.delete(key);
  }

  /** A new row (its id a Convex id of the table, its creation time after this transaction's last, as Convex's). */
  async insert(table: string, fields: Record<string, unknown>): Promise<string> {
    const id = await newRowId(this.ctx, table);
    const now = this.ctx.now();
    const created = now <= this.lastCreated ? this.lastCreated + 0.001 : now;
    this.lastCreated = created;
    this.write(table, id, { ...withoutUndefined(fields), _id: id, _creationTime: created }, false);
    return id;
  }

  /** Convex's `patch`: the fields given set, those given as undefined removed. */
  async patch(table: string, id: string, fields: Record<string, unknown>): Promise<void> {
    const doc = await this.get(table, id);
    if (doc === null) throw new Error(`Update on nonexistent document ID ${id}`);
    const next = { ...doc };
    for (const [name, value] of Object.entries(fields)) {
      if (value === undefined) delete next[name];
      else next[name] = value;
    }
    this.write(table, id, next, true);
  }

  /** Convex's `replace`: every field the given ones, its id and creation time kept. */
  async replace(table: string, id: string, fields: Record<string, unknown>): Promise<void> {
    const doc = await this.get(table, id);
    if (doc === null) throw new Error(`Replace on nonexistent document ID ${id}`);
    this.write(table, id, { ...withoutUndefined(fields), _id: doc._id, _creationTime: doc._creationTime }, true);
  }

  async delete(table: string, id: string): Promise<void> {
    if ((await this.get(table, id)) === null) throw new Error(`Delete on nonexistent document ID ${id}`);
    this.write(table, id, null, true);
  }

  /**
   * The writes, one statement a row as it ends up, in the order first written; a table's deletes together, up to
   * `DELETES` rows a statement (D1 binds at most 100 values to one), where its first one was, so a reset of the
   * library is a few statements and not one a version (each row's change log entry still comes by its trigger).
   */
  statements(): D1Statement[] {
    const out: D1Statement[] = [];
    const deleted = new Map<string, string[]>();
    for (const [id, change] of this.changes) if (change.doc === null && change.existed) deleted.set(change.table, [...(deleted.get(change.table) ?? []), id]);
    for (const [id, change] of this.changes) {
      if (change.doc === null) {
        const ids = deleted.get(change.table);
        if (!change.existed || ids === undefined) continue;
        deleted.delete(change.table);
        for (let at = 0; at < ids.length; at += DELETES) {
          const some = ids.slice(at, at + DELETES);
          out.push(this.db.prepare(`DELETE FROM "${change.table}" WHERE "_id" IN (${some.map(() => "?").join(", ")})`).bind(...some));
        }
        continue;
      }
      const { row, problems } = rowOf(change.table, stringify(change.doc));
      if (problems.length > 0) throw new Error(`A ${change.table} row Convex wouldn't keep: ${problems.join(", ")}`);
      if (!change.existed) {
        const { sql, values } = insertOf(change.table, row);
        out.push(this.db.prepare(sql).bind(...values));
        continue;
      }
      const columns = tableOf(change.table).columns.map((column) => column.name);
      out.push(this.db.prepare(`UPDATE "${change.table}" SET ${columns.map((name) => `"${name}" = ?`).join(", ")} WHERE "_id" = ?`).bind(...columns.map((name) => row[name] ?? null), id));
    }
    return out;
  }

  /** A guard for every read: insert an impossible row when what it found isn't exactly what it would find now. */
  guardStatements(): D1Statement[] {
    return this.guards.map((guard) => this.db.prepare(`INSERT INTO "_guard" ("ok") SELECT 0 WHERE (${guard.sql}) IS NOT ?`).bind(...guard.values, guard.fp));
  }
}

const withoutUndefined = (fields: Record<string, unknown>) => Object.fromEntries(Object.entries(fields).filter(([, value]) => value !== undefined));

/**
 * The change log's entries past a `seq` (bound first) naming any of `tables` (bound after): what docs.ts's staleness
 * checks ask. `NOT INDEXED` makes it a seek on the integer primary key (seq > ?), reading only the entries written
 * since the work began, whatever their table. Left to itself SQLite takes the row index (tbl, rowId, seq) by `tbl`
 * and reads every entry the table ever had: on prod's log (Dec 6, 33,066 entries) 21,241 rows read for an editMedia
 * check against 10 this way, and 1,504 against 10 for a review's three tables. A (tbl, seq) index reads as few (1 to
 * 8 on a local copy of that log, scripts/d1/bench-changes.ts) but costs every change-logged write a row more (7 to 8
 * rows written for one insert), so it isn't there.
 */
export const changedSince = (tables: string[]) => `SELECT 1 FROM "_changes" NOT INDEXED WHERE "seq" > ? AND "tbl" IN (${tables.map(() => "?").join(", ")})`;

/** One run of a function: the clock stopped at its start, the work it sets off kept apart until its batch goes in. */
const runOf = (ctx: PortCtx): PortCtx => {
  const at = ctx.now();
  return { ...ctx, now: () => at, effects: ctx.effects === undefined ? undefined : [] };
};

/** A mutation as one transaction: `work` against a `Tx`, its writes in one guarded batch, run again if it lost a race. */
export async function transact<T>(ctx: PortCtx, work: (tx: Tx) => Promise<T>): Promise<T> {
  for (let attempt = 1; ; attempt++) {
    const run = runOf(ctx);
    const tx = new Tx(run, true);
    const result = await work(tx);
    const statements = tx.statements();
    try {
      if (statements.length > 0) await ctx.db.batch([...tx.guardStatements(), ...statements]);
      ctx.effects?.push(...(run.effects ?? []));
      return result;
    } catch (error) {
      if (attempt < TRIES && error instanceof Error && error.message.includes(STALE)) continue;
      throw error;
    }
  }
}

/** A query: `work` against a `Tx` that doesn't write, its clock stopped at its start. */
export async function read<T>(ctx: PortCtx, work: (tx: Tx) => Promise<T>): Promise<T> {
  return work(new Tx(runOf(ctx), false));
}

// A port's input type comes from its exact runtime validator. A mutation
// retries the same checked arguments in a fresh transaction after a conflict.
type Handler<S extends Shape> = (tx: Tx, args: Parsed<S>) => Promise<unknown>;

export function queryPort<S extends Shape>(shape: S, run: Handler<S>): Port {
  return { kind: "query", run: (ctx, raw) => read(ctx, (tx) => run(tx, parse<Parsed<S>>(shape, raw))) };
}

export function mutationPort<S extends Shape>(shape: S, run: Handler<S>): Port {
  return {
    kind: "mutation",
    run(ctx, raw) {
      const args = parse<Parsed<S>>(shape, raw);
      return transact(ctx, (tx) => run(tx, args));
    },
  };
}
