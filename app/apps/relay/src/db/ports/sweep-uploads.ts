import { ATTACH_MS } from "../bodies";
import type { Port } from "../port-kit";
import { v, validate } from "./rows";

/**
 * `edit:sweepUploads` on D1 (convex/edit.ts, the daily cron "edit orphaned
 * uploads", now the relay's: index.ts): removes uploads no project kept, a
 * save that never committed or lost a conflict. Only JSON files a day old
 * count (Edit's project bodies are the only stored JSON). A page of 200 at a
 * time; while there's more, the next page is the work it sets off, as Convex
 * scheduled it (`ctx.effects`, which the relay's cron follows).
 *
 * Bytes first, then the row (bodies.ts `sweepBodies`' order): a row whose
 * bytes are gone is still an orphan the next sweep finds; bytes without a row
 * nobody would. Both are idempotent (a missing object is no error; a row
 * attached or kept meanwhile isn't deleted).
 *
 * Two differences from Convex, both on purpose (D1_REWRITE.md, "Project
 * bodies" and "The way back"):
 * - a body a D1 commit attached (`_storage.projectId`) is kept even after a
 *   newer revision replaces it, until the way back is retired; bodies copied
 *   from Convex aren't attached, so they're swept as Convex swept them;
 * - the cutoff is never later than a commit may still attach an upload
 *   (`ATTACH_MS`), so a body is never deleted under a commit about to take it.
 * Expired upload URLs (`_uploads`, D1's own) go too.
 *
 * Scenarios: scripts/d1/scenarios/sweep-uploads.ts.
 */

const ORPHAN_MS = 24 * 3_600_000;
const PAGE = 200;

const paginationOpts = v.object({
  numItems: v.number(),
  cursor: v.union(v.string(), v.null()),
  endCursor: v.optional(v.union(v.string(), v.null())),
  id: v.optional(v.number()),
  maximumRowsRead: v.optional(v.number()),
  maximumBytesRead: v.optional(v.number()),
});

/** A page's cursor (this port's own, not Convex's): the last file's `[creation time, id]`; anything else starts over. */
function cursorOf(cursor: string | null): [number, string] | null {
  if (cursor === null) return null;
  try {
    const parsed: unknown = JSON.parse(cursor);
    return Array.isArray(parsed) && parsed.length === 2 && typeof parsed[0] === "number" && typeof parsed[1] === "string" ? [parsed[0], parsed[1]] : null;
  } catch {
    return null;
  }
}

/** An orphan: JSON, older than the cutoff, never attached by a D1 commit, and no project's body. */
const ORPHAN = `substr("contentType", 1, 16) = 'application/json' AND "projectId" IS NULL AND NOT EXISTS (SELECT 1 FROM "editProjects" WHERE "editProjects"."body" = "_storage"."_id")`;

const sweepUploads: Port = {
  kind: "mutation",
  internal: true,
  async run(ctx, args) {
    validate(args, { cutoff: v.optional(v.number()), paginationOpts: v.optional(paginationOpts) });
    const now = ctx.now();
    const cutoff = Math.min((args.cutoff as number | undefined) ?? now - ORPHAN_MS, now - ATTACH_MS);
    const page = (args.paginationOpts as { numItems: number; cursor: string | null } | undefined) ?? { numItems: PAGE, cursor: null };
    await ctx.db.prepare('DELETE FROM "_uploads" WHERE "expiresAt" <= ?').bind(now).run();
    // Only orphans are paged (a body kept is never one, and D1 keeps every body a commit attached): read in Convex's
    // order, a page's files all go, and the next page starts after the last one's place, gone or not.
    const after = cursorOf(page.cursor);
    const found = await ctx.db
      .prepare(`SELECT "_id", "_creationTime", "key" FROM "_storage" WHERE "_creationTime" < ? AND ${ORPHAN} ${after === null ? "" : 'AND ("_creationTime" > ? OR ("_creationTime" = ? AND "_id" > ?))'} ORDER BY "_creationTime", "_id" LIMIT ?`)
      .bind(cutoff, ...(after === null ? [] : [after[0], after[0], after[1]]), Math.max(1, Math.floor(page.numItems)))
      .all<{ _id: string; _creationTime: number; key: string | null }>();
    const orphans = found.results;
    if (orphans.length > 0) {
      if (ctx.files === undefined) throw new Error("Sweeping uploads deletes their bytes on R2, which this relay can't reach.");
      await ctx.files.delete(orphans.flatMap((row) => (row.key === null ? [] : [row.key])));
    }
    // Each row only while it's still an orphan: a commit can't attach an upload past the cutoff (bodies.ts ATTACH_MS).
    const gone = orphans.length === 0 ? [] : await ctx.db.batch(orphans.map((row) => ctx.db.prepare(`DELETE FROM "_storage" WHERE "_id" = ? AND ${ORPHAN} RETURNING "_id"`).bind(row._id)));
    const last = orphans.at(-1);
    if (orphans.length >= page.numItems && last !== undefined) ctx.effects?.push({ name: "edit:sweepUploads", args: { cutoff, paginationOpts: { numItems: PAGE, cursor: JSON.stringify([last._creationTime, last._id]) } } });
    return { removed: gone.filter((result) => result.results.length > 0).length };
  },
};

export const sweepUploadsPorts: [string, Port][] = [["edit:sweepUploads", sweepUploads]];
