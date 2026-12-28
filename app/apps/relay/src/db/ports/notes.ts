import { needProject } from "../access";
import { decode } from "../ids";
import { fail, newRowId, type Port, type PortCtx } from "../port-kit";
import { creatorFields, keptCreator, shownCreator, type Creator } from "../creator";
import { callerArg, v } from "../validate";
import { docOf, docsOf, guard, insertDoc, retried, setOf, rowPort, type Doc } from "./rows";

/**
 * An edit's notes on D1 (convex/edit.ts, "Notes"): `edit:listNotes`,
 * `edit:addNote`, `edit:editNote`, `edit:removeNote`, `edit:sendNotes`,
 * `edit:resolveNote`. Left in Edit at the playhead, queued, sent to the agent,
 * then done, left, or queued again.
 *
 * - A note's id is its Convex `_id`, public (Edit holds it): a new one is a
 *   Convex id of `editNotes` (`newRowId`), and one named is found as Convex's
 *   `normalizeId` would (`noteOn`: an id of another table, or of another
 *   project's note, is "No note … on this project").
 * - Every check in Convex's order: the project id, then who may work on it,
 *   then the note, then its fields one by one (the first bad one is the one
 *   named).
 * - A change is planned on the note as read and guarded on it (`retried`): a
 *   note sent while someone edits its words isn't edited (the retry says
 *   it's no longer queued); one removed meanwhile is "No note".
 * - `sendNotes` is one statement: every queued note of the project (of its
 *   first 2000, oldest first, as Convex reads them) sent at once.
 *
 * Scenarios: scripts/d1/scenarios/notes.ts.
 */

const NOTE_LIMIT = 500;
const PROJECT_ID = /^[A-Za-z0-9_-]{1,120}$/;

type Box = { x: number; y: number; w: number; h: number };
type NoteDoc = Doc & {
  projectId: string;
  text: string;
  frame: number;
  endFrame?: number;
  fps: number;
  clipId?: string;
  source?: string;
  sourceMs?: number;
  box?: Box;
  status: "queued" | "sent" | "done" | "left";
  fix?: { summary: string; clips: string[]; ranges: number[][] };
  reason?: string;
  at: number;
  updatedAt: number;
  by: Creator;
};

function bounded(value: string, what: string, most: number): string {
  const trimmed = value.trim();
  if (!trimmed || trimmed.length > most) throw fail("invalid", `${what} must be 1 to ${most} characters.`);
  return trimmed;
}

function projectIdOf(value: string): string {
  if (!PROJECT_ID.test(value)) throw fail("invalid", "projectId must be a project's id.");
  return value;
}

function frameOf(value: number, what: string): number {
  if (!Number.isFinite(value) || value < 0 || value > 1e9) throw fail("invalid", `${what} must be a frame.`);
  return Math.round(value);
}

const fraction = (value: number) => Number.isFinite(value) && value >= 0 && value <= 1;

const shownNote = (row: NoteDoc) => ({
  id: row._id,
  projectId: row.projectId,
  text: row.text,
  frame: row.frame,
  endFrame: row.endFrame ?? null,
  fps: row.fps,
  clipId: row.clipId ?? null,
  source: row.source ?? null,
  sourceMs: row.sourceMs ?? null,
  box: row.box ?? null,
  status: row.status,
  fix: row.fix ?? null,
  reason: row.reason ?? null,
  at: row.at,
  updatedAt: row.updatedAt,
  by: shownCreator(row.by),
});

/** Whether `id` is a Convex id of `table` here (Convex's `normalizeId`). */
export async function isIdOf(ctx: PortCtx, table: string, id: string): Promise<boolean> {
  const decoded = decode(id);
  if (decoded === null) return false;
  const row = await ctx.db.prepare('SELECT "number" FROM "_tables" WHERE "name" = ?').bind(table).first<{ number: number }>();
  return row !== null && row.number === decoded.table;
}

/** A note as read, with its version (its newest change-log entry): what a change to it is guarded on. */
type Read = NoteDoc & { version: number | null };

