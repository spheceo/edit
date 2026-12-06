import type { D1Statement } from "../d1";
import { stringify } from "../cjson";
import type { Port, PortCtx } from "../port-kit";
import { queueCleanup } from "./cleanup";
import { CLEANUP_KIND, clearedMedia, due, footageOf, identities, lastActive, plan, registrySources, type RegistryRow, type SweepProject, type SweepScript } from "./footage-plan";
import { docsOf, guard, retried, v, validate, type Doc } from "./rows";

/**
 * The footage sweep on D1 (convex/footage.ts and footageSweep.ts, Sphe, Nov
 * 15): a project Done on Home and untouched for 30 days has the footage only
 * it uses deleted from R2, to be fetched again from its sources when someone
 * brings it back. Which footage is footage-plan.ts (accounts' footagePlan.ts,
 * copied as it is). The relay runs `footage:sweep` once a day (index.ts),
 * sending what Writer's live scripts hold in their `edit-shared.json`.
 *
 * - `footage:state`, `footage:registry` (internal queries): what the sweep
 *   reads, bodies aside.
 * - `footage:clear` (internal mutation): all or none. Each planned project
 *   must still be as planned (same rev, still due, the same last activity);
 *   then its targets are queued for the relay's cleanup, its sources marked
 *   not ready, and what went recorded on its row. One batch, guarded on each
 *   planned project's row, Later mark and lease as read (their change-log
 *   versions, or their absence), so nothing that changed meanwhile is cleared
 *   on an old plan (the retry plans on what's there now), while a lease
 *   renewed on another project, every few seconds across the team, doesn't
 *   make it plan again.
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

type ProjectDoc = Doc & { projectId: string; name: string; rev: number; body: string; updatedAt: number; openedAt?: number; archived?: unknown; footageCleared?: unknown; summary: unknown };
type LaterDoc = Doc & { key: string; done?: boolean; at: number };
type LockDoc = Doc & { projectId: string; until: number };
type ScriptDoc = Doc & { scriptId: string; title: string; updatedAt: number; deletedAt?: number; handoff?: unknown; files: unknown };

export interface State {
  now: number;
  projects: (Omit<SweepProject, "footage"> & { body: string })[];
  held: [string, string][];
  scripts: (Omit<SweepScript, "refs"> & { refs: string[]; shared: boolean })[];
}

const all = async <T>(ctx: PortCtx, table: string, limit: number) => docsOf<T>(table, (await ctx.db.prepare(`SELECT * FROM "${table}" ORDER BY "_creationTime", rowid LIMIT ?`).bind(limit).all()).results);

/** Convex's `JSON.stringify(row)` of a document: its fields in the order Convex keeps them (`_id`, `_creationTime`, then the rest). */
const textOf = (row: Doc) => JSON.stringify(row);

