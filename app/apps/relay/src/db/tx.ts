import { stringify } from "./cjson";
import type { D1, D1Statement } from "./d1";
import { newRowId, type Effect, type Port, type PortCtx } from "./port-kit";
import { parse, type Parsed, type Shape } from "./validate";
import { columnsOf, insertOf, lineOf, rowOf, tableOf, type Sql } from "./rows";

/**
 * A Convex mutation's transaction on D1 (D1_REWRITE.md, "Each write's real
 * contract"): a port reads and writes through a `Tx` as its Convex function
 * did through `ctx.db`, and every write lands in one `batch()`, guarded by
 * everything it read, or none does. Accounts, channels, groups and the
 * library all use this transaction. Its reads are scoped to one attempt.
 *
 * - Reads go to D1 as they come, each with a fingerprint of what it found
 *   (its rows, every column, REALs to 17 digits), taken in the same
 *   statement batch. Reads see the transaction's own writes first, as
 *   Convex's do (an insert is found by the query after it, a delete is gone).
 * - Writes are kept until the end. The commit is one batch: a guard per read
 *   (it inserts into `_guard`, breaking its `stale_read` check, only when the
 *   read would now find something else), then the writes. A zero-row guard is
 *   a statement that succeeded, so it never guards what follows on its own:
 *   the check makes a stale read abort the whole batch, the change log's
 *   entries with it (its triggers run in the batch).
 * - A stale read runs the whole function again on what's there now, as
 *   Convex retries a mutation that lost a race, up to `ATTEMPTS` times; a
 *   refusal it throws (`PortError`) commits nothing, as in Convex. Reads are
 *   separate round trips, so a function could see two moments at once: one
 *   that writes nothing, or throws, first asks whether everything it read is
 *   still there (`fresh`) and runs again if not, so neither an answer nor a
 *   refusal ever comes from a view Convex couldn't have given.
 * - New rows get Convex ids (`newRowId`) and `_creationTime`s that only go
 *   forward within the transaction (`now`, then a thousandth of a
 *   millisecond more for each), as Convex spaces a mutation's inserts.
 *
 * A query reads through a `Tx` too (`query`), without fingerprints or
 * writes. A range on a field compares as SQL does, so a missing value never
 * matches one (Convex sorts undefined first); every range the ports use is
 * on a field that's always there.
 */

export type Doc = Record<string, unknown> & { _id: string; _creationTime: number };
export type Scalar = string | number | boolean | null;

export type Find = {
  /** The index's fields in order (none: by creation, as `ctx.db.query(table)`). */
  index?: string[];
  /** Equal to these: a prefix of the index's fields, as `withIndex(…, q => q.eq(…))`. */
  eq?: Record<string, Scalar>;
  /** One more of the index's fields against a value (`q.lt`, `q.gt`…). */
  range?: { field: string; op: "<" | "<=" | ">" | ">="; value: string | number };
  order?: "asc" | "desc";
  /** `take(n)`; none: every row (`collect()`). */
  limit?: number;
};

type Lookup = Omit<Find, "index"> & { index?: string | string[] };

/** Allow a schema index name or the ordered fields of an index. */
function fieldsOf(table: string, index: Lookup["index"]): string[] {
  if (typeof index !== "string") return index ?? [];
  const found = tableOf(table).indexes.find((one) => one.name === index);
  if (!found) throw new Error(`${table} has no index ${index}.`);
  return found.fields;
}

const ATTEMPTS = 8;
/** D1 binds at most 100 values per statement. */
const DELETES = 100;
const STALE = "stale_read";

type Write = { table: string; existed: boolean } & ({ doc: Doc; row: Record<string, Sql> } | { doc: null });
type Guard = { sql: string; values: Sql[]; fp: string };

const quote = (name: string) => `"${name.replaceAll('"', '""')}"`;
const sqlValue = (value: Scalar): Sql => (typeof value === "boolean" ? (value ? 1 : 0) : value);

/** Convex's order of values: undefined, null, numbers, booleans, strings, then the rest. */
function rank(value: unknown): number {
  if (value === undefined) return 0;
  if (value === null) return 1;
  if (typeof value === "number" || typeof value === "bigint") return 2;
  if (typeof value === "boolean") return 3;
  if (typeof value === "string") return 4;
  return Array.isArray(value) ? 6 : 7;
}
export function compareValues(a: unknown, b: unknown): number {
  const ra = rank(a);
  const rb = rank(b);
  if (ra !== rb) return ra - rb;
  if (ra === 2 || ra === 3) return Number(a) - Number(b);
  if (ra === 4) return (a as string) < (b as string) ? -1 : (a as string) > (b as string) ? 1 : 0;
  return 0;
}

