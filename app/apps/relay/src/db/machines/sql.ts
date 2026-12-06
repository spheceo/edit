import { MACHINES_MIGRATIONS } from "./migrations";

/**
 * The Machines object's SQLite (D1_REWRITE.md, "One `Machines` Durable Object per environment"), as its ports use it:
 * synchronous, as a SQLite-backed object's `ctx.storage.sql` is, so a function runs start to end in one transaction
 * (`transaction`), single-threaded, as a Convex mutation did, and a refusal thrown halfway rolls back what it wrote.
 *
 * In the object it's `ctx.storage.sql` and `ctx.storage.transactionSync` (`objectSql`); the scenarios and tests give a
 * SQLite of their own the same shape (local-sql.ts). Every write's change-log entry is made by the tables' triggers
 * (machines-migrations), inside the same transaction.
 */

export type SqlValue = string | number | null;
export type SqlRow = Record<string, SqlValue>;

export interface MachinesSql {
  all(sql: string, ...values: SqlValue[]): SqlRow[];
  run(sql: string, ...values: SqlValue[]): void;
  /** `fn` as one transaction: all of it, or none of it when it throws. */
  transaction<T>(fn: () => T): T;
}

/** What the object uses of its storage (a SQLite-backed Durable Object's). */
export interface ObjectStorage {
  sql: { exec(query: string, ...bindings: SqlValue[]): { toArray(): unknown[] } };
  transactionSync<T>(fn: () => T): T;
}

export function objectSql(storage: ObjectStorage): MachinesSql {
  return {
    all: (sql, ...values) => storage.sql.exec(sql, ...values).toArray() as SqlRow[],
    run: (sql, ...values) => void storage.sql.exec(sql, ...values).toArray(),
    transaction: (fn) => storage.transactionSync(fn),
  };
}

/**
 * The migrations not yet applied (machines/migrations.ts, from src/db/machines-migrations), in order, each recorded
 * as `wrangler d1 migrations apply` records one, in the same transaction as its statements.
 */
export function migrateMachines(sql: MachinesSql, migrations: [string, string][] = MACHINES_MIGRATIONS): string[] {
  sql.run("CREATE TABLE IF NOT EXISTS d1_migrations(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT UNIQUE, applied_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP NOT NULL)");
  const done = new Set(sql.all("SELECT name FROM d1_migrations").map((row) => String(row.name)));
  const applied: string[] = [];
  for (const [name, text] of migrations) {
    if (done.has(name)) continue;
    const statements = text.split("--> statement-breakpoint").map((part) => part.trim()).filter((part) => part.replace(/^--.*$/gm, "").trim() !== "");
    sql.transaction(() => {
      for (const statement of statements) sql.run(statement);
      sql.run("INSERT INTO d1_migrations (name) VALUES (?)", name);
    });
    applied.push(name);
  }
  return applied;
}
