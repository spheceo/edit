import { stringify } from "./cjson";
import type { D1Statement } from "./d1";
import { newRowId, type PortCtx } from "./port-kit";
import { columnsOf, insertOf, tableOf, type Column, type Sql } from "./rows";
import { changedSince } from "./tx";

/**
 * Convex's `ctx.db` for a port whose write reads before it writes, as one
 * Convex transaction did (D1_REWRITE.md, "Each write's real contract"): the
 * review ports' first, and any other area's that reads what it just wrote.
 *
 * - `get`, `query`: rows as Convex documents (absent fields left out, JSON
 *   parsed, booleans as booleans), and every later read sees this write's own
 *   inserts, patches and deletes, as inside a Convex mutation: a note inserted
 *   and then its review read again counts it.
 * - `insert`, `patch`, `delete`: kept here, then committed as ONE `batch()`:
 *   each row's final state (an INSERT, the changed columns' UPDATE, a DELETE),
 *   with the change log's entries written by its triggers in the same batch.
 * - The batch begins with a guard: if any table this write read or wrote has
 *   changed since its first read (a `_changes` entry past the `seq` it began
 *   at), the guard fails the whole batch, nothing is written, and `transact`
 *   runs the work again from the start on what's there now, as Convex retries
 *   a mutation that lost a race. A zero-row UPDATE never stands in for this:
 *   nothing in the batch runs on a state the work didn't see.
 *
 * - What it answers without writing (a refusal, a retry answered with what's
 *   there, a query) comes from one moment's state too, as Convex's snapshot
 *   reads did: D1 runs each read on its own, so when a table it read changed
 *   while it was reading (`stale`), it reads again (`transact`, `snapshot`).
 * - The guard's line (`since`, the change log's newest `seq`) is read in the
 *   same batch as the first read, so it costs no round trip of its own; and a
 *   read made in one batch (one statement, or several through `queries`) is
 *   one moment's state already, so `snapshot` doesn't ask whether it's stale.
 *
 * Reads a port makes straight on `ctx.db` (access checks against projects and
 * scripts) aren't guarded, as the relay's own checks never were.
 */

export type Doc = Record<string, unknown> & { _id: string; _creationTime: number };

type Entry = { table: string; doc: Doc; isNew: boolean; changed: Set<string>; deleted: boolean };

/** How many times a write is run again after losing a race before it gives up (Convex retries a few times too). */
export const ATTEMPTS = 5;

/**
 * A value as Convex hands one to a function or keeps one: every object's fields in order of name (`convexToJson`
 * sorts them, at every depth, crossing into and out of a function), `undefined` fields gone. A port iterating a
 * document's `meta` meets its keys in the order Convex's function did.
 */
export function convexOrder<T>(value: T): T {
  if (Array.isArray(value)) return value.map(convexOrder) as T;
  if (value === null || typeof value !== "object" || Object.getPrototypeOf(value) !== Object.prototype) return value;
  // Define own fields even for names such as "__proto__". A validator must see every supplied key.
  const fields = value as Record<string, unknown>;
  return Object.fromEntries(Object.keys(fields).sort().filter((key) => fields[key] !== undefined).map((key) => [key, convexOrder(fields[key])])) as T;
}

/** A row as Convex's document: an optional field left out when empty, a JSON field parsed, a boolean a boolean. */
export function docOf(table: string, row: Record<string, unknown>): Doc {
  const shape = tableOf(table);
  const doc: Record<string, unknown> = {};
  for (const column of columnsOf(shape)) {
    if (shape.extra.includes(column)) continue;
    const value = row[column.name];
    if (value === null || value === undefined) {
      if (!shape.fields[column.name]?.optional) doc[column.name] = null;
      continue;
    }
    doc[column.name] = column.kind === "json" ? convexOrder(JSON.parse(String(value))) : column.kind === "boolean" ? value === 1 || value === true : value;
  }
  return convexOrder(doc) as Doc;
}

