import type { D1Statement } from "./d1";
import { arg, newRowId, only, type Port, type PortCtx } from "./port-kit";

/**
 * Accounts' `convex/records.ts` for the D1 ports: the stored-files cleanup
 * queue (`queueCleanup`), and `cleanup:enqueue`, which is that and nothing
 * else.
 *
 * Its other half, `service(token)` (the shared service token every Convex
 * function checks), has no port: a port is reached only from the relay's own
 * code, after it verified who's asking (auth.ts), never over a network a
 * token would guard. Convex keeps checking it until it's turned off.
 */

/**
 * The statements queueing a cleanup of `target` once, in the batch of the
 * write that removes its record (so a record is never gone without its
 * cleanup), and the row's id: the one queued before for this target, or
 * `id`, made for it here. The last statement reads that id.
 */
export async function queueCleanup(ctx: PortCtx, kind: string, target: string): Promise<{ statements: D1Statement[]; id: string }> {
  const id = await newRowId(ctx, "cleanup");
  const now = ctx.now();
  return {
    id,
    statements: [
      ctx.db
        .prepare('INSERT INTO "cleanup" ("_id", "_creationTime", "kind", "target", "attempts", "lastError", "nextAt", "createdAt") SELECT ?, ?, ?, ?, 0.0, NULL, ?, ? WHERE NOT EXISTS (SELECT 1 FROM "cleanup" WHERE "kind" = ? AND "target" = ?)')
        .bind(id, now, kind, target, now, now, kind, target),
      ctx.db.prepare('SELECT "_id" FROM "cleanup" WHERE "kind" = ? AND "target" = ? ORDER BY "_creationTime" LIMIT 1').bind(kind, target),
    ],
  };
}

/** `cleanup:enqueue`: queues a stored-files cleanup once per target; the queued row's id. */
export const enqueuePort: [string, Port] = [
  "cleanup:enqueue",
  {
    kind: "mutation",
    async run(ctx, args) {
      only(args, ["kind", "target"]);
      const kind = arg(args, "kind", "string");
      const target = arg(args, "target", "string");
      const { statements } = await queueCleanup(ctx, kind, target);
      const results = await ctx.db.batch<{ _id: string }>(statements);
      return results[results.length - 1].results[0]._id;
    },
  },
];
