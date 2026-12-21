import { forbidden, mayWork, mayWriteScript, PROJECT_UNAVAILABLE, SCRIPT_UNAVAILABLE, shapeOf, type PortCaller } from "../access";
import { SCRIPTS_TABLE, SCRIPT_LOCK_PREFIX } from "../../script_names";
import { attach, ORPHAN_MS, ownedElsewhere, sweepPage, SWEEP_PAGE, uploadRefusal, type StoredBody } from "../bodies";
import { stringify } from "../cjson";
import { creatorArg, keptCreator, shownCreator, type Creator } from "../creator";
import type { D1, D1Statement } from "../d1";
import { optimistic, still, unless } from "../occ";
import { anyArg, arg, ArgsError, callerOf, fail, idArg, newRowId, only, type Port, type PortCtx } from "../port-kit";

/**
 * Edit's cloud projects, their leases and their bodies on D1 (accounts'
 * convex/edit.ts, "projects"; D1_REWRITE.md, "Each write's real contract"
 * and "Project bodies"): every function Edit's sync calls, with Convex's
 * arguments, answers, typed refusals (`locked`, `conflict`, `missing_body`,
 * `invalid`, `forbidden`) and checks in Convex's order, each proved against
 * Convex by the scenarios (scripts/d1/scenarios/projects-*.ts).
 *
 * - A project is keyed by its public `projectId`; its lease (`editLocks`) by
 *   the same. Creating and updating are separate statements, as in Convex
 *   (`insert` and `patch`): a first commit inserts, a later one updates.
 * - `acquireLock`: refused while another holder's lease is live, unless
 *   `force`; the same holder may take it again; a fresh token every time; a
 *   lease whose `until` is now has run out. A lease is never a visit, even
 *   when acquired (sync and maintenance take leases, too).
 * - `renewLock` extends a lease whose token matches, run out or not, until a
 *   successor takes it; `releaseLock` deletes only the matching token's.
 * - `commitProject`: an existing project needs a live lease with the matching
 *   token; a first commit (base 0) needs none while nobody holds a live one.
 *   The body (bodies.ts) is attached in the commit's batch; the one it
 *   replaces loses its row there, as Convex deleted the file.
 * - `deleteProject`: refused over someone else's live lease; its lock goes
 *   either way; who started it or an admin only.
 * - Reads (`listProjects`, `getProject`) give Convex's card; `getProject`'s
 *   `bodyUrl` is a presigned GET of the body (bodies.ts), never the generic
 *   R2 routes.
 *
 * Each write reads, decides as Convex's handler does, and writes in one batch
 * guarded on what it read (occ.ts): a lost race runs it again, never half.
 */

/** How long a lease lasts without a heartbeat. */
export const LEASE_MS = 2 * 60_000;
const SUMMARY_LIMIT = 64 * 1024;
const LIST_LIMIT = 500;
/** The footage sweep's deletions (accounts' footagePlan.ts `CLEANUP_KIND`). */
const FOOTAGE_CLEANUP = "edit-footage";

type ProjectRow = {
  _id: string;
  _creationTime: number;
  projectId: string;
  name: string;
  rev: number;
  body: string;
  bodySize: number;
  updatedAt: number;
  updatedBy: string;
  summary: string;
  archived: string | null;
  restore: string | null;
  createdBy: string | null;
  measuredOpen: number | null;
  footageCleared: string | null;
};
type LockRow = { _id: string; projectId: string; holder: string; token: string; until: number };

// Expose only measured visits on cards. The old openedAt column on the
// project row is a lease timestamp, retained for legacy cleanup alone.
const MEASURED_OPEN = `(SELECT nullif("openedAt", 0) FROM "_activity" WHERE "key" = 'edit:' || "editProjects"."projectId") AS "measuredOpen"`;
const PROJECT = 'SELECT * FROM "editProjects" WHERE "projectId" = ? ORDER BY "_creationTime" LIMIT 1';
const LOCK = 'SELECT * FROM "editLocks" WHERE "projectId" = ? ORDER BY "_creationTime" LIMIT 1';
/** What a decision about a project rests on: which row, at which rev (a commit moves it; nothing else changes its summary or body). */
const PROJECT_SEEN = `SELECT "_id" || '/' || "rev" FROM "editProjects" WHERE "projectId" = ? ORDER BY "_creationTime" LIMIT 1`;
/** And about a lease: which row, whose token, until when. */
const LOCK_SEEN = `SELECT "_id" || '/' || "token" || '/' || "until" FROM "editLocks" WHERE "projectId" = ? ORDER BY "_creationTime" LIMIT 1`;

