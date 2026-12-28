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
  const Database = (typeof (globalThis as { Bun?: unknown }).Bun !== "undefined"
    ? (await import("bun:sqlite" as string)).Database
    : (await import("node:sqlite" as string)).DatabaseSync) as new (path: string) => {
      prepare(sql: string): Statement;
      exec(sql: string): void;
      close(): void;
    };
  const db = new Database(":memory:");
  const cache = new Map<string, Statement>();
  function prepare(sql: string) {
    let statement = cache.get(sql);
    if (statement === undefined) cache.set(sql, (statement = db.prepare(sql)));
    return statement;
  }
  return {
    all: (sql, ...values) => prepare(sql).all(...values) as SqlRow[],
    run: (sql, ...values) => void prepare(sql).run(...values),
    transaction<T>(fn: () => T): T {
      // SQLite resolves the innermost matching savepoint. Releasing the
      // outermost one commits, and a rejected commit still needs rollback.
      db.exec("SAVEPOINT machines");
      try {
        const out = fn();
        db.exec("RELEASE machines");
        return out;
      } catch (error) {
        db.exec("ROLLBACK TO machines; RELEASE machines");
        throw error;
      }
    },
    close: () => db.close(),
  };
}
