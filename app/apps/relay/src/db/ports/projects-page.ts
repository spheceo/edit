import type { D1Statement } from "../d1";
import { fail, newRowId, type Port, type PortCtx } from "../port-kit";
import { v } from "../validate";
import { docOf, docsOf, guard, insertDoc, retried, setOf, validate, versionSql, type Doc } from "./rows";
import { SCRIPT_APP, SCRIPTS_TABLE } from "../../script_names";

/**
 * Repack's Projects page on D1 (convex/projectsPage.ts): `projectsPage:list`,
 * `projectsPage:inventory`, `projectsPage:archive`, `projectsPage:restore`,
 * `projectsPage:totals`, `projectsPage:saveSizes`. Every Edit project and
 * script, what it keeps on R2, archiving them, and the worked-out
 * sizes. Only Repack's server ever called these (no app's relay may), and
 * Repack stays on Convex (Sphe, Dec 6: a frozen Convex refuses it after the
 * switch); ported so the area is whole and the way back has every table.
 *
 * - `archive` is refused while someone holds the Edit project's lease: one
 *   batch guarded on the lease being free and the row as read.
 * - `saveSizes` replaces the sizes as Convex does (patch the ones given,
 *   delete the rest, insert the new), guarded on the table as read.
 * - `inventory`'s `bodyUrl` is a link to read the body (`ctx.files.url`), as
 *   Convex's `storage.getUrl`.
 *
 * Scenarios: scripts/d1/scenarios/projects-page.ts.
 */

type App = "edit" | typeof SCRIPT_APP;

function appOf(value: string): App {
  if (value !== "edit" && value !== SCRIPT_APP) throw fail("invalid", `app must be "edit" or "${SCRIPT_APP}".`);
  return value;
}

type ProjectDoc = Doc & { projectId: string; name: string; body: string; updatedAt: number; updatedBy: string; archived?: unknown; restore?: unknown };
type ScriptDoc = Doc & { scriptId: string; title: string; bodyKey: string; files: unknown; updatedAt: number; updatedBy: string; deletedAt?: number; archived?: unknown; restore?: unknown };
type SizeDoc = Doc & { app: string; projectId: string; bytes: number; frees: number; computedAt: number };
type ReviewDoc = Doc & { token: string; openCount: number; currentVersion: number; approved?: unknown };

const first = (ctx: PortCtx, table: string, where: string, ...values: unknown[]) => ctx.db.prepare(`SELECT * FROM "${table}" WHERE ${where} ORDER BY "_creationTime", rowid LIMIT 1`).bind(...values);
async function one<T>(ctx: PortCtx, table: string, where: string, ...values: unknown[]): Promise<T | null> {
  const row = await first(ctx, table, where, ...values).first();
  return row === null ? null : docOf<T>(table, row);
}

const editRow = (ctx: PortCtx, projectId: string) => one<ProjectDoc>(ctx, "editProjects", '"projectId" = ?', projectId);
const scriptRow = (ctx: PortCtx, scriptId: string) => one<ScriptDoc>(ctx, SCRIPTS_TABLE, '"scriptId" = ?', scriptId);
const lockOf = (ctx: PortCtx, projectId: string) => one<Doc & { holder: string; until: number }>(ctx, "editLocks", '"projectId" = ?', projectId);
const reviewOf = (ctx: PortCtx, app: App, sourceId: string) => one<ReviewDoc>(ctx, "reviews", '"app" = ? AND "sourceId" = ?', app, sourceId);
const sizeOf = (ctx: PortCtx, app: App, projectId: string) => one<SizeDoc>(ctx, "projectSizes", '"app" = ? AND "projectId" = ?', app, projectId);

async function reviewState(ctx: PortCtx, app: App, sourceId: string) {
  const review = await reviewOf(ctx, app, sourceId);
  return review ? { token: review.token, open: review.openCount, version: review.currentVersion, approved: review.approved ?? null } : null;
}

const sizeView = (size: SizeDoc | null) => (size ? { bytes: size.bytes, frees: size.frees, computedAt: size.computedAt } : null);

/** Convex's `by_updated` index read: by `updatedAt`, then creation (`desc` both reversed). */
const byUpdated = async <T>(ctx: PortCtx, table: string, order: "asc" | "desc") => {
  const dir = order === "desc" ? "DESC" : "ASC";
  return docsOf<T>(table, (await ctx.db.prepare(`SELECT * FROM "${table}" ORDER BY "updatedAt" ${dir}, "_creationTime" ${dir}, rowid ${dir} LIMIT 1000`).all()).results);
};