const json = <T>(text: string | null): T | undefined => (text === null ? undefined : (JSON.parse(text) as T));

/** A project and its lease (and `also`'s rows) as one consistent read, with what the write's guard compares. */
async function read(db: D1, projectId: string, caller?: PortCaller, also: D1Statement[] = []): Promise<{ row: ProjectRow | null; lock: LockRow | null; guard: [string, ...unknown[]][]; also: Record<string, unknown>[][] }> {
  // Scripts use the same leases as edits. A forced lock must check its script even though no edit has that id.
  const scriptId = caller && !caller.admin && projectId.startsWith(SCRIPT_LOCK_PREFIX) ? projectId.slice(SCRIPT_LOCK_PREFIX.length) : null;
  const script = `SELECT "summary", "createdBy", "_id" || '/' || "rev" AS version FROM "${SCRIPTS_TABLE}" WHERE "scriptId" = ? LIMIT 1`;
  const [project, lock, seen, ...rest] = await db.batch([
    db.prepare(PROJECT.replace("*", `*, ${MEASURED_OPEN}`)).bind(projectId),
    db.prepare(LOCK).bind(projectId),
    db.prepare(`SELECT (${PROJECT_SEEN}) AS "project", (${LOCK_SEEN}) AS "lock"`).bind(projectId, projectId),
    ...also,
    ...(scriptId ? [db.prepare(script).bind(scriptId)] : []),
  ]);
  const fingerprint = (seen?.results[0] ?? { project: null, lock: null }) as { project: string | null; lock: string | null };
  const guard = [still(PROJECT_SEEN, [projectId], fingerprint.project), still(LOCK_SEEN, [projectId], fingerprint.lock)];
  if (scriptId && caller) {
    const row = rest.pop()?.results[0] as { summary: string | null; createdBy: string | null; version: string } | undefined;
    if (row && !mayWriteScript(caller, json(row.summary) ?? {}, json(row.createdBy))) throw forbidden(SCRIPT_UNAVAILABLE);
    guard.push(still(`SELECT version FROM (${script})`, [scriptId], row?.version ?? null));
  }
  return {
    row: (project?.results[0] as ProjectRow | undefined) ?? null,
    lock: (lock?.results[0] as LockRow | undefined) ?? null,
    guard,
    also: rest.map((result) => result.results),
  };
}

/** Who holds the lease, as stored: callers compare `until` with their own clock. */
const lease = (lock: LockRow | null) => (lock ? { holder: lock.holder, until: lock.until } : null);
const live = (lock: LockRow | null, now: number): lock is LockRow => !!lock && lock.until > now;

/** A project as every list and read shows it (Convex's `card`), without its body. */
function card(row: ProjectRow, lock: LockRow | null) {
  const footageCleared = json<{ at: number; media: unknown }>(row.footageCleared);
  return {
    projectId: row.projectId,
    name: row.name,
    rev: row.rev,
    bodySize: row.bodySize,
    updatedAt: row.updatedAt,
    updatedBy: row.updatedBy,
    summary: JSON.parse(row.summary) as unknown,
    lock: lease(lock),
    archived: json(row.archived) ?? null,
    restore: json(row.restore) ?? null,
    createdBy: shownCreator(json<Creator>(row.createdBy)),
    footageCleared: footageCleared ? { at: footageCleared.at, media: footageCleared.media } : null,
    openedAt: row.measuredOpen ?? null,
  };
}

/** Convex's `label`: a projectId or holder of 1 to 200 characters, not all space. */
function label(value: string, what: string): string {
  if (!value.trim() || value.length > 200) throw fail("invalid", `${what} must be 1 to 200 characters.`);
  return value;
}

