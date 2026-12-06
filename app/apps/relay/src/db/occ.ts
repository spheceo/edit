import type { D1, D1Statement } from "./d1";

/**
 * Convex's transactions on D1 (D1_REWRITE.md, "Each write's real contract"):
 * a Convex mutation reads, decides and writes as one serializable
 * transaction, retried by Convex when what it read changed before it
 * committed. A port does the same in two steps:
 *
 * 1. it reads what Convex's handler reads and decides as it does (which
 *    answer, which refusal, which writes);
 * 2. it sends its writes as one `batch()` (one transaction on D1) whose first
 *    statement is `unless(…)`: what the port read, still so. If it isn't (a
 *    commit, a lease taken, a body attached since), that statement fails and
 *    D1 rolls the whole batch back, so nothing after it runs: a stale
 *    decision is never half written, unlike a zero-row conditional UPDATE,
 *    which succeeds and lets what follows it run. `optimistic` then runs the
 *    port again from its reads, as Convex would, at most `TRIES` times.
 *
 * Every write in the batch logs itself to the change log (`_changes`) by
 * trigger in the same transaction, so a rolled-back batch logs nothing.
 *
 * The failing statement is `json()` of text that isn't JSON, chosen in a
 * CASE so only a false condition reaches it (SQLite's `raise()` works only in
 * triggers): D1 answers "malformed JSON", which only this statement can
 * cause in a port's batch (every JSON a port writes is `stringify`'s).
 */

/** How often a port is run again after what it read changed under it, before it gives up (Edit's sync tries again later). */
export const TRIES = 5;

/** A batch's first statement: the batch fails, all of it, unless every condition holds (each an SQL expression and its values). */
export function unless(db: D1, conditions: [string, ...unknown[]][]): D1Statement {
  const where = conditions.length === 0 ? "1" : conditions.map(([sql]) => `(${sql})`).join(" AND ");
  return db.prepare(`SELECT json(CASE WHEN ${where} THEN 'null' ELSE 'changed since read' END) AS "unchanged"`).bind(...conditions.flatMap(([, ...values]) => values));
}

/** The condition that `expression` (a scalar subquery, with its own `values`) still gives `seen`, as the port read it (null: still nothing). */
export const still = (expression: string, values: unknown[], seen: unknown): [string, ...unknown[]] => [`(${expression}) IS ?`, ...values, seen ?? null];

/** Whether a batch failed on its `unless`: what the port read had changed. */
export function changedSinceRead(error: unknown): boolean {
  return /malformed JSON/.test(error instanceof Error ? error.message : String(error));
}

/** A port's read-decide-write, run again while what it read changed before it wrote (`TRIES` at most). */
export async function optimistic<T>(attempt: () => Promise<T>): Promise<T> {
  for (let tries = 1; ; tries++) {
    try {
      return await attempt();
    } catch (error) {
      if (!changedSinceRead(error)) throw error;
      if (tries >= TRIES) throw new Error(`What this changes changed ${TRIES} times as it was written: try again.`);
    }
  }
}
