import { forbidden, mayClearRestore, mayDoScriptWork, mayReadScript, mayWriteScript, SCRIPT_UNAVAILABLE } from "../access";
import { CREATOR, keptCreator, shownCreator, type Creator } from "../creator";
import { AGAIN, CALLER, callerOf, changed, checkArgs, docsOf, fail, newRowId, retried, uniqueBy, v, type Doc, type Port, type PortCtx } from "../port-kit";
import { insertUnlessOf, patchOf } from "../rows";
import { SCRIPT_KEYS, SCRIPTS_TABLE } from "../../script_names";
import { ARCHIVED_BY } from "./script-archive-plan";

/**
 * Script mode's scripts on D1 (from accounts' Convex functions, D1_REWRITE.md
 * step 3): `scripts:listScripts|scriptChanges|getScript` and
 * `scripts:commitScript|deleteScript|setHandoff|clearRestore` (an older build's
 * `writer:…` reaches them through script_names.ts `renamedCall`), with Convex's
 * arguments, answers and refusals in Convex's order. A script's body and files
 * are on R2 under `SCRIPT_KEYS` `scripts/<id>/`; its row (in `SCRIPTS_TABLE`)
 * names the rev and its keys.
 *
 * - `commitScript` is by base revision only and takes **no lock token**: a
 *   script lock (the server's script/locks.rs) is advisory, held by the Mac that's writing, and never
 *   checked here (D1_REWRITE.md, "Each write's real contract"). The first
 *   commit creates the row only while none has its id (`NOT EXISTS`); a later
 *   one updates it only at the rev it read (`WHERE rev = ?`). When a guard
 *   matches nothing another save landed in between, and the mutation runs
 *   again from its read (port-kit.ts `retried`), as Convex re-runs it: the
 *   second save from one base gets `conflict` with the rev it's at, and the
 *   Mac keeps its version as a copy. It answers the keys the previous rev
 *   used that this one doesn't, for the caller to delete from R2.
 * - A delete is a mark (`deletedAt`, rev moved on, files emptied, the handoff
 *   taken back), so every Mac removes it; it answers the keys to delete.
 * - `setHandoff` and `clearRestore` change neither the rev nor `updatedAt`,
 *   so no Mac's next save conflicts over them; every write moves `changedAt`
 *   (`scriptChanges`' cursor).
 *
 * Each write is one statement; its change log entry is written by trigger in
 * the same transaction.
 */

const SUMMARY_LIMIT = 64 * 1024;
const FILES_LIMIT = 5_000;
const LIST_LIMIT = 1_000;
/** How many changed rows `scriptChanges` gives before it gives the whole list instead. */
const CHANGES_LIMIT = 500;
/** How far before `since` `scriptChanges` looks again (a write may commit after an answer read later). */
const CHANGES_OVERLAP_MS = 60_000;
const PREFIX = `${SCRIPT_KEYS}scripts/`;
const CANT_CHANGE = "Your account can't change scripts of that kind. Ask an admin at accounts.spheceo.com.";

function label(value: string, what: string): string {
  if (!value.trim() || value.length > 200) throw fail("invalid", `${what} must be 1 to 200 characters.`);
  return value;
}

/** A key of this script's, under `PREFIX<id>/`. */
function ownKey(scriptId: string, key: unknown): string {
  if (typeof key !== "string" || !key.startsWith(`${PREFIX}${scriptId}/`) || key.length > 1024) throw fail("invalid", "Every key must sit under the script's own folder.");
  return key;
}

type File = { name: string; key: string; size: number };
function filesOf(scriptId: string, given: unknown): File[] {
  if (!Array.isArray(given) || given.length > FILES_LIMIT) throw fail("invalid", `files must list at most ${FILES_LIMIT} files.`);
  return given.map((file: unknown) => {
    if (typeof file !== "object" || file === null) throw fail("invalid", "Each file needs a name, key and size.");
    const { name, key, size } = file as Record<string, unknown>;
    if (typeof name !== "string" || !name || name.length > 500) throw fail("invalid", "Each file needs a name.");
    if (typeof size !== "number" || !Number.isFinite(size) || size < 0) throw fail("invalid", "Each file needs a size.");
    return { name, key: ownKey(scriptId, key), size };
  });
}

const scriptOf = (ctx: PortCtx, scriptId: unknown) => uniqueBy(ctx, SCRIPTS_TABLE, "scriptId", scriptId);

/** A script's summary as the relay reads it for one script: `undefined` when it isn't in the cloud or was deleted. */
const summaryOf = (row: Doc | null): unknown => (row === null || row.deletedAt !== undefined ? undefined : (row.summary ?? {}));