const list: Port = {
  kind: "query",
  async run(ctx, args) {
    validate(args, {});
    const [edits, scripts] = [await byUpdated<ProjectDoc>(ctx, "editProjects", "desc"), await byUpdated<ScriptDoc>(ctx, SCRIPTS_TABLE, "desc")];
    const editItems = [];
    for (const row of edits) {
      const lock = await lockOf(ctx, row.projectId);
      editItems.push({
        app: "edit" as const,
        id: row.projectId,
        title: row.name,
        updatedAt: row.updatedAt,
        updatedBy: row.updatedBy,
        holder: lock ? { holder: lock.holder, until: lock.until } : null,
        review: await reviewState(ctx, "edit", row.projectId),
        archived: row.archived ?? null,
        restore: row.restore ?? null,
        size: sizeView(await sizeOf(ctx, "edit", row.projectId)),
      });
    }
    const scriptItems = [];
    for (const row of scripts.filter((one) => !one.deletedAt)) {
      scriptItems.push({
        app: SCRIPT_APP,
        id: row.scriptId,
        title: row.title,
        updatedAt: row.updatedAt,
        updatedBy: row.updatedBy,
        holder: null,
        review: await reviewState(ctx, SCRIPT_APP, row.scriptId),
        archived: row.archived ?? null,
        restore: row.restore ?? null,
        size: sizeView(await sizeOf(ctx, SCRIPT_APP, row.scriptId)),
      });
    }
    return [...editItems, ...scriptItems].sort((a, b) => b.updatedAt - a.updatedAt);
  },
};

const inventory: Port = {
  kind: "query",
  async run(ctx, args) {
    validate(args, {});
    const [edits, scripts] = [await byUpdated<ProjectDoc>(ctx, "editProjects", "asc"), await byUpdated<ScriptDoc>(ctx, SCRIPTS_TABLE, "asc")];
    const reviewKeys = async (app: App, sourceId: string) => {
      const review = await reviewOf(ctx, app, sourceId);
      if (!review) return [];
      const versions = docsOf<Doc & { key: string; posterKey?: string; deletedAt?: number }>("reviewVersions", (await ctx.db.prepare('SELECT * FROM "reviewVersions" WHERE "reviewId" = ? ORDER BY "n", "_creationTime", rowid').bind(review._id).all()).results);
      return versions.filter((row) => !row.deletedAt).flatMap((row) => (row.posterKey ? [row.key, row.posterKey] : [row.key]));
    };
    const active = (row: { archived?: unknown; restore?: unknown }) => !row.archived || !!row.restore;
    const bodyUrl = async (storageId: string) => {
      const stored = await ctx.db.prepare('SELECT "key" FROM "_storage" WHERE "_id" = ?').bind(storageId).first<{ key: string | null }>();
      if (stored === null || stored.key === null) return null;
      if (ctx.files === undefined) throw new Error("A body's link needs R2, which this relay can't reach.");
      return ctx.files.url(stored.key);
    };
    const edit = [];
    for (const row of edits) edit.push({ id: row.projectId, active: active(row), bodyUrl: await bodyUrl(row.body), reviewKeys: await reviewKeys("edit", row.projectId) });
    const scriptList = [];
    for (const row of scripts.filter((one) => !one.deletedAt)) {
      scriptList.push({ id: row.scriptId, active: active(row), bodyKey: row.bodyKey, files: row.files as { name: string; key: string; size: number }[], reviewKeys: await reviewKeys(SCRIPT_APP, row.scriptId) });
    }
    // Repack reads the scripts under the scripts' app id.
    return { edit, [SCRIPT_APP]: scriptList };
  },
};

/** Marks these sources not ready (their keys and names kept): the statements, each answering the row it marked. */
const markNotReady = (ctx: PortCtx, sources: string[], now: number): D1Statement[] =>
  [...new Set(sources)].map((source) => ctx.db.prepare('UPDATE "editMedia" SET "originalReady" = 0, "proxyReady" = 0, "updatedAt" = ? WHERE "_id" = (SELECT "_id" FROM "editMedia" WHERE "source" = ? ORDER BY "_creationTime", rowid LIMIT 1) RETURNING "_id"').bind(now, source));

const archive: Port = {
  kind: "mutation",
  async run(ctx, args) {
    validate(args, { app: v.string(), id: v.string(), by: v.string(), freedBytes: v.number(), sources: v.array(v.string()) });
    const app = appOf(args.app as string);
    const id = args.id as string;
    const by = (args.by as string).trim().slice(0, 200) || "Repack";
    return retried(async () => {
      const now = ctx.now();
      const archived = { at: now, by, freedBytes: Math.max(0, args.freedBytes as number) };
      let write: D1Statement[];
      if (app === "edit") {
        const row = await editRow(ctx, id);
        if (!row) throw fail("missing", "That project is not in the cloud.");
        const lock = await lockOf(ctx, id);
        if (lock && lock.until > now) throw fail("locked", `${lock.holder} is editing this project.`);
        const set = setOf("editProjects", { archived, restore: undefined });
        write = [
          // Nobody took the lease since it was read free, and the row is still there.
          guard(ctx.db, 'NOT EXISTS (SELECT 1 FROM "editLocks" WHERE "projectId" = ? AND "until" > ?) AND EXISTS (SELECT 1 FROM "editProjects" WHERE "_id" = ?)', id, now, row._id),
          ctx.db.prepare(`UPDATE "editProjects" SET ${set.sql} WHERE "_id" = ?`).bind(...set.values, row._id),
        ];
      } else {
        const row = await scriptRow(ctx, id);
        if (!row || row.deletedAt) throw fail("missing", "That script is not in the cloud.");
        const set = setOf(SCRIPTS_TABLE, { archived, restore: undefined, changedAt: now });
        write = [guard(ctx.db, `EXISTS (SELECT 1 FROM "${SCRIPTS_TABLE}" WHERE "_id" = ? AND "deletedAt" IS NULL)`, row._id), ctx.db.prepare(`UPDATE "${SCRIPTS_TABLE}" SET ${set.sql} WHERE "_id" = ?`).bind(...set.values, row._id)];
      }
      const results = await ctx.db.batch([...write, ...markNotReady(ctx, args.sources as string[], now)]);
      const marked = results.slice(write.length).filter((result) => result.results.length > 0).length;
      return { archived, marked };
    });
  },
};

