import type { D1Statement } from "../d1";
import { stringify } from "../cjson";
import type { Port, PortCtx } from "../port-kit";
import { queueCleanup } from "./cleanup";
import { CLEANUP_KIND, DAY, INACTIVE_DAYS, baseOf, clearedIds, clearedMedia, due, dueForKeptSource, footageOf, identities, isMasterKey, keptSourcePrefix, lastActive, plan, refetchable, registrySources, rotated, type RegistryRow, type SweepProject, type SweepScript, type Unit } from "./footage-plan";
import { v } from "../validate";
import { docsOf, guard, isStale, retried, validate, type Doc } from "./rows";
import { activityColumns, activityOf, activityValues, idleOwners, referenceStamp, sameActivity, sameReferences } from "./activity";
import { SCRIPT_LOCK_PREFIX, SCRIPTS_TABLE } from "../../script_names";

/**
 * The footage sweep applies the team's activity clock and keeps anything
 * Edit cannot fetch back. A master and its kept source wait 30 days in
 * footage-plan.ts and accounts' footagePlan.ts. The relay runs
 * `footage:sweep` once a day (index.ts),
 * sending what the live scripts hold in their `edit-shared.json`.
 *
 * - `footage:state`, `footage:registry` (internal queries): what the sweep
 *   reads, bodies aside.
 * - `footage:clear` (internal mutation): all or none. Each planned project
 *   must still be as planned (same rev, still due, the same last activity);
 *   then its targets are queued for the relay's cleanup, its sources marked
 *   not ready (the kept source row is deleted), and what went recorded on its row. One batch, guarded on each
 *   planned project's row, Later mark and lease as read (their change-log
 *   versions, or their absence), so nothing that changed meanwhile is cleared
 *   on an old plan (the retry plans on what's there now), while a lease
 *   renewed on another project, every few seconds across the team, doesn't
 *   make it plan again. Each medium recorded keeps where Edit fetched it
 *   from (`source.origin`, its link as `source.url`): an import's
 *   `sha256:` source names no place, and Edit fetches it again from there.
 * - `footageSweep:run` (internal action) and `footage:sweep` (the action the
 *   relay calls): every project's body read from R2 one at a time (only
 *   what's planned on kept of each), the plan made, and cleared when the
 *   switch (SWEEP) is on and every live script's `edit-shared.json` was sent.
 *
 * Scenarios: scripts/d1/scenarios/footage.ts.
 */

/** As convex/footage.ts: on since Dec 3. */
export const SWEEP = { clear: true };

const BATCH = 400;

type ProjectDoc = Doc & { projectId: string; name: string; rev: number; body: string; updatedAt: number; openedAt?: number; archived?: unknown; footageCleared?: { media: unknown[]; targets: string[]; freedBytes: number }; summary: unknown };
type LaterDoc = Doc & { key: string; done?: boolean; at: number };
type LockDoc = Doc & { projectId: string; until: number };
type ScriptDoc = Doc & { scriptId: string; title: string; updatedAt: number; deletedAt?: number; handoff?: unknown; files: unknown };

export interface State {
  now: number;
  projects: (Omit<SweepProject, "footage"> & { body: string })[];
  held: [string, string][];
  scripts: (Omit<SweepScript, "refs"> & { refs: string[]; shared: boolean })[];
}

/**
 * What a run costs (the sweep is one memory-limited cron invocation): the tables it
 * reads whole are read a page at a time (`PAGE` rows: a page of thumbnails, up to 142 KB a row on prod, is a few MB,
 * where 4,000 at once could be hundreds), each page's references taken and the page let go; every body's R2 key
 * comes with the projects' read, the registry `BATCH` sources a statement, and `clear`'s reads one batch; the bodies
 * are read from R2 `BODIES` at a time. On prod (Dec 6: 174 projects, 166 live scripts) that's about 20 D1 calls and
 * the 174 body reads, where it was a D1 call a body, a registry source and a planned project's three reads.
 */
const PAGE = 100;
const BODIES = 6;

const rowsOf = async (ctx: PortCtx, table: string, limit: number, select = "*") => (await ctx.db.prepare(`SELECT ${select} FROM "${table}" ORDER BY "_creationTime", rowid LIMIT ?`).bind(limit).all()).results;
const all = async <T>(ctx: PortCtx, table: string, limit: number) => docsOf<T>(table, await rowsOf(ctx, table, limit));

/** Freeze the order using only row numbers. The last library version has
 * exactly the same hold on its footage as the first, however large the library. */