/** A field's value as its column keeps it (cjson.ts for a JSON field: every number a float64). */
function sqlOf(column: Column, value: unknown): Sql {
  if (value === undefined) return null;
  if (column.kind === "json") return stringify(value);
  if (value === null) return null;
  if (column.kind === "boolean") return value ? 1 : 0;
  return value as string | number;
}

const copy = (doc: Doc): Doc => ({ ...doc });

/** Index order: these fields, then `_creationTime` and `_id`, as Convex orders an index (`desc`: newest first). */
export function byIndex(fields: string[], desc = false): (a: Doc, b: Doc) => number {
  const keys = [...fields, "_creationTime", "_id"];
  return (a, b) => {
    for (const key of keys) {
      const x = a[key] as string | number | undefined;
      const y = b[key] as string | number | undefined;
      if (x === y) continue;
      // Convex orders an absent field first.
      const order = x === undefined ? -1 : y === undefined ? 1 : x < y ? -1 : 1;
      return desc ? -order : order;
    }
    return 0;
  };
}

/** An index read for `Docs.query` and `Docs.queries`. */
export type Query = { table: string; sql: string; binds: unknown[]; match: (doc: Doc) => boolean; order: (a: Doc, b: Doc) => number };

export class Docs {
  private entries = new Map<string, Entry>();
  private order: string[] = [];
  private tables = new Set<string>();
  private made = 0;
  /** The change log's `seq` at this work's first read: the guard's line (null until it reads). */
  private since: number | null = null;
  /** The batches it has read in: one is one moment's state. */
  trips = 0;

  constructor(readonly ctx: PortCtx) {}

  /** These reads in one batch (one transaction: one moment), the first one led by the change log's newest `seq`. */
  private async read(statements: D1Statement[]): Promise<Record<string, unknown>[][]> {
    this.trips++;
    const first = this.since === null;
    const answers = await this.ctx.db.batch(first ? [this.ctx.db.prepare(NEWEST), ...statements] : statements);
    if (first) this.since = (answers[0]!.results[0] as { seq: number } | undefined)?.seq ?? 0;
    return answers.slice(first ? 1 : 0).map((answer) => answer.results as Record<string, unknown>[]);
  }

  /** `ctx.db.get`: the document, this write's own changes included; null when there's none. */
  async get(table: string, id: string): Promise<Doc | null> {
    this.tables.add(table);
    const entry = this.entries.get(id);
    if (entry !== undefined) return entry.table === table && !entry.deleted ? copy(entry.doc) : null;
    const row = (await this.read([this.ctx.db.prepare(`SELECT * FROM "${table}" WHERE "_id" = ?`).bind(id)]))[0]![0] ?? null;
    if (row === null) return null;
    const doc = docOf(table, row);
    this.entries.set(id, { table, doc, isNew: false, changed: new Set(), deleted: false });
    return copy(doc);
  }

  /**
   * An index read: `sql` selects whole rows of `table` (`SELECT * …`), `match` says the same of a document, `order`
   * sorts as the index does. This write's own inserts and patches that match are in it, its deletes aren't. A limit
   * in `sql` is applied before them: only read with one before this write has written that table.
   */
  async query(table: string, sql: string, binds: unknown[], match: (doc: Doc) => boolean, order: (a: Doc, b: Doc) => number): Promise<Doc[]> {
    return (await this.queries([{ table, sql, binds, match, order }]))[0]!;
  }

  /** Several index reads (as `query`) in one batch: one round trip, and one moment's state. */
  async queries(reads: Query[]): Promise<Doc[][]> {
    for (const one of reads) this.tables.add(one.table);
    const answers = await this.read(reads.map((one) => this.ctx.db.prepare(one.sql).bind(...one.binds)));
    return reads.map((one, i) => this.merged(one, answers[i]!));
  }