async function noteOn(ctx: PortCtx, projectId: string, given: string): Promise<Read> {
  const row = (await isIdOf(ctx, "editNotes", given)) ? await ctx.db.prepare(`SELECT *, ${ROW_VERSION} AS "version" FROM "editNotes" WHERE "_id" = ?`).bind(given).first<Record<string, unknown> & { version: number | null }>() : null;
  const note = row === null ? null : docOf<NoteDoc>("editNotes", row);
  if (row === null || !note || note.projectId !== projectId) throw fail("invalid", `No note ${given} on this project.`);
  return { ...note, version: row.version };
}

const ROW_VERSION = `(SELECT max("seq") FROM "_changes" WHERE "tbl" = 'editNotes' AND "rowId" = "editNotes"."_id")`;

/** The note still there and as read: the guard of a change to it. */
const unchanged = (ctx: PortCtx, note: Read) => guard(ctx.db, `EXISTS (SELECT 1 FROM "editNotes" WHERE "_id" = ? AND ${ROW_VERSION} IS ?)`, note._id, note.version);

const listNotes = rowPort("query", { projectId: v.string(), caller: callerArg }, async (ctx, args) => {
  const projectId = projectIdOf(args.projectId);
  await needProject(ctx.db, args.caller, projectId);
  const rows = await ctx.db.prepare('SELECT * FROM "editNotes" WHERE "projectId" = ? ORDER BY "at" DESC, "_creationTime" DESC, rowid DESC LIMIT ?').bind(projectId, NOTE_LIMIT).all();
  return docsOf<NoteDoc>("editNotes", rows.results).reverse().map(shownNote);
});

const boxArg = v.object({ x: v.number(), y: v.number(), w: v.number(), h: v.number() });

const addNote = rowPort("mutation", {
  projectId: v.string(),
  text: v.string(),
  frame: v.number(),
  endFrame: v.optional(v.number()),
  fps: v.number(),
  clipId: v.optional(v.string()),
  source: v.optional(v.string()),
  sourceMs: v.optional(v.number()),
  box: v.optional(boxArg),
  actor: v.optional(creatorFields),
  caller: callerArg,
}, async (ctx, args) => {
  const projectId = projectIdOf(args.projectId);
  await needProject(ctx.db, args.caller, projectId);
  const frame = frameOf(args.frame, "frame");
  const endFrame = args.endFrame === undefined ? undefined : frameOf(args.endFrame, "endFrame");
  if (endFrame !== undefined && endFrame <= frame) throw fail("invalid", "endFrame must be after frame.");
  if (!Number.isFinite(args.fps) || args.fps <= 0 || args.fps > 1000) throw fail("invalid", "fps must be a frame rate.");
  const { box } = args;
  if (box && !(fraction(box.x) && fraction(box.y) && fraction(box.w) && fraction(box.h) && box.w > 0 && box.h > 0 && box.x + box.w <= 1.0001 && box.y + box.h <= 1.0001)) throw fail("invalid", "box must be fractions of the frame.");
  const now = ctx.now();
  // In Convex's order: the text is checked before the clip.
  const text = bounded(args.text, "text", 4000);
  const clipId = args.clipId?.trim() ? bounded(args.clipId, "clipId", 200) : undefined;
  const note: NoteDoc = {
    _id: await newRowId(ctx, "editNotes"),
    _creationTime: now,
    projectId,
    text,
    frame,
    ...(endFrame !== undefined ? { endFrame } : {}),
    fps: args.fps,
    ...(clipId !== undefined ? { clipId } : {}),
    ...(args.source?.trim() ? { source: args.source.trim().slice(0, 300) } : {}),
    ...(args.sourceMs !== undefined && Number.isFinite(args.sourceMs) && args.sourceMs >= 0 ? { sourceMs: Math.round(args.sourceMs) } : {}),
    ...(box ? { box } : {}),
    status: "queued",
    at: now,
    updatedAt: now,
    by: keptCreator(args.actor ?? { sub: "", name: "Edit" }),
  };
  await insertDoc(ctx.db, "editNotes", note).run();
  return shownNote(note);
});

