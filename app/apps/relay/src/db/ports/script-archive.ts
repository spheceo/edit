import { rotated } from "./footage-plan";
import { activityColumns, activityOf, activityValues, sameActivity } from "./activity";
import type { D1, D1Result, D1Statement } from "../d1";
import type { Port, PortCtx } from "../port-kit";
import { queueCleanup } from "./cleanup";
import { v } from "../validate";
import { guard, setOf, validate } from "./rows";
import { archivedOf, footageOf, smallOf, SCRIPT_CLEANUP_KIND, SMALL_NAMES, whyNotBack, whyNotYet, type ArchiveScript, type ArchiveSmall, type RestoreSource, type ScriptFile } from "./script-archive-plan";
import { SCRIPT_LOCK_PREFIX, SCRIPTS_TABLE } from "../../script_names";

/**
 * Idle scripts archived, beside the footage sweep (index.ts FOOTAGE_SWEEP, cloud.ts `archiveScripts`): which
 * ones is script-archive-plan.ts. `footage:archiveScripts` (internal action) reads every script's row, its Done or
 * undone mark and its lease, then the small files of those the database alone lets go (R2, at most READS a run, the
 * most footage first), and archives each it can tell will come back: `archived: {at, by: "the footage sweep",
 * freedBytes}` on its row (its rev and `updatedAt` kept, `changedAt` moved so every Mac hears it) and its footage's
 * keys queued for the cleanup consumer (cloud.ts `emptyCleanups`, kind `SCRIPT_CLEANUP_KIND`), in one batch a script,
 * guarded on its row, mark and lease as read just before (their change-log versions, or their absence), and taken only
 * when they're still as planned (the same rev, `changedAt` and files): nothing that changed since is archived on an old
 * plan. At most ARCHIVES a run, so a run stays well inside the invocation's subrequests beside the footage sweep's.
 *
 * The small files are read only for a script that changed since the last run said why it waits (`known`: each such
 * script's `changedAt` and reason, kept by cloud.ts between runs), so one that can't be told isn't read again every
 * night. Each footage key is asked of R2 (HEAD) before it counts: one already gone (a Mac that went on without it,
 * whose push dropping it hasn't landed) isn't freed again, and a script with none left waits.
 *
 * With the switch off (`SCRIPT_ARCHIVE.on`) it only says what it would archive. Either way the run's report is logged
 * (index.ts): how many and how much, by kind, the biggest, why the rest wait, and what the run cost in D1 calls and
 * statements and R2 requests (a Worker's invocation has 10,000 subrequests, the footage sweep's beside it).
 *
 * Edit (script/archive.rs) deletes an archived script's footage on each Mac, and the Mac working on it brings it back
 * as it opens; `scripts:clearRestore` takes the archive off only when that Mac says the footage is back (scripts.ts).
 */

/** On since it was written (Dec 16). */
export const SCRIPT_ARCHIVE = { on: true };

/** R2 requests (small files read, footage keys asked) a run makes at most. */
const R2_CALLS = 1_000;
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

/** A D1 that counts what it's asked: calls (each a subrequest; a batch is one) and statements. */
class Counted implements D1Statement {
  constructor(
    readonly inner: D1Statement,
    private readonly cost: Cost,
  ) {}
  bind(...values: unknown[]): D1Statement {
    return new Counted(this.inner.bind(...values), this.cost);
  }
  first<T = Record<string, unknown>>(column?: string): Promise<T | null> {
    this.cost.d1 += 1;
    this.cost.statements += 1;
    return column === undefined ? this.inner.first<T>() : this.inner.first<T>(column);
  }
  all<T = Record<string, unknown>>(): Promise<D1Result<T>> {
    this.cost.d1 += 1;
    this.cost.statements += 1;
    return this.inner.all<T>();
  }
  run<T = Record<string, unknown>>(): Promise<D1Result<T>> {
    this.cost.d1 += 1;
    this.cost.statements += 1;
    return this.inner.run<T>();
  }
  raw<T = unknown[]>(): Promise<T[]> {
    this.cost.d1 += 1;
    this.cost.statements += 1;
    return this.inner.raw<T>();
  }
}

type Cost = { d1: number; statements: number; r2: number };

const counted = (db: D1, cost: Cost): D1 => ({
  prepare: (sql) => new Counted(db.prepare(sql), cost),
  async batch<T = Record<string, unknown>>(statements: D1Statement[]): Promise<D1Result<T>[]> {
    cost.d1 += 1;
    cost.statements += statements.length;
    return db.batch<T>(statements.map((one) => (one instanceof Counted ? one.inner : one)));
  },
  exec: (sql) => {
    cost.d1 += 1;
    return db.exec(sql);
  },
});

type ScriptRow = Record<string, unknown> & { _id: string; scriptId: string; title: string; rev: number; updatedAt: number; changedAt: number | null; deletedAt: number | null; archived: unknown; files: unknown; summary: unknown };