async function eachPage<T>(ctx: PortCtx, table: string, each: (rows: T[]) => void): Promise<void> {
  const order = (await ctx.db.prepare(`SELECT rowid AS "r" FROM "${table}" ORDER BY "_creationTime", rowid`).all<{ r: number }>()).results.map((row) => row.r);
  for (let at = 0; at < order.length; at += PAGE) {
    const some = order.slice(at, at + PAGE);
    const found = (await ctx.db.prepare(`SELECT *, rowid AS "_rowid" FROM "${table}" WHERE rowid IN (SELECT "value" FROM json_each(?))`).bind(JSON.stringify(some)).all()).results;
    const byRowid = new Map<number, Record<string, unknown>>(found.map((row) => [row._rowid as number, row]));
    // A row deleted since the first read is left out, as a read a moment later would.
    each(docsOf<T>(table, some.map((rowid) => byRowid.get(rowid)).filter((row) => row !== undefined)));
  }
}

/** Convex's `JSON.stringify(row)` of a document: its fields in the order Convex keeps them (`_id`, `_creationTime`, then the rest). */
const textOf = (row: Doc) => JSON.stringify(row);

/** `footage:state`'s answer, and each project body's R2 key (by its `_storage` id; null: none) for the run. */
async function gather(ctx: PortCtx): Promise<{ state: State; keys: Map<string, string | null> }> {
  const now = ctx.now();
  const [found, locks, later, scriptVisits] = await Promise.all([
    rowsOf(ctx, "editProjects", 4000, `*, ${activityColumns("edit")}, (SELECT "key" FROM "_storage" WHERE "_storage"."_id" = "editProjects"."body") AS "_bodyKey"`),
    all<LockDoc>(ctx, "editLocks", 4000),
    all<LaterDoc>(ctx, "editLater", 4000),
    ctx.db.prepare(`SELECT "scriptId", ${activityColumns("script")} FROM "${SCRIPTS_TABLE}" WHERE "deletedAt" IS NULL`).all(),
  ]);
  if ([found, locks, later].some((rows) => rows.length === 4000)) throw new Error("Refusing to clear footage with an incomplete project scan.");
  const rows = docsOf<ProjectDoc>("editProjects", found);
  const keys = new Map(found.map((row) => [String(row.body), (row._bodyKey as string | null) ?? null]));
  const lockOf = new Map(locks.map((lock) => [lock.projectId, lock.until]));
  const doneAt = new Map(later.filter((row) => row.done === true && row.key.startsWith("edit:")).map((row) => [row.key.slice("edit:".length), row.at]));
  const visits = new Map(scriptVisits.results.map((row) => [String(row.scriptId), activityOf(row)]));
  const scriptLater = new Map(later.filter((row) => row.key.startsWith("script:")).map((row) => [row.key.slice("script:".length), row]));
  const held = new Map<string, string>();
  const hold = (text: string, who: string) => {
    for (const ref of identities(text)) if (!held.has(ref)) held.set(ref, who);
  };
  const scripts: State["scripts"] = [];
  await eachPage<ScriptDoc>(ctx, SCRIPTS_TABLE, (page) => {
    for (const row of page) {
      if (row.deletedAt) continue;
      const mark = scriptLater.get(row.scriptId);
      scripts.push({
        ...visits.get(row.scriptId),
        lockedUntil: lockOf.get(`${SCRIPT_LOCK_PREFIX}${row.scriptId}`) ?? null,
        scriptId: row.scriptId,
        title: row.title,
        updatedAt: row.updatedAt,
        laterAt: mark?.at ?? null,
        done: mark?.done === true,
        handoff: !!row.handoff,
        refs: [...identities(textOf(row))],
        shared: Array.isArray(row.files) && (row.files as { name?: unknown }[]).some((file) => file?.name === "edit-shared.json"),
      });
    }
  });
  const holdLive = (who: string) => (page: (Doc & { deletedAt?: number })[]) => {
    for (const row of page) if (!row.deletedAt) hold(textOf(row), who);
  };
  await eachPage(ctx, "ideas", holdLive("an idea"));
  await eachPage(ctx, "thumbnails", holdLive("a thumbnail"));
  await eachPage(ctx, "thumbnailAssets", holdLive("a thumbnail asset"));
  await eachPage<Doc>(ctx, "editLibraryVersions", (page) => {
    for (const row of page) hold(textOf(row), "a library version");
  });
  await eachPage<Doc>(ctx, "editNotes", (page) => {
    for (const row of page) hold(textOf(row), "a note");
  });
  const state: State = {
    now,
    projects: rows.map((row, i) => ({
      ...activityOf(found[i]!),
      projectId: row.projectId,
      name: row.name,
      rev: row.rev,
      updatedAt: row.updatedAt,
      openedAt: row.openedAt ?? null,
      doneAt: doneAt.get(row.projectId) ?? null,
      archived: !!row.archived,
      cleared: !!row.footageCleared,
      ...(row.footageCleared ? { clearedRefs: [...clearedIds(row.footageCleared)] } : {}),
      lockedUntil: lockOf.get(row.projectId) ?? null,
      body: row.body,
    })),
    held: [...held],
    scripts,
  };
  return { state, keys };
}

