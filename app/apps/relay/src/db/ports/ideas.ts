import { forbidden, mayIdeaOf, needIdeas, NOT_THIS_WORKSPACE, THUMBNAIL_UNAVAILABLE, WORKSPACES } from "../access";
import { creatorFields, keptCreator, shownCreator, type Creator } from "../creator";
import { AGAIN, callerOf, changed, docsOf, fail, newRowId, retried, uniqueBy, type Doc, type Port } from "../port-kit";
import { callerArg, checkArgs, v } from "../validate";
import { insertUnlessOf, patchOf } from "../rows";

/**
 * Edit's ideas and thumbnails on D1 (accounts' convex/ideas.ts and
 * convex/thumbnails.ts, D1_REWRITE.md step 3): `ideas:list|get|commit|remove`,
 * `thumbnails:list|get|commit|remove` and the team's overlays
 * (`thumbnails:listAssets|putAsset|removeAsset`), each with Convex's
 * arguments, answers and refusals, in Convex's order:
 *
 * - the arguments as Convex's validators check them (validate.ts `checkArgs`),
 *   then who's asking (`needIdeas`), then the ids, `by`, the workspace and the
 *   sizes, then the row, whose workspace or channel the caller must hold
 *   (access.ts `mayIdeaOf`), then deleted (`missing`), then the rev
 *   (`conflict`, with the rev it's at);
 * - a commit is by base revision only, no lock (an idea's or a thumbnail's
 *   writers are Edit's sync and its agent, both of which re-read on
 *   `conflict`). A new one is created only while no row has its id (the
 *   insert is `NOT EXISTS`-guarded), an existing one updated only at the rev
 *   that was read (`WHERE rev = ?`): when either guard matches nothing,
 *   another write landed between the read and this one, and the whole
 *   mutation runs again from its read, as Convex re-runs it (`retried`), so a
 *   second commit from the same base gets `conflict`, never a lost update;
 * - a delete is a mark (`deletedAt`, the rev moved on), so a list and every
 *   Mac stop showing it; deleting again is `{deleted: false}`;
 * - an overlay is put whole (created or changed by its id) and removed by a
 *   mark, the same way.
 *
 * Each write is one statement, and its row's change log entry is written by
 * trigger in the same transaction (migrations, `_changes`). The scenarios
 * (scripts/d1/scenarios/ideas*.ts, thumbnails*.ts) replay each function
 * against Convex and these ports and must find nothing different.
 */

const BODY_LIMIT = 512 * 1024;
const SUMMARY_LIMIT = 16 * 1024;
const ASSET_LIMIT = 16 * 1024;
const LIST_LIMIT = 1_000;

function label(value: string, what: string): string {
  if (!value.trim() || value.length > 200) throw fail("invalid", `${what} must be 1 to 200 characters.`);
  return value;
}

/** An id Edit makes (`i<ms>-<random>`), nothing that could be a path. */
function idOf(value: string, what: string): string {
  if (!/^[A-Za-z0-9_-]{4,80}$/.test(value)) throw fail("invalid", `${what} must be 4 to 80 letters, digits, - or _.`);
  return value;
}

/** What tells an idea from a thumbnail: its table, its public id, its words, and whether its workspace is its own or defaults. */
type Kind = { table: "ideas" | "thumbnails"; id: "ideaId" | "thumbId"; noun: "idea" | "thumbnail"; unavailable: string; ownWorkspace: boolean };
const IDEA: Kind = { table: "ideas", id: "ideaId", noun: "idea", unavailable: NOT_THIS_WORKSPACE, ownWorkspace: true };
const THUMB: Kind = { table: "thumbnails", id: "thumbId", noun: "thumbnail", unavailable: THUMBNAIL_UNAVAILABLE, ownWorkspace: false };

/** The workspace one is in: an idea's own; a thumbnail's own, or Interrogation. */
const workspaceOf = (kind: Kind, doc: Doc) => (kind.ownWorkspace ? doc.workspace : (doc.workspace ?? "interrogation"));

/** A list's row (no body). */
const rowOf = (kind: Kind, doc: Doc) => ({
  [kind.id]: doc[kind.id],
  workspace: workspaceOf(kind, doc),
  rev: doc.rev,
  summary: doc.summary,
  updatedAt: doc.updatedAt,
  updatedBy: doc.updatedBy,
  createdBy: shownCreator(doc.createdBy as Creator | undefined),
});