/** Convex's `needProject` on the row as read: a project outside the caller's kinds is refused; one not in the cloud is anyone's. */
function needRow(caller: PortCaller | undefined, row: ProjectRow | null): void {
  if (caller && !caller.admin && row !== null && !mayWork(caller, shapeOf(JSON.parse(row.summary)), json(row.createdBy))) throw forbidden(PROJECT_UNAVAILABLE);
}

/** Convex's `newToken`: 24 random bytes as hex. */
const newToken = (ctx: PortCtx) => Array.from(ctx.random(24), (byte) => byte.toString(16).padStart(2, "0")).join("");

// ---------------------------------------------------------------- reads

/** A project's card by its public id, with no access check (the relay's own checks: backend/index.ts). Null: not in the cloud. */
export async function projectCard(db: D1, projectId: string): Promise<Record<string, unknown> | null> {
  const { row, lock } = await read(db, projectId);
  return row === null ? null : card(row, lock);
}

/**
 * Every project's card, newest first, at most `LIST_LIMIT`, the caller's kinds only (none: all). One statement: the
 * newest projects selected once, each with its first lease (`LOCK`'s: its project's oldest editLocks row).
 */
export async function projectCards(db: D1, caller?: PortCaller): Promise<Record<string, unknown>[]> {
  const order = (table: string) => `"${table}"."updatedAt" DESC, "${table}"."_creationTime" DESC, "${table}"."_id" DESC`;
  const newest = `SELECT *, ${MEASURED_OPEN} FROM "editProjects" ORDER BY ${order("editProjects")} LIMIT ${LIST_LIMIT}`;
  const leases = LOCK_COLUMNS.map((name) => `"l"."${name}" AS "lock.${name}"`).join(", ");
  const first = 'SELECT rowid FROM "editLocks" WHERE "projectId" = "p"."projectId" ORDER BY "_creationTime" LIMIT 1';
  const found = await db.prepare(`SELECT "p".*, ${leases} FROM (${newest}) AS "p" LEFT JOIN "editLocks" AS "l" ON "l".rowid = (${first}) ORDER BY ${order("p")}`).all<Record<string, unknown>>();
  const cards: Record<string, unknown>[] = [];
  for (const joined of found.results) {
    const row: Record<string, unknown> = {};
    const lock: Record<string, unknown> = {};
    for (const [name, value] of Object.entries(joined)) {
      if (name.startsWith("lock.")) lock[name.slice("lock.".length)] = value;
      else row[name] = value;
    }
    const project = row as ProjectRow;
    if (caller && !mayWork(caller, shapeOf(JSON.parse(project.summary)), json(project.createdBy))) continue;
    cards.push(card(project, lock._id === null ? null : (lock as LockRow)));
  }
  return cards;
}
const LOCK_COLUMNS: (keyof LockRow)[] = ["_id", "projectId", "holder", "token", "until"];

const listProjects: Port = {
  kind: "query",
  async run(ctx, args) {
    only(args, ["caller"]);
    return projectCards(ctx.db, callerOf(args));
  },
};

const getProject: Port = {
  kind: "query",
  async run(ctx, args) {
    only(args, ["projectId", "caller"]);
    const projectId = arg(args, "projectId", "string");
    const caller = callerOf(args);
    const { row, lock, also } = await read(ctx.db, projectId, caller, [ctx.db.prepare(`SELECT "key" FROM "_storage" WHERE "_id" = (${PROJECT.replace("*", '"body"')})`).bind(projectId)]);
    if (!row) return null;
    needRow(caller, row);
    const body = (also[0]?.[0] as { key: string } | undefined) ?? null;
    return { ...card(row, lock), bodyUrl: body === null || ctx.bodies === undefined ? null : await ctx.bodies.url(body.key) };
  },
};

// ---------------------------------------------------------------- leases

