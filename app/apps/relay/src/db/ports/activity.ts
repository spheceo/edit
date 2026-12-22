/**
 * The team's last deliberate entry and last foreground interaction, independent
 * of Home's per-person read receipts, file saves and lease traffic. Keep just
 * two timestamps per project. A delayed offline delivery can't move either back.
 * Open feedback and the latest review protect files without counting as visits.
 */
import { SCRIPT_APP, SCRIPT_LOCK_PREFIX, SCRIPTS_TABLE } from "../../script_names";
import type { D1 } from "../d1";
import { guard } from "./rows";
import { forbidden, mayLater } from "../access";
import { arg, callerOf, fail, only, type Port } from "../port-kit";

export const markActivity: Port = {
  kind: "mutation",
  async run(ctx, args) {
    only(args, ["caller", "key", "event", "at"]);
    const key = arg(args, "key", "string");
    const event = arg(args, "event", "string");
    const at = arg(args, "at", "number");
    if (!/^(edit|script):[A-Za-z0-9_-]{1,120}$/.test(key) || (event !== "open" && event !== "work") || !Number.isSafeInteger(at) || at <= 0) {
      throw fail("invalid", "Expected a project key, open or work, and a timestamp.");
    }
    const caller = callerOf(args);
    if (!caller?.sub || !(await mayLater(ctx.db, caller, key))) throw forbidden("This project isn't available to your account.");
    const field = event === "open" ? "openedAt" : "workedAt";
    const exists = key.startsWith("edit:")
      ? 'SELECT 1 FROM "editProjects" WHERE "projectId" = ?'
      : `SELECT 1 FROM "${SCRIPTS_TABLE}" WHERE "scriptId" = ? AND "deletedAt" IS NULL`;
    const when = Math.min(at, ctx.now());
    const result = await ctx.db.prepare(`INSERT INTO "_activity" ("key", "${field}")
      SELECT ?, ? WHERE EXISTS (${exists})
      ON CONFLICT("key") DO UPDATE SET "${field}" = excluded."${field}" WHERE "${field}" < excluded."${field}"`)
      .bind(key, when, key.slice(key.indexOf(":") + 1)).run();
    if (result.meta.changes > 0) return { recorded: true };
    // An older visit is settled. One to a project not saved to the cloud yet isn't: `missing` asks for it again.
    const row = await ctx.db.prepare(exists).bind(key.slice(key.indexOf(":") + 1)).first();
    return row === null ? { recorded: false, missing: true } : { recorded: false };
  },
};

export interface Activity {
  /** Null on builds which hadn't started sending explicit activity yet. */
  activityAt?: number | null;
  /** A pre-tracking client may still have opened an unmeasured project.
   * Use Home's older receipts only to delay cleanup, never as measured opens. */
  legacySeenAt?: number | null;
  reviewAt?: number | null;
  openNotes?: number;
}

/** Added to the edit/script read, including the second read just before queuing deletion. */
export function activityColumns(kind: "edit" | "script"): string {
  const id = kind === "edit" ? '"editProjects"."projectId"' : `"${SCRIPTS_TABLE}"."scriptId"`;
  const review = `FROM "reviews" WHERE "app" = '${kind === "edit" ? "edit" : SCRIPT_APP}' AND "sourceId" = ${id}`;
  return `(SELECT max("openedAt", "workedAt") FROM "_activity" WHERE "key" = '${kind}:' || ${id}) AS "activityAt",
    (SELECT max("at") FROM "editSeen" WHERE "key" = '${kind}:' || ${id}) AS "legacySeenAt",
    (SELECT max("updatedAt") ${review}) AS "reviewAt", (SELECT coalesce(sum("openCount"), 0) ${review}) AS "openNotes"`;
}

export function activityOf(row: Record<string, unknown>): Activity {
  return {
    activityAt: typeof row.activityAt === "number" ? row.activityAt : null,
    legacySeenAt: typeof row.legacySeenAt === "number" ? row.legacySeenAt : null,
    reviewAt: typeof row.reviewAt === "number" ? row.reviewAt : null,
    openNotes: Number(row.openNotes ?? 0),
  };
}

/** Inside the deletion batch, also catch the very first visit or comment since the read. */
export const sameActivity = `(SELECT max("openedAt", "workedAt") FROM "_activity" WHERE "key" = ?) IS ?
  AND (? IS NOT NULL OR (SELECT max("at") FROM "editSeen" WHERE "key" = ?) IS ?)
  AND NOT EXISTS (SELECT 1 FROM "reviews" WHERE "app" = ? AND "sourceId" = ? AND ("openCount" > 0 OR "updatedAt" > ?))`;

export function activityValues(kind: "edit" | "script", id: string, row: Activity) {
  const key = `${kind}:${id}`;
  return [key, row.activityAt ?? null, row.activityAt ?? null, key, row.legacySeenAt ?? null,
    kind === "edit" ? "edit" : SCRIPT_APP, id, row.reviewAt ?? 0];
}

/** The long part of a sweep reads bodies from R2. A new reference anywhere
 * during that read invalidates the plan. Activity and leases are independent
 * and checked only for the owners of the files about to be released. */
export async function referenceStamp(db: D1): Promise<number> {
  return (await db.prepare('SELECT coalesce(max("seq"), 0) AS "stamp" FROM "_changes"').first<number>("stamp"))!;
}

export const sameReferences = (db: D1, stamp: number) => guard(db,
  `NOT EXISTS (SELECT 1 FROM "_changes" WHERE "seq" > ? AND "tbl" IN
    ('editProjects', '${SCRIPTS_TABLE}', 'ideas', 'thumbnails', 'thumbnailAssets', 'editNotes', 'editLibraryVersions'))`, stamp);

export function idleOwners(db: D1, kind: "edit" | "script", ids: string[], cutoff: number, now: number) {
  const lock = kind === "edit" ? "" : SCRIPT_LOCK_PREFIX;
  const app = kind === "edit" ? "edit" : SCRIPT_APP;
  return guard(db, `NOT EXISTS (
    SELECT 1 FROM json_each(?) o
    WHERE EXISTS (SELECT 1 FROM "_activity" WHERE "key" = '${kind}:' || o.value AND max("openedAt", "workedAt") > ?)
       OR (NOT EXISTS (SELECT 1 FROM "_activity" WHERE "key" = '${kind}:' || o.value)
           AND EXISTS (SELECT 1 FROM "editSeen" WHERE "key" = '${kind}:' || o.value AND "at" > ?))
       OR EXISTS (SELECT 1 FROM "editLocks" WHERE "projectId" = '${lock}' || o.value AND "until" > ?)
       OR EXISTS (SELECT 1 FROM "editLater" WHERE "key" = '${kind}:' || o.value AND "at" > ?)
       OR EXISTS (SELECT 1 FROM "reviews" WHERE "app" = '${app}' AND "sourceId" = o.value AND ("openCount" > 0 OR "updatedAt" > ?))
  )`, JSON.stringify(ids), cutoff, cutoff, now, cutoff, cutoff);
}