const list = (kind: Kind): Port => ({
  kind: "query",
  async run(ctx, args) {
    checkArgs(args, { caller: callerArg, withCoverage: v.optional(v.boolean()) });
    const caller = callerOf(args);
    needIdeas(caller);
    const docs = await docsOf(ctx, kind.table, `SELECT "_id", "_creationTime", "${kind.id}", "workspace", "rev", "summary", "updatedAt", "updatedBy", "deletedAt", "createdBy" FROM "${kind.table}" ORDER BY "updatedAt" DESC, "_creationTime" DESC, "_id" DESC LIMIT ?`, LIST_LIMIT);
    // A channel's for who's been given that channel, whatever workspaces they hold; the rest by workspace.
    const rows = docs.filter((doc) => !doc.deletedAt && (!caller || mayIdeaOf(caller, workspaceOf(kind, doc), doc.summary, kind.noun, doc.createdBy))).map((doc) => rowOf(kind, doc));
    // A partial listing cannot prove that a cached document was deleted.
    return args.withCoverage ? { rows, complete: docs.length < LIST_LIMIT } : rows;
  },
});

const get = (kind: Kind): Port => ({
  kind: "query",
  async run(ctx, args) {
    checkArgs(args, { [kind.id]: v.string(), caller: callerArg });
    const caller = callerOf(args);
    needIdeas(caller);
    const doc = await uniqueBy(ctx, kind.table, kind.id, args[kind.id]);
    if (!doc || doc.deletedAt) return null;
    if (caller && !mayIdeaOf(caller, workspaceOf(kind, doc), doc.summary, kind.noun, doc.createdBy)) throw forbidden(kind.unavailable);
    return { ...rowOf(kind, doc), body: doc.body };
  },
});

/** `baseRev` is the rev the change began from (0 for a new one): the next rev, or `conflict` with the rev it's at. */
const commit = (kind: Kind): Port => ({
  kind: "mutation",
  async run(ctx, args) {
    checkArgs(args, {
      [kind.id]: v.string(),
      workspace: kind.ownWorkspace ? v.string() : v.optional(v.string()),
      baseRev: v.number(),
      body: v.any(),
      summary: v.any(),
      by: v.string(),
      actor: v.optional(creatorFields),
      caller: callerArg,
    });
    const caller = callerOf(args);
    needIdeas(caller);
    const id = idOf(args[kind.id] as string, kind.id);
    const by = label(args.by as string, "by");
    const given = args.workspace as string | undefined;
    if (kind.ownWorkspace ? !WORKSPACES.has(given as string) : given !== undefined && !WORKSPACES.has(given)) throw fail("invalid", `There are no ideas for the ${given} workspace.`);
    if (JSON.stringify(args.body ?? null).length > BODY_LIMIT) throw fail("invalid", `The ${kind.noun} is too large.`);
    if (JSON.stringify(args.summary ?? null).length > SUMMARY_LIMIT) throw fail("invalid", `The ${kind.noun}'s summary is too large.`);
    const baseRev = args.baseRev as number;
    return retried(async () => {
      const doc = await uniqueBy(ctx, kind.table, kind.id, id);
      // A thumbnail without one stays where it is (a new one: Interrogation).
      const workspace = kind.ownWorkspace ? given : (given ?? (doc?.workspace as string | undefined));
      // As what it says it is, and never over one that isn't the caller's.
      if (caller && !(mayIdeaOf(caller, workspace, args.summary, kind.noun, doc ? doc.createdBy : args.actor) && (!doc || mayIdeaOf(caller, workspaceOf(kind, doc), doc.summary, kind.noun, doc.createdBy)))) throw forbidden(kind.unavailable);
      if (doc?.deletedAt) throw fail("missing", `This ${kind.noun} was deleted.`);
      const rev = (doc?.rev as number | undefined) ?? 0;
      if (baseRev !== rev) throw fail("conflict", `This ${kind.noun} was changed elsewhere since rev ${baseRev}; it is now at rev ${rev}.`, { rev });
      const now = ctx.now();
      const fields = { ...(workspace !== undefined ? { workspace } : {}), rev: rev + 1, body: args.body ?? null, summary: args.summary ?? null, updatedAt: now, updatedBy: by };
      if (doc) {
        const { set, values } = patchOf(kind.table, fields);
        if (!changed(await ctx.db.prepare(`UPDATE "${kind.table}" SET ${set} WHERE "_id" = ? AND "rev" = ?`).bind(...values, doc._id, rev).run())) return AGAIN;
      } else {
        const actor = args.actor as Creator | undefined;
        const { sql, values } = insertUnlessOf(kind.table, { _id: await newRowId(ctx, kind.table), _creationTime: now, [kind.id]: id, ...fields, ...(actor ? { createdBy: keptCreator(actor) } : {}) }, kind.id);
        if (!changed(await ctx.db.prepare(sql).bind(...values).run())) return AGAIN;
      }
      return { rev: fields.rev };
    });
  },
});

