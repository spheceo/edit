/**
 * Who may reach what, as Convex's `convex/access.ts` (accounts repo) says it,
 * for the D1 ports (D1_REWRITE.md, "Access"): the same `caller` the relay
 * already verified (auth.ts `withCaller`: `{sub, admin, perms}`), checked the
 * same way, word for word, so a port refuses exactly what Convex refused.
 *
 * - a channel's work (a project, script, idea or thumbnail whose summary names
 *   a channel): the channel alone, in full (`channel.<key>`) or by its label
 *   (`channel.<key>.label`), and nobody's without it;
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

import type { D1 } from "./d1";
import { PortError, type PortCaller } from "./port-kit";
import { lineOf } from "./rows";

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

export const has = (caller: Caller, id: string) => caller.admin || caller.perms.includes(id);
const any = (caller: Caller, prefix: string) => caller.admin || caller.perms.some((perm) => perm.startsWith(prefix));

const isObject = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);

// ---------------------------------------------------------------- channels

/** Whether the caller may see work whose summary names a channel (none named: yes). */
export function mayChannelWork(caller: Caller | undefined, summary: unknown): boolean {
  if (caller === undefined || caller.admin) return true;
  const channel = channelOf(summary);
  return channel === null || holdsChannel(caller, channel);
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

export const PROJECT_UNAVAILABLE = "This project isn't available to your account: an admin can give you its kind of video at accounts.spheceo.com.";

export type Shape = { style: string; subtitles: boolean; footageOnly: boolean; channel?: string };

const STYLES = new Set(["bodycam", "interrogation", "courtroom", "commentary", "horror", "shorts"]);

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

/** Whether the caller may see and change a project of this shape: a channel's by the channel alone. */
export function mayWork(caller: Caller, shape: Shape): boolean {
  if (caller.admin) return true;
  const channel = channelOf(shape);
  if (channel !== null) return holdsChannel(caller, channel);
  if (!shape.subtitles && caller.perms.includes(`edit.${shape.style}`)) return true;
  return caller.perms.includes("video.subtitles") && (shape.subtitles || shape.footageOnly);
}

/** Whether the caller edits video of any kind (what a project's upload needs): a channel's included. */
export const editsVideo = (caller: Caller) => any(caller, "edit.") || has(caller, "video.subtitles") || holdsAnyChannel(caller);

/** A project's row, or null when it isn't in the cloud. */
export const projectRow = (source: Source, projectId: string) => uniqueOf(source, "editProjects", "projectId", projectId);

/** A project's summary, or null when it isn't in the cloud. */
export async function projectSummary(source: Source, projectId: string): Promise<{ summary: unknown } | null> {
  const row = await projectRow(source, projectId);
  return row === null ? null : { summary: row.summary };
}

/** Whether the caller may work on this project: one not in the cloud is anyone's to start. */
export async function mayOpenProject(source: Source, caller: Caller, projectId: string): Promise<boolean> {
  if (caller.admin) return true;
  const row = await projectRow(source, projectId);
  return row === null || mayWork(caller, shapeOf(row.summary));
}

/** Refuses a project outside the caller's kinds (none: as before). */
export async function needProject(source: Source, caller: Caller | undefined, projectId: string): Promise<void> {
  if (caller && !(await mayOpenProject(source, caller, projectId))) throw forbidden(PROJECT_UNAVAILABLE);
}

/** Footage (`editMedia`) is for who edits or writes (a channel's work included). */
export const usesFootage = (caller: Caller) => editsVideo(caller) || any(caller, "scripts.");

export const NO_FOOTAGE = "Your account doesn't edit video or write scripts, so it has no footage: an admin can give you a kind of video or script at accounts.spheceo.com.";

// ---------------------------------------------------------------- Scripts

export const SCRIPT_UNAVAILABLE = "This script isn't available to your account: an admin can give you its kind of script at accounts.spheceo.com.";

/** Some kind of script work. */
export const writesScripts = (caller: Caller) => any(caller, "scripts.");

/** Script work at all: a kind of script, or a channel given, whose scripts are theirs with it. */
const writesAtAll = (caller: Caller) => writesScripts(caller) || holdsAnyChannel(caller);

/** The work a script is, from its summary; null for a kind Script mode doesn't know. */
export function workOf(summary: unknown): string | null {
  if (!isObject(summary)) return null;
  if (summary.sourceKind === "commentary") return "scripts.commentary";
  const kind = typeof summary.kind === "string" ? summary.kind : "interrogation";
  if (summary.compilation === true) return kind === "courtroom" ? "scripts.courtroom-compilation" : kind === "foia" ? "scripts.foia-compilation" : "scripts.interrogation-compilation";
  return ["interrogation", "foia", "courtroom"].includes(kind) ? `scripts.${kind}` : null;
}

/** The work a script is, as Script mode's can.ts reads it (no kind, or one it doesn't know: an interrogation). */
export function scriptWork(summary: unknown): string {
  const given = isObject(summary) ? summary : {};
  if (given.sourceKind === "commentary") return "scripts.commentary";
  const kind = typeof given.kind === "string" ? given.kind : "interrogation";
  if (given.compilation === true) return kind === "courtroom" ? "scripts.courtroom-compilation" : kind === "foia" ? "scripts.foia-compilation" : "scripts.interrogation-compilation";
  return kind === "foia" ? "scripts.foia" : kind === "courtroom" ? "scripts.courtroom" : "scripts.interrogation";
}

/** The Edit style a script is made into (writer_handoff.ts); null before it has a kind. */
export function scriptEditStyle(summary: unknown): string | null {
  const given = isObject(summary) ? summary : {};
  if (given.sourceKind === "commentary") return "commentary";
  if (typeof given.kind !== "string" || given.kind === "") return null;
  return given.kind === "commentary" ? "commentary" : given.kind === "courtroom" ? "courtroom" : given.kind === "foia" ? "bodycam" : "interrogation";
}

/** Whether the caller may see a script with this summary (`undefined`: not in the cloud, or deleted). */
export function mayReadScript(caller: Caller, summary: unknown): boolean {
  if (caller.admin) return true;
  const channel = channelOf(summary);
  if (channel !== null) return holdsChannel(caller, channel);
  const edits = any(caller, "edit.");
  if (summary === undefined) return writesAtAll(caller) || edits;
  if (caller.perms.includes(scriptWork(summary))) return true;
  const style = scriptEditStyle(summary);
  return style === null ? edits : caller.perms.includes(`edit.${style}`);
}

/** Whether the caller may change a script with this summary (`undefined`: not in the cloud yet, anyone who writes scripts). */
export function mayWriteScript(caller: Caller, summary: unknown): boolean {
  if (caller.admin) return true;
  const channel = channelOf(summary);
  if (channel !== null) return holdsChannel(caller, channel);
  return summary === undefined ? writesAtAll(caller) : caller.perms.includes(scriptWork(summary));
}

/** Whether the caller may commit or delete a script that says it is `summary`. */
export function mayDoScriptWork(caller: Caller, summary: unknown): boolean {
  if (caller.admin) return true;
  const channel = channelOf(summary);
  if (channel !== null) return holdsChannel(caller, channel);
  const work = summary === undefined ? null : workOf(summary);
  return work ? caller.perms.includes(work) : writesScripts(caller);
}

/** Whether the caller may clear a script's restore. */
export function mayClearRestore(caller: Caller, summary: unknown): boolean {
  if (writesScripts(caller)) return true;
  const channel = channelOf(summary);
  return channel !== null && holdsChannel(caller, channel);
}

/** A script's row, deleted or not, or null. */
export const scriptRow = (source: Source, scriptId: string) => uniqueOf(source, "writerScripts", "scriptId", scriptId);

/** A script's summary as the relay reads it for one script: `undefined` when it isn't in the cloud or was deleted. */
export async function scriptSummary(source: Source, scriptId: string): Promise<unknown> {
  const row = await scriptRow(source, scriptId);
  return row === null || (row.deletedAt !== undefined && row.deletedAt !== null) ? undefined : (row.summary ?? {});
}

// ---------------------------------------------------------------- Ideas and thumbnails

export const WORKSPACES = new Set(["interrogation", "bodycam"]);

export const NO_IDEAS = "Your account can't work on ideas yet: an admin can give you Interrogation or bodycam ideas at accounts.spheceo.com.";
export const NOT_THIS_WORKSPACE = "This idea isn't available to your account: an admin can give you its workspace's ideas at accounts.spheceo.com.";
export const THUMBNAIL_UNAVAILABLE = "This thumbnail isn't available to your account: an admin can give you its workspace's ideas at accounts.spheceo.com.";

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
export function mayIdeaOf(caller: Caller, workspace: unknown, summary: unknown): boolean {
  if (caller.admin) return true;
  const channel = channelOf(summary);
  return channel !== null ? holdsChannel(caller, channel) : mayWorkspace(caller, workspace);
}

// ---------------------------------------------------------------- Reviews' sources

export type ReviewUse = "read" | "write" | "remove";

/**
 * Whether the caller may use a review of `app`'s on `sourceId`: an edit's by its project, a script's by its script.
 * Edit's (`app` "edit") needs only the project, and `review.share` to delete a link; Script mode's (`app` "writer")
 * reads by `mayReadScript`, and every other call needs `review.share` and `mayWriteScript`.
 */
export async function maySource(source: Source, caller: Caller, app: string, sourceId: string, use: ReviewUse): Promise<boolean> {
  if (caller.admin) return true;
  if (app === "writer") {
    if (use !== "read" && !caller.perms.includes("review.share")) return false;
    const summary = await scriptSummary(source, sourceId);
    return use === "read" ? mayReadScript(caller, summary) : mayWriteScript(caller, summary);
  }
  if (use === "remove" && !caller.perms.includes("review.share")) return false;
  return mayOpenProject(source, caller, sourceId);
}

const SOURCE_UNAVAILABLE = (app: string) => (app === "writer" ? SCRIPT_UNAVAILABLE : PROJECT_UNAVAILABLE);

/** Refuses a review whose source isn't the caller's (none: as before). */
export async function needSource(source: Source, caller: Caller | undefined, app: string, sourceId: string, use: ReviewUse): Promise<void> {
  if (!caller || (await maySource(source, caller, app, sourceId, use))) return;
  if (!caller.perms.includes("review.share") && (use === "remove" || (app === "writer" && use === "write")))
    throw forbidden(use === "remove" ? "Your account can't delete review links: it needs “Share for review”. Ask an admin at accounts.spheceo.com." : "Your account can't share or fix reviews. Ask an admin at accounts.spheceo.com.");
  throw forbidden(SOURCE_UNAVAILABLE(app));
}

/** For a list, read through a transaction: whether each source is the caller's to see, asked once each. */
export function sourceFilter(source: Source, caller: Caller, app: string) {
  const known = new Map<string, Promise<boolean>>();
  const judge = async (sourceId: string) => {
    if (app !== "writer") return mayOpenProject(source, caller, sourceId);
    const row = await scriptRow(source, sourceId);
    return row === null || mayReadScript(caller, row.summary ?? {});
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
  const [table, key] = app === "writer" ? ["writerScripts", "scriptId"] : ["editProjects", "projectId"];
  const rows = new Map<string, { summary: unknown }>();
  for (let at = 0; at < ids.length; at += BIND_CHUNK) {
    const chunk = ids.slice(at, at + BIND_CHUNK);
    const found = (await db.prepare(`SELECT "${key}" AS "id", "summary" FROM "${table}" WHERE "${key}" IN (${chunk.map(() => "?").join(", ")})`).bind(...chunk).all<{ id: string; summary: string | null }>()).results;
    for (const row of found) {
      if (rows.has(row.id)) throw new Error(`unique() query returned more than one result from table ${table}`);
      rows.set(row.id, { summary: JSON.parse(row.summary ?? "null") });
    }
  }
  const theirs = new Set<string>();
  for (const id of ids) {
    const row = rows.get(id);
    if (row === undefined || (app === "writer" ? mayReadScript(caller, row.summary ?? {}) : mayWork(caller, shapeOf(row.summary)))) theirs.add(id);
  }
  return theirs;
}

// ---------------------------------------------------------------- Later

async function mayIdea(source: Source, caller: Caller, ideaId: string): Promise<boolean> {
  const idea = await uniqueOf(source, "ideas", "ideaId", ideaId);
  return idea === null || (idea.deletedAt !== undefined && idea.deletedAt !== null) ? mayIdeas(caller) : mayIdeaOf(caller, idea.workspace, idea.summary);
}

/** Whether the caller may see (and set aside) what a Later key names: an edit by its project, a script by `mayReadScript`, an idea by its workspace, a board card by working on ideas. */
export async function mayLater(source: Source, caller: Caller, key: string): Promise<boolean> {
  if (caller.admin) return true;
  const at = key.indexOf(":");
  const kind = key.slice(0, at);
  const id = key.slice(at + 1);
  if (kind === "edit") return mayOpenProject(source, caller, id);
  if (kind === "script") return mayReadScript(caller, await scriptSummary(source, id));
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
 * `mayLater` for many keys at once on D1 (Home's list): each key judged as `mayLater` judges it (convex/access.ts,
 * word for word: a project not in the cloud is anyone's, a script deleted or not there is judged as none, an idea
 * deleted or not there by working on ideas at all), the rows they name read a few at a time, not one query per key.
 */
export async function laterJudge(db: D1, caller: Caller, keys: string[]): Promise<(key: string) => boolean> {
  if (caller.admin) return () => true;
  const split = (key: string) => {
    const at = key.indexOf(":");
    return { kind: key.slice(0, at), id: key.slice(at + 1) };
  };
  const idsOf = (kind: string) => [...new Set(keys.map(split).filter((one) => one.kind === kind).map((one) => one.id))];
  const projects = await firstRows<{ id: string; summary: string }>(db, "editProjects", "projectId", '"summary"', idsOf("edit"));
  const scripts = await firstRows<{ id: string; summary: string; deletedAt: number | null }>(db, "writerScripts", "scriptId", '"summary", "deletedAt"', idsOf("script"));
  const ideas = await firstRows<{ id: string; workspace: string | null; summary: string | null; deletedAt: number | null }>(db, "ideas", "ideaId", '"workspace", "summary", "deletedAt"', idsOf("idea"));
  return (key) => {
    const { kind, id } = split(key);
    if (kind === "edit") {
      const row = projects.get(id);
      return row === undefined || mayWork(caller, shapeOf(parsed(row.summary)));
    }
    if (kind === "script") {
      const row = scripts.get(id);
      return mayReadScript(caller, row === undefined || row.deletedAt !== null ? undefined : parsed(row.summary));
    }
    if (kind === "idea") {
      const row = ideas.get(id);
      return row === undefined || row.deletedAt !== null ? mayIdeas(caller) : mayIdeaOf(caller, row.workspace, parsed(row.summary));
    }
    if (kind === "card") return mayIdeas(caller);
    return false;
  };
}