const card = (row: Doc) => ({
  scriptId: row.scriptId,
  title: row.title,
  rev: row.rev,
  bodyKey: row.bodyKey,
  bodySize: row.bodySize,
  files: row.files,
  summary: row.summary,
  updatedAt: row.updatedAt,
  updatedBy: row.updatedBy,
  deletedAt: row.deletedAt ?? null,
  handoff: row.handoff ?? null,
  archived: row.archived ?? null,
  restore: row.restore ?? null,
  createdBy: shownCreator(row.createdBy as Creator | undefined),
});

const newestFirst = (ctx: PortCtx) => docsOf(ctx, SCRIPTS_TABLE, `SELECT * FROM "${SCRIPTS_TABLE}" ORDER BY "updatedAt" DESC, "_creationTime" DESC, "_id" DESC LIMIT ?`, LIST_LIMIT);

/** Every script, newest first, deleted ones included so each Mac can remove them. */
const listScripts: Port = {
  kind: "query",
  async run(ctx, args) {
    checkArgs(args, { caller: CALLER });
    const caller = callerOf(args);
    return (await newestFirst(ctx)).filter((row) => !caller || mayReadScript(caller, row.summary ?? {})).map(card);
  },
};

/** The scripts changed since `since` (tombstones included), or the whole list (`full`) without one or past CHANGES_LIMIT. */
const scriptChanges: Port = {
  kind: "query",
  async run(ctx, args) {
    checkArgs(args, { since: v.optional(v.number), caller: CALLER });
    const cursor = ctx.now();
    const caller = callerOf(args);
    const seen = (row: Doc) => !caller || mayReadScript(caller, row.summary ?? {});
    if (args.since !== undefined) {
      const from = (args.since as number) - CHANGES_OVERLAP_MS;
      const rows = await docsOf(ctx, SCRIPTS_TABLE, `SELECT * FROM "${SCRIPTS_TABLE}" WHERE "changedAt" > ? ORDER BY "changedAt", "_creationTime", "_id" LIMIT ?`, from, CHANGES_LIMIT + 1);
      if (rows.length <= CHANGES_LIMIT) return { full: false, cursor, scripts: rows.filter(seen).map(card) };
    }
    return { full: true, cursor, scripts: (await newestFirst(ctx)).filter(seen).map(card) };
  },
};

/** One script, or null when the cloud has never had it (a deleted one comes, marked). */
const getScript: Port = {
  kind: "query",
  async run(ctx, args) {
    checkArgs(args, { scriptId: v.string, caller: CALLER });
    const caller = callerOf(args);
    const row = await scriptOf(ctx, args.scriptId);
    if (row && caller && !mayReadScript(caller, row.summary ?? {})) throw forbidden(SCRIPT_UNAVAILABLE);
    return row ? card(row) : null;
  },
};

/** Makes an uploaded body and files the script's next rev after `baseRev`: `{rev, stale}` (the keys to delete). */
const commitScript: Port = {
  kind: "mutation",
  async run(ctx, args) {
    checkArgs(args, { scriptId: v.string, baseRev: v.number, title: v.string, bodyKey: v.string, bodySize: v.number, files: v.any, summary: v.any, holder: v.string, actor: v.optional(CREATOR), caller: CALLER });
    const caller = callerOf(args);
    const scriptId = label(args.scriptId as string, "scriptId");
    const holder = label(args.holder as string, "holder");
    const baseRev = args.baseRev as number;
    return retried(async () => {
      const row = await scriptOf(ctx, scriptId);
      // Saved as the caller's own kind of script, and never over another kind's.
      if (caller && !(mayDoScriptWork(caller, args.summary) && mayWriteScript(caller, summaryOf(row)))) throw forbidden(CANT_CHANGE);
      if (JSON.stringify(args.summary ?? null).length > SUMMARY_LIMIT) throw fail("invalid", "The summary is too large.");
      const bodyKey = ownKey(scriptId, args.bodyKey);
      const listed = filesOf(scriptId, args.files);
      const rev = (row?.rev as number | undefined) ?? 0;
      if (baseRev !== rev) throw fail("conflict", `This script was saved elsewhere since rev ${baseRev}; it is now at rev ${rev}.`, { rev });
      const now = ctx.now();
      const fields = { title: (args.title as string).slice(0, 500), rev: rev + 1, bodyKey, bodySize: args.bodySize, files: listed, summary: args.summary ?? null, updatedAt: now, updatedBy: holder, deletedAt: undefined, changedAt: now };
      if (row) {
        const { set, values } = patchOf(SCRIPTS_TABLE, fields);
        if (!changed(await ctx.db.prepare(`UPDATE "${SCRIPTS_TABLE}" SET ${set} WHERE "_id" = ? AND "rev" = ?`).bind(...values, row._id, rev).run())) return AGAIN;
      } else {
        const actor = args.actor as Creator | undefined;
        const { sql, values } = insertUnlessOf(SCRIPTS_TABLE, { _id: await newRowId(ctx, SCRIPTS_TABLE), _creationTime: now, scriptId, ...fields, ...(actor ? { createdBy: keptCreator(actor) } : {}) }, "scriptId");
        if (!changed(await ctx.db.prepare(sql).bind(...values).run())) return AGAIN;
      }
      const kept = new Set([bodyKey, ...listed.map((file) => file.key)]);
      const stale = row ? [row.bodyKey as string, ...(row.files as File[]).map((file) => file.key)].filter((key) => !kept.has(key)) : [];
      return { rev: fields.rev, stale };
    });
  },
};