const filesOf = (value: unknown): ScriptFile[] =>
  Array.isArray(value)
    ? value.flatMap((file) => {
        const one = file as Record<string, unknown> | null;
        return one !== null && typeof one === "object" && typeof one.name === "string" && typeof one.key === "string" ? [{ name: one.name, key: one.key, size: typeof one.size === "number" ? one.size : 0 }] : [];
      })
    : [];

/** A row as the plan reads it. */
function scriptOf(row: ScriptRow, laterAt: number | null, lockedUntil: number | null, done: boolean): ArchiveScript {
  const summary = (json(row.summary) ?? {}) as Record<string, unknown>;
  const missing = Array.isArray(summary.missing)
    ? summary.missing.flatMap((one) => {
        const id = typeof one === "string" ? one : (one as Record<string, unknown> | null)?.id;
        return typeof id === "string" && id !== "" ? [id] : typeof id === "number" ? [String(id)] : [];
      })
    : [];
  return {
    ...activityOf(row),
    done,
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
    durationMs: typeof summary.durationMs === "number" ? summary.durationMs : 0,
    missing,
    files: filesOf(json(row.files)),
  };
}

const COLUMNS = `"_id", "scriptId", "title", "rev", "updatedAt", "changedAt", "deletedAt", "archived", "files", "summary", ${activityColumns("script")}`;

