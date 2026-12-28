/**
 * Who may reach what on D1, using only the verified caller (auth.ts) and the
 * creator stamped on first commit. A channel.<key> or channel.<key>.label
 * grant covers the channel. An own.<key>.<type> restriction narrows one type
 * to rows that person created, including on direct reads, writes and reviews.
 * An older row with no creator stays hidden under a restriction.
 *
 * - an Edit project: subtitled, `video.subtitles`; otherwise `edit.<style>`;
 *   footage only, `video.subtitles` too. One not in the cloud is anyone's;
 * - a script: seen by who writes its kind or edits its style, changed by who
 *   writes its kind;
 * - an idea or a thumbnail: `ideas.<workspace>` (none named: interrogation);
 * - an admin: everything.
 *
 * What only the store knows (a project's, script's or idea's row) is read from
 * a `Source`: a port's transaction (tx.ts and guarded.ts both read
 * `unique(table, {index: [field], eq})`), so a mutation's check is guarded like
 * its other reads, or D1 itself for a port that reads with plain statements.
 * Proved against Convex's own by the `accounts-access` scenario
 * (scripts/d1/scenarios/).
 */

import type { Style } from "@edit/types";
import type { ProjectType } from "./channel-grants";
import type { D1 } from "./d1";
import { PortError, type PortCaller } from "./port-kit";
import { lineOf } from "./rows";
import { SCRIPT_APP, SCRIPTS_TABLE } from "../script_names";
import { THUMBNAIL_APP } from "./ports/review-rules";

export type { PortCaller };
export type Caller = PortCaller;

type Doc = Record<string, unknown> & { _id: string; _creationTime: number };

/** Where a check reads a row: a port's transaction (its reads guarded with its writes), or D1. */
export type Source = D1 | { unique(table: string, find: { index: string[]; eq: Record<string, string> }): Promise<Doc | null> };

/** Convex's `.withIndex(by <field>, q.eq(field, value)).unique()` of `table`, from either kind of source. */
async function uniqueOf(source: Source, table: string, field: string, value: string): Promise<Doc | null> {
  if (!("prepare" in source)) return source.unique(table, { index: [field], eq: { [field]: value } });
  const rows = (await source.prepare(`SELECT * FROM "${table}" WHERE "${field}" = ? ORDER BY "_creationTime" LIMIT 2`).bind(value).all()).results;
  if (rows.length > 1) throw new Error(`unique() query returned more than one result from table ${table}`);
  return rows.length === 0 ? null : (JSON.parse(lineOf(table, rows[0] as Record<string, unknown>)) as Doc);
}

/** Refused: not this person's. `data.code` is "forbidden" (access.ts `forbidden`). */
export const forbidden = (message: string) => new PortError({ code: "forbidden", message });

const teacherActions = {
  groups: "groups channels",
  channels: "adds a channel or changes one",
  library: "changes the templates, the sounds, the fonts, the agent's skills and the niches",
};

/** Service calls have no caller. A signed-in teacher still needs access to the place being changed. */
export function needTeacher(caller: PortCaller | undefined, area: keyof typeof teacherActions) {
  if (caller && !caller.admin && !caller.perms.includes("agent.teach")) throw forbidden(`Only a teacher ${teacherActions[area]}: an admin can make you one at accounts.spheceo.com.`);
}

export const has = (caller: Caller, id: string) => caller.admin || caller.perms.includes(id);
const any = (caller: Caller, prefix: string) => caller.admin || caller.perms.some((perm) => perm.startsWith(prefix));

const isObject = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);

// ---------------------------------------------------------------- channels

/** Restricted callers need the current channel even when a file was just moved or its first commit just landed. */
export const restricted = (caller: Caller, type: ProjectType) =>
  !caller.admin && caller.perms.some((perm) => perm.startsWith("own.") && perm.endsWith(`.${type}`));