const state = async (ctx: PortCtx): Promise<State> => (await gather(ctx)).state;

/** Each source's first registry row (none: left out), in the order asked, `BATCH` sources a statement. */
async function registry(ctx: PortCtx, sources: string[]): Promise<RegistryRow[]> {
  const out: RegistryRow[] = [];
  for (let at = 0; at < sources.length; at += BATCH) {
    const found = await ctx.db
      .prepare('SELECT "m"."source", "m"."originalKey", "m"."originalReady", "m"."proxyKey", "m"."size" FROM json_each(?) AS "j" JOIN "editMedia" AS "m" ON "m".rowid = (SELECT rowid FROM "editMedia" WHERE "source" = "j"."value" ORDER BY "_creationTime", rowid LIMIT 1) ORDER BY "j"."key"')
      .bind(JSON.stringify(sources.slice(at, at + BATCH)))
      .all<{ source: string; originalKey: string; originalReady: number; proxyKey: string | null; size: number }>();
    for (const row of found.results) out.push({ source: row.source, originalKey: row.originalKey, originalReady: row.originalReady === 1, proxyKey: row.proxyKey ?? null, size: row.size });
  }
  return out;
}

type Planned = { projectId: string; rev: number; lastActive: number; media: unknown[]; targets: string[]; sources: string[]; freedBytes: number };

const clearedMediaArg = v.object({ id: v.string(), name: v.string(), key: v.string(), size: v.number(), source: v.object({ kind: v.string(), id: v.string(), url: v.optional(v.string()), origin: v.optional(v.string()) }) });
const plannedArg = v.object({ projectId: v.string(), rev: v.number(), lastActive: v.number(), media: v.array(clearedMediaArg), targets: v.array(v.string()), sources: v.array(v.string()), freedBytes: v.number() });

/** The first row of `table` where `field` is the value, with its change-log version (null: never written since the log began). */
const firstWithVersion = (table: string, field: string, columns: string) =>
  `SELECT "_id", ${columns}, (SELECT max("seq") FROM "_changes" WHERE "tbl" = '${table}' AND "rowId" = "${table}"."_id") AS "version" FROM "${table}" WHERE "${field}" = ? ORDER BY "_creationTime", rowid LIMIT 1`;

/** The same first row still, unchanged since read: one part of `clear`'s guard (the row, or its absence, as read). */
const sameFirst = (table: string, field: string) => `(SELECT "_id" FROM "${table}" WHERE "${field}" = ? ORDER BY "_creationTime", rowid LIMIT 1) IS ? AND (SELECT max("seq") FROM "_changes" WHERE "tbl" = '${table}' AND "rowId" = ?) IS ?`;

type Versioned = { _id: string; version: number | null };

/** Planned projects whose reads `clear` sends in one batch (three statements each). */
const CLEAR_READS = 50;