const docOf = (table: string, row: Record<string, unknown>) => JSON.parse(lineOf(table, row)) as Doc;
const clone = (doc: Doc) => structuredClone(doc);

/** A document's row values, checked against the table's shape (a write that wouldn't come back the same is a bug). */
function rowValues(table: string, doc: Doc): Record<string, Sql> {
  const { row, problems } = rowOf(table, stringify(doc));
  if (problems.length > 0) throw new Error(`${table} ${doc._id}: ${problems.join(", ")}`);
  return row;
}

/** The columns as a fingerprint reads them: REALs to 17 significant digits, so any change of a double shows. */
function fingerprintColumns(table: string): string {
  return columnsOf(tableOf(table))
    .map((column) => (column.kind === "real" ? `CASE typeof(${quote(column.name)}) WHEN 'real' THEN printf('%!.17g', ${quote(column.name)}) ELSE ${quote(column.name)} END` : quote(column.name)))
    .join(", ");
}

function selectOf(table: string, find: Find, limit: number | null): { sql: string; values: Sql[] } {
  tableOf(table);
  const where: string[] = [];
  const values: Sql[] = [];
  for (const [field, value] of Object.entries(find.eq ?? {})) {
    if (value === null) where.push(`${quote(field)} IS NULL`);
    else {
      where.push(`${quote(field)} = ?`);
      values.push(sqlValue(value));
    }
  }
  if (find.range !== undefined) {
    where.push(`${quote(find.range.field)} ${find.range.op} ?`);
    values.push(find.range.value);
  }
  const direction = find.order === "desc" ? "DESC" : "ASC";
  const order = [...(find.index ?? []), "_creationTime", "_id"].map((field) => `${quote(field)} ${direction}`).join(", ");
  if (limit !== null) values.push(limit);
  return { sql: `SELECT * FROM ${quote(table)}${where.length > 0 ? ` WHERE ${where.join(" AND ")}` : ""} ORDER BY ${order}${limit === null ? "" : " LIMIT ?"}`, values };
}

function matches(doc: Doc, find: Find): boolean {
  for (const [field, value] of Object.entries(find.eq ?? {})) if ((doc[field] ?? null) !== value) return false;
  if (find.range !== undefined) {
    const value = doc[find.range.field];
    if (value === undefined || value === null) return false;
    const c = compareValues(value, find.range.value);
    const { op } = find.range;
    if (!(op === "<" ? c < 0 : op === "<=" ? c <= 0 : op === ">" ? c > 0 : c >= 0)) return false;
  }
  return true;
}

function comparator(find: Find): (a: Doc, b: Doc) => number {
  const fields = [...(find.index ?? []), "_creationTime", "_id"];
  const sign = find.order === "desc" ? -1 : 1;
  return (a, b) => {
    for (const field of fields) {
      const c = compareValues(a[field], b[field]);
      if (c !== 0) return sign * c;
    }
    return 0;
  };
}

/** A Convex `ctx.db` over D1, for one attempt of one function. */
export class Tx {
  private readonly writes = new Map<string, Write>();
  private readonly rows = new Map<string, Doc | null>();
  private readonly ranges = new Map<string, Doc[]>();
  private readonly guards: Guard[] = [];
  private readonly effects: Effect[] = [];
  private lastCreation = 0;
  readonly now: number;

  constructor(
    readonly ctx: PortCtx,
    private readonly mode: "read" | "write",
  ) {
    this.now = ctx.now();
  }

  private get db(): D1 {
    return this.ctx.db;
  }

  /** Rows from D1 for a read, and (writing) its fingerprint, in one round trip. */
  private async fetch(table: string, find: Find, limit: number | null): Promise<Doc[]> {
    const { sql, values } = selectOf(table, find, limit);
    // The cache is the database side of each read. Always merge pending
    // writes afterwards. A changed limit gets its own query and guard.
    const key = JSON.stringify([sql, values]);
    const cached = this.ranges.get(key);
    if (cached) return cached;
    const select = this.db.prepare(sql).bind(...values);
    let rows;
    if (this.mode === "read") {
      rows = await select.all();
    } else {
      const fpSql = `SELECT json_group_array(json_array(${fingerprintColumns(table)})) AS "fp" FROM (${sql})`;
      const [read, fp] = await this.db.batch([select, this.db.prepare(fpSql).bind(...values)]);
      rows = read!;
      this.guards.push({ sql: fpSql, values, fp: String((fp!.results[0] as { fp: string }).fp) });
    }
    const docs = rows.results.map((row) => docOf(table, row as Record<string, unknown>));
    for (const doc of docs) this.rows.set(`${table}\0${doc._id}`, doc);
    this.ranges.set(key, docs);
    return docs;
  }