/** A new row will be stamped with the caller. For an existing row always use its original creator, even on a move. */
export function mayChannelWork(caller: Caller, channel: string, type: ProjectType, createdBy: unknown): boolean {
  if (caller.admin) return true;
  if (!holdsChannel(caller, channel)) return false;
  return !caller.perms.includes(`own.${channel}.${type}`) || (isObject(createdBy) && createdBy.sub === caller.sub && caller.sub !== "");
}

/** The channel a summary names (Edit V2's work), or null: none, or "" (V1's). */
export function channelOf(summary: unknown): string | null {
  const channel = isObject(summary) ? summary.channel : undefined;
  return typeof channel === "string" && channel !== "" ? channel : null;
}

/** Whether the caller holds this channel, in full or by its label (admins every one). */
export const holdsChannel = (caller: Caller, channel: string) => caller.admin || caller.perms.includes(`channel.${channel}`) || caller.perms.includes(`channel.${channel}.label`);

/** Whether the caller holds any channel, in full or by its label (admins every one). */
export const holdsAnyChannel = (caller: Caller) => any(caller, "channel.");

// ---------------------------------------------------------------- Edit's projects

export const PROJECT_UNAVAILABLE = "This project isn't available to your account: ask an admin at accounts.spheceo.com.";

export type Shape = { style: string; subtitles: boolean; footageOnly: boolean; channel?: string };

/** Edit's styles; any other (one Edit no longer has) reads as bodycam, as Edit reads it. */
const STYLES = new Set<string>(["bodycam", "interrogation", "courtroom", "shorts"] satisfies Style[]);

/** A project's shape from its summary (none: an edit in the default style). */
export function shapeOf(summary: unknown): Shape {
  const field = (name: string) => (isObject(summary) ? summary[name] : undefined);
  const style = field("style");
  return {
    style: typeof style === "string" && STYLES.has(style) ? style : "bodycam",
    subtitles: field("subtitles") === true,
    footageOnly: field("footageOnly") === true,
    ...(typeof field("channel") === "string" ? { channel: field("channel") as string } : {}),
  };
}

/** Whether the caller may see and change a project of this shape: including its creator restriction. */
export function mayWork(caller: Caller, shape: Shape, createdBy: unknown): boolean {
  if (caller.admin) return true;
  const channel = channelOf(shape);
  if (channel !== null) return mayChannelWork(caller, channel, "edit", createdBy);
  if (!shape.subtitles && caller.perms.includes(`edit.${shape.style}`)) return true;
  return caller.perms.includes("video.subtitles") && (shape.subtitles || shape.footageOnly);
}

/** Whether the caller edits video of any kind (what a project's upload needs): a channel's included. */
export const editsVideo = (caller: Caller) => any(caller, "edit.") || has(caller, "video.subtitles") || holdsAnyChannel(caller);

/** A project's row, or null when it isn't in the cloud. */
export const projectRow = (source: Source, projectId: string) => uniqueOf(source, "editProjects", "projectId", projectId);

/** Whether the caller may work on this project: one not in the cloud is anyone's to start. */
export async function mayOpenProject(source: Source, caller: Caller, projectId: string): Promise<boolean> {
  if (caller.admin) return true;
  const row = await projectRow(source, projectId);
  return row === null || mayWork(caller, shapeOf(row.summary), row.createdBy);
}

/** Refuses a project outside the caller's kinds (none: as before). */
export async function needProject(source: Source, caller: Caller | undefined, projectId: string): Promise<void> {
  if (caller && !(await mayOpenProject(source, caller, projectId))) throw forbidden(PROJECT_UNAVAILABLE);
}

/** Footage (`editMedia`) is for who edits or writes (a channel's work included). */
export const usesFootage = (caller: Caller) => editsVideo(caller) || any(caller, "scripts.");

export const NO_FOOTAGE = "Your account doesn't edit video or write scripts, so it has no footage: ask an admin for a channel at accounts.spheceo.com.";

// ---------------------------------------------------------------- Scripts

export const SCRIPT_UNAVAILABLE = "This script isn't available to your account: ask an admin at accounts.spheceo.com.";

