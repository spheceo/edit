import type { D1Statement } from "../d1";
import type { Port, PortCtx } from "../port-kit";
import { queueCleanup } from "./cleanup";
import { guard, setOf, validate } from "./rows";
import { archivedOf, footageOf, smallOf, SCRIPT_CLEANUP_KIND, SMALL_NAMES, whyNotBack, whyNotYet, type ArchiveScript, type ArchiveSmall, type ScriptFile } from "./script-archive-plan";

/**
 * Idle Writer scripts archived, beside the footage sweep (index.ts FOOTAGE_SWEEP, cloud.ts `archiveScripts`): which
 * ones is script-archive-plan.ts. `footage:archiveScripts` (internal action) reads every script's row, its Done or
 * undone mark and its lease, then the small files of those the database alone lets go (R2, at most READS a run, the
 * most footage first), and archives each it can tell will come back: `archived: {at, by: "the footage sweep",
 * freedBytes}` on its row (its rev and `updatedAt` kept, `changedAt` moved so every Mac hears it) and its footage's
 * keys queued for the cleanup consumer (cloud.ts `emptyCleanups`, kind `writer-footage`), in one batch a script,
 * guarded on its row, mark and lease as read just before (their change-log versions, or their absence), and taken only
 * when they're still as planned (the same rev, `changedAt` and files): nothing that changed since is archived on an old
 * plan. At most ARCHIVES a run, so a run stays well inside the invocation's subrequests beside the footage sweep's.
 *
 * With the switch off (`SCRIPT_ARCHIVE.on`) it only says what it would archive. Either way the run's report is logged
 * (index.ts): how many and how much, by kind, the biggest, and why the rest wait.
 *
 * Edit (writer/archive.rs) deletes an archived script's footage on each Mac, and the Mac working on it brings it back
 * as it opens; `writer:clearRestore` takes the archive off only when that Mac says the footage is back (writer.ts).
 */

/** On since it was written (Dec 16). */
export const SCRIPT_ARCHIVE = { on: true };

/** Small-file reads a run makes at most. */
const READS = 150;
/** Scripts a run archives at most. */
const ARCHIVES = 40;
/** Rows read a statement. */
const PAGE = 100;

/** A row's first match with its change-log version (null: never written since the log began). */
const firstWithVersion = (table: string, field: string, columns: string) =>
  `SELECT "_id", ${columns}, (SELECT max("seq") FROM "_changes" WHERE "tbl" = '${table}' AND "rowId" = "${table}"."_id") AS "version" FROM "${table}" WHERE "${field}" = ? ORDER BY "_creationTime", rowid LIMIT 1`;

/** The same first row still, unchanged since read (or still absent). */
const sameFirst = (table: string, field: string) => `(SELECT "_id" FROM "${table}" WHERE "${field}" = ? ORDER BY "_creationTime", rowid LIMIT 1) IS ? AND (SELECT max("seq") FROM "_changes" WHERE "tbl" = '${table}' AND "rowId" = ?) IS ?`;

const json = (text: unknown): unknown => {
  if (typeof text !== "string") return text ?? null;
  try {
    return JSON.parse(text) as unknown;
  } catch {
    return null;
  }
};

const set = (value: unknown) => value !== null && value !== undefined && value !== false;

type ScriptRow = { _id: string; scriptId: string; title: string; rev: number; updatedAt: number; changedAt: number | null; deletedAt: number | null; archived: unknown; files: unknown; summary: unknown };

const filesOf = (value: unknown): ScriptFile[] =>
  Array.isArray(value)
    ? value.flatMap((file) => {
        const one = file as Record<string, unknown> | null;
        return one !== null && typeof one === "object" && typeof one.name === "string" && typeof one.key === "string" ? [{ name: one.name, key: one.key, size: typeof one.size === "number" ? one.size : 0 }] : [];
      })
    : [];