async function clear(ctx: PortCtx, projects: Planned[], snapshot?: { stamp: number; scriptIds: string[] }): Promise<{ cleared: number; why?: string }> {
  return retried(async () => {
    const now = ctx.now();
    const rows: ProjectDoc[] = [];
    // What each planned project was judged on: its row, its Later mark and its lease, each as read (or absent).
    const judged: D1Statement[] = [];
    // Each planned project's row, Later mark and lease, read in one batch a chunk of projects (one moment's state).
    const reads: (Record<string, unknown> | null)[][] = [];
    for (let at = 0; at < projects.length; at += CLEAR_READS) {
      const statements = projects.slice(at, at + CLEAR_READS).flatMap((planned) => [
        ctx.db.prepare(firstWithVersion("editProjects", "projectId", `*, ${activityColumns("edit")}`)).bind(planned.projectId),
        ctx.db.prepare(firstWithVersion("editLater", "key", '"done", "at"')).bind(`edit:${planned.projectId}`),
        ctx.db.prepare(firstWithVersion("editLocks", "projectId", '"until"')).bind(planned.projectId),
      ]);
      const answers = await ctx.db.batch(statements);
      for (let one = 0; one < answers.length; one += 3) reads.push([0, 1, 2].map((part) => answers[one + part]!.results[0] ?? null));
    }
    for (const [at, planned] of projects.entries()) {
      const [found, laterRow, lockRow] = reads[at]! as [(Record<string, unknown> & Versioned) | null, (Versioned & { done: number | null; at: number }) | null, (Versioned & { until: number }) | null];
      const [row] = found === null ? [] : docsOf<ProjectDoc>("editProjects", [found]);
      if (!row || row.rev !== planned.rev) return { cleared: 0, why: `${planned.projectId} changed since` };
      const later = laterRow;
      const lock = lockRow;
      const project: SweepProject = {
        ...activityOf(found!),
        projectId: row.projectId,
        name: row.name,
        rev: row.rev,
        updatedAt: row.updatedAt,
        openedAt: row.openedAt ?? null,
        doneAt: later?.done === 1 ? later.at : null,
        archived: !!row.archived,
        cleared: !!row.footageCleared,
        ...(row.footageCleared ? { clearedRefs: [...clearedIds(row.footageCleared)] } : {}),
        lockedUntil: lock?.until ?? null,
        footage: { media: [], refs: new Set<string>() },
      };
      const hasKeptSource = planned.sources.some((source) => {
        const base = baseOf(source);
        const prefix = keptSourcePrefix(base);
        return source === `${base}#source` && prefix !== null && planned.targets.includes(prefix);
      });
      const isDue = hasKeptSource ? dueForKeptSource(project, now) : due(project, now);
      if (!isDue || lastActive(project) !== planned.lastActive) return { cleared: 0, why: `${planned.projectId} is no longer due` };
      rows.push(row);
      // One guard a project (D1 binds at most 100 values a statement): a change to any of these makes it plan again,
      // as Convex's OCC would; a lease renewed on another project, or another mark set, doesn't.
      judged.push(
        guard(
          ctx.db,
          [sameFirst("editProjects", "projectId"), sameFirst("editLater", "key"), sameFirst("editLocks", "projectId"), sameActivity].join(" AND "),
          ...[planned.projectId, found!._id, found!._id, found!.version],
          ...[`edit:${planned.projectId}`, later?._id ?? null, later?._id ?? null, later?.version ?? null],
          ...[planned.projectId, lock?._id ?? null, lock?._id ?? null, lock?.version ?? null],
          ...activityValues("edit", planned.projectId, project),
        ),
      );
    }
    const writes: D1Statement[] = [];
    const targets = new Set(projects.flatMap((one) => one.targets));
    for (const target of targets) writes.push(await queueCleanup(ctx, CLEANUP_KIND, target));
    for (const source of new Set(projects.flatMap((one) => one.sources))) {
      const base = baseOf(source);
      const prefix = keptSourcePrefix(base);
      if (source === `${base}#source` && prefix !== null && targets.has(prefix)) {
        const masters = [...targets].filter((target) => isMasterKey(base, target));
        judged.push(guard(ctx.db, `EXISTS (SELECT 1 FROM "editMedia" WHERE "source" = ? AND "originalReady" = 1 AND "originalKey" IN (SELECT "value" FROM json_each(?)))`, base, JSON.stringify(masters)));
        writes.push(ctx.db.prepare('DELETE FROM "editMedia" WHERE "source" = ? AND substr("originalKey", 1, ?) = ?').bind(source, prefix.length, prefix));
        continue;
      }
      writes.push(ctx.db.prepare('UPDATE "editMedia" SET "originalReady" = 0, "proxyReady" = 0, "updatedAt" = ? WHERE "_id" = (SELECT "_id" FROM "editMedia" WHERE "source" = ? ORDER BY "_creationTime", rowid LIMIT 1)').bind(now, source));
    }
    for (const [at, planned] of projects.entries()) {
      const row = rows[at]!;
      const previous = row.footageCleared;
      const cleared = {
        at: now,
        media: [...(previous?.media ?? []), ...planned.media],
        targets: [...new Set([...(previous?.targets ?? []), ...planned.targets])],
        freedBytes: (previous?.freedBytes ?? 0) + planned.freedBytes,
      };
      writes.push(ctx.db.prepare('UPDATE "editProjects" SET "footageCleared" = ? WHERE "_id" = ?').bind(stringify(cleared), row._id));
    }
    // Nothing planned: nothing to write (Convex's loops run over nothing).
    if (judged.length === 0 && writes.length === 0) return { cleared: 0 };
    if (snapshot) {
      judged.push(sameReferences(ctx.db, snapshot.stamp));
      if (snapshot.scriptIds.length) judged.push(idleOwners(ctx.db, "script", snapshot.scriptIds, now - INACTIVE_DAYS * DAY, now));
    }
    try {
      await ctx.db.batch([...judged, ...writes]);
    } catch (error) {
      // A changed shared dependency requires a whole new R2 plan, not a retry
      // of this batch with yesterday's owners.
      if (snapshot && isStale(error)) return { cleared: 0, why: "references or activity changed during the scan" };
      throw error;
    }
    return { cleared: rows.length };
  });
}

