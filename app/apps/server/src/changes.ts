// Every change to a project, kept so the agent can undo any of them (Sphe,
// Nov 11: "an overall ability for the agent to undo changes"; "it must be able
// to"). The editor's ⌘Z is the person's, in their browser; this is the
// server's: each saved revision with when, who made it (the agent and which
// tool, the person, Edit by itself) and the patch that takes it back
// (patch.ts: only what changed). Undoing is a new revision, so an undo is
// itself undone the same way. Kept for the last MOST changes of a project, on
// disk beside it, so a restart forgets nothing.

import fs from "node:fs";

import type { App } from "./app.ts";
import * as diag from "./diag.ts";
import type { Clip, Project } from "./model.ts";
import * as patches from "@edit/types/patch";
import { join } from "./paths.ts";
import { callers, registerTool, text, handlerFor, type Caller } from "./mcp/registry.ts";
import { clipEnd, fps as fpsOf } from "./project.ts";
import { agentCalls } from "./store.ts";
import * as thread from "./thread.ts";

/** Changes kept a project. */
const MOST = 300;

/** What says which kind of project it is, whose channel, that it was moved onto it (`removal_held`, set with the channel), and where its footage lives: never changed by undo_changes. */
const IDENTITY = ["channel", "removal_held", "local_media"] as const;

export interface Change {
  rev: number;
  at: number;
  /** Who: "agent" (with its tool), "person", or Edit's own name for what it did ("effects", "cloud"…). */
  by: string;
  tool?: string;
  /** An agent's: which ("edit", Edit's own; else an outside MCP client's name, mcp/registry.ts `Caller.key`). Older changes have none. */
  client?: string;
  /** The clips it really changed or added (moved along alone isn't a change), and where each of those and each it removed was: what a note's fix is made of (reviews.ts). */
  clips?: string[];
  spans?: [number, number][];
  /** Tracks this change added (a test track left empty can then be removed by the turn that made it, and no older empty one). */
  tracks?: string[];
  /** What changed, in a line. */
  what: string;
  /** Takes this change back. */
  undo: patches.Patch;
  /** What it changed (the patch's ids and fields), to tell when a later change touched the same things. */
  touched: string[];
}

const kept = new Map<string, Change[]>();
/**
 * Changes saved this run to a project whose kept changes aren't read yet: added to the end of its file, and to its list
 * once that's read. Read on the first change after a start, a big project's file held the server's thread (Nov 22, the
 * Linux prod Edit: 185 and 168 MB, 0.8 s each, at every start); now it's read when something asks for its changes, or
 * a line at a time off to the side once LOAD_AFTER have been saved, to cut it to the last MOST.
 */
const unread = new Map<string, Change[]>();
const LOAD_AFTER = 50;
const loading = new Set<string>();

function file(app: App, id: string): string {
  return join(app.store.home, "projects", "changes", `${id}.jsonl`);
}

/** The changes in a file's text, a line each; a line cut short by a crash is passed over. */
function parsed(text: string): Change[] {
  const list: Change[] = [];
  for (const line of text.split("\n")) {
    if (line.trim() === "") continue;
    try {
      list.push(JSON.parse(line) as Change);
    } catch {
      // A line cut short by a crash: the rest are kept.
    }
  }
  return list;
}

/** What was read, with what this run saved that it may not have had yet (by rev, once each), the last MOST. */
function settle(id: string, read: Change[]): Change[] {
  const revs = new Set(read.map((one) => one.rev));
  const list = [...read, ...(unread.get(id) ?? []).filter((one) => !revs.has(one.rev))].sort((a, b) => a.rev - b.rev).slice(-MOST);
  unread.delete(id);
  kept.set(id, list);
  return list;
}

/** A project's changes, oldest first (read from disk once). */
export function changesOf(app: App, id: string): Change[] {
  const list = kept.get(id);
  if (list !== undefined) return list;
  let text = "";
  try {
    text = fs.readFileSync(file(app, id), "utf8");
  } catch {
    // None kept yet.
  }
  return settle(id, parsed(text));
}