const restore: Port = {
  kind: "mutation",
  async run(ctx, args) {
    validate(args, { app: v.string(), id: v.string(), by: v.string() });
    const app = appOf(args.app as string);
    const id = args.id as string;
    return retried(async () => {
      const table = app === "edit" ? "editProjects" : SCRIPTS_TABLE;
      const row = app === "edit" ? await editRow(ctx, id) : await scriptRow(ctx, id);
      if (!row) throw fail("missing", "That project is not in the cloud.");
      if (!row.archived) throw fail("invalid", "That project is not archived.");
      const now = ctx.now();
      const restore = { at: now, by: (args.by as string).trim().slice(0, 200) || "Repack" };
      const set = setOf(table, { restore, ...(app === SCRIPT_APP ? { changedAt: now } : {}) });
      await ctx.db.batch([guard(ctx.db, `EXISTS (SELECT 1 FROM "${table}" WHERE "_id" = ? AND "archived" IS NOT NULL)`, row._id), ctx.db.prepare(`UPDATE "${table}" SET ${set.sql} WHERE "_id" = ?`).bind(...set.values, row._id)]);
      return { restore };
    });
  },
};

const TOTALS = { app: "total", projectId: "all" } as const;

const totals: Port = {
  kind: "query",
  async run(ctx, args) {
    validate(args, {});
    const row = await one<SizeDoc>(ctx, "projectSizes", '"app" = ? AND "projectId" = ?', TOTALS.app, TOTALS.projectId);
    return row ? { bytes: row.bytes, suggestedFrees: row.frees, computedAt: row.computedAt } : null;
  },
};

type Size = { app: string; projectId: string; bytes: number; frees: number };

const saveSizes: Port = {
  kind: "mutation",
  async run(ctx, args) {
    validate(args, { totals: v.object({ bytes: v.number(), suggestedFrees: v.number() }), sizes: v.array(v.object({ app: v.string(), projectId: v.string(), bytes: v.number(), frees: v.number() })) });
    const sizes = args.sizes as Size[];
    const given0 = args.totals as { bytes: number; suggestedFrees: number };
    return retried(async () => {
      const now = ctx.now();
      const given = new Map<string, Size>(sizes.map((size) => [`${appOf(size.app)}:${size.projectId}`, size]));
      given.set(`${TOTALS.app}:${TOTALS.projectId}`, { ...TOTALS, bytes: given0.bytes, frees: given0.suggestedFrees });
      const [versions, read] = await ctx.db.batch([ctx.db.prepare(`SELECT ${versionSql("projectSizes")} AS "version"`), ctx.db.prepare('SELECT * FROM "projectSizes" ORDER BY "_creationTime", rowid LIMIT 4000')]);
      const version = (versions!.results[0] as { version: number | null }).version;
      const writes: D1Statement[] = [];
      for (const row of docsOf<SizeDoc>("projectSizes", read!.results)) {
        const size = given.get(`${row.app}:${row.projectId}`);
        if (!size) writes.push(ctx.db.prepare('DELETE FROM "projectSizes" WHERE "_id" = ?').bind(row._id));
        else {
          writes.push(ctx.db.prepare('UPDATE "projectSizes" SET "bytes" = ?, "frees" = ?, "computedAt" = ? WHERE "_id" = ?').bind(size.bytes, size.frees, now, row._id));
          given.delete(`${row.app}:${row.projectId}`);
        }
      }
      for (const size of given.values()) writes.push(insertDoc(ctx.db, "projectSizes", { _id: await newRowId(ctx, "projectSizes"), _creationTime: now, app: size.app, projectId: size.projectId, bytes: size.bytes, frees: size.frees, computedAt: now }));
      await ctx.db.batch([guard(ctx.db, `${versionSql("projectSizes")} IS ?`, version), ...writes]);
      return { saved: sizes.length };
    });
  },
};

export const projectsPagePorts: [string, Port][] = [
  ["projectsPage:list", list],
  ["projectsPage:inventory", inventory],
  ["projectsPage:archive", archive],
  ["projectsPage:restore", restore],
  ["projectsPage:totals", totals],
  ["projectsPage:saveSizes", saveSizes],
];