  /** `ctx.db.query(table).withIndex(…)…`: what Convex's query would give now, this transaction's writes included. */
  async read(table: string, lookup: Lookup = {}): Promise<Doc[]> {
    const index = fieldsOf(table, lookup.index);
    const find = { ...lookup, index };
    const fields = Object.keys(find.eq ?? {});
    if (find.range) fields.push(find.range.field);
    for (const [i, name] of fields.entries()) {
      if (index[i] !== name) throw new Error(`${table}.${lookup.index}: ${name} isn't its next field.`);
    }
    const touched = [...this.writes.entries()].filter(([, write]) => write.table === table);
    const limit = find.limit ?? null;
    const fetched = await this.fetch(table, find, limit === null ? null : limit + touched.length);
    if (touched.length === 0) return structuredClone(fetched);
    const ids = new Set(touched.map(([id]) => id));
    const docs = fetched.filter((doc) => !ids.has(doc._id));
    for (const [, write] of touched) if (write.doc !== null && matches(write.doc, find)) docs.push(write.doc);
    docs.sort(comparator(find));
    return structuredClone(limit === null ? docs : docs.slice(0, limit));
  }

  /** `.first()`. */
  async first(table: string, find: Lookup = {}): Promise<Doc | null> {
    return (await this.read(table, { ...find, limit: 1 }))[0] ?? null;
  }

  /** `.unique()`: none, one, or Convex's error for more. */
  async unique(table: string, find: Lookup = {}): Promise<Doc | null> {
    const found = await this.read(table, { ...find, limit: 2 });
    if (found.length > 1) throw new Error(`unique() query returned more than one result from table ${table}: [${found.map((doc) => doc._id).join(", ")}, ...]`);
    return found[0] ?? null;
  }

  /** `ctx.db.get(id)` of a row of `table`. */
  async get(table: string, id: string): Promise<Doc | null> {
    const write = this.writes.get(id);
    if (write) return write.table === table && write.doc ? clone(write.doc) : null;
    const key = `${table}\0${id}`;
    if (!this.rows.has(key)) this.rows.set(key, (await this.fetch(table, { eq: { _id: id } }, 1))[0] ?? null);
    const doc = this.rows.get(key);
    return doc ? clone(doc) : null;
  }

  private writable(): void {
    if (this.mode !== "write") throw new Error("A query can't write.");
  }

  private put(table: string, id: string, at: number, fields: Record<string, unknown>, existed: boolean) {
    const doc = Object.fromEntries(Object.entries({ ...fields, _id: id, _creationTime: at }).filter(([, value]) => value !== undefined)) as Doc;
    // Keep the document seen by later reads identical to its prepared row
    // even when the caller goes on to edit a nested object it supplied.
    this.writes.set(id, { table, doc: clone(doc), existed, row: rowValues(table, doc) });
  }

  async insert(table: string, fields: Record<string, unknown>): Promise<string> {
    this.writable();
    const id = await newRowId(this.ctx, table);
    this.lastCreation = this.now <= this.lastCreation ? this.lastCreation + 0.001 : this.now;
    this.put(table, id, this.lastCreation, fields, false);
    return id;
  }

  private async update(table: string, id: string, fields: Record<string, unknown>, replace: boolean) {
    this.writable();
    const current = await this.get(table, id);
    if (!current) throw new Error(`${replace ? "Replace" : "Update"} on nonexistent document ID ${id}`);
    this.put(table, id, current._creationTime, replace ? fields : { ...current, ...fields }, this.writes.get(id)?.existed ?? true);
  }

  /** Undefined removes a field. A replacement also drops fields left out entirely. */
  patch(table: string, id: string, fields: Record<string, unknown>) {
    return this.update(table, id, fields, false);
  }

  replace(table: string, id: string, fields: Record<string, unknown>) {
    return this.update(table, id, fields, true);
  }

  /** `ctx.db.delete`. */
  async delete(table: string, id: string): Promise<void> {
    this.writable();
    const current = await this.get(table, id);
    if (current === null) throw new Error(`Delete on nonexistent document ID ${id}`);
    this.writes.set(id, { table, doc: null, existed: this.writes.get(id)?.existed ?? true });
  }

