/**
 * What the relay uses of a D1 database (the Workers binding's shape, as
 * @cloudflare/workers-types has it), so this code typechecks without the
 * Workers types and runs on Miniflare's D1 in tests (local.ts).
 *
 * Every write that has to happen together goes in one `batch()`: D1 runs it
 * as one transaction, and the change log's triggers write their entries in it
 * too. A conditional UPDATE that matches nothing still succeeds, so a
 * statement after it that depends on it is guarded with `changes()` (see
 * `afterChange`). A result's `meta.changes` counts the change log's rows as
 * well (a one-row UPDATE says 2): read it as none or some, never as a count.
 */

export interface D1Result<T = Record<string, unknown>> {
  results: T[];
  success: boolean;
  meta: { changes: number; last_row_id: number; duration?: number; rows_read?: number; rows_written?: number };
}

export interface D1Statement {
  bind(...values: unknown[]): D1Statement;
  first<T = Record<string, unknown>>(column?: string): Promise<T | null>;
  all<T = Record<string, unknown>>(): Promise<D1Result<T>>;
  run<T = Record<string, unknown>>(): Promise<D1Result<T>>;
  raw<T = unknown[]>(): Promise<T[]>;
}

export interface D1 {
  prepare(sql: string): D1Statement;
  batch<T = Record<string, unknown>>(statements: D1Statement[]): Promise<D1Result<T>[]>;
  exec(sql: string): Promise<unknown>;
}

/**
 * A statement that runs only if the one before it in the batch changed a row:
 * `INSERT … SELECT … WHERE changes() > 0` and the like. `changes()` is the
 * rows the previous INSERT, UPDATE or DELETE changed (a trigger's own writes
 * don't count), so this guard is only for the statement right after.
 */
export const afterChange = (where: string) => `(${where}) AND changes() > 0`;