/** Reads a project's changes off to the side: the file read without waiting on it, each line parsed with a breath. */
async function loadAside(app: App, id: string): Promise<void> {
  if (loading.has(id) || kept.has(id)) return;
  loading.add(id);
  try {
    let text = "";
    try {
      text = await Bun.file(file(app, id)).text();
    } catch {
      // None kept yet.
    }
    const breathe = thread.breather();
    const read: Change[] = [];
    for (const line of text.split("\n")) {
      await breathe();
      if (line.trim() === "") continue;
      try {
        read.push(JSON.parse(line) as Change);
      } catch {
        // A line cut short by a crash.
      }
    }
    if (!kept.has(id)) settle(id, read);
  } finally {
    loading.delete(id);
  }
}

/** Whether the person or an agent changed `id` here (its kept changes: since Nov 11, the last MOST). */
export function workedIn(app: App, id: string): boolean {
  return changesOf(app, id).some((one) => one.by === "person" || one.by === "agent");
}

/** A change's patch as a line: what it added, changed and removed. */
function summary(forward: patches.Patch): string {
  const parts: string[] = [];
  for (const [name, list] of Object.entries(forward.lists)) {
    const bits = [list.put.length > 0 ? `${list.put.length} added or changed` : "", list.remove.length > 0 ? `${list.remove.length} removed` : "", list.order !== undefined && list.put.length === 0 && list.remove.length === 0 ? "reordered" : ""].filter(Boolean);
    if (bits.length > 0) parts.push(`${name}: ${bits.join(", ")}${list.put.length > 0 && list.put.length <= 3 ? ` (${list.put.map((item) => (item as { id?: string }).id).join(", ")})` : ""}`);
  }
  const fields = [...Object.keys(forward.set), ...forward.unset];
  if (fields.length > 0) parts.push(fields.join(", "));
  return parts.join("; ") || "nothing visible";
}

type PersonListener = (app: App, id: string, before: Project, after: Project) => void;
const personListeners = new Set<PersonListener>();

/** Notified synchronously when a person changes a project (before the 300-entry change ring buffer can drop older edits). */
export function onPersonChange(listener: PersonListener): () => void {
  personListeners.add(listener);
  return () => personListeners.delete(listener);
}

/**
 * The clips a change really changed or added (one only moved along by a
 * ripple, its start alone different, isn't), and the stretches they and the
 * ones it removed covered: [after's for changed and added, before's for
 * removed]. Read off its patch, so a ripple over 1,821 clips costs a compare each.
 */
export function clipsChanged(before: Project, forward: patches.Patch): { clips: string[]; spans: [number, number][] } {
  const list = forward.lists.clips;
  if (list === undefined || (list.put.length === 0 && list.remove.length === 0)) return { clips: [], spans: [] };
  const was = new Map(before.clips.map((clip) => [clip.id, clip]));
  const same = (a: object, b: object) => JSON.stringify({ ...a, start: 0 }) === JSON.stringify({ ...b, start: 0 });
  const clips: string[] = [];
  const spans: [number, number][] = [];
  for (const item of list.put as Project["clips"]) {
    const old = was.get(item.id);
    if (old !== undefined && same(old, item)) continue;
    clips.push(item.id);
    spans.push([item.start, clipEnd(item)]);
  }
  for (const removed of list.remove) {
    const old = was.get(removed);
    if (old !== undefined) spans.push([old.start, clipEnd(old)]);
  }
  return { clips, spans };
}

/** The tracks a forward patch adds (ids it puts that weren't there before). */
function tracksAdded(before: Project, forward: patches.Patch): string[] {
  const list = forward.lists.tracks;
  if (list === undefined) return [];
  const was = new Set(before.tracks.map((track) => track.id));
  return (list.put as Project["tracks"]).filter((track) => !was.has(track.id)).map((track) => track.id);
}