const acquireLock: Port = {
  kind: "mutation",
  async run(ctx, args) {
    only(args, ["projectId", "holder", "force", "caller"]);
    const given = { projectId: arg(args, "projectId", "string"), holder: arg(args, "holder", "string"), force: arg(args, "force", "boolean", true) };
    const caller = callerOf(args);
    const projectId = label(given.projectId, "projectId");
    const holder = label(given.holder, "holder");
    return optimistic(async () => {
      const now = ctx.now();
      const { row, lock, guard } = await read(ctx.db, projectId, caller);
      needRow(caller, row);
      if (live(lock, now) && lock.holder !== holder && !given.force) {
        return { acquired: false as const, heldBy: lock.holder, until: lock.until };
      }
      const token = newToken(ctx);
      const until = now + LEASE_MS;
      const take = lock
        ? ctx.db.prepare('UPDATE "editLocks" SET "holder" = ?, "token" = ?, "until" = ? WHERE "_id" = ?').bind(holder, token, until, lock._id)
        : ctx.db.prepare('INSERT INTO "editLocks" ("_id", "_creationTime", "projectId", "holder", "token", "until") VALUES (?, ?, ?, ?, ?, ?)').bind(await newRowId(ctx, "editLocks"), now, projectId, holder, token, until);
      await ctx.db.batch([unless(ctx.db, guard), take]);
      return { acquired: true as const, token, until };
    });
  },
};

const renewLock: Port = {
  kind: "mutation",
  async run(ctx, args) {
    only(args, ["projectId", "lockToken", "caller"]);
    const projectId = arg(args, "projectId", "string");
    const lockToken = arg(args, "lockToken", "string");
    const caller = callerOf(args);
    return optimistic(async () => {
      const { row, lock, guard } = await read(ctx.db, projectId, caller);
      needRow(caller, row);
      if (!lock || lock.token !== lockToken) return { renewed: false as const, heldBy: lock?.holder ?? null, until: lock?.until ?? null };
      const until = ctx.now() + LEASE_MS;
      await ctx.db.batch([unless(ctx.db, guard), ctx.db.prepare('UPDATE "editLocks" SET "until" = ? WHERE "_id" = ?').bind(until, lock._id)]);
      return { renewed: true as const, until };
    });
  },
};

const releaseLock: Port = {
  kind: "mutation",
  async run(ctx, args) {
    only(args, ["projectId", "lockToken", "caller"]);
    const projectId = arg(args, "projectId", "string");
    const lockToken = arg(args, "lockToken", "string");
    const caller = callerOf(args);
    return optimistic(async () => {
      const { row, lock, guard } = await read(ctx.db, projectId, caller);
      needRow(caller, row);
      if (!lock || lock.token !== lockToken) return { released: false };
      await ctx.db.batch([unless(ctx.db, guard), ctx.db.prepare('DELETE FROM "editLocks" WHERE "_id" = ?').bind(lock._id)]);
      return { released: true };
    });
  },
};

// ---------------------------------------------------------------- saving

/** The body's row as read, with what the commit's guard compares: which project has it, and which project's row names it. */
const BODY_SEEN = `SELECT coalesce("projectId", '-') FROM "_storage" WHERE "_id" = ?`;
const OWNER_SEEN = 'SELECT "projectId" FROM "editProjects" WHERE "body" = ? ORDER BY "_creationTime" LIMIT 1';