  private merged({ table, match, order }: Query, rows: Record<string, unknown>[]): Doc[] {
    const found = new Map<string, Doc>();
    for (const row of rows) {
      const id = String(row._id);
      const entry = this.entries.get(id);
      if (entry === undefined) {
        const doc = docOf(table, row);
        this.entries.set(id, { table, doc, isNew: false, changed: new Set(), deleted: false });
        found.set(id, doc);
      } else if (!entry.deleted && match(entry.doc)) found.set(id, entry.doc);
    }
    for (const [id, entry] of this.entries) {
      if (entry.table === table && !entry.deleted && (entry.isNew || entry.changed.size > 0) && !found.has(id) && match(entry.doc)) found.set(id, entry.doc);
    }
    return [...found.values()].sort(order).map(copy);
  }

  /** `ctx.db.insert`: a new row under a new Convex id (ids.ts), made now. */
  async insert(table: string, fields: Record<string, unknown>): Promise<string> {
    this.tables.add(table);
    const id = await newRowId(this.ctx, table);
    // Rows made in one write are made in order, a microsecond apart, as Convex spaces them.
    const doc = { _id: id, _creationTime: this.ctx.now() + this.made++ * 0.001 } as Doc;
    for (const [key, value] of Object.entries(fields)) if (value !== undefined) doc[key] = value;
    this.entries.set(id, { table, doc: convexOrder(doc), isNew: true, changed: new Set(), deleted: false });
    this.order.push(id);
    return id;
  }

  /** `ctx.db.patch`: these fields set, an `undefined` one removed. */
  async patch(table: string, id: string, fields: Record<string, unknown>): Promise<void> {
    if ((await this.get(table, id)) === null) throw new Error(`Patch on non-existent document with ID "${id}"`);
    const entry = this.entries.get(id)!;
    const doc = { ...entry.doc };
    for (const [key, value] of Object.entries(fields)) {
      if (key === "_id" || key === "_creationTime") continue;
      if (value === undefined) delete doc[key];
      else doc[key] = value;
      entry.changed.add(key);
    }
    entry.doc = convexOrder(doc);
    if (!this.order.includes(id)) this.order.push(id);
  }

  /** `ctx.db.delete`. */
  async delete(table: string, id: string): Promise<void> {
    if ((await this.get(table, id)) === null) throw new Error(`Delete on non-existent document with ID "${id}"`);
    this.entries.get(id)!.deleted = true;
    if (!this.order.includes(id)) this.order.push(id);
  }

  /** The rows of `table` this write changed, made or deleted, as they were last (a deleted one as it was). */
  written(table: string): Doc[] {
    return this.order.map((id) => this.entries.get(id)!).filter((entry) => entry.table === table).map((entry) => copy(entry.doc));
  }

  /** A document this write has read or written (deleted or not), without reading it: null when it hasn't. */
  seen(id: string): Doc | null {
    const entry = this.entries.get(id);
    return entry === undefined ? null : copy(entry.doc);
  }

  /** Whether a table this work read or wrote has changed since it began: what the batch's guard refuses. */
  async stale(): Promise<boolean> {
    const tables = [...this.tables];
    // Nothing read: nothing it decided on can have changed.
    if (tables.length === 0 || this.since === null) return false;
    const row = await this.ctx.db.prepare(`SELECT EXISTS (${changedSince(tables)}) AS "stale"`).bind(this.since, ...tables).first<{ stale: number }>();
    return row?.stale === 1;
  }