function record(app: App, id: string, before: Project, after: Project, rev: number, origin: string): void {
  const forward = patches.diff(before, after);
  if (patches.empty(forward)) return;
  const call = agentCalls.getStore();
  const agent = call?.active === true;
  const caller = agent ? callers.getStore() : undefined;
  const changed = clipsChanged(before, forward);
  const tracks = tracksAdded(before, forward);
  const change: Change = {
    rev,
    at: Date.now(),
    // The editor's saves come as its connection ("ui-…"); Edit's own work as a word (effects, cloud, script…).
    by: agent ? "agent" : origin.startsWith("ui-") || origin === "" ? "person" : origin,
    ...(agent && call?.tool !== undefined ? { tool: call.tool } : {}),
    ...(caller !== undefined ? { client: caller.key } : {}),
    ...(changed.clips.length > 0 || changed.spans.length > 0 ? changed : {}),
    ...(tracks.length > 0 ? { tracks } : {}),
    what: summary(forward),
    undo: patches.diff(after, before),
    touched: [...patches.touched(forward)],
  };
  if (change.by === "person") {
    for (const listener of personListeners) {
      try {
        listener(app, id, before, after);
      } catch (error) {
        diag.warn("changes", `${id}: person-change listener: ${diag.messageOf(error)}`);
      }
    }
  }
  const list = kept.get(id);
  if (list === undefined) {
    // Not read yet: added to the file's end, read when it's asked for (see `unread`).
    const waiting = unread.get(id) ?? [];
    waiting.push(change);
    unread.set(id, waiting);
    try {
      fs.mkdirSync(join(app.store.home, "projects", "changes"), { recursive: true });
      fs.appendFileSync(file(app, id), `${JSON.stringify(change)}\n`);
    } catch (error) {
      diag.warn("changes", `${id}: keeping a change: ${diag.messageOf(error)}`);
    }
    if (waiting.length >= LOAD_AFTER) void loadAside(app, id).catch((error: unknown) => diag.warn("changes", `${id}: reading its changes: ${diag.messageOf(error)}`));
    return;
  }
  list.push(change);
  if (list.length > MOST) list.splice(0, list.length - MOST);
  try {
    fs.mkdirSync(join(app.store.home, "projects", "changes"), { recursive: true });
    // Rewritten now and then to its last MOST, else one line added.
    if (list.length === MOST && rev % 50 === 0) fs.writeFileSync(file(app, id), list.map((one) => JSON.stringify(one)).join("\n") + "\n");
    else fs.appendFileSync(file(app, id), `${JSON.stringify(change)}\n`);
  } catch (error) {
    diag.warn("changes", `${id}: keeping a change: ${diag.messageOf(error)}`);
  }
}

/** The stores whose changes are kept (one, the server's; each test's its own). */
const started = new WeakSet<object>();

/** Keeps every project's changes from now on, and gives the agent its tools for them (once). */
export function start(app: App): void {
  if (handlerFor("edit_history") === undefined) {
    registerTool("edit_history", ({ app, args, projectId, caller }) => {
      const count = typeof args.count === "number" && Number.isInteger(args.count) ? Math.min(100, Math.max(1, args.count)) : 15;
      return text(history(app, projectId, count, caller));
    });
    registerTool("undo_changes", async ({ app, args, projectId }) => {
      const revs = Array.isArray(args.revs) ? (args.revs as unknown[]).filter((one): one is number => typeof one === "number" && Number.isInteger(one)) : undefined;
      const backTo = typeof args.back_to === "number" && Number.isInteger(args.back_to) ? args.back_to : undefined;
      if (typeof args.kept === "string") {
        if (revs !== undefined || backTo !== undefined) throw new Error("give kept alone, not with revs or back_to");
        return text(await bringBack(app, projectId, args.kept));
      }
      return text(await undo(app, projectId, { ...(revs !== undefined ? { revs } : {}), ...(backTo !== undefined ? { backTo } : {}) }));
    });
  }
  if (started.has(app.store)) return;
  started.add(app.store);
  app.store.subscribe((event) => {
    if (event.type !== "project" || typeof event.id !== "string") return;
    const before = (event as unknown as { before?: { rev: number; project: Project } }).before;
    const project = (event as unknown as { project?: Project }).project;
    if (before === undefined || project === undefined) return;
    record(app, event.id, before.project, project, (event as unknown as { rev: number }).rev, String((event as unknown as { origin?: string }).origin ?? ""));
  });
}

