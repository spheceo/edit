import type { MachinesSql, SqlRow, SqlValue } from "./sql";

/**
 * A SQLite in memory shaped as the Machines object's (sql.ts), for the scenarios and tests on this machine: Bun's
 * own under Bun, Node's under Node (vitest). The Worker never imports this; the object itself runs on workerd's
 * SQLite (the benchmark and the object's tests run it there, under Miniflare).
 */

interface Statement {
  all(...values: SqlValue[]): unknown[];
  run(...values: SqlValue[]): unknown;
}

export async function localSql(): Promise<MachinesSql & { close(): void }> {
  let prepare: (sql: string) => Statement;
  let exec: (sql: string) => void;
  let close: () => void;
  if (typeof (globalThis as { Bun?: unknown }).Bun !== "undefined") {
    const { Database } = (await import("bun:sqlite" as string)) as { Database: new (path: string) => { query(sql: string): Statement; exec(sql: string): void; close(): void } };
    const db = new Database(":memory:");
    const cache = new Map<string, Statement>();
    prepare = (sql) => {
      let statement = cache.get(sql);
      if (statement === undefined) cache.set(sql, (statement = db.query(sql)));
      return statement;
    };
    exec = (sql) => db.exec(sql);
    close = () => db.close();
  } else {
    const { DatabaseSync } = (await import("node:sqlite" as string)) as { DatabaseSync: new (path: string) => { prepare(sql: string): Statement; exec(sql: string): void; close(): void } };
    const db = new DatabaseSync(":memory:");
    const cache = new Map<string, Statement>();
    prepare = (sql) => {
      let statement = cache.get(sql);
      if (statement === undefined) cache.set(sql, (statement = db.prepare(sql)));
      return statement;
    };
    exec = (sql) => db.exec(sql);
    close = () => db.close();
  }
  let depth = 0;
  return {
    all: (sql, ...values) => prepare(sql).all(...values) as SqlRow[],
    run: (sql, ...values) => void prepare(sql).run(...values),
    transaction<T>(fn: () => T): T {
      // Nested, as transactionSync allows: a savepoint.
      const name = `t${depth}`;
      exec(depth === 0 ? "BEGIN" : `SAVEPOINT ${name}`);
      depth++;
      try {
        const out = fn();
        depth--;
        exec(depth === 0 ? "COMMIT" : `RELEASE ${name}`);
        return out;
      } catch (error) {
        depth--;
        exec(depth === 0 ? "ROLLBACK" : `ROLLBACK TO ${name}; RELEASE ${name}`);
        throw error;
      }
    },
    close,
  };
}