/** The sweep's work (convex/footageSweep.ts `run`): every body read, the plan made, cleared when it may be; the report. */
async function run(ctx: PortCtx, scriptShared: { scriptId: string; text: string }[]): Promise<unknown> {
  const files = ctx.files;
  if (files === undefined) throw new Error("The footage sweep reads project bodies from R2, which this relay can't reach.");
  const stamp = await referenceStamp(ctx.db);
  const { state: found, keys } = await gather(ctx);
  const shared = new Map<string, string[]>();
  for (const { scriptId, text } of scriptShared) shared.set(scriptId, [...(shared.get(scriptId) ?? []), ...identities(text)]);
  const scripts: SweepScript[] = found.scripts.map(({ shared: _shared, refs, ...script }) => ({ ...script, refs: new Set([...refs, ...(shared.get(script.scriptId) ?? [])]) }));
  const unseen = found.scripts.filter((script) => script.shared && !shared.has(script.scriptId));
  // Each body read and let go, `BODIES` at a time, in the projects' order.
  const projects: SweepProject[] = new Array(found.projects.length);
  let next = 0;
  const reader = async () => {
    for (let at = next++; at < found.projects.length; at = next++) {
      const { body, ...row } = found.projects[at]!;
      let footage = null;
      try {
        const key = keys.get(body) ?? null;
        footage = footageOf((key ? await files.text(key) : null) ?? "");
      } catch {
        footage = null;
      }
      projects[at] = { ...row, footage };
    }
  };
  await Promise.all(Array.from({ length: Math.min(BODIES, found.projects.length) }, reader));
  const sources = registrySources(projects, found.now);
  const rows: RegistryRow[] = [];
  for (let at = 0; at < sources.length; at += BATCH) rows.push(...(await registry(ctx, sources.slice(at, at + BATCH))));
  const input = { now: found.now, projects, scripts, held: new Map(found.held), registry: new Map(rows.map((row) => [row.source, row])) };
  let planned = plan(input);
  // A stale ready flag must never release the kept source if the object is gone.
  const clearingSources = new Set(planned.flatMap((one) => one.units.map((unit) => unit.base)));
  const masters = rows.filter((row) => clearingSources.has(row.source) && row.originalReady && isMasterKey(row.source, row.originalKey));
  for (let at = 0; at < masters.length; at += BODIES) {
    await Promise.all(masters.slice(at, at + BODIES).map(async (row) => {
      row.originalReady = (await files.exists?.(row.originalKey).catch(() => false)) ?? false;
    }));
  }
  if (masters.some((row) => !row.originalReady)) planned = plan(input);
  // Test all owners before changing any. A missing source keeps its whole
  // unit, even where another project could fetch its own copy. Retry on
  // later passes, including when another unit has already been cleared.
  const saved = new Map(projects.map((project) => [project.projectId, project.updatedAt]));
  const named = planned.flatMap((one) => one.units.flatMap((unit) => unit.media.map((media) => {
    const source = unit.kind === "local" ? media.origin : media.source;
    // The project keeps its master's size. The source link gives the file it was made from, whose size is on the
    // kept source's own row; without that row there's nothing to compare Drive's file with.
    const master = unit.kind === "local" && isMasterKey(unit.base, media.original);
    const size = master ? input.registry.get(`${unit.base}#source`)?.size : media.size;
    return {
      base: unit.base, source, size, savedAt: saved.get(one.projectId)!,
      unknown: master && size === undefined && source?.startsWith("drive:") === true && !source.includes("#"),
      // Whole Drive downloads recorded by hash can be checked byte-for-byte.
      // An excerpt or a remux has its own bytes, distinct from the source.
      sha256: unit.kind === "local" && media.origin?.startsWith("drive:") && !media.origin.includes("#")
        && !master ? /^sha256:([a-f0-9]{64})$/.exec(unit.base)?.[1] : undefined,
    };
  })));
  const checks = rotated(named, ({ source }) => baseOf(source ?? ""), found.now);
  const missing = new Set<string>();
  for (let at = 0; at < checks.length; at += BODIES) {
    await Promise.all(checks.slice(at, at + BODIES).map(async ({ base, source, size, savedAt, sha256, unknown }) => {
      if (!source || unknown || !(await files.canRestore?.(source, source.includes("#") ? undefined : size, savedAt, sha256).catch(() => false))) missing.add(base);
    }));
  }
  for (const one of planned) one.units = one.units.filter((unit) => !missing.has(unit.base));
  const clearing = SWEEP.clear && unseen.length === 0;
  // A source shared by projects cleared together counts once.
  const sum = (which: (unit: Unit) => boolean) => {
    const counted = new Map<string, number>();
    for (const one of planned) for (const unit of one.units) if (which(unit)) counted.set(unit.base, unit.bytes);
    return [...counted.values()].reduce((total, bytes) => total + bytes, 0);
  };
  const clearingNow = planned.filter((one) => one.units.length > 0);
  const releasing = new Set(clearingNow.flatMap((one) => one.units.map((unit) => unit.base)));
  const scriptIds = scripts.filter((script) => [...script.refs].some((ref) => releasing.has(ref))).map((script) => script.scriptId);
  const done: { cleared: number; why?: string } =
    clearing && clearingNow.length > 0
      ? await clear(
          ctx,
          clearingNow.map((one) => ({
            projectId: one.projectId,
            rev: one.rev,
            lastActive: one.lastActive,
            media: clearedMedia(one),
            targets: [...new Set(one.units.flatMap((unit) => unit.targets))],
            sources: [...new Set(one.units.flatMap((unit) => unit.sources))],
            freedBytes: one.units.reduce((bytes, unit) => bytes + unit.bytes, 0),
          })),
          { stamp, scriptIds },
        )
      : { cleared: 0 };
  return {
    dryRun: !clearing,
    ...(missing.size ? { unavailableSources: missing.size } : {}),
    ...(unseen.length > 0 ? { scriptsUnseen: unseen.length } : {}),
    ...(done.why !== undefined ? { notCleared: done.why } : {}),
    projects: planned.filter((one) => one.units.length > 0).length,
    cleared: done.cleared,
    bytes: sum(() => true),
    refetchableBytes: sum(refetchable),
    localBytes: sum((unit) => !refetchable(unit)),
    biggest: planned
      .map((one) => ({ name: one.name, bytes: one.units.reduce((bytes, unit) => bytes + unit.bytes, 0) }))
      .filter((one) => one.bytes > 0)
      .sort((a, b) => b.bytes - a.bytes)
      .slice(0, 10),
  };
}