function clock(at: number): string {
  return new Date(at).toTimeString().slice(0, 8);
}

function when(at: number): string {
  return `${new Date(at).toLocaleDateString("en-GB", { day: "numeric", month: "short" })} ${clock(at)}`;
}

/**
 * Who made a change, as `reader` reads it: "you" for its own, "Edit's agent"
 * for Edit's in-app agent's, an outside client by its name (Dec 1, #28: an
 * outside client found Edit's agent's deletes listed as its own). An agent's
 * change kept before callers were told apart is "you", as it always read.
 */
export function whoMade(one: Pick<Change, "by" | "client">, reader: Caller | undefined): string {
  if (one.by === "person") return "the person";
  if (one.by !== "agent") return `Edit (${one.by})`;
  if (one.client === undefined || one.client === (reader?.key ?? "edit")) return "you";
  return one.client === "edit" ? "Edit's agent" : `another agent (${one.client}, over MCP)`;
}

/** The changes made at or after `at` (oldest first), as kept, read off to the side first so a big file never holds the thread. */
export async function changesSince(app: App, id: string, at: number): Promise<Change[]> {
  await loadAside(app, id);
  return changesOf(app, id).filter((one) => one.at >= at);
}

/** The changes after `rev` (oldest first), as kept: the last MOST. */
export function since(app: App, id: string, rev: number): Change[] {
  return changesOf(app, id).filter((one) => one.rev > rev);
}

/** The newest `count` changes, newest first, as the agent reads them (`reader`: who's asking); then the versions kept aside, if any. */
export function history(app: App, id: string, count: number, reader?: Caller): string {
  const list = changesOf(app, id);
  const lines = list
    .slice(-count)
    .reverse()
    .map((one) => `- rev ${one.rev}, ${clock(one.at)}, ${one.by === "agent" ? `${whoMade(one, reader)} (${one.tool ?? "a tool"})` : whoMade(one, reader)}: ${one.what}`);
  const changed = list.length === 0 ? "No changes kept yet for this project." : `The newest changes (undo_changes takes their revs):\n${lines.join("\n")}`;
  const kept = keptLines(app, id);
  return kept === "" ? changed : `${changed}\n\n${kept}`;
}

/**
 * The project's versions kept aside (`Store.keepAside`: this computer's edit
 * the cloud overtook, an old "(conflicted copy)" folded in), newest first,
 * for undo_changes' `kept`.
 */
function keptLines(app: App, id: string): string {
  const kept = app.store.kept(id).reverse();
  if (kept.length === 0) return "";
  const lines = kept.map((one) => {
    let what = "";
    try {
      const project = app.store.keptVersion(id, one.name);
      what = ` (“${project.name}”, ${project.clips.length} clips)`;
    } catch {
      // Listed all the same: its name is what bringing it back reports on.
    }
    return `- ${one.name}, ${when(one.at)}: ${one.why === "copy" ? "an old “(conflicted copy)” of it, folded in" : "this computer's version, which another computer's overtook"}${what}`;
  });
  return `Versions kept aside (undo_changes kept: <name> brings one back as the edit; the person asks for it):\n${lines.join("\n")}`;
}

/**
 * Brings a version kept aside back as the edit, as one new change (undone
 * like any other). The project stays itself: its id, name, and what says
 * who it is and where it lives (Drive, its channel, its creator, its test
 * mark, its note, V2) are the current ones; the edit is the kept version's.
 */