/** Some kind of script work. */
export const writesScripts = (caller: Caller) => any(caller, "scripts.");

/** Script work at all: a kind of script, or a channel given, whose scripts are theirs with it. */
const writesAtAll = (caller: Caller) => writesScripts(caller) || holdsAnyChannel(caller);

/** The work a script is, from its summary; null for a kind Script mode doesn't know. */
export function workOf(summary: unknown): string | null {
  if (!isObject(summary)) return null;
  const kind = typeof summary.kind === "string" ? summary.kind : "interrogation";
  if (summary.compilation === true) return kind === "courtroom" ? "scripts.courtroom-compilation" : kind === "foia" ? "scripts.foia-compilation" : "scripts.interrogation-compilation";
  return ["interrogation", "foia", "courtroom"].includes(kind) ? `scripts.${kind}` : null;
}

/** The work a script is, as Script mode's can.ts reads it (no kind, or one it doesn't know: an interrogation). */
export function scriptWork(summary: unknown): string {
  const given = isObject(summary) ? summary : {};
  const kind = typeof given.kind === "string" ? given.kind : "interrogation";
  if (given.compilation === true) return kind === "courtroom" ? "scripts.courtroom-compilation" : kind === "foia" ? "scripts.foia-compilation" : "scripts.interrogation-compilation";
  return kind === "foia" ? "scripts.foia" : kind === "courtroom" ? "scripts.courtroom" : "scripts.interrogation";
}

/** The Edit style a script is made into (the server's script_handoff.rs); null before it has a kind. */
export function scriptEditStyle(summary: unknown): string | null {
  const given = isObject(summary) ? summary : {};
  if (typeof given.kind !== "string" || given.kind === "") return null;
  return given.kind === "courtroom" ? "courtroom" : given.kind === "foia" ? "bodycam" : "interrogation";
}

/** Whether the caller may see a script with this summary (`undefined`: not in the cloud, or deleted). */
export function mayReadScript(caller: Caller, summary: unknown, createdBy: unknown): boolean {
  if (caller.admin) return true;
  const channel = channelOf(summary);
  if (channel !== null) return mayChannelWork(caller, channel, "script", createdBy);
  const edits = any(caller, "edit.");
  if (summary === undefined) return writesAtAll(caller) || edits;
  if (caller.perms.includes(scriptWork(summary))) return true;
  const style = scriptEditStyle(summary);
  return style === null ? edits : caller.perms.includes(`edit.${style}`);
}

/** Whether the caller may change a script with this summary (`undefined`: not in the cloud yet, anyone who writes scripts). */
export function mayWriteScript(caller: Caller, summary: unknown, createdBy: unknown): boolean {
  if (caller.admin) return true;
  const channel = channelOf(summary);
  if (channel !== null) return mayChannelWork(caller, channel, "script", createdBy);
  return summary === undefined ? writesAtAll(caller) : caller.perms.includes(scriptWork(summary));
}

/** Whether the caller may commit or delete a script that says it is `summary`. */
export function mayDoScriptWork(caller: Caller, summary: unknown, createdBy: unknown): boolean {
  if (caller.admin) return true;
  const channel = channelOf(summary);
  if (channel !== null) return mayChannelWork(caller, channel, "script", createdBy);
  const work = summary === undefined ? null : workOf(summary);
  return work ? caller.perms.includes(work) : writesScripts(caller);
}

/** Whether the caller may clear a script's restore. */
export function mayClearRestore(caller: Caller, summary: unknown, createdBy: unknown): boolean {
  const channel = channelOf(summary);
  return channel === null ? writesScripts(caller) : mayChannelWork(caller, channel, "script", createdBy);
}

/** A script's row, deleted or not, or null. */
export const scriptRow = (source: Source, scriptId: string) => uniqueOf(source, SCRIPTS_TABLE, "scriptId", scriptId);

/** A deleted channel script keeps its original visibility for its review, files and any restore. */
export function scriptSummary(row: Record<string, unknown> | null): unknown {
  if (!row || (row.deletedAt != null && !channelOf(row.summary))) return undefined;
  return row.summary ?? {};
}

