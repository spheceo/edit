import { forbidden, laterJudge, mayLater } from "../access";
import { callerOf, fail, newRowId, type Port, type PortCaller } from "../port-kit";
import { creatorFields, keptCreator, shownCreator, type Creator } from "../creator";
import { callerArg, v } from "../validate";
import { docsOf, insertDoc, setOf, validate, type Doc } from "./rows";

/**
 * Home's Later on D1 (convex/edit.ts, "Later"): `edit:listLater`,
 * `edit:setLater`, `edit:clearLater`. Something set aside (an edit, a script,
 * an idea or a board card, by its key), the team's, until a time or done.
 *
 * - The same checks in Convex's order: arguments, the key, who may see what it
 *   names (`mayLater`), then the times.
 * - `setLater` is Convex's `replace` of the key's row, or an insert: one batch,
 *   the update first and the insert only where there's no row, so two setting
 *   the same key at once leave one row, the later one's (the row keeps its id
 *   and creation time, as a replace does).
 * - `clearLater` deletes the key's row and says whether there was one.
 * - The list is in creation order (Convex's default), the first 2000 rows,
 *   left without what the caller may not see (`laterJudge`: the same check as
 *   `mayLater`, the projects, scripts and ideas it names read 90 at a time, not
 *   one query per row: Home polls this list).
 *
 * Scenarios: scripts/d1/scenarios/later.ts.
 */

const LATER_KEY = /^(edit|script|idea|card):[A-Za-z0-9_-]{1,120}$/;
const LATER_LIMIT = 2000;

type LaterDoc = Doc & { key: string; until?: number; done?: boolean; at: number; by: Creator };

function laterKey(key: string): string {
  if (!LATER_KEY.test(key)) throw fail("invalid", "key must be edit:, script:, idea: or card: and an id.");
  return key;
}

async function needLater(db: Parameters<typeof mayLater>[0], caller: PortCaller | undefined, key: string) {
  if (caller && !(await mayLater(db, caller, key))) throw forbidden("That isn't available to your account: ask an admin at accounts.spheceo.com.");
}

const listLater: Port = {
  kind: "query",
  async run(ctx, args) {
    validate(args, { caller: callerArg });
    const caller = callerOf(args);
    const all = docsOf<LaterDoc>("editLater", (await ctx.db.prepare('SELECT * FROM "editLater" ORDER BY "_creationTime", rowid LIMIT ?').bind(LATER_LIMIT).all()).results);
    const sees = caller ? await laterJudge(ctx.db, caller, all.map((row) => row.key)) : () => true;
    const rows = all.filter((row) => sees(row.key));
    return rows.map((row) => ({ key: row.key, until: row.until ?? null, done: row.done === true, at: row.at, by: shownCreator(row.by) }));
  },
};

const setLater: Port = {
  kind: "mutation",
  async run(ctx, args) {
    validate(args, { key: v.string(), until: v.optional(v.number()), done: v.optional(v.boolean()), actor: v.optional(creatorFields), caller: callerArg });
    const until = args.until as number | undefined;
    const done = args.done as boolean | undefined;
    const key = laterKey(args.key as string);
    await needLater(ctx.db, callerOf(args), key);
    if (done === true && until !== undefined) throw fail("invalid", "Something done has no time to come back.");
    const now = ctx.now();
    if (until !== undefined && (!Number.isFinite(until) || until <= now)) throw fail("invalid", "until must be in the future.");
    const by = keptCreator((args.actor as Creator | undefined) ?? { sub: "", name: "Edit" });
    const fields = { until, done: done === true ? true : undefined, at: now, by };
    const id = await newRowId(ctx, "editLater");
    const set = setOf("editLater", fields);
    await ctx.db.batch([
      ctx.db.prepare(`UPDATE "editLater" SET ${set.sql} WHERE "_id" = (SELECT "_id" FROM "editLater" WHERE "key" = ? ORDER BY "_creationTime" LIMIT 1)`).bind(...set.values, key),
      // Only when the update above found no row (its `changes()` is 0): the key's first.
      insertDoc(ctx.db, "editLater", { _id: id, _creationTime: now, key, ...fields }, "changes() = 0"),
    ]);
    return { key, until: until ?? null, done: done === true };
  },
};

const clearLater: Port = {
  kind: "mutation",
  async run(ctx, args) {
    validate(args, { key: v.string(), caller: callerArg });
    const key = laterKey(args.key as string);
    await needLater(ctx.db, callerOf(args), key);
    const gone = await ctx.db.prepare('DELETE FROM "editLater" WHERE "_id" = (SELECT "_id" FROM "editLater" WHERE "key" = ? ORDER BY "_creationTime" LIMIT 1) RETURNING "_id"').bind(key).all();
    return { cleared: gone.results.length > 0 };
  },
};

export const laterPorts: [string, Port][] = [
  ["edit:listLater", listLater],
  ["edit:setLater", setLater],
  ["edit:clearLater", clearLater],
];