export async function bringBack(app: App, id: string, name: string): Promise<string> {
  if (app.store.get(id) === null) throw new Error("no such project");
  const kept = app.store.keptVersion(id, name);
  const own = ["id", "name", "drive", "created_by", "origin", "shown", "note", "channel", "removal_held", "local_media"] as const;
  // A restore: the kept version's clips are the edit as it was, its cleaned strips among them (store.ts `restore`).
  await app.store.update(id, "agent", (project) => {
    const restored = structuredClone(kept) as unknown as Record<string, unknown>;
    const current = project as unknown as Record<string, unknown>;
    for (const key of own) {
      if (key in current) restored[key] = current[key];
      else delete restored[key];
    }
    for (const key of Object.keys(current)) if (!(key in restored)) delete current[key];
    Object.assign(current, restored);
  }, app.store.get(id) ?? undefined, { restore: true });
  return `Brought back kept version ${name} (${kept.clips.length} clips) as the edit. It's one new change: undo_changes takes it back too.`;
}

/**
 * Takes changes back, as one new revision: `revs` those changes alone (newest
 * first; refused where a later change, not being undone, touched the same
 * thing, so nothing done since is lost), or `backTo` everything after that
 * revision. Answers what was undone.
 */
export async function undo(app: App, id: string, given: { revs?: number[]; backTo?: number }): Promise<string> {
  const live = app.store.get(id);
  if (live === null) throw new Error("no such project");
  const list = changesOf(app, id);
  let chosen: Change[];
  if (given.backTo !== undefined) {
    chosen = list.filter((one) => one.rev > given.backTo!);
    if (chosen.length === 0) throw new Error(`nothing changed after rev ${given.backTo}`);
    const oldest = list[0];
    if (oldest !== undefined && oldest.rev > given.backTo + 1) throw new Error(`changes before rev ${oldest.rev} aren't kept: the furthest back is ${oldest.rev - 1}`);
  } else {
    const wanted = new Set(given.revs ?? []);
    if (wanted.size === 0) throw new Error("give revs (the changes to undo) or back_to (a revision to go back to)");
    chosen = list.filter((one) => wanted.has(one.rev));
    const missing = [...wanted].filter((rev) => !chosen.some((one) => one.rev === rev));
    if (missing.length > 0) throw new Error(`no change kept at rev ${missing.join(", ")}: edit_history lists them`);
    // Each against what came after it and stays: undone over a later change to the same thing, that change would be lost.
    for (const one of chosen) {
      const later = list.filter((other) => other.rev > one.rev && !wanted.has(other.rev) && other.touched.some((name) => one.touched.includes(name)));
      if (later.length > 0) {
        throw new Error(`rev ${one.rev} can't be undone alone: rev ${later.map((other) => `${other.rev} (${other.by === "agent" ? "you" : other.by})`).join(", ")} changed the same ${later[0]!.touched.filter((name) => one.touched.includes(name)).slice(0, 4).join(", ")} since. Undo those with it, or go back_to ${one.rev - 1}`);
      }
    }
  }
  // Which kind of project it is and whose channel isn't an edit (Nov 21, channel_move.ts: an edit moved onto a channel
  // from Home): undone, the project would go back to today's kind under the very turn undoing it, with V2's tools and
  // conversation. Never undone here, as a kept version brought back keeps them (`bringBack`).
  const moves = chosen.filter((one) => one.touched.length > 0 && one.touched.every((name) => (IDENTITY as readonly string[]).includes(name)));
  if (moves.length === chosen.length) {
    throw new Error(`rev ${moves.map((one) => one.rev).join(", ")} moved this project onto its channel, which isn't an edit and isn't undone: the person moves a project from Home. Undo the edits around it instead.`);
  }
  const newestFirst = [...chosen].sort((a, b) => b.rev - a.rev);
  // A restore: what it brings back is the edit as it was, its cleaned strips among them (store.ts `restore`).
  await app.store.update(id, "agent", (project) => {
    let restored: Project = project;
    for (const one of newestFirst) restored = patches.apply(restored, one.undo);
    for (const key of IDENTITY) {
      if (key in project) (restored as unknown as Record<string, unknown>)[key] = project[key];
      else delete (restored as unknown as Record<string, unknown>)[key];
    }
    for (const key of Object.keys(project) as (keyof Project)[]) if (!(key in restored)) delete project[key];
    Object.assign(project, restored);
  }, app.store.get(id) ?? undefined, { restore: true });
  return `Undone: ${newestFirst.map((one) => `rev ${one.rev} (${one.what})`).join("; ")}. It's one new change: undo_changes takes it back too.`;
}