  /** The batch: the guard, then each row changed in its final state. Empty when nothing was written. */
  statements(): D1Statement[] {
    const db = this.ctx.db;
    const writes: D1Statement[] = [];
    for (const id of this.order) {
      const entry = this.entries.get(id)!;
      const columns = columnsOf(tableOf(entry.table));
      if (entry.isNew) {
        if (entry.deleted) continue;
        const row: Record<string, Sql> = {};
        for (const column of columns) row[column.name] = sqlOf(column, entry.doc[column.name]);
        const { sql, values } = insertOf(entry.table, row);
        writes.push(db.prepare(sql).bind(...values));
      } else if (entry.deleted) {
        writes.push(db.prepare(`DELETE FROM "${entry.table}" WHERE "_id" = ?`).bind(id));
      } else if (entry.changed.size > 0) {
        const set = columns.filter((column) => entry.changed.has(column.name));
        if (set.length !== entry.changed.size) throw new Error(`${entry.table} has no field ${[...entry.changed].find((name) => !set.some((column) => column.name === name))}.`);
        writes.push(db.prepare(`UPDATE "${entry.table}" SET ${set.map((column) => `"${column.name}" = ?`).join(", ")} WHERE "_id" = ?`).bind(...set.map((column) => sqlOf(column, entry.doc[column.name])), id));
      }
    }
    if (writes.length === 0) return [];
    // Nothing read (inserts alone): no state it decided on to guard, as a Convex mutation that reads nothing never conflicts.
    if (this.since === null) return writes;
    const tables = [...this.tables];
    const guard = db.prepare(`SELECT abs(CASE WHEN EXISTS (${changedSince(tables)}) THEN -9223372036854775808 ELSE 0 END) AS "stale"`).bind(this.since, ...tables);
    return [guard, ...writes];
  }
}

/** The guard's failure: what it read has changed since (SQLite's own error for the guard's `abs`). */
export const lostRace = (error: unknown) => error instanceof Error && /integer overflow/i.test(error.message);

/**
 * A write as one Convex mutation: `work` reads and writes through `docs`, then it all commits in one guarded batch,
 * or, when another write got there first, runs again on what's there now (at most `ATTEMPTS` times). A refusal
 * `work` throws writes nothing. `after` runs once it has committed, with what it wrote.
 */
export async function transact<T>(ctx: PortCtx, work: (docs: Docs) => Promise<T>, after?: (docs: Docs) => Promise<void>): Promise<T> {
  for (let attempt = 1; ; attempt++) {
    const docs = new Docs(ctx);
    let value: T;
    try {
      value = await work(docs);
    } catch (error) {
      // A refusal read from two moments (a write landed between its reads) is decided again on one.
      if (attempt < ATTEMPTS && docs.trips > 1 && (await docs.stale())) continue;
      throw error;
    }
    const batch = docs.statements();
    // Nothing to write: the answer stands if what it read held still (the batch's guard isn't there to say).
    if (batch.length === 0 && attempt < ATTEMPTS && docs.trips > 1 && (await docs.stale())) continue;
    try {
      if (batch.length > 0) await ctx.db.batch(batch);
    } catch (error) {
      if (lostRace(error) && attempt < ATTEMPTS) continue;
      if (lostRace(error)) throw new Error(`Busy: ${ATTEMPTS} other writes got there first. Try again.`);
      throw error;
    }
    if (after !== undefined) await after(docs);
    return value;
  }
}

/** The change log's last `seq`: where a piece of work's reads begin. */
const NEWEST = 'SELECT coalesce(max("seq"), 0) AS "seq" FROM "_changes"';

/**
 * A query as Convex ran one, on one moment's state: `work` only reads, and when a table it read changed while it
 * was reading, it reads again (at most `ATTEMPTS` times; the last answer stands, as a page's next read corrects it).
 * A read made in one batch is one moment's state as it is.
 */
export async function snapshot<T>(ctx: PortCtx, work: (docs: Docs) => Promise<T>): Promise<T> {
  for (let attempt = 1; ; attempt++) {
    const docs = new Docs(ctx);
    let value: T;
    try {
      value = await work(docs);
    } catch (error) {
      if (attempt < ATTEMPTS && docs.trips > 1 && (await docs.stale())) continue;
      throw error;
    }
    if (attempt < ATTEMPTS && docs.trips > 1 && (await docs.stale())) continue;
    return value;
  }
}