/** Marks one deleted, so no list shows it. Deleting again is harmless. */
const remove = (kind: Kind): Port => ({
  kind: "mutation",
  async run(ctx, args) {
    checkArgs(args, { [kind.id]: v.string(), by: v.string(), caller: callerArg });
    const caller = callerOf(args);
    needIdeas(caller);
    const by = label(args.by as string, "by");
    return retried(async () => {
      const doc = await uniqueBy(ctx, kind.table, kind.id, args[kind.id]);
      if (!doc || doc.deletedAt) return { deleted: false };
      if (caller && !mayIdeaOf(caller, workspaceOf(kind, doc), doc.summary, kind.noun, doc.createdBy)) throw forbidden(kind.unavailable);
      const now = ctx.now();
      const { set, values } = patchOf(kind.table, { deletedAt: now, updatedAt: now, updatedBy: by, rev: (doc.rev as number) + 1 });
      if (!changed(await ctx.db.prepare(`UPDATE "${kind.table}" SET ${set} WHERE "_id" = ? AND "rev" = ?`).bind(...values, doc._id, doc.rev).run())) return AGAIN;
      return { deleted: true };
    });
  },
});

// ---------------------------------------------------------------- the team's overlays and pictures

const listAssets: Port = {
  kind: "query",
  async run(ctx, args) {
    checkArgs(args, { caller: callerArg });
    needIdeas(callerOf(args));
    const docs = await docsOf(ctx, "thumbnailAssets", 'SELECT * FROM "thumbnailAssets" ORDER BY "_creationTime", "_id" LIMIT ?', LIST_LIMIT);
    return docs.filter((doc) => !doc.deletedAt).map((doc) => ({ assetId: doc.assetId, body: doc.body, updatedAt: doc.updatedAt }));
  },
};

/** Adds or changes one of the team's assets (its name, its note); a removed one comes back. */
const putAsset: Port = {
  kind: "mutation",
  async run(ctx, args) {
    checkArgs(args, { assetId: v.string(), body: v.any(), by: v.string(), caller: callerArg });
    needIdeas(callerOf(args));
    const assetId = idOf(args.assetId as string, "assetId");
    const by = label(args.by as string, "by");
    if (JSON.stringify(args.body ?? null).length > ASSET_LIMIT) throw fail("invalid", "The asset is too large.");
    return retried(async () => {
      const found = await uniqueBy(ctx, "thumbnailAssets", "assetId", assetId);
      const now = ctx.now();
      const fields = { body: args.body ?? null, updatedAt: now, updatedBy: by, deletedAt: undefined };
      if (found) {
        const { set, values } = patchOf("thumbnailAssets", fields);
        await ctx.db.prepare(`UPDATE "thumbnailAssets" SET ${set} WHERE "_id" = ?`).bind(...values, found._id).run();
      } else {
        const { sql, values } = insertUnlessOf("thumbnailAssets", { _id: await newRowId(ctx, "thumbnailAssets"), _creationTime: now, assetId, ...fields }, "assetId");
        if (!changed(await ctx.db.prepare(sql).bind(...values).run())) return AGAIN;
      }
      return { ok: true };
    });
  },
};

const removeAsset: Port = {
  kind: "mutation",
  async run(ctx, args) {
    checkArgs(args, { assetId: v.string(), by: v.string(), caller: callerArg });
    needIdeas(callerOf(args));
    const by = label(args.by as string, "by");
    return retried(async () => {
      const found = await uniqueBy(ctx, "thumbnailAssets", "assetId", args.assetId);
      if (!found || found.deletedAt) return { deleted: false };
      const now = ctx.now();
      const { set, values } = patchOf("thumbnailAssets", { deletedAt: now, updatedAt: now, updatedBy: by });
      if (!changed(await ctx.db.prepare(`UPDATE "thumbnailAssets" SET ${set} WHERE "_id" = ? AND "deletedAt" IS NULL`).bind(...values, found._id).run())) return AGAIN;
      return { deleted: true };
    });
  },
};

export const ideaPorts: [string, Port][] = [
  ["ideas:list", list(IDEA)],
  ["ideas:get", get(IDEA)],
  ["ideas:commit", commit(IDEA)],
  ["ideas:remove", remove(IDEA)],
  ["thumbnails:list", list(THUMB)],
  ["thumbnails:get", get(THUMB)],
  ["thumbnails:commit", commit(THUMB)],
  ["thumbnails:remove", remove(THUMB)],
  ["thumbnails:listAssets", listAssets],
  ["thumbnails:putAsset", putAsset],
  ["thumbnails:removeAsset", removeAsset],
];