/** A clip the person changed by hand, as it was before and after (null: not there). */
export interface HandEdit {
  before: Clip | null;
  after: Clip | null;
}

/**
 * The person's own changes to the clips `pick` takes, newest first, read from the changes kept (the last MOST): each
 * of the person's changes is seen as the project was either side of it by taking every change after it back from
 * `now`, so a clip they deleted, moved or lengthened is told from one an agent's re-run replaced since. What a
 * re-run keeps of their hand fixes (repack_subtitles, Nov 22: lines deleted and holds lengthened came back).
 */
export function byHand(app: App, id: string, now: Project, pick: (clip: Clip) => boolean): HandEdit[] {
  const list = changesOf(app, id);
  const clips = new Map(now.clips.map((clip) => [clip.id, clip]));
  const out: HandEdit[] = [];
  for (let index = list.length - 1; index >= 0; index--) {
    const change = list[index]!;
    const undo = change.undo.lists.clips;
    if (undo === undefined) continue;
    const touched = [...undo.remove, ...undo.put.map((item) => (item as { id: string }).id)];
    const after = new Map(touched.map((one) => [one, clips.get(one) ?? null]));
    for (const one of undo.remove) clips.delete(one);
    for (const item of undo.put) clips.set((item as Clip).id, item as Clip);
    if (change.by !== "person") continue;
    for (const one of new Set(touched)) {
      const [was, is] = [clips.get(one) ?? null, after.get(one) ?? null];
      if ((was !== null && pick(was)) || (is !== null && pick(is))) out.push({ before: was, after: is });
    }
  }
  return out;
}

// ---------------------------------------------------------------------------
// A note's fix: what was changed for it

/**
 * Each note an agent took (pull_feedback, or a message's queued notes): the
 * revision it was taken at, when, and who took it (`Caller.key`), by the id
 * the agent is given (a review note's, or "app:<id>"). Its fix is what changed
 * since, by that caller, the person or Edit, never another agent's (Dec 1,
 * #33: an outside client's first feedback_done was credited with the whole
 * round, Edit's agent's work in it, and the four after it with nothing).
 */
const taken = new Map<string, { project: string; rev: number; at: number; by: string }>();
/** Per project, each revision already in a note's fix, and whose: never in another's too. */
const credited = new Map<string, Map<number, string>>();

/** Stretches a second apart or closer, one. */
function merged(spans: [number, number][], join: number): [number, number][] {
  const out: [number, number][] = [];
  for (const span of [...spans].sort((a, b) => a[0] - b[0])) {
    const last = out[out.length - 1];
    if (last !== undefined && span[0] <= last[1] + join) last[1] = Math.max(last[1], span[1]);
    else out.push([...span]);
  }
  return out;
}

/** Notes taken by `by` on `project` now (at the live revision): their fixes are counted from here. Starts keeping changes if nothing has yet. */
export function noteTaken(app: App, project: string, notes: string[], by: string): void {
  start(app);
  const rev = app.store.get(project)?.rev ?? 0;
  for (const note of notes) {
    taken.set(note, { project, rev, at: Date.now(), by });
    // Taken again: what it was credited with before is free for it (or another) again.
    for (const [at, owner] of credited.get(project) ?? []) if (owner === note) credited.get(project)!.delete(at);
  }
}