const commitProject: Port = {
  kind: "mutation",
  async run(ctx, args) {
    only(args, ["projectId", "baseRev", "storageId", "bodySize", "name", "summary", "holder", "lockToken", "actor", "caller"]);
    const given = {
      projectId: arg(args, "projectId", "string"),
      baseRev: arg(args, "baseRev", "number"),
      storageId: await idArg(ctx, args, "storageId", "_storage"),
      bodySize: arg(args, "bodySize", "number", true),
      name: arg(args, "name", "string"),
      summary: anyArg(args, "summary"),
      holder: arg(args, "holder", "string"),
      lockToken: arg(args, "lockToken", "string", true),
      actor: creatorArg(args, "actor"),
    };
    const caller = callerOf(args);
    const projectId = label(given.projectId, "projectId");
    const holder = label(given.holder, "holder");
    return optimistic(async () => {
      const now = ctx.now();
      const { row, lock, guard, also } = await read(ctx.db, projectId, caller, [
        ctx.db.prepare('SELECT "_id", "_creationTime", "sha256", "size", "contentType", "key", "uploadedBy", "projectId" FROM "_storage" WHERE "_id" = ?').bind(given.storageId),
        ctx.db.prepare(`SELECT (${BODY_SEEN}) AS "body", (${OWNER_SEEN}) AS "owner"`).bind(given.storageId, given.storageId),
      ]);
      const body = (also[0]?.[0] as StoredBody | undefined) ?? null;
      const { body: bodySeen, owner } = (also[1]?.[0] ?? { body: null, owner: null }) as { body: string | null; owner: string | null };
      // Neither over another kind's project, nor as one of a kind not the caller's.
      needRow(caller, row);
      if (caller && !mayWork(caller, shapeOf(given.summary), row ? json(row.createdBy) : given.actor)) throw forbidden(PROJECT_UNAVAILABLE);
      if (JSON.stringify(given.summary ?? null).length > SUMMARY_LIMIT) throw fail("invalid", "The summary is too large.");
      const refused = uploadRefusal(body, { projectId, sub: caller?.sub ?? "", now });
      if (refused !== null) throw refused;
      const mine = live(lock, now) && lock.token === given.lockToken;
      if (row ? !mine : live(lock, now) && !mine) {
        throw fail("locked", live(lock, now) ? `${lock.holder} is editing this project.` : "Take the project's lock before saving.", { heldBy: live(lock, now) ? lock.holder : null, until: lock?.until ?? null });
      }
      if ((owner !== null && owner !== projectId) || ownedElsewhere(body!, projectId)) throw fail("invalid", "That upload already belongs to another project.");
      const rev = row?.rev ?? 0;
      if (given.baseRev !== rev) throw fail("conflict", `This project was saved elsewhere since rev ${given.baseRev}; it is now at rev ${rev}.`, { rev });
      const fields = { name: given.name.slice(0, 500), rev: rev + 1, body: given.storageId, bodySize: body!.size, updatedAt: now, updatedBy: holder, summary: stringify(given.summary ?? null) };
      const writes: D1Statement[] = [unless(ctx.db, [...guard, still(BODY_SEEN, [given.storageId], bodySeen), still(OWNER_SEEN, [given.storageId], owner)])];
      if (row) {
        writes.push(ctx.db.prepare('UPDATE "editProjects" SET "name" = ?, "rev" = ?, "body" = ?, "bodySize" = ?, "updatedAt" = ?, "updatedBy" = ?, "summary" = ? WHERE "_id" = ?').bind(fields.name, fields.rev, fields.body, fields.bodySize, fields.updatedAt, fields.updatedBy, fields.summary, row._id));
      } else {
        const createdBy = given.actor ? stringify(keptCreator(given.actor)) : null;
        writes.push(
          ctx.db
            .prepare('INSERT INTO "editProjects" ("_id", "_creationTime", "projectId", "name", "rev", "body", "bodySize", "updatedAt", "updatedBy", "summary", "createdBy") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)')
            .bind(await newRowId(ctx, "editProjects"), now, projectId, fields.name, fields.rev, fields.body, fields.bodySize, fields.updatedAt, fields.updatedBy, fields.summary, createdBy),
        );
      }
      writes.push(attach(ctx.db, given.storageId, projectId, now));
      // The body it replaces goes, as Convex deleted the file (its bytes stay on R2 for the way back: bodies.ts).
      if (row && row.body !== given.storageId) writes.push(ctx.db.prepare('DELETE FROM "_storage" WHERE "_id" = ?').bind(row.body));
      await ctx.db.batch(writes);
      return { rev: fields.rev };
    });
  },
};

const deleteProject: Port = {
  kind: "mutation",
  async run(ctx, args) {
    only(args, ["projectId", "lockToken", "caller"]);
    const projectId = arg(args, "projectId", "string");
    const lockToken = arg(args, "lockToken", "string", true);
    const caller = callerOf(args);
    return optimistic(async () => {
      const now = ctx.now();
      const { row, lock, guard } = await read(ctx.db, projectId, caller);
      // Only who started it, or an admin, deletes a project of the caller's kinds.
      if (caller && row && !caller.admin) {
        needRow(caller, row);
        if (json<Creator>(row.createdBy)?.sub !== caller.sub) throw forbidden("Only who started this project, or an admin, can delete it.");
      }
      if (live(lock, now) && lock.token !== lockToken) throw fail("locked", `${lock.holder} is editing this project.`, { heldBy: lock.holder, until: lock.until });
      const writes: D1Statement[] = [unless(ctx.db, guard)];
      if (lock) writes.push(ctx.db.prepare('DELETE FROM "editLocks" WHERE "_id" = ?').bind(lock._id));
      if (row) writes.push(ctx.db.prepare('DELETE FROM "editProjects" WHERE "_id" = ?').bind(row._id), ctx.db.prepare('DELETE FROM "_storage" WHERE "_id" = ?').bind(row.body));
      if (writes.length > 1) await ctx.db.batch(writes);
      return { deleted: !!row };
    });
  },
};