/** A row as the plan reads it. */
function scriptOf(row: ScriptRow, laterAt: number | null, lockedUntil: number | null): ArchiveScript {
  const summary = (json(row.summary) ?? {}) as Record<string, unknown>;
  return {
    scriptId: row.scriptId,
    title: row.title,
    rev: row.rev,
    updatedAt: row.updatedAt,
    changedAt: row.changedAt ?? row.updatedAt,
    laterAt,
    lockedUntil,
    deleted: row.deletedAt !== null && row.deletedAt !== undefined,
    archived: set(json(row.archived)),
    kind: typeof summary.sourceKind === "string" ? summary.sourceKind : "",
    status: typeof summary.status === "string" ? summary.status : "",
    files: filesOf(json(row.files)),
  };
}

const COLUMNS = '"_id", "scriptId", "title", "rev", "updatedAt", "changedAt", "deletedAt", "archived", "files", "summary"';

/** Every script as the plan reads it, a page of rows at a time. */
async function gather(ctx: PortCtx): Promise<ArchiveScript[]> {
  const [later, locks] = await ctx.db.batch<{ key: string; at: number }>([
    ctx.db.prepare(`SELECT "key", "at" FROM "editLater" WHERE "key" LIKE 'script:%' ORDER BY "_creationTime", rowid`),
    ctx.db.prepare(`SELECT "projectId" AS "key", "until" AS "at" FROM "editLocks" WHERE "projectId" LIKE 'writer-%' ORDER BY "_creationTime", rowid`),
  ]);
  const first = (rows: { key: string; at: number }[], prefix: string) => {
    const out = new Map<string, number>();
    for (const row of rows) if (!out.has(row.key.slice(prefix.length))) out.set(row.key.slice(prefix.length), row.at);
    return out;
  };
  const marks = first(later!.results, "script:");
  const leases = first(locks!.results, "writer-");
  const out: ArchiveScript[] = [];
  for (let after = -1; ; ) {
    const page = (await ctx.db.prepare(`SELECT rowid AS "r", ${COLUMNS} FROM "writerScripts" WHERE rowid > ? ORDER BY rowid LIMIT ?`).bind(after, PAGE).all<ScriptRow & { r: number }>()).results;
    for (const row of page) out.push(scriptOf(row, marks.get(row.scriptId) ?? null, leases.get(row.scriptId) ?? null));
    if (page.length < PAGE) return out;
    after = page[page.length - 1]!.r;
  }
}

type Planned = { script: ArchiveScript; footage: ScriptFile[]; bytes: number };

/** Archives one script as planned, unless anything it was planned on changed: whether it did, and why not. */
async function archiveOne(ctx: PortCtx, planned: Planned): Promise<string | null> {
  const { script } = planned;
  const id = script.scriptId;
  const [rowRead, laterRead, lockRead] = await ctx.db.batch<Record<string, unknown> & { _id: string; version: number | null }>([
    ctx.db.prepare(firstWithVersion("writerScripts", "scriptId", COLUMNS.replace('"_id", ', ""))).bind(id),
    ctx.db.prepare(firstWithVersion("editLater", "key", '"at"')).bind(`script:${id}`),
    ctx.db.prepare(firstWithVersion("editLocks", "projectId", '"until"')).bind(`writer-${id}`),
  ]);
  const row = rowRead!.results[0] ?? null;
  const later = laterRead!.results[0] ?? null;
  const lock = lockRead!.results[0] ?? null;
  if (row === null) return "gone since";
  const now = ctx.now();
  const fresh = scriptOf(row as unknown as ScriptRow, (later?.at as number | undefined) ?? null, (lock?.until as number | undefined) ?? null);
  const same = fresh.rev === script.rev && fresh.changedAt === script.changedAt && fresh.updatedAt === script.updatedAt && fresh.laterAt === script.laterAt && JSON.stringify(fresh.files) === JSON.stringify(script.files);
  if (!same) return "changed since";
  const why = whyNotYet(fresh, now);
  if (why !== null) return why;
  const { sql, values } = setOf("writerScripts", { archived: archivedOf(now, planned.bytes), changedAt: now });
  const writes: D1Statement[] = [ctx.db.prepare(`UPDATE "writerScripts" SET ${sql} WHERE "_id" = ?`).bind(...values, row._id)];
  for (const file of planned.footage) writes.push(await queueCleanup(ctx, SCRIPT_CLEANUP_KIND, file.key));
  try {
    await ctx.db.batch([
      guard(
        ctx.db,
        [sameFirst("writerScripts", "scriptId"), sameFirst("editLater", "key"), sameFirst("editLocks", "projectId")].join(" AND "),
        ...[id, row._id, row._id, row.version],
        ...[`script:${id}`, later?._id ?? null, later?._id ?? null, later?.version ?? null],
        ...[`writer-${id}`, lock?._id ?? null, lock?._id ?? null, lock?.version ?? null],
      ),
      ...writes,
    ]);
  } catch (error) {
    if (error instanceof Error && /malformed JSON/.test(error.message)) return "changed while it was archived";
    throw error;
  }
  return null;
}