// ---------------------------------------------------------------- Ideas and thumbnails

export const WORKSPACES = new Set(["interrogation", "bodycam"]);

export const NO_IDEAS = "Your account can't work on ideas yet: ask an admin for a channel at accounts.spheceo.com.";
export const NOT_THIS_WORKSPACE = "This idea isn't available to your account: ask an admin at accounts.spheceo.com.";
export const THUMBNAIL_UNAVAILABLE = "This thumbnail isn't available to your account: ask an admin at accounts.spheceo.com.";

/** Whether the caller works on ideas at all: an `ideas.*` capability, a channel given, or an admin. */
export const mayIdeas = (caller: Caller) => any(caller, "ideas.") || holdsAnyChannel(caller);

/** Refuses a caller who doesn't work on ideas (none: as before). */
export function needIdeas(caller: Caller | undefined): void {
  if (caller && !mayIdeas(caller)) throw forbidden(NO_IDEAS);
}

/** Whether the caller works on ideas in `workspace` (none named: Interrogation). */
export function mayWorkspace(caller: Caller, workspace: unknown): boolean {
  if (caller.admin) return true;
  const named = workspace === undefined || workspace === null || workspace === "" ? "interrogation" : workspace;
  return typeof named === "string" && WORKSPACES.has(named) && caller.perms.includes(`ideas.${named}`);
}

/** Whether the caller may work on an idea or a thumbnail: a channel's by the channel alone, any other by its workspace. */
export function mayIdeaOf(caller: Caller, workspace: unknown, summary: unknown, type: "idea" | "thumbnail", createdBy: unknown): boolean {
  if (caller.admin) return true;
  const channel = channelOf(summary);
  return channel !== null ? mayChannelWork(caller, channel, type, createdBy) : mayWorkspace(caller, workspace);
}

/** A project picture follows its idea or thumbnail. Uploads can precede the first commit. Team overlays stay shared. */
export async function mayUsePicture(db: D1 | undefined, caller: Caller, key: string): Promise<boolean> {
  if (caller.admin) return true;
  const match = /^edit\/(ideas|thumbnails)\/([^/]+)\//.exec(key);
  if (!match || (match[1] === "thumbnails" && match[2] === "assets")) return true;
  const [type, table, field] = match[1] === "ideas" ? ["idea", "ideas", "ideaId"] as const : ["thumbnail", "thumbnails", "thumbId"] as const;
  if (!db) return !restricted(caller, type);
  const row = await db.prepare(`SELECT "summary", "createdBy", "workspace" FROM "${table}" WHERE "${field}" = ? LIMIT 1`)
    .bind(match[2]).first<{ summary: string | null; createdBy: string | null; workspace: string | null }>();
  return !row || mayIdeaOf(caller, row.workspace, parsed(row.summary), type, parsed(row.createdBy));
}

// ---------------------------------------------------------------- Reviews' sources

export type ReviewUse = "read" | "write" | "remove";

/**
 * Whether the caller may use a review of `app`'s on `sourceId`: an edit's by its project, a script's by its script, a
 * thumbnail's by the thumbnail.
 * Sharing or deleting a review link is open to whoever may work on that project or write that script (Nov 6).
 */
export async function maySource(source: Source, caller: Caller, app: string, sourceId: string, use: ReviewUse): Promise<boolean> {
  if (caller.admin) return true;
  if (app === SCRIPT_APP) {
    const row = await scriptRow(source, sourceId);
    const summary = scriptSummary(row);
    return use === "read" ? mayReadScript(caller, summary, row?.createdBy) : mayWriteScript(caller, summary, row?.createdBy);
  }
  if (app === THUMBNAIL_APP) return mayThumbnail(caller, await uniqueOf(source, "thumbnails", "thumbId", sourceId));
  return mayOpenProject(source, caller, sourceId);
}