async function state(ctx: PortCtx): Promise<State> {
  const now = ctx.now();
  const [rows, locks, later] = await Promise.all([all<ProjectDoc>(ctx, "editProjects", 4000), all<LockDoc>(ctx, "editLocks", 4000), all<LaterDoc>(ctx, "editLater", 4000)]);
  const lockOf = new Map(locks.map((lock) => [lock.projectId, lock.until]));
  const doneAt = new Map(later.filter((row) => row.done === true && row.key.startsWith("edit:")).map((row) => [row.key.slice("edit:".length), row.at]));
  const scriptLater = new Map(later.filter((row) => row.key.startsWith("script:")).map((row) => [row.key.slice("script:".length), row]));
  const held = new Map<string, string>();
  const hold = (text: string, who: string) => {
    for (const ref of identities(text)) if (!held.has(ref)) held.set(ref, who);
  };
  const scripts: State["scripts"] = [];
  for (const row of await all<ScriptDoc>(ctx, "writerScripts", 4000)) {
    if (row.deletedAt) continue;
    const mark = scriptLater.get(row.scriptId);
    scripts.push({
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
  for (const row of await all<Doc & { deletedAt?: number }>(ctx, "ideas", 4000)) if (!row.deletedAt) hold(textOf(row), "an idea");
  for (const row of await all<Doc & { deletedAt?: number }>(ctx, "thumbnails", 4000)) if (!row.deletedAt) hold(textOf(row), "a thumbnail");
  for (const row of await all<Doc & { deletedAt?: number }>(ctx, "thumbnailAssets", 4000)) if (!row.deletedAt) hold(textOf(row), "a thumbnail asset");
  for (const row of await all<Doc>(ctx, "editNotes", 8000)) hold(textOf(row), "a note");
  return {
    now,
    projects: rows.map((row) => ({
      projectId: row.projectId,
      name: row.name,
      rev: row.rev,
      updatedAt: row.updatedAt,
      openedAt: row.openedAt ?? null,
      doneAt: doneAt.get(row.projectId) ?? null,
      archived: !!row.archived,
      cleared: !!row.footageCleared,
      lockedUntil: lockOf.get(row.projectId) ?? null,
      body: row.body,
    })),
    held: [...held],
    scripts,
  };
}

async function registry(ctx: PortCtx, sources: string[]): Promise<RegistryRow[]> {
  const out: RegistryRow[] = [];
  for (const source of sources) {
    const row = await ctx.db.prepare('SELECT "source", "originalKey", "proxyKey", "size" FROM "editMedia" WHERE "source" = ? ORDER BY "_creationTime", rowid LIMIT 1').bind(source).first<{ source: string; originalKey: string; proxyKey: string | null; size: number }>();
    if (row) out.push({ source: row.source, originalKey: row.originalKey, proxyKey: row.proxyKey ?? null, size: row.size });
  }
  return out;
}

type Planned = { projectId: string; rev: number; lastActive: number; media: unknown[]; targets: string[]; sources: string[]; freedBytes: number };

const clearedMediaArg = v.object({ id: v.string(), name: v.string(), key: v.string(), size: v.number(), source: v.object({ kind: v.string(), id: v.string(), url: v.optional(v.string()) }) });
const plannedArg = v.object({ projectId: v.string(), rev: v.number(), lastActive: v.number(), media: v.array(clearedMediaArg), targets: v.array(v.string()), sources: v.array(v.string()), freedBytes: v.number() });

/** The first row of `table` where `field` is the value, with its change-log version (null: never written since the log began). */
const firstWithVersion = (table: string, field: string, columns: string) =>
  `SELECT "_id", ${columns}, (SELECT max("seq") FROM "_changes" WHERE "tbl" = '${table}' AND "rowId" = "${table}"."_id") AS "version" FROM "${table}" WHERE "${field}" = ? ORDER BY "_creationTime", rowid LIMIT 1`;

/** The same first row still, unchanged since read: one part of `clear`'s guard (the row, or its absence, as read). */
const sameFirst = (table: string, field: string) => `(SELECT "_id" FROM "${table}" WHERE "${field}" = ? ORDER BY "_creationTime", rowid LIMIT 1) IS ? AND (SELECT max("seq") FROM "_changes" WHERE "tbl" = '${table}' AND "rowId" = ?) IS ?`;

type Versioned = { _id: string; version: number | null };

async function clear(ctx: PortCtx, projects: Planned[]): Promise<{ cleared: number; why?: string }> {
  return retried(async () => {
    const now = ctx.now();
    const rows: ProjectDoc[] = [];
    // What each planned project was judged on: its row, its Later mark and its lease, each as read (or absent).
    const judged: D1Statement[] = [];
    for (const planned of projects) {
      const found = await ctx.db.prepare(firstWithVersion("editProjects", "projectId", "*")).bind(planned.projectId).first<Record<string, unknown> & Versioned>();
      const [row] = found === null ? [] : docsOf<ProjectDoc>("editProjects", [found]);
      if (!row || row.rev !== planned.rev) return { cleared: 0, why: `${planned.projectId} changed since` };
      const later = await ctx.db.prepare(firstWithVersion("editLater", "key", '"done", "at"')).bind(`edit:${planned.projectId}`).first<Versioned & { done: number | null; at: number }>();
      const lock = await ctx.db.prepare(firstWithVersion("editLocks", "projectId", '"until"')).bind(planned.projectId).first<Versioned & { until: number }>();
      const project: SweepProject = {
        projectId: row.projectId,
        name: row.name,
        rev: row.rev,
        updatedAt: row.updatedAt,
        openedAt: row.openedAt ?? null,
        doneAt: later?.done === 1 ? later.at : null,
        archived: !!row.archived,
        cleared: !!row.footageCleared,
        lockedUntil: lock?.until ?? null,
        footage: { media: [], refs: new Set<string>() },
      };
      if (!due(project, now) || lastActive(project) !== planned.lastActive) return { cleared: 0, why: `${planned.projectId} is no longer due` };
      rows.push(row);
      // One guard a project (D1 binds at most 100 values a statement): a change to any of these makes it plan again,
      // as Convex's OCC would; a lease renewed on another project, or another mark set, doesn't.
      judged.push(
        guard(
          ctx.db,
          [sameFirst("editProjects", "projectId"), sameFirst("editLater", "key"), sameFirst("editLocks", "projectId")].join(" AND "),
          ...[planned.projectId, found!._id, found!._id, found!.version],
          ...[`edit:${planned.projectId}`, later?._id ?? null, later?._id ?? null, later?.version ?? null],
          ...[planned.projectId, lock?._id ?? null, lock?._id ?? null, lock?.version ?? null],
        ),
      );
    }
    const writes: D1Statement[] = [];
    for (const target of new Set(projects.flatMap((one) => one.targets))) writes.push(await queueCleanup(ctx, CLEANUP_KIND, target));
    for (const source of new Set(projects.flatMap((one) => one.sources))) {
      writes.push(ctx.db.prepare('UPDATE "editMedia" SET "originalReady" = 0, "proxyReady" = 0, "updatedAt" = ? WHERE "_id" = (SELECT "_id" FROM "editMedia" WHERE "source" = ? ORDER BY "_creationTime", rowid LIMIT 1)').bind(now, source));
    }
    for (const [at, planned] of projects.entries()) {
      writes.push(ctx.db.prepare('UPDATE "editProjects" SET "footageCleared" = ? WHERE "_id" = ?').bind(stringify({ at: now, media: planned.media, targets: planned.targets, freedBytes: planned.freedBytes }), rows[at]!._id));
    }
    // Nothing planned: nothing to write (Convex's loops run over nothing).
    if (judged.length === 0 && writes.length === 0) return { cleared: 0 };
    await ctx.db.batch([...judged, ...writes]);
    return { cleared: rows.length };
  });
}

/** The sweep's work (convex/footageSweep.ts `run`): every body read, the plan made, cleared when it may be; the report. */
async function run(ctx: PortCtx, writerShared: { scriptId: string; text: string }[]): Promise<unknown> {
  const files = ctx.files;
  if (files === undefined) throw new Error("The footage sweep reads project bodies from R2, which this relay can't reach.");
  const found = await state(ctx);
  const shared = new Map<string, string[]>();
  for (const { scriptId, text } of writerShared) shared.set(scriptId, [...(shared.get(scriptId) ?? []), ...identities(text)]);
  const scripts: SweepScript[] = found.scripts.map(({ shared: _shared, refs, ...script }) => ({ ...script, refs: new Set([...refs, ...(shared.get(script.scriptId) ?? [])]) }));
  const unseen = found.scripts.filter((script) => script.shared && !shared.has(script.scriptId));
  const projects: SweepProject[] = [];
  for (const { body, ...row } of found.projects) {
    let footage = null;
    try {
      const stored = await ctx.db.prepare('SELECT "key" FROM "_storage" WHERE "_id" = ?').bind(body).first<{ key: string | null }>();
      footage = footageOf((stored?.key ? await files.text(stored.key) : null) ?? "");
    } catch {
      footage = null;
    }
    projects.push({ ...row, footage });
  }
  const sources = registrySources(projects, found.now);
  const rows: RegistryRow[] = [];
  for (let at = 0; at < sources.length; at += BATCH) rows.push(...(await registry(ctx, sources.slice(at, at + BATCH))));
  const planned = plan({ now: found.now, projects, scripts, held: new Map(found.held), registry: new Map(rows.map((row) => [row.source, row])) });
  const clearing = SWEEP.clear && unseen.length === 0;
  // A source shared by projects cleared together counts once.
  const sum = (kinds: (kind: string) => boolean) => {
    const counted = new Map<string, number>();
    for (const one of planned) for (const unit of one.units) if (kinds(unit.kind)) counted.set(unit.base, unit.bytes);
    return [...counted.values()].reduce((total, bytes) => total + bytes, 0);
  };
  const clearingNow = planned.filter((one) => one.units.length > 0);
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
        )
      : { cleared: 0 };
  return {
    dryRun: !clearing,
    ...(unseen.length > 0 ? { writerUnseen: unseen.length } : {}),
    ...(done.why !== undefined ? { notCleared: done.why } : {}),
    projects: planned.filter((one) => one.units.length > 0).length,
    cleared: done.cleared,
    bytes: sum(() => true),
    refetchableBytes: sum((kind) => kind !== "local"),
    localBytes: sum((kind) => kind === "local"),
    biggest: planned
      .map((one) => ({ name: one.name, bytes: one.units.reduce((bytes, unit) => bytes + unit.bytes, 0) }))
      .filter((one) => one.bytes > 0)
      .sort((a, b) => b.bytes - a.bytes)
      .slice(0, 10),
  };
}

const writerSharedArg = v.array(v.object({ scriptId: v.string(), text: v.string() }));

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
        validate(args, { writerShared: writerSharedArg });
        return run(ctx, args.writerShared as { scriptId: string; text: string }[]);
      },
    },
  ],
  [
    "footage:sweep",
    {
      kind: "action",
      async run(ctx, args) {
        validate(args, { writerShared: writerSharedArg });
        return run(ctx, args.writerShared as { scriptId: string; text: string }[]);
      },
    },
  ],
];