/** A change to one note, planned on it as read: written with `fields` only while it's still as read, then read back. */
async function changeNote(ctx: PortCtx, note: Read, fields: Record<string, unknown>) {
  const set = setOf("editNotes", fields);
  const [, , read] = await ctx.db.batch([unchanged(ctx, note), ctx.db.prepare(`UPDATE "editNotes" SET ${set.sql} WHERE "_id" = ?`).bind(...set.values, note._id), ctx.db.prepare('SELECT * FROM "editNotes" WHERE "_id" = ?').bind(note._id)]);
  return shownNote(docOf<NoteDoc>("editNotes", read!.results[0] as Record<string, unknown>));
}

const editNote = rowPort("mutation", { projectId: v.string(), id: v.string(), text: v.string(), caller: callerArg }, async (ctx, args) => {
  const projectId = projectIdOf(args.projectId);
  await needProject(ctx.db, args.caller, projectId);
  return retried(async () => {
    const note = await noteOn(ctx, projectId, args.id);
    if (note.status !== "queued") throw fail("invalid", "Only a queued note can be changed: the agent has it.");
    return changeNote(ctx, note, { text: bounded(args.text, "text", 4000), updatedAt: ctx.now() });
  });
});

const removeNote = rowPort("mutation", { projectId: v.string(), id: v.string(), caller: callerArg }, async (ctx, args) => {
  const projectId = projectIdOf(args.projectId);
  await needProject(ctx.db, args.caller, projectId);
  return retried(async () => {
    const note = await noteOn(ctx, projectId, args.id);
    await ctx.db.batch([unchanged(ctx, note), ctx.db.prepare('DELETE FROM "editNotes" WHERE "_id" = ?').bind(note._id)]);
    return { removed: true };
  });
});

const sendNotes = rowPort("mutation", { projectId: v.string(), caller: callerArg }, async (ctx, args) => {
  const projectId = projectIdOf(args.projectId);
  await needProject(ctx.db, args.caller, projectId);
  const now = ctx.now();
  const sent = await ctx.db
    .prepare('UPDATE "editNotes" SET "status" = \'sent\', "updatedAt" = ? WHERE "_id" IN (SELECT "_id" FROM "editNotes" WHERE "projectId" = ? ORDER BY "at", "_creationTime", rowid LIMIT ?) AND "status" = \'queued\' RETURNING *')
    .bind(now, projectId, NOTE_LIMIT * 4)
    .all();
  // RETURNING's order isn't the index's: oldest first, as Convex walked them.
  return docsOf<NoteDoc>("editNotes", sent.results)
    .sort((a, b) => a.at - b.at || a._creationTime - b._creationTime)
    .map(shownNote);
});

const resolveNote = rowPort("mutation", {
  projectId: v.string(),
  id: v.string(),
  status: v.literal("done", "left", "queued"),
  summary: v.optional(v.string()),
  clips: v.optional(v.array(v.string())),
  ranges: v.optional(v.array(v.array(v.number()))),
  reason: v.optional(v.string()),
  caller: callerArg,
}, async (ctx, args) => {
  const projectId = projectIdOf(args.projectId);
  await needProject(ctx.db, args.caller, projectId);
  return retried(async () => {
    const note = await noteOn(ctx, projectId, args.id);
    const now = ctx.now();
    if (args.status === "queued") return changeNote(ctx, note, { status: "queued", fix: undefined, reason: undefined, updatedAt: now });
    if (args.status === "done") {
      const ranges = (args.ranges ?? []).slice(0, 200).map((range) => {
        if (range.length !== 2) throw fail("invalid", "each range is [start, end] frames.");
        return [frameOf(range[0]!, "a range's start"), frameOf(range[1]!, "a range's end")];
      });
      return changeNote(ctx, note, {
        status: "done",
        fix: { summary: bounded(args.summary ?? "", "summary", 2000), clips: (args.clips ?? []).slice(0, 500).map((clip) => clip.slice(0, 200)), ranges },
        reason: undefined,
        updatedAt: now,
      });
    }
    return changeNote(ctx, note, { status: "left", reason: bounded(args.reason ?? "", "reason", 2000), fix: undefined, updatedAt: now });
  });
});

export const notePorts: [string, Port][] = [
  ["edit:listNotes", listNotes],
  ["edit:addNote", addNote],
  ["edit:editNote", editNote],
  ["edit:removeNote", removeNote],
  ["edit:sendNotes", sendNotes],
  ["edit:resolveNote", resolveNote],
];