const scriptSharedArg = v.array(v.object({ scriptId: v.string(), text: v.string() }));

export const footagePorts: [string, Port][] = [
  [
    "footage:state",
    {
      kind: "query",
      internal: true,
      async run(ctx, args) {
        validate(args, {});
        return state(ctx);
      },
    },
  ],
  [
    "footage:registry",
    {
      kind: "query",
      internal: true,
      async run(ctx, args) {
        validate(args, { sources: v.array(v.string()) });
        return registry(ctx, args.sources as string[]);
      },
    },
  ],
  [
    "footage:clear",
    {
      kind: "mutation",
      internal: true,
      async run(ctx, args) {
        validate(args, { projects: v.array(plannedArg) });
        return clear(ctx, args.projects as Planned[]);
      },
    },
  ],
  [
    "footageSweep:run",
    {
      kind: "action",
      internal: true,
      async run(ctx, args) {
        validate(args, { scriptShared: scriptSharedArg });
        return run(ctx, args.scriptShared as { scriptId: string; text: string }[]);
      },
    },
  ],
  [
    "footage:sweep",
    {
      kind: "action",
      async run(ctx, args) {
        validate(args, { scriptShared: scriptSharedArg });
        return run(ctx, args.scriptShared as { scriptId: string; text: string }[]);
      },
    },
  ],
];