/** Whether a thumbnail is the caller's to work on (none in the cloud yet, or one deleted that was no channel's: anyone's who works on them). */
const mayThumbnail = (caller: Caller, row: Record<string, unknown> | null): boolean =>
  row === null || (row.deletedAt != null && !channelOf(row.summary)) ? mayIdeas(caller) : mayIdeaOf(caller, row.workspace, row.summary, "thumbnail", row.createdBy);

const SOURCE_UNAVAILABLE = (app: string) => (app === SCRIPT_APP ? SCRIPT_UNAVAILABLE : app === THUMBNAIL_APP ? THUMBNAIL_UNAVAILABLE : PROJECT_UNAVAILABLE);

/** Refuses a review whose source isn't the caller's (none: as before). */
export async function needSource(source: Source, caller: Caller | undefined, app: string, sourceId: string, use: ReviewUse): Promise<void> {
  if (!caller || (await maySource(source, caller, app, sourceId, use))) return;
  throw forbidden(SOURCE_UNAVAILABLE(app));
}

/** For a list, read through a transaction: whether each source is the caller's to see, asked once each. */
export function sourceFilter(source: Source, caller: Caller, app: string) {
  const known = new Map<string, Promise<boolean>>();
  const judge = async (sourceId: string) => {
    if (app !== SCRIPT_APP) return maySource(source, caller, app, sourceId, "read");
    const row = await scriptRow(source, sourceId);
    return row === null || mayReadScript(caller, row.summary ?? {}, row.createdBy);
  };
  return (sourceId: string) => {
    let answer = known.get(sourceId);
    if (answer === undefined) known.set(sourceId, (answer = judge(sourceId)));
    return answer;
  };
}

/** Bound values D1 takes in one statement (100), less room for the rest. */
const BIND_CHUNK = 90;

/**
 * For a list on D1: the sources the caller may see, of these (Convex's `sourceFilter`, judged the same way: an edit's
 * review whose project isn't in the cloud stays, and a script's whose script was never listed; a deleted script's is
 * judged by its last summary). Convex read each source's row on its own, in-process; here they're read a chunk of
 * sources per D1 query, so a list of 1000 reviews isn't 1000 round trips. A source with two rows fails as Convex's
 * `unique()`.
 */
export async function theirSources(db: D1, caller: Caller, app: string, sourceIds: string[]): Promise<Set<string>> {
  const ids = [...new Set(sourceIds)];
  if (caller.admin) return new Set(ids);
  if (app === THUMBNAIL_APP) {
    const allowed = await Promise.all(ids.map((id) => maySource(db, caller, app, id, "read")));
    return new Set(ids.filter((_, at) => allowed[at]));
  }
  const [table, key] = app === SCRIPT_APP ? [SCRIPTS_TABLE, "scriptId"] : ["editProjects", "projectId"];
  const rows = new Map<string, { summary: unknown; createdBy: unknown }>();
  for (let at = 0; at < ids.length; at += BIND_CHUNK) {
    const chunk = ids.slice(at, at + BIND_CHUNK);
    const found = (await db.prepare(`SELECT "${key}" AS "id", "summary", "createdBy" FROM "${table}" WHERE "${key}" IN (${chunk.map(() => "?").join(", ")})`).bind(...chunk).all<{ id: string; summary: string | null; createdBy: string | null }>()).results;
    for (const row of found) {
      if (rows.has(row.id)) throw new Error(`unique() query returned more than one result from table ${table}`);
      rows.set(row.id, { summary: parsed(row.summary), createdBy: parsed(row.createdBy) });
    }
  }
  const theirs = new Set<string>();
  for (const id of ids) {
    const row = rows.get(id);
    if (row === undefined || (app === SCRIPT_APP ? mayReadScript(caller, row.summary ?? {}, row.createdBy) : mayWork(caller, shapeOf(row.summary), row.createdBy))) theirs.add(id);
  }
  return theirs;
}

// ---------------------------------------------------------------- Later