/** A note answered without a fix (left, or a question answered): it's no longer open. */
export function noteSettled(note: string): void {
  taken.delete(note);
}

/**
 * A note's fix, as `by` marks it done: `given.clips` (ids) or `given.ranges`
 * (frames) when the caller says which, else every change since the note was
 * taken (`takenAt`, ms, when that isn't known here: a restart since) that's
 * not another agent's and not in another note's fix. `others`: the notes this
 * caller took that are still open, when the fix was worked out (some of it may
 * be theirs).
 */
export function fixFor(app: App, project: string, note: string, by: string, given: { clips?: string[]; ranges?: [number, number][] } = {}, takenAt?: number): { clips: string[]; ranges: [number, number][]; others: number } {
  const live = app.store.get(project);
  if (live === null) throw new Error("no such project");
  const join = Math.round(fpsOf(live.project));
  const mine = credited.get(project) ?? new Map<number, string>();
  credited.set(project, mine);
  for (const [rev, owner] of mine) if (owner === note) mine.delete(rev);
  const from = taken.get(note);
  const changes = (from !== undefined ? since(app, project, from.rev) : takenAt !== undefined ? changesOf(app, project).filter((one) => one.at >= takenAt) : [])
    .filter((one) => !(one.by === "agent" && one.client !== undefined && one.client !== by))
    .filter((one) => mine.get(one.rev) === undefined);
  const now = new Map(live.project.clips.map((clip) => [clip.id, clip]));
  const spanNow = (id: string): [number, number] | null => {
    const clip = now.get(id);
    return clip === undefined ? null : [clip.start, clipEnd(clip)];
  };
  // Each change's clips (where they are now, or were) and the stretches it covered.
  const pieces = changes.map((one) => {
    const ids = one.clips ?? [];
    const spans = (one.spans ?? []).map((span, index): [number, number] => (index < ids.length ? (spanNow(ids[index]!) ?? span) : span));
    return { rev: one.rev, ids, spans };
  });
  let chosen = pieces;
  let ranges: [number, number][];
  let clips: string[];
  if (given.clips !== undefined && given.clips.length > 0) {
    const wanted = new Set(given.clips);
    const unknown = given.clips.filter((id) => !now.has(id) && !pieces.some((piece) => piece.ids.includes(id)));
    if (unknown.length > 0) throw new Error(`no clip ${unknown.slice(0, 5).join(", ")} in the edit or in what changed since the note was taken`);
    chosen = pieces.filter((piece) => piece.ids.some((id) => wanted.has(id)));
    clips = [...wanted];
    ranges = merged(clips.flatMap((id) => {
      const span = spanNow(id) ?? pieces.flatMap((piece) => piece.ids.flatMap((one, index) => (one === id ? [piece.spans[index]!] : [])))[0];
      return span === undefined ? [] : [span];
    }), join);
  } else if (given.ranges !== undefined && given.ranges.length > 0) {
    const over = (span: [number, number]) => given.ranges!.some(([start, end]) => span[0] < end && start < span[1]);
    chosen = pieces.filter((piece) => piece.spans.some(over));
    ranges = merged(given.ranges.map(([start, end]): [number, number] => [Math.max(0, Math.round(start)), Math.max(Math.round(start) + 1, Math.round(end))]), join);
    clips = [...new Set(chosen.flatMap((piece) => piece.ids.filter((id) => now.has(id) && over(spanNow(id)!))))];
  } else {
    clips = [...new Set(pieces.flatMap((piece) => piece.ids.filter((id) => now.has(id))))];
    ranges = merged(pieces.flatMap((piece) => piece.spans), join);
  }
  for (const piece of chosen) mine.set(piece.rev, note);
  taken.delete(note);
  const others = [...taken.entries()].filter(([, one]) => one.project === project && one.by === by).length;
  return { clips, ranges, others };
}

/** Tests: forget what's kept in memory (the files stay). */
export function forgetForTests(): void {
  kept.clear();
  unread.clear();
  taken.clear();
  credited.clear();
}
