import { forbidden } from "../access";
import { arg, callerOf, fail, newRowId, type Port, type PortCaller } from "../port-kit";

/**
 * `edit:markSeen` and `edit:listSeen` on D1 (convex/edit.ts, "Seen"): when
 * each person last opened an edit, script, idea or thumbnail. The first port, and
 * the example the others follow (D1_REWRITE.md, step 3):
 *
 * - the same checks in the same order (arguments, then who's asking, then the
 *   key), the same refusals (`forbidden`, `invalid`) and the same answers;
 * - a write that read before it wrote in Convex (one transaction there) is one
 *   `batch()` here: insert if there's no mark, move it on if this one is
 *   later, read it back. Nothing can land between the three;
 * - the time is `ctx.now()`, a new row's id `newRowId`, so the scenarios
 *   (scripts/d1/scenarios/seen.ts) replay it against Convex step for step.
 */

const SEEN_KEY = /^(edit|script|idea|thumbnail):[A-Za-z0-9_-]{1,120}$/;
const SEEN_LIMIT = 2000;

function seenSub(caller: PortCaller | undefined): string {
  if (!caller || caller.sub === "") throw forbidden("Sign in to Edit: what you've opened is kept for you.");
  return caller.sub;
}

const markSeen: Port = {
  kind: "mutation",
  async run(ctx, args) {
    const key = arg(args, "key", "string") as string;
    const given = arg(args, "at", "number", true);
    const sub = seenSub(callerOf(args));
    if (!SEEN_KEY.test(key)) throw fail("invalid", "key must be edit:, script:, idea: or thumbnail: and an id.");
    const now = ctx.now();
    // A time from a computer whose clock runs ahead is taken as now.
    const at = given === undefined || !Number.isFinite(given) ? now : Math.min(given, now);
    const id = await newRowId(ctx, "editSeen");
    const [, , read] = await ctx.db.batch<{ at: number }>([
      ctx.db.prepare('INSERT INTO "editSeen" ("_id", "_creationTime", "sub", "key", "at") SELECT ?, ?, ?, ?, ? WHERE NOT EXISTS (SELECT 1 FROM "editSeen" WHERE "sub" = ? AND "key" = ?)').bind(id, now, sub, key, at, sub, key),
      // A mark only moves on: one sent late from another computer never takes it back.
      ctx.db.prepare('UPDATE "editSeen" SET "at" = ? WHERE "sub" = ? AND "key" = ? AND "at" < ?').bind(at, sub, key, at),
      ctx.db.prepare('SELECT "at" FROM "editSeen" WHERE "sub" = ? AND "key" = ?').bind(sub, key),
    ]);
    return { key, at: read!.results[0]!.at };
  },
};

const listSeen: Port = {
  kind: "query",
  async run(ctx, args) {
    const sub = seenSub(callerOf(args));
    const rows = await ctx.db.prepare('SELECT "key", "at" FROM "editSeen" WHERE "sub" = ? ORDER BY "at" DESC, "_creationTime" DESC LIMIT ?').bind(sub, SEEN_LIMIT).all<{ key: string; at: number }>();
    return rows.results.map((row) => ({ key: row.key, at: row.at }));
  },
};

export const seenPorts: [string, Port][] = [
  ["edit:markSeen", markSeen],
  ["edit:listSeen", listSeen],
];
