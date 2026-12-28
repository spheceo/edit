import { forbidden, NO_FOOTAGE, usesFootage } from "../access";
import type { D1, D1Statement } from "../d1";
import { callerOf, fail, newRowId, type Port } from "../port-kit";
import { CLEANUP_KIND, SWEEP_KIND, targetsOf } from "./footage-plan";
import { callerArg, v } from "../validate";
import { docOf, docsOf, guard, insertDoc, retried, rowVersionSql, setOf, validate, type Doc } from "./rows";

/**
 * Edit's footage registry on D1 (convex/edit.ts, "media"): `edit:getMedia`,
 * `edit:listMedia`, `edit:putMedia` and `edit:deleteMedia` (`edit:clearRestore`
 * is the projects' port, ports/projects.ts). Footage is keyed by its source (`drive:<id>`, `sha256:<hex>`…),
 * the public id every Edit holds.
 *
 * - `putMedia` creates and updates separately, as Convex: a source not yet
 *   registered needs `name`, `originalKey` and `size` (ready flags false); a
 *   known one takes only the fields given. Each is one guarded batch (the
 *   source still absent, or its row unchanged since read: its change-log
 *   version), so two Macs registering one source at once make one row, the
 *   other's write becomes an update, and the row answered is the row written
 *   (another field changed meanwhile is planned on again, as Convex retries).
 * - A file marked ready again drops the footage sweep's deletions still
 *   waiting for its keys (`keepFootage`), in the same batch: a restore is
 *   never followed by the cleanup deleting what it put back.
 * - `deleteMedia` is the relay's own (no caller): once the files are gone.
 *
 * Scenarios: scripts/d1/scenarios/media.ts.
 */

const LIST_LIMIT = 500;

export type MediaDoc = Doc & { source: string; name: string; originalKey: string; originalReady: boolean; proxyKey?: string; proxyReady: boolean; size: number; duration?: number; createdAt: number; updatedAt: number };

const media = (row: MediaDoc) => ({
  source: row.source,
  name: row.name,
  originalKey: row.originalKey,
  originalReady: row.originalReady,
  proxyKey: row.proxyKey ?? null,
  proxyReady: row.proxyReady,
  size: row.size,
  duration: row.duration ?? null,
  createdAt: row.createdAt,
  updatedAt: row.updatedAt,
});

function label(value: string, what: string): string {
  if (!value.trim() || value.length > 200) throw fail("invalid", `${what} must be 1 to 200 characters.`);
  return value;
}

const needFootage = (args: Record<string, unknown>) => {
  const caller = callerOf(args);
  if (caller && !usesFootage(caller)) throw forbidden(NO_FOOTAGE);
};

/** A source's row (Convex's `by_source` `.unique()`): the first. */
export async function mediaOf(db: D1, source: string): Promise<MediaDoc | null> {
  const row = await db.prepare('SELECT * FROM "editMedia" WHERE "source" = ? ORDER BY "_creationTime", rowid LIMIT 1').bind(source).first();
  return row === null ? null : docOf<MediaDoc>("editMedia", row);
}

/** A registry row's own targets (footagePlan `targetsOf`), for `keepFootage`. */
export const sourceTargets = (row: { source: string; originalKey: string; proxyKey?: string | null }) => targetsOf(row.source, row.originalKey, row.proxyKey ?? null, true);

/**
 * Every sweep's deletions still waiting for these targets, dropped: statements for the caller's batch. The footage
 * sweep queues a target as it's named here. The R2 sweep (r2_sweep.ts) queues single files, so those under a target
 * that's a folder go too. A reused object keeps its old timestamp and ETag, so the consumer alone can't tell it's
 * wanted again. An object that's still unused is planned again the next day.
 */
export function keepFootage(db: D1, targets: string[]): D1Statement[] {
  return [
    db.prepare(`DELETE FROM "cleanup" WHERE ("kind" = ? OR substr("kind", 1, ${SWEEP_KIND.length}) = '${SWEEP_KIND}') AND EXISTS (
      SELECT 1 FROM json_each(?) WHERE "cleanup"."target" = "value"
        OR (substr("value", -1) = '/' AND substr("cleanup"."target", 1, length("value")) = "value"))`).bind(CLEANUP_KIND, JSON.stringify([...new Set(targets)])),
  ];
}

const getMedia: Port = {
  kind: "query",
  async run(ctx, args) {
    validate(args, { source: v.string(), caller: callerArg });
    needFootage(args);
    const row = await mediaOf(ctx.db, args.source as string);
    return row ? media(row) : null;
  },
};