async function mayIdea(source: Source, caller: Caller, ideaId: string): Promise<boolean> {
  const idea = await uniqueOf(source, "ideas", "ideaId", ideaId);
  return idea === null || (idea.deletedAt != null && !channelOf(idea.summary)) ? mayIdeas(caller) : mayIdeaOf(caller, idea.workspace, idea.summary, "idea", idea.createdBy);
}

/** Whether the caller may see (and set aside) what a Later key names: an edit by its project, a script by `mayReadScript`, an idea by its workspace, a board card by working on ideas. */
export async function mayLater(source: Source, caller: Caller, key: string): Promise<boolean> {
  if (caller.admin) return true;
  const at = key.indexOf(":");
  const kind = key.slice(0, at);
  const id = key.slice(at + 1);
  if (kind === "edit") return mayOpenProject(source, caller, id);
  if (kind === "script") {
    const row = await scriptRow(source, id);
    return mayReadScript(caller, scriptSummary(row), row?.createdBy);
  }
  if (kind === "idea") return mayIdea(source, caller, id);
  if (kind === "card") return mayIdeas(caller);
  return false;
}

/** A table's first row for each of these ids (Convex's `.unique()` on the id's index), read 90 at a time (D1 binds at most 100 values). */
async function firstRows<T extends { id: string }>(db: D1, table: string, idField: string, columns: string, ids: string[]): Promise<Map<string, T>> {
  const found = new Map<string, T>();
  for (let at = 0; at < ids.length; at += BIND_CHUNK) {
    const some = ids.slice(at, at + BIND_CHUNK);
    const rows = await db.prepare(`SELECT "${idField}" AS "id", ${columns} FROM "${table}" WHERE "${idField}" IN (${some.map(() => "?").join(", ")}) ORDER BY "_creationTime", rowid`).bind(...some).all<T>();
    for (const row of rows.results) if (!found.has(row.id)) found.set(row.id, row);
  }
  return found;
}

const parsed = (text: string | null): unknown => (text === null ? null : JSON.parse(text));

/**
 * Home's Later list, judged as `mayLater` judges individual keys. Read the rows in batches and keep
 * the channel and original creator on deleted documents so their keys stay private too.
 */
export async function laterJudge(db: D1, caller: Caller, keys: string[]): Promise<(key: string) => boolean> {
  if (caller.admin) return () => true;
  const split = (key: string) => {
    const at = key.indexOf(":");
    return { kind: key.slice(0, at), id: key.slice(at + 1) };
  };
  const idsOf = (kind: string) => [...new Set(keys.map(split).filter((one) => one.kind === kind).map((one) => one.id))];
  type SourceRow = { id: string; summary: string | null; createdBy: string | null };
  const projects = await firstRows<SourceRow>(db, "editProjects", "projectId", '"summary", "createdBy"', idsOf("edit"));
  const scripts = await firstRows<SourceRow & { deletedAt: number | null }>(db, SCRIPTS_TABLE, "scriptId", '"summary", "createdBy", "deletedAt"', idsOf("script"));
  const ideas = await firstRows<SourceRow & { workspace: string | null; deletedAt: number | null }>(db, "ideas", "ideaId", '"workspace", "summary", "createdBy", "deletedAt"', idsOf("idea"));
  return (key) => {
    const { kind, id } = split(key);
    if (kind === "edit") {
      const row = projects.get(id);
      return row === undefined || mayWork(caller, shapeOf(parsed(row.summary)), parsed(row.createdBy));
    }
    if (kind === "script") {
      const row = scripts.get(id);
      const summary = row ? scriptSummary({ summary: parsed(row.summary), deletedAt: row.deletedAt }) : undefined;
      return mayReadScript(caller, summary, row && parsed(row.createdBy));
    }
    if (kind === "idea") {
      const row = ideas.get(id);
      const summary = row && parsed(row.summary);
      return !row || (row.deletedAt !== null && !channelOf(summary)) ? mayIdeas(caller) : mayIdeaOf(caller, row.workspace, summary, "idea", parsed(row.createdBy));
    }
    if (kind === "card") return mayIdeas(caller);
    return false;
  };
}
