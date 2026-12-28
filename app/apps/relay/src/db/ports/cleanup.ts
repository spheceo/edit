import type { D1, D1Statement } from "../d1";
import { newRowId, type Port, type PortCtx } from "../port-kit";
import { isIdOf } from "./notes";
import { v } from "../validate";
import { docsOf, guard, insertDoc, retried, validate, type Doc } from "./rows";

/**
 * The cleanup queue on D1 (convex/cleanup.ts): `cleanup:enqueue`,
 * `cleanup:due`, `cleanup:settle`, `cleanup:status`. Files to remove once
 * their record is gone, kept until removal succeeds: a failure is tried again
 * later with growing waits (15 minutes, doubling, at most a day apart).
 *
 * The relay's cleanup consumer (cloud.ts `emptyCleanups`, every half hour)
 * deletes a due row's R2 objects first and settles the row after, so a row is
 * never gone while its files are still there; deleting is idempotent (a
 * missing object is no error) and so is settling (a row already gone is
 * nothing to do), so a run cut short repeats safely.
 *
 * - `enqueue` (and `queueCleanup`, for writes that queue in their own batch)
 *   queues a target once per kind: one statement, insert where absent.
 * - `settle` counts the attempt on the row as read: two settling one row at
 *   once count two attempts, as Convex's serialized mutations would.
 *
 * Scenarios: scripts/d1/scenarios/cleanup.ts.
 */

type CleanupDoc = Doc & { kind: string; target: string; attempts: number; lastError: string | null; nextAt: number; createdAt: number };

/** Queues a target's cleanup unless it's queued already (convex/records.ts `queueCleanup`): the statement, for the caller's batch. */
export async function queueCleanup(ctx: PortCtx, kind: string, target: string): Promise<D1Statement> {
  const now = ctx.now();
  const doc: CleanupDoc = { _id: await newRowId(ctx, "cleanup"), _creationTime: now, kind, target, attempts: 0, lastError: null, nextAt: now, createdAt: now };
  return insertDoc(ctx.db, "cleanup", doc, 'NOT EXISTS (SELECT 1 FROM "cleanup" WHERE "kind" = ? AND "target" = ?)', kind, target);
}

const firstOf = (db: D1, kind: string, target: string) => db.prepare('SELECT "_id" FROM "cleanup" WHERE "kind" = ? AND "target" = ? ORDER BY "_creationTime", rowid LIMIT 1').bind(kind, target);

const enqueue: Port = {
  kind: "mutation",
  async run(ctx, args) {
    validate(args, { kind: v.string(), target: v.string() });
    const kind = args.kind as string;
    const target = args.target as string;
    const [, found] = await ctx.db.batch<{ _id: string }>([await queueCleanup(ctx, kind, target), firstOf(ctx.db, kind, target)]);
    return String(found!.results[0]!._id);
  },
};

const due: Port = {
  kind: "query",
  async run(ctx, args) {
    validate(args, { limit: v.number(), prefix: v.optional(v.string()) });
    const limit = Math.max(1, Math.min(50, args.limit as number));
    const prefix = args.prefix as string | undefined;
    const take = (n: number) => ctx.db.prepare('SELECT * FROM "cleanup" WHERE "nextAt" <= ? ORDER BY "nextAt", "_creationTime", rowid LIMIT ?').bind(ctx.now(), Math.ceil(n)).all();
    const rows = docsOf<CleanupDoc>("cleanup", (await take(prefix === undefined ? limit : 500)).results);
    const picked = prefix === undefined ? rows : rows.filter((row) => row.target.startsWith(prefix)).slice(0, limit);
    return picked.map((row) => ({ id: String(row._id), kind: row.kind, target: row.target, attempts: row.attempts, createdAt: row.createdAt }));
  },
};

const settle: Port = {
  kind: "mutation",
  async run(ctx, args) {
    validate(args, { id: v.string(), error: v.union(v.string(), v.null()) });
    const id = args.id as string;
    const error = args.error as string | null;
    if (!(await isIdOf(ctx, "cleanup", id))) return null;
    return retried(async () => {
      const row = await ctx.db.prepare('SELECT "attempts" FROM "cleanup" WHERE "_id" = ?').bind(id).first<{ attempts: number }>();
      if (row === null) return null;
      if (error === null) {
        await ctx.db.prepare('DELETE FROM "cleanup" WHERE "_id" = ?').bind(id).run();
        return null;
      }
      const attempts = row.attempts + 1;
      await ctx.db.batch([
        guard(ctx.db, 'EXISTS (SELECT 1 FROM "cleanup" WHERE "_id" = ? AND "attempts" = ?)', id, row.attempts),
        // 15 minutes, doubling, at most a day apart.
        ctx.db.prepare('UPDATE "cleanup" SET "attempts" = ?, "lastError" = ?, "nextAt" = ? WHERE "_id" = ?').bind(attempts, error.slice(0, 500), ctx.now() + Math.min(86_400_000, 900_000 * 2 ** (attempts - 1)), id),
      ]);
      return null;
    });
  },
};

const status: Port = {
  kind: "query",
  async run(ctx, args) {
    validate(args, {});
    const rows = docsOf<CleanupDoc>("cleanup", (await ctx.db.prepare('SELECT * FROM "cleanup" ORDER BY "_creationTime", rowid LIMIT 1000').all()).results);
    return {
      pending: rows.length,
      failing: rows.filter((row) => row.attempts > 0).length,
      oldest: rows.reduce((oldest, row) => Math.min(oldest, row.createdAt), ctx.now()),
    };
  },
};

export const cleanupPorts: [string, Port][] = [
  ["cleanup:enqueue", enqueue],
  ["cleanup:due", due],
  ["cleanup:settle", settle],
  ["cleanup:status", status],
];