/** Every script as the plan reads it, a page of rows at a time. */
async function gather(ctx: PortCtx): Promise<ArchiveScript[]> {
  const [later, locks] = await ctx.db.batch<{ key: string; at: number; done?: number }>([
    ctx.db.prepare(`SELECT "key", "at", "done" FROM "editLater" WHERE "key" LIKE 'script:%' ORDER BY "_creationTime", rowid`),
    ctx.db.prepare(`SELECT "projectId" AS "key", "until" AS "at" FROM "editLocks" WHERE "projectId" LIKE '${SCRIPT_LOCK_PREFIX}%' ORDER BY "_creationTime", rowid`),
  ]);
  const first = (rows: { key: string; at: number; done?: number }[], prefix: string) => {
    const out = new Map<string, (typeof rows)[number]>();
    for (const row of rows) if (!out.has(row.key.slice(prefix.length))) out.set(row.key.slice(prefix.length), row);
    return out;
  };
  const marks = first(later!.results, "script:");
  const leases = first(locks!.results, SCRIPT_LOCK_PREFIX);
  const out: ArchiveScript[] = [];
  for (let after = -1; ; ) {
    const page = (await ctx.db.prepare(`SELECT rowid AS "r", ${COLUMNS} FROM "${SCRIPTS_TABLE}" WHERE rowid > ? ORDER BY rowid LIMIT ?`).bind(after, PAGE).all<ScriptRow & { r: number }>()).results;
    for (const row of page) {
      const mark = marks.get(row.scriptId);
      out.push(scriptOf(row, mark?.at ?? null, leases.get(row.scriptId)?.at ?? null, mark?.done === 1));
    }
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
    ctx.db.prepare(firstWithVersion(SCRIPTS_TABLE, "scriptId", COLUMNS.replace('"_id", ', ""))).bind(id),
    ctx.db.prepare(firstWithVersion("editLater", "key", '"at", "done"')).bind(`script:${id}`),
    ctx.db.prepare(firstWithVersion("editLocks", "projectId", '"until"')).bind(`${SCRIPT_LOCK_PREFIX}${id}`),
  ]);
  const row = rowRead!.results[0] ?? null;
  const later = laterRead!.results[0] ?? null;
  const lock = lockRead!.results[0] ?? null;
  if (row === null) return "gone since";
  const now = ctx.now();
  const fresh = scriptOf(row as unknown as ScriptRow, (later?.at as number | undefined) ?? null, (lock?.until as number | undefined) ?? null, later?.done === 1);
  const same = fresh.rev === script.rev && fresh.changedAt === script.changedAt && fresh.updatedAt === script.updatedAt && fresh.laterAt === script.laterAt && fresh.done === script.done && fresh.activityAt === script.activityAt && JSON.stringify(fresh.files) === JSON.stringify(script.files);
  if (!same) return "changed since";
  const why = whyNotYet(fresh, now);
  if (why !== null) return why;
  const { sql, values } = setOf(SCRIPTS_TABLE, { archived: archivedOf(now, planned.bytes), changedAt: now });
  const writes: D1Statement[] = [ctx.db.prepare(`UPDATE "${SCRIPTS_TABLE}" SET ${sql} WHERE "_id" = ?`).bind(...values, row._id)];
  for (const file of planned.footage) writes.push(await queueCleanup(ctx, SCRIPT_CLEANUP_KIND, file.key));
  try {
    await ctx.db.batch([
      guard(
        ctx.db,
        [sameFirst(SCRIPTS_TABLE, "scriptId"), sameFirst("editLater", "key"), sameFirst("editLocks", "projectId"), sameActivity].join(" AND "),
        ...[id, row._id, row._id, row.version],
        ...[`script:${id}`, later?._id ?? null, later?._id ?? null, later?.version ?? null],
        ...[`${SCRIPT_LOCK_PREFIX}${id}`, lock?._id ?? null, lock?._id ?? null, lock?.version ?? null],
        ...activityValues("script", id, fresh),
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

/** Why a script waits, as a run found it: kept between runs so it isn't read again until it changes. */
export interface Known {
  scriptId: string;
  changedAt: number;
  why: string;
}

/** The archive's run: the plan, the archiving when it's on, and the report (`known`: what the next run is handed). */
export async function archiveScripts(given: PortCtx, on = SCRIPT_ARCHIVE.on, known: Known[] = []): Promise<Record<string, unknown> & { known: Known[] }> {
  const files = given.files;
  if (files === undefined) throw new Error("The script archive reads scripts' small files from R2, which this relay can't reach.");
  const cost: Cost = { d1: 0, statements: 0, r2: 0 };
  const ctx: PortCtx = { ...given, db: counted(given.db, cost) };
  const now = ctx.now();
  const scripts = await gather(ctx);
  const remembered = new Map(known.map((one) => [one.scriptId, one]));
  const keep: Known[] = [];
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
  let later = 0;
  let recalled = 0;
  const wait = (one: Planned, why: string) => {
    count(waiting, why);
    keep.push({ scriptId: one.script.scriptId, changedAt: one.script.changedAt, why });
  };
  // Every script's sources share one run's checks (recovery_sources.ts), so a long list starts further on each day.
  for (const one of rotated(candidates, ({ script }) => script.scriptId, now, ARCHIVES)) {
    const before = remembered.get(one.script.scriptId);
    if (before !== undefined && before.changedAt === one.script.changedAt) {
      recalled += 1;
      wait(one, before.why);
      continue;
    }
    const wanted = smallOf(one.script);
    if (cost.r2 + wanted.length + one.footage.length > R2_CALLS) {
      later += 1;
      continue;
    }
    const small: ArchiveSmall = { shared: null, manifest: null, videos: null };
    for (const which of wanted) {
      const file = one.script.files.find((kept) => kept.name === SMALL_NAMES[which]);
      if (file === undefined) continue;
      cost.r2 += 1;
      try {
        small[which] = await files.text(file.key);
      } catch {
        small[which] = null;
      }
    }
    const sources: RestoreSource[] = [];
    const why = whyNotBack(one.script, small, sources);
    if (why !== null) {
      wait(one, `can't tell it would come back: ${why}`);
      continue;
    }
    // A syntactically correct manifest can point to an unavailable recording.
    // A temporary API failure shouldn't enter the unchanged-script cache.
    let available = sources.length > 0;
    for (let at = 0; at < sources.length && available; at += 6) {
      const batch = await Promise.all(sources.slice(at, at + 6).map(({ source, size }) =>
        files.canRestore?.(source, size, one.script.updatedAt).catch(() => false)));
      available = batch.every(Boolean);
    }
    if (!available) {
      count(waiting, "source availability not confirmed");
      continue;
    }
    // Only what R2 still holds: a key already deleted isn't freed again.
    const live: ScriptFile[] = [];
    for (const file of one.footage) {
      if (files.exists === undefined) {
        live.push(file);
        continue;
      }
      cost.r2 += 1;
      if (await files.exists(file.key)) live.push(file);
    }
    if (live.length === 0) {
      wait(one, "its footage is gone from the cloud already");
      continue;
    }
    plan.push({ script: one.script, footage: live, bytes: live.reduce((sum, file) => sum + file.size, 0) });
  }
  plan.sort((a, b) => b.bytes - a.bytes);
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
  const took = on ? archived : archiving;
  const byKind: Record<string, { scripts: number; bytes: number }> = {};
  for (const one of took) {
    const kind = (byKind[one.script.kind] ??= { scripts: 0, bytes: 0 });
    kind.scripts += 1;
    kind.bytes += one.bytes;
  }
  return {
    dryRun: !on,
    archived: took.length,
    bytes: took.reduce((sum, one) => sum + one.bytes, 0),
    byKind,
    ...(later > 0 ? { nextRun: later } : {}),
    ...(Object.keys(refused).length > 0 ? { notArchived: refused } : {}),
    waiting,
    ...(recalled > 0 ? { notReadAgain: recalled } : {}),
    biggest: took.slice(0, 10).map((one) => ({ scriptId: one.script.scriptId, title: one.script.title, kind: one.script.kind, bytes: one.bytes })),
    cost,
    known: keep,
  };
}

export const scriptArchivePorts: [string, Port][] = [
  [
    "footage:archiveScripts",
    {
      kind: "action",
      internal: true,
      async run(ctx, args) {
        validate(args, { known: v.optional(v.array(v.object({ scriptId: v.string(), changedAt: v.number(), why: v.string() }))) });
        return archiveScripts(ctx, SCRIPT_ARCHIVE.on, (args.known as Known[] | undefined) ?? []);
      },
    },
  ],
];