  /** Work set off when this commits (`ctx.scheduler.runAfter(0, …)`), into `ctx.effects`. */
  effect(name: string, args: Record<string, unknown>): void {
    this.writable();
    this.effects.push({ name, args });
  }

  /** Whether everything this transaction read would read the same now (one batch). */
  async fresh(): Promise<boolean> {
    if (this.guards.length === 0) return true;
    const now = await this.db.batch(this.guards.map((guard) => this.db.prepare(guard.sql).bind(...guard.values)));
    return now.every((result, i) => String((result.results[0] as { fp: string }).fp) === this.guards[i]!.fp);
  }

  /** The guards, then the writes, in one batch: all of it, or none of it when something read has changed. */
  async commit(): Promise<void> {
    const statements: D1Statement[] = [];
    // A library reset can remove thousands of versions. Collect ids in
    // linear time and write each table at its first pending deletion.
    const deletes = new Map<string, string[]>();
    for (const [id, write] of this.writes) {
      if (write.doc !== null || !write.existed) continue;
      const ids = deletes.get(write.table);
      if (ids) ids.push(id);
      else deletes.set(write.table, [id]);
    }
    for (const [id, write] of this.writes) {
      if (write.doc === null) {
        const ids = deletes.get(write.table);
        if (!write.existed || !ids) continue;
        deletes.delete(write.table);
        for (let i = 0; i < ids.length; i += DELETES) {
          const page = ids.slice(i, i + DELETES);
          statements.push(this.db.prepare(`DELETE FROM ${quote(write.table)} WHERE "_id" IN (${page.map(() => "?").join(", ")})`).bind(...page));
        }
        continue;
      }
      const { row } = write;
      if (!write.existed) {
        const { sql, values } = insertOf(write.table, row);
        statements.push(this.db.prepare(sql).bind(...values));
        continue;
      }
      const columns = columnsOf(tableOf(write.table)).filter((column) => column.name !== "_id" && column.name !== "_creationTime");
      statements.push(this.db.prepare(`UPDATE ${quote(write.table)} SET ${columns.map((column) => `${quote(column.name)} = ?`).join(", ")} WHERE "_id" = ?`).bind(...columns.map((column) => row[column.name] ?? null), id));
    }
    if (statements.length === 0) {
      if (!(await this.fresh())) throw new Error(`${STALE}: read changed before an answer without writes`);
    } else {
      const guards = this.guards.map((guard) => this.db.prepare(`INSERT INTO "_guard" ("ok") SELECT 0 WHERE (${guard.sql}) IS NOT ?`).bind(...guard.values, guard.fp));
      await this.db.batch([...guards, ...statements]);
    }
    this.ctx.effects?.push(...this.effects);
  }
}

/** Whether a commit failed because something it read had changed. */
export const stale = (error: unknown) => error instanceof Error && error.message.includes(STALE);

/** A Convex mutation on D1: `body` reads and writes through its `Tx`, run again on a stale read, its writes one batch. */
export async function mutation<T>(ctx: PortCtx, body: (tx: Tx) => Promise<T>): Promise<T> {
  for (let attempt = 1; ; attempt++) {
    const tx = new Tx(ctx, "write");
    let value: T;
    try {
      value = await body(tx);
    } catch (error) {
      if (attempt < ATTEMPTS && !(await tx.fresh().catch(() => true))) continue;
      throw error;
    }
    try {
      await tx.commit();
      return value;
    } catch (error) {
      if (!stale(error) || attempt >= ATTEMPTS) throw error;
    }
  }
}

/** A Convex query on D1: reads only. */
export async function query<T>(ctx: PortCtx, body: (tx: Tx) => Promise<T>): Promise<T> {
  return body(new Tx(ctx, "read"));
}

/** What an access check or a shared helper reads through: a query's or a mutation's `Tx`. */
export type Reader = Pick<Tx, "read" | "first" | "unique" | "get" | "ctx" | "now">;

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

// A port's input type comes from its exact runtime validator. A mutation
// retries the same checked arguments in a fresh transaction after a conflict.
type Handler<S extends Shape> = (tx: Tx, args: Parsed<S>) => Promise<unknown>;

export function queryPort<S extends Shape>(shape: S, run: Handler<S>): Port {
  return { kind: "query", run: (ctx, raw) => query(ctx, (tx) => run(tx, parse(shape, raw))) };
}

export function mutationPort<S extends Shape>(shape: S, run: Handler<S>): Port {
  return {
    kind: "mutation",
    run(ctx, raw) {
      const args = parse(shape, raw);
      return mutation(ctx, (tx) => run(tx, args));
    },
  };
}