const listMedia: Port = {
  kind: "query",
  async run(ctx, args) {
    validate(args, { sources: v.array(v.string()), caller: callerArg });
    needFootage(args);
    const sources = args.sources as string[];
    if (sources.length > LIST_LIMIT) throw fail("invalid", `Ask for at most ${LIST_LIMIT} sources at a time.`);
    const wanted = [...new Set(sources)];
    const found = new Map<string, MediaDoc>();
    // D1 binds at most 100 values a statement.
    for (let at = 0; at < wanted.length; at += 90) {
      const some = wanted.slice(at, at + 90);
      const rows = await ctx.db.prepare(`SELECT * FROM "editMedia" WHERE "source" IN (${some.map(() => "?").join(", ")}) ORDER BY "_creationTime", rowid`).bind(...some).all();
      for (const row of docsOf<MediaDoc>("editMedia", rows.results)) if (!found.has(row.source)) found.set(row.source, row);
    }
    return wanted.flatMap((source) => {
      const row = found.get(source);
      return row ? [media(row)] : [];
    });
  },
};

const mediaFields = {
  name: v.optional(v.string()),
  originalKey: v.optional(v.string()),
  originalReady: v.optional(v.boolean()),
  proxyKey: v.optional(v.string()),
  proxyReady: v.optional(v.boolean()),
  size: v.optional(v.number()),
  duration: v.optional(v.number()),
};

type MediaFields = Partial<Pick<MediaDoc, "name" | "originalKey" | "originalReady" | "proxyKey" | "proxyReady" | "size" | "duration">>;

/** A registry row's version in the change log (null: never written since the log began), read beside the row. */
const MEDIA_VERSION = `(SELECT max("seq") FROM "_changes" WHERE "tbl" = 'editMedia' AND "rowId" = "editMedia"."_id")`;

const putMedia: Port = {
  kind: "mutation",
  async run(ctx, args) {
    validate(args, { source: v.string(), ...mediaFields, caller: callerArg });
    needFootage(args);
    const { source, caller: _caller, ...given } = args;
    const key = label(source as string, "source");
    const fields = Object.fromEntries(Object.entries(given).filter(([, value]) => value !== undefined)) as MediaFields;
    return retried(async () => {
      const found = await ctx.db.prepare(`SELECT *, ${MEDIA_VERSION} AS "version" FROM "editMedia" WHERE "source" = ? ORDER BY "_creationTime", rowid LIMIT 1`).bind(key).first<Record<string, unknown> & { version: number | null }>();
      const row = found === null ? null : docOf<MediaDoc>("editMedia", found);
      const now = ctx.now();
      if (row && found) {
        const set = setOf("editMedia", { ...fields, updatedAt: now });
        const merged = { ...row, ...fields, updatedAt: now };
        // Fetched again (a restore, or a new import of footage the sweep cleared): its deletions still waiting are dropped.
        const kept = fields.originalReady === true || fields.proxyReady === true ? keepFootage(ctx.db, sourceTargets(merged)) : [];
        await ctx.db.batch([
          // Planned on the row as read (what's answered, and the targets kept, are its).
          guard(ctx.db, `EXISTS (SELECT 1 FROM "editMedia" WHERE "_id" = ?) AND ${rowVersionSql} IS ?`, row._id, "editMedia", row._id, found.version),
          ctx.db.prepare(`UPDATE "editMedia" SET ${set.sql} WHERE "_id" = ?`).bind(...set.values, row._id),
          ...kept,
        ]);
        return media(merged);
      }
      const { name, originalKey, size } = fields;
      if (name === undefined || originalKey === undefined || size === undefined) throw fail("invalid", "New footage needs a name, originalKey and size.");
      const created: MediaDoc = {
        _id: await newRowId(ctx, "editMedia"),
        _creationTime: now,
        ...fields,
        source: key,
        name,
        originalKey,
        size,
        originalReady: fields.originalReady ?? false,
        proxyReady: fields.proxyReady ?? false,
        createdAt: now,
        updatedAt: now,
      };
      // Only while the source is still unknown: registered meanwhile, this becomes an update on the retry.
      const kept = created.originalReady || created.proxyReady ? keepFootage(ctx.db, sourceTargets(created)) : [];
      await ctx.db.batch([guard(ctx.db, 'NOT EXISTS (SELECT 1 FROM "editMedia" WHERE "source" = ?)', key), insertDoc(ctx.db, "editMedia", created), ...kept]);
      return media(created);
    });
  },
};

const deleteMedia: Port = {
  kind: "mutation",
  async run(ctx, args) {
    validate(args, { source: v.string() });
    const gone = await ctx.db.prepare('DELETE FROM "editMedia" WHERE "_id" = (SELECT "_id" FROM "editMedia" WHERE "source" = ? ORDER BY "_creationTime", rowid LIMIT 1) RETURNING "_id"').bind(args.source).all();
    return { deleted: gone.results.length > 0 };
  },
};

export const mediaPorts: [string, Port][] = [
  ["edit:getMedia", getMedia],
  ["edit:listMedia", listMedia],
  ["edit:putMedia", putMedia],
  ["edit:deleteMedia", deleteMedia],
];