/** And whether the footage sweep has cleared it since (it doesn't move the rev). */
const CLEARED_SEEN = `SELECT coalesce("footageCleared", '') FROM "editProjects" WHERE "projectId" = ? ORDER BY "_creationTime" LIMIT 1`;

const clearRestore: Port = {
  kind: "mutation",
  async run(ctx, args) {
    only(args, ["projectId", "caller"]);
    const projectId = arg(args, "projectId", "string");
    const caller = callerOf(args);
    return optimistic(async () => {
      const { row, guard } = await read(ctx.db, projectId, caller);
      needRow(caller, row);
      if (!row) return { cleared: false };
      const cleared = json<{ targets: string[] }>(row.footageCleared);
      const writes: D1Statement[] = [unless(ctx.db, [...guard, still(CLEARED_SEEN, [projectId], row.footageCleared ?? "")])];
      // Its footage is back: the sweep's deletions still waiting are dropped (footage.ts `keepFootage`).
      if (cleared) writes.push(ctx.db.prepare('DELETE FROM "cleanup" WHERE "kind" = ? AND "target" IN (SELECT "value" FROM json_each(?))').bind(FOOTAGE_CLEANUP, JSON.stringify(cleared.targets)));
      writes.push(ctx.db.prepare('UPDATE "editProjects" SET "restore" = NULL, "archived" = NULL, "footageCleared" = NULL WHERE "_id" = ?').bind(row._id));
      await ctx.db.batch(writes);
      return { cleared: true };
    });
  },
};

// ---------------------------------------------------------------- the sweep

/**
 * `edit:sweepUploads` (internal: Convex's daily cron, the relay's on D1,
 * bodies.ts `sweepBodies`): one page of uploads no project kept, removed;
 * the next page set off as Convex schedules it.
 */
const sweepUploads: Port = {
  kind: "mutation",
  internal: true,
  async run(ctx, args) {
    only(args, ["cutoff", "paginationOpts"]);
    const cutoff = arg(args, "cutoff", "number", true) ?? ctx.now() - ORPHAN_MS;
    const opts = args.paginationOpts as { numItems?: unknown; cursor?: unknown } | undefined;
    if (opts !== undefined && (typeof opts !== "object" || opts === null || typeof opts.numItems !== "number" || (opts.cursor !== null && typeof opts.cursor !== "string"))) throw new ArgsError("Value does not match validator. Path: .paginationOpts");
    // Convex's `paginationOptsValidator` takes these and no other.
    if (opts !== undefined) only(opts as Record<string, unknown>, ["numItems", "cursor", "endCursor", "id", "maximumRowsRead", "maximumBytesRead"]);
    // The bytes go through the bodies' store, or the stored files' (the relay's own jobs have only that).
    const store = ctx.bodies?.store ?? ctx.files;
    if (store === undefined) throw new Error("The sweep needs the bodies' store.");
    const page = await sweepPage(ctx.db, store, { cutoff, numItems: (opts?.numItems as number | undefined) ?? SWEEP_PAGE, cursor: (opts?.cursor as string | null | undefined) ?? null });
    if (!page.isDone) ctx.effects?.push({ name: "edit:sweepUploads", args: { cutoff, paginationOpts: { numItems: SWEEP_PAGE, cursor: page.continueCursor } } });
    return { removed: page.removed };
  },
};

export const projectPorts: [string, Port][] = [
  ["edit:listProjects", listProjects],
  ["edit:getProject", getProject],
  ["edit:acquireLock", acquireLock],
  ["edit:renewLock", renewLock],
  ["edit:releaseLock", releaseLock],
  ["edit:commitProject", commitProject],
  ["edit:deleteProject", deleteProject],
  ["edit:clearRestore", clearRestore],
  ["edit:sweepUploads", sweepUploads],
];