const count = (into: Record<string, number>, why: string) => {
  into[why] = (into[why] ?? 0) + 1;
};

/** The archive's run: the plan, the archiving when it's on, and the report. */
export async function archiveScripts(ctx: PortCtx, on = SCRIPT_ARCHIVE.on): Promise<unknown> {
  const files = ctx.files;
  if (files === undefined) throw new Error("The script archive reads scripts' small files from R2, which this relay can't reach.");
  const now = ctx.now();
  const scripts = await gather(ctx);
  const waiting: Record<string, number> = {};
  const candidates: Planned[] = [];
  for (const script of scripts) {
    const why = whyNotYet(script, now);
    if (why === null) {
      const footage = footageOf(script);
      candidates.push({ script, footage, bytes: footage.reduce((sum, file) => sum + file.size, 0) });
    } else if (why !== "deleted" && why !== "archived already") count(waiting, why);
  }
  candidates.sort((a, b) => b.bytes - a.bytes);
  const plan: Planned[] = [];
  let reads = 0;
  let later = 0;
  for (const one of candidates) {
    const wanted = smallOf(one.script);
    if (reads + wanted.length > READS) {
      later += 1;
      continue;
    }
    const small: ArchiveSmall = { shared: null, manifest: null, videos: null };
    for (const which of wanted) {
      const file = one.script.files.find((kept) => kept.name === SMALL_NAMES[which]);
      if (file === undefined) continue;
      reads += 1;
      try {
        small[which] = await files.text(file.key);
      } catch {
        small[which] = null;
      }
    }
    const why = whyNotBack(one.script, small);
    if (why === null) plan.push(one);
    else count(waiting, `can't tell it would come back: ${why}`);
  }
  const archiving = plan.slice(0, ARCHIVES);
  later += plan.length - archiving.length;
  const archived: Planned[] = [];
  const refused: Record<string, number> = {};
  if (on) {
    for (const one of archiving) {
      const why = await archiveOne(ctx, one);
      if (why === null) archived.push(one);
      else count(refused, why);
    }
  }
  const counted = on ? archived : archiving;
  const byKind: Record<string, { scripts: number; bytes: number }> = {};
  for (const one of counted) {
    const kind = (byKind[one.script.kind] ??= { scripts: 0, bytes: 0 });
    kind.scripts += 1;
    kind.bytes += one.bytes;
  }
  return {
    dryRun: !on,
    archived: counted.length,
    bytes: counted.reduce((sum, one) => sum + one.bytes, 0),
    byKind,
    ...(later > 0 ? { nextRun: later } : {}),
    ...(Object.keys(refused).length > 0 ? { notArchived: refused } : {}),
    waiting,
    biggest: counted.slice(0, 10).map((one) => ({ scriptId: one.script.scriptId, title: one.script.title, kind: one.script.kind, bytes: one.bytes })),
  };
}

export const scriptArchivePorts: [string, Port][] = [
  [
    "footage:archiveScripts",
    {
      kind: "action",
      internal: true,
      async run(ctx, args) {
        validate(args, {});
        return archiveScripts(ctx);
      },
    },
  ],
];