/** Marks a script deleted, so every Mac removes it: `{deleted, keys}` (its keys, for the caller to delete from R2). */
const deleteScript: Port = {
  kind: "mutation",
  async run(ctx, args) {
    checkArgs(args, { scriptId: v.string, holder: v.string, caller: CALLER });
    const caller = callerOf(args);
    const holder = label(args.holder as string, "holder");
    return retried(async () => {
      const row = await scriptOf(ctx, args.scriptId);
      if (caller && !mayDoScriptWork(caller, row ? row.summary : undefined)) throw forbidden(CANT_CHANGE);
      if (!row || row.deletedAt) return { deleted: false, keys: [] as string[] };
      const now = ctx.now();
      const { set, values } = patchOf(SCRIPTS_TABLE, { deletedAt: now, updatedAt: now, updatedBy: holder, rev: (row.rev as number) + 1, files: [], handoff: undefined, changedAt: now });
      if (!changed(await ctx.db.prepare(`UPDATE "${SCRIPTS_TABLE}" SET ${set} WHERE "_id" = ? AND "rev" = ?`).bind(...values, row._id, row.rev).run())) return AGAIN;
      return { deleted: true, keys: [row.bodyKey as string, ...(row.files as File[]).map((file) => file.key)] };
    });
  },
};

/** "Send to Edit": marks a script ready (when, by whom, at which rev), or takes the mark back. The relay itself only (no caller). */
const setHandoff: Port = {
  kind: "mutation",
  async run(ctx, args) {
    checkArgs(args, { scriptId: v.string, ready: v.boolean, by: v.string });
    const by = label(args.by as string, "by");
    return retried(async () => {
      const row = await scriptOf(ctx, args.scriptId);
      if (!row || row.deletedAt) throw fail("missing", "That script is not in the cloud.");
      const now = ctx.now();
      const handoff = args.ready ? { at: now, by, rev: row.rev } : undefined;
      const { set, values } = patchOf(SCRIPTS_TABLE, { handoff, changedAt: now });
      // At the rev read: the mark names it, and a delete (which moves it) takes the mark back.
      if (!changed(await ctx.db.prepare(`UPDATE "${SCRIPTS_TABLE}" SET ${set} WHERE "_id" = ? AND "rev" = ?`).bind(...values, row._id, row.rev).run())) return AGAIN;
      return { handoff: handoff ?? null };
    });
  },
};

/**
 * Says an archived script is back: clears `restore` and `archived`. Harmless with nothing to clear. The footage sweep's
 * archive (script-archive.ts) stays until the Mac says its footage is back (`back`): an Edit from nightly-139 or before
 * says so after a restore that can't make a compilation's preview again, and its archive is kept for one that can.
 */
const clearRestore: Port = {
  kind: "mutation",
  async run(ctx, args) {
    checkArgs(args, { scriptId: v.string, back: v.optional(v.boolean), caller: CALLER });
    const caller = callerOf(args);
    const row = await scriptOf(ctx, args.scriptId);
    // Who writes scripts, or holds this script's channel.
    if (caller && !mayClearRestore(caller, row?.summary)) throw forbidden("Your account can't write scripts. Ask an admin at accounts.spheceo.com.");
    if (!row) return { cleared: false };
    const swept = (row.archived as { by?: unknown } | null | undefined)?.by === ARCHIVED_BY;
    const keep = swept && args.back !== true;
    const { set, values } = patchOf(SCRIPTS_TABLE, { restore: undefined, ...(keep ? {} : { archived: undefined }), changedAt: ctx.now() });
    await ctx.db.prepare(`UPDATE "${SCRIPTS_TABLE}" SET ${set} WHERE "_id" = ?`).bind(...values, row._id).run();
    return { cleared: true };
  },
};

export const scriptPorts: [string, Port][] = [
  ["scripts:listScripts", listScripts],
  ["scripts:scriptChanges", scriptChanges],
  ["scripts:getScript", getScript],
  ["scripts:commitScript", commitScript],
  ["scripts:deleteScript", deleteScript],
  ["scripts:setHandoff", setHandoff],
  ["scripts:clearRestore", clearRestore],
];
