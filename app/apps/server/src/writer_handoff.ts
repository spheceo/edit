// Writer's scripts into Edit:
// Writer is where scripts are written, and its scripts sync to Repack's
// Convex with their files on R2 (`writer:scriptChanges` / `listScripts` /
// `getScript`, read through Edit's relay, which never lets Edit write them). Importing one
// makes an Edit project with the script as a Doc would give it, and the
// script import does the rest: footage Writer put in the shared registry
// (`editMedia`, by Drive id or YouTube id) is found there, not downloaded.
//
// Writer's footage script is clips in play order on one clock: footage
// ranges of the source (`startMs`/`endMs`), and cut-ins holding a narration
// paragraph. A Drive folder's recordings are joined on that clock, `parts`
// saying where each one starts and its link; a footage clip across two
// recordings plays as one range of each. A clip's notes are the producer's
// comments for the editor: the edit's blocks keep them as `comments`, each on
// the words it's about, and the agent carries them out there.

import { createHash } from "node:crypto";
import * as fs from "node:fs";

import { Option, Schema } from "effect";

import * as accounts from "./accounts.ts";
import type { App } from "./app.ts";
import * as channels from "./channels.ts";
import * as cloud from "./cloud.ts";
import * as diag from "./diag.ts";
import { THIS_MACHINE } from "./machine.ts";
import { ApiError, bad } from "./http/errors.ts";
import * as kinds from "./kinds.ts";
import * as caseNames from "./names.ts";
import { withDocuments } from "./writer/casefiles.ts";
import * as writerResearch from "./writer/research.ts";
import * as writerCloud from "./writer/cloud.ts";
import * as exactAfter from "./writer/exact_after.ts";
import * as drive from "./writer/drive.ts";
import * as writerShare from "./writer/handoff.ts";
import * as writerStore from "./writer/store.ts";
import type { Router } from "./http/router.ts";
import type { Creator, ScriptBlock, ScriptComment, Style } from "./model.ts";
import * as script from "./script.ts";
import * as scriptSync from "./script_sync.ts";
import { markReusedScript, parseScriptText } from "./compilation_input.ts";
import type { Parsed } from "./seams.ts";
import { writeAtomic } from "./files.ts";
import { join } from "./paths.ts";
import { DEFAULT_SETTINGS } from "./project.ts";
import { stableStringify } from "./stable.ts";
import { THE_MACHINE } from "./machine.ts";
import * as agentLibrary from "./agent_library.ts";
import * as relay from "./relay.ts";

/** A producer's comment on a Writer clip: on a cut-in's narration words, or a footage clip's timestamp (or its spoken words). */
type WriterNote = { id?: string; text: string; anchor?: { quote: string } };

/**
 * A script clip's comments as its edit keeps them (Sphe, Nov 10: "leave notes
 * which the edit agent will pick up and follow at that exact moment"): each
 * with the words it's on, so the agent finds the frame they're said at.
 */
export function commentsOf(clip: { notes?: WriterNote[] }): ScriptComment[] {
  return (clip.notes ?? []).flatMap((note, index) => {
    const text = note.text.trim();
    if (text === "") return [];
    const on = note.anchor?.quote.trim() ?? "";
    return [{ id: note.id || `note-${index + 1}`, text, ...(on !== "" ? { on } : {}) }];
  });
}

/** A Writer script as its `script.json` has it (the parts the handoff reads). */
export interface WriterScript {
  id: string;
  title: string;
  sourceKind?: string;
  sourceUrl?: string;
  kind?: string;
  /** The channel it was written for (Script's channel). */
  channel?: string;
  clips?: { id: string; startMs: number; endMs: number; kind?: string; narration?: string; reuse?: string; notes?: WriterNote[] }[];
  /** When its first build was saved: written, even with no narration cards. */
  builtAt?: number;
  durationMs?: number;
  parts?: { title: string; startMs: number; durationMs: number; url?: string; reuse?: string; mediaSource?: string; originalKey?: string }[];
  reuses?: { url: string; after: number; title?: string; script?: string; scriptTitle?: string; scriptText?: string; scriptBlocks?: ScriptBlock[] }[];
  commentary?: {
    sources?: { id: string; title: string; origin: string; role?: string }[];
    draft?: {
      open?: WriterExcerpt[];
      sections: { heading: string; paragraphs: { id?: string; pieces: ({ kind: "say"; text: string } | (WriterExcerpt & { kind: "clip" }))[]; note?: string; marks?: { line: string; on: string }[] }[] }[];
    };
  } | null;
}

export interface WriterExcerpt {
  source?: string;
  video?: string;
  link: string;
  startMs: number;
  endMs: number;
  quote?: string;
  verify?: string;
}

/** The house style a Writer script's kind edits in. */
export function styleOf(kind: string | undefined): Style {
  return kind === "commentary" ? "commentary" : kind === "courtroom" ? "courtroom" : kind === "foia" ? "bodycam" : "interrogation";
}

export function scriptStyle(given: WriterScript): Style {
  return isCommentary(given) ? "commentary" : styleOf(given.kind);
}

/** A narrated essay written from sources (writer/commentary.ts), not a case's footage. */
export const isCommentary = (given: Pick<WriterScript, "sourceKind" | "commentary">): boolean => given.sourceKind === "commentary" || given.commentary != null;

/**
 * The style of the edit made from `given` for `channel` (null: none, V1's
 * `scriptStyle`). A channel's edit runs in the channel's style
 * (channels.styleOf), as New edit's channel projects do; but one made from a
 * commentary keeps commentary's (Nov 21: commentary's home is the
 * InternetJanitor channel), since what an essay's edit needs that isn't a
 * graphic answers by it until a channel holds its add-ons: its YouTube footage
 * in excerpts and its essay checks (addons.ts `has`, from the project's style
 * meanwhile), the team's recording fetched and placed (script.ts, by
 * model.ts `NARRATION`). As a bodycam edit it would download whole videos,
 * research the case and voice the narration.
 */
export function editStyleOf(given: WriterScript, channel: channels.Channel | null): Style {
  if (channel === null || isCommentary(given)) return scriptStyle(given);
  return channels.styleOf(channel);
}

/** Preserve the writer's order, citations, verification requests and anchored
 * production notes. These are editing inputs, never spoken as narration. */
export function commentaryParsed(given: WriterScript): Parsed {
  const draft = given.commentary?.draft;
  if (draft === undefined) throw new Error("this commentary script has no finished draft yet");
  const blocks: ScriptBlock[] = [];
  const footage = (one: WriterExcerpt, notes: string[]) => {
    const file = script.footageFile(one.link);
    if (file === null || !Number.isFinite(one.startMs) || !Number.isFinite(one.endMs) || one.startMs < 0 || one.endMs <= one.startMs) {
      throw new Error(`invalid commentary excerpt: ${one.video ?? one.link}`);
    }
    const words = script.quoteCue(one.quote);
    blocks.push({ kind: "footage", file, url: one.link, start: one.startMs / 1000, end: one.endMs / 1000, ...(words ? { words } : {}),
      label: `${mmss(one.startMs / 1000)} - ${mmss(one.endMs / 1000)}`,
      notes: [...notes, `Source: ${one.source ?? ""} ${one.video ?? ""} ${one.link}`.trim(),
        ...(one.quote ? [`Expected words (verify against the recording): ${one.quote}`] : []),
        ...(one.verify ? [`Verify: ${one.verify}`] : [])] });
  };
  for (const one of draft.open ?? []) footage(one, ["Chapter: Cold open"]);
  for (const section of draft.sections) {
    for (const paragraph of section.paragraphs) {
      const notes = [`Chapter: ${section.heading}`, ...(paragraph.id ? [`Writer paragraph: ${paragraph.id}`] : []),
        ...(paragraph.note?.trim() ? [paragraph.note.trim()] : []),
        ...(paragraph.marks ?? []).map((mark) => `At “${mark.on}”: ${mark.line}`)];
      for (const piece of paragraph.pieces) {
        if (piece.kind === "say") {
          if (piece.text.trim() !== "") blocks.push({ kind: "narration", text: piece.text.trim(), notes: [...notes] });
        } else footage(piece, notes);
      }
    }
  }
  if (blocks.length === 0) throw new Error("this commentary draft is empty");
  return { title: given.title, blocks };
}

const mmss = (seconds: number) => {
  const whole = Math.max(Math.round(seconds), 0);
  return `${String(Math.floor(whole / 60)).padStart(2, "0")}:${String(whole % 60).padStart(2, "0")}`;
};

/** A script's recordings on its clock (ms), each with its file as Edit names it. */
export function recordingFiles(given: WriterScript): { start: number; end: number; url: string; file: string; originalKey?: string }[] {
  const parts = (given.parts ?? []).filter((part) => part.durationMs > 0);
  const files: { start: number; end: number; url: string; file: string; originalKey?: string }[] = [];
  if (parts.length === 0) {
    const url = given.sourceUrl ?? "";
    const file = script.footageFile(url);
    if (file === null) throw new Error(`its footage (${given.sourceKind ?? "a file"}) is only on ${THE_MACHINE} that imported it: import it in Writer from Drive or YouTube to hand it over`);
    files.push({ start: 0, end: Number.MAX_SAFE_INTEGER, url, file });
  } else {
    for (const part of parts) {
      const shared = part.mediaSource;
      if (shared !== undefined && (!/^sha256:[a-fA-F0-9]{64}$/u.test(shared) || !part.originalKey?.startsWith(`edit/originals/sha256/${shared.slice(7)}/`) || part.originalKey.includes(".."))) throw new Error(`"${part.title}" has an invalid shared folder master`);
      const file = shared ?? (part.url === undefined ? null : script.footageFile(part.url));
      if (file === null) {
        // A Drive folder's recordings are joined into one master that goes up to Edit's originals after the import; until then only the Mac that imported it has them.
        if (part.url !== undefined && drive.isDrive(part.url) && drive.parse(part.url).kind === "folder") throw new Error(`"${part.title}" is a Drive folder whose joined recordings aren't in Edit's cloud yet: Start the edit on ${THE_MACHINE} that imported the script, which sends them up first`);
        throw new Error(`"${part.title}" has no Drive or YouTube link: import it in Writer from Drive or YouTube to hand it over`);
      }
      files.push({ start: part.startMs, end: part.startMs + part.durationMs, url: part.url ?? "", file, ...(shared ? { originalKey: part.originalKey } : {}) });
    }
  }
  return files;
}

/**
 * A Writer script as Edit's script blocks, or why it can't come over: a
 * commentary script has no footage of its own, and footage only on the Mac
 * it was imported on (a disk file) has no link another machine can fetch.
 */
export function toParsed(given: WriterScript): Parsed {
  if (given.sourceKind === "commentary" || (given.commentary !== undefined && given.commentary !== null)) {
    return commentaryParsed(given);
  }
  const files = recordingFiles(given);
  const blocks: ScriptBlock[] = [];
  const reused = new Set<string>();
  const appendReuse = (url: string) => {
    if (reused.has(url)) return;
    const reuse = given.reuses?.find((one) => one.url === url);
    if (script.docId(url) !== null || (script.footageFile(url) === null && reuse?.script && script.docId(reuse.script) !== null)) {
      const parsed = reuse?.scriptBlocks ? { title: reuse.scriptTitle ?? "", blocks: structuredClone(reuse.scriptBlocks) } : reuse?.scriptText ? parseScriptText(reuse.scriptText, reuse.scriptTitle) : null;
      if (!parsed || !parsed.blocks.some((block) => block.kind === "footage")) throw new Error("The reused case has no complete linked script text. Finish syncing it in Writer; the narration summary cannot rebuild it.");
      blocks.push(...markReusedScript(parsed, reuse?.script ?? url).blocks);
    } else {
      const file = script.footageFile(url);
      if (file === null) throw new Error(`The reused video has no supported footage link: ${url}`);
      blocks.push({ kind: "footage", url, file, start: 0, end: 1, label: script.REUSE, notes: [`Reuse: ${url}`] });
    }
    reused.add(url);
  };
  for (const clip of given.clips ?? []) {
    const comments = commentsOf(clip);
    if (clip.kind === "cut-in") {
      const text = (clip.narration ?? "").trim();
      if (text !== "" && !(clip.reuse && text === "REUSE")) blocks.push({ kind: "narration", text, ...(comments.length > 0 ? { comments } : {}), origin: clip.id });
      if (clip.reuse) appendReuse(clip.reuse);
      continue;
    }
    // One range of each recording the clip plays over; its comments go with the first.
    let first = true;
    for (const one of files) {
      const from = Math.max(clip.startMs, one.start);
      const to = Math.min(clip.endMs, one.end);
      if (to - from < 100) continue;
      const [start, end] = [(from - one.start) / 1000, (to - one.start) / 1000];
      blocks.push({
        kind: "footage",
        url: one.url,
        file: one.file,
        start,
        end,
        label: `${mmss(start)} - ${mmss(end)}`,
        ...(first && comments.length > 0 ? { comments } : {}),
        ...(one.originalKey ? { notes: [`Shared original: ${one.originalKey}`] } : {}),
        origin: clip.id,
      });
      first = false;
    }
  }
  if (given.reuses?.some((reuse) => !reused.has(reuse.url))) throw new Error("A reused case has no transition on the Writer timeline. Build the compilation in Writer before importing it.");
  if (!blocks.some((block) => block.kind === "footage")) throw new Error("it has no footage ranges yet: build the script in Writer first");
  return { title: given.title, blocks };
}

/** Older Writer versions kept only a narration summary; read the original
 * Doc rather than silently using that summary as the finished script. */
export async function resolveWriterCases(given: WriterScript, read = script.fetchDoc): Promise<WriterScript> {
  const resolved = structuredClone(given);
  for (const reuse of resolved.reuses ?? []) {
    if (reuse.scriptText) continue;
    if (script.docId(reuse.url) === null) {
      if (script.footageFile(reuse.url) === null && reuse.script) throw new Error("The earlier case's selected script text is missing. Sync it again in Writer; its whole compilation Doc cannot replace the selected case.");
      continue;
    }
    const id = script.docId(reuse.script ?? reuse.url);
    if (id === null) throw new Error("The reused case is missing its earlier script link.");
    const [html, title] = await read(id);
    // Its own reused scripts in too, at any depth (they were left out).
    const joined = await script.joinCases(script.parse(html), async (doc) => (await read(doc))[0], new Set([id]));
    reuse.scriptBlocks = joined.blocks;
    reuse.scriptTitle ??= title;
  }
  return resolved;
}

/** Which Writer scripts were made into which Edit projects here (`<home>/writer-imports.json`). */
function imports(home: string): Record<string, string> {
  try {
    return JSON.parse(fs.readFileSync(join(home, "writer-imports.json"), "utf8")) as Record<string, string>;
  } catch {
    return {};
  }
}

/** The Edit project made from a script here, while it's still a project: the same project's other mode. */
export function projectFor(app: App, id: string): string | null {
  const project = imports(app.store.home)[id];
  return project !== undefined && app.store.get(project) !== null ? project : null;
}

/** Who started a script, as the cloud's row has it. */
function creatorOf(value: unknown): Creator | null {
  const given = value as { sub?: unknown; name?: unknown; picture?: unknown } | null | undefined;
  if (typeof given?.sub !== "string" || given.sub === "" || typeof given.name !== "string") return null;
  return typeof given.picture === "string" && given.picture !== "" ? { sub: given.sub, name: given.name, picture: given.picture } : { sub: given.sub, name: given.name };
}

/**
 * The handoff's list of Writer's scripts, kept from what changed since its last answer (`writer:scriptChanges`
 * through Edit's route, Dec 6): Home asks for it every minute, and the whole list was every script's row each time
 * (535 scripts, ~1,070 D1 rows a call). Its own cursor, apart from Script mode's (writer/cloud.ts `scriptListing`):
 * Edit's route names a changed script the person may no longer see (`gone`), and another person, relay or set of
 * grants starts it again from the whole list. A relay or Convex without the call (refused, or not there): the whole
 * list, as before.
 */
const handoffListing = writerCloud.scriptListing(
  async (since) => {
    let value: unknown;
    try {
      value = await cloud.query("writer:scriptChanges", since === undefined ? {} : { since });
    } catch (error) {
      // Not known there: an older relay refuses it on this route (403), a relay or Convex without it says so. Anything
      // else (offline, paused, signed out) fails the list as it would have.
      if (error instanceof cloud.ConvexFailure && (error.kind === "function" || (error.kind === "relay" && (error.status === 403 || error.status === 404)))) return null;
      throw error;
    }
    return Option.getOrNull(Schema.decodeUnknownOption(writerCloud.ChangesAnswer)(value));
  },
  async () => {
    const rows = await cloud.query("writer:listScripts", {});
    return (Array.isArray(rows) ? rows : []) as Record<string, unknown>[];
  },
);
/** How the handoff's lists were answered, for tests ("full", "changes", "list"). */
export const handoffPullsForTests = handoffListing.pulls;
export const resetHandoffForTests = (): void => handoffListing.reset();

/** Writer's scripts in the cloud, newest first (deleted ones left out), each with the Edit project made from it here. */
export async function list(
  app: App,
): Promise<{ id: string; title: string; rev: number; updatedAt: number; updatedBy: string | null; createdBy: Creator | null; project: string | null; handoff: { at: number; by: string | null; changed: boolean } | null; clips: number; durationMs: number; built: boolean; builtAt?: number; style: Style | null; compilation: boolean; runFailed: { at: number; error: string } | null; note?: string; test?: boolean; shown?: boolean; channel?: string }[]> {
  const made = imports(app.store.home);
  if (!cloud.enabled()) throw new Error("Writer's scripts need Edit's cloud (the relay token)");
  // Whose list: who's signed in to which relay, with what grants (a grant taken back starts it again, whole).
  const grants = kinds.granted();
  const rows = await handoffListing.rows(`${relay.url()}\n${accounts.creator()?.sub ?? ""}\n${grants === null ? "*" : [...grants].sort().join(",")}`);
  // A commentary's sources are part of it, not scripts of their own (Script mode hides them too): only this Mac's copies say which.
  let sources = new Set<string>();
  // This Mac's copies: one changed here since the cloud's (a rename, a new category) shows as it is here until its push lands.
  let here = new Map<string, { title: string; kind: string | undefined; updatedAt: number; note: string; test: boolean; shown: boolean; channel: string | undefined }>();
  try {
    const local = await writerStore.listAsync(writerStore.dataDir(app.store.home));
    sources = new Set(local.flatMap((one) => (one.inCommentary ? [one.id] : [])));
    here = new Map(local.map((one) => [one.id, { title: one.title, kind: one.kind, updatedAt: one.updatedAt, note: one.note ?? "", test: one.test === true, shown: one.shown === true, channel: one.channel }]));
  } catch {
    // No scripts here yet.
  }
  /** This Mac's copy of `row`'s script when it's newer than the cloud's. */
  const newer = (row: Record<string, unknown>) => {
    const local = here.get(String(row.scriptId ?? ""));
    return local !== undefined && local.updatedAt > Number(row.updatedAt ?? 0) ? local : null;
  };
  // Deleted here, the cloud not told yet (its sync does it in a moment): gone from the list already.
  for (const id of writerCloud.beingDeleted(writerStore.dataDir(app.store.home))) sources.add(id);
  return (Array.isArray(rows) ? rows : [])
    .filter((row) => (row.deletedAt === undefined || row.deletedAt === null) && !sources.has(String(row.scriptId ?? "")))
    .map((row) => ({
      id: String(row.scriptId ?? ""),
      title: newer(row)?.title || String(row.title ?? "Untitled"),
      rev: Number(row.rev ?? 0),
      updatedAt: Number(row.updatedAt ?? 0),
      updatedBy: typeof row.updatedBy === "string" ? row.updatedBy : null,
      // Who started it, as the cloud recorded it from their sign-in (Home shows them on its row).
      createdBy: creatorOf(row.createdBy),
      // From Writer's library row: a built script has its footage cut into clips (a source being researched is one whole clip, or none).
      ...(() => {
        const summary = (row.summary ?? {}) as { clipCount?: unknown; cutInCount?: unknown; draftWords?: unknown; durationMs?: unknown; status?: unknown; kind?: unknown; sourceKind?: unknown; compilation?: unknown; runFailed?: unknown; note?: unknown; test?: unknown; shown?: unknown; channel?: unknown; builtAt?: unknown };
        const clips = typeof summary.clipCount === "number" ? summary.clipCount : 0;
        // Its kind of video, once Writer's row says it (as its script's `kind`): this Mac's, when its copy is newer.
        // A category changed here showed the old one until the push landed, ~8 s later (JJ, Nov 6: "it doesn't change when I click it").
        const kind = newer(row)?.kind ?? summary.kind;
        const style = summary.sourceKind === "commentary" ? "commentary" : typeof kind === "string" && kind !== "" ? styleOf(kind) : null;
        // Over several videos, and whether Claude's last run on it failed (Home's category and Needs you, whichever Mac made it).
        const failed = summary.runFailed as { at?: unknown; error?: unknown } | null | undefined;
        const runFailed = failed && typeof failed.at === "number" && typeof failed.error === "string" ? { at: failed.at, error: failed.error } : null;
        // Its note: this Mac's when it has the script (a note left here shows before its push lands), else the cloud's.
        const note = here.get(String(row.scriptId ?? ""))?.note ?? (typeof summary.note === "string" ? summary.note : "");
        // A test script (writer/store.ts TEST_FILE), hidden on Home unless shown: this Mac's mark when it has the script (just marked here), else the cloud's.
        const mine = here.get(String(row.scriptId ?? ""));
        const test = mine?.test ?? summary.test === true;
        const shown = test && (mine?.shown ?? summary.shown === true);
        const channel = mine?.channel ?? (typeof summary.channel === "string" && summary.channel !== "" ? summary.channel : undefined);
        // When its first build was saved (Home's New), on whichever Mac wrote it.
        const cutIns = typeof summary.cutInCount === "number" ? summary.cutInCount : 0;
        const draftWords = typeof summary.draftWords === "number" ? summary.draftWords : 0;
        // Written means the writing exists: narration cards in a footage script, a draft in a commentary. An import
        // that's merely ready, or a failed build's one source-range clip, is neither; a saved build (`builtAt`) is.
        const written = cutIns > 0 || draftWords > 0 || typeof summary.builtAt === "number";
        return { clips, durationMs: typeof summary.durationMs === "number" ? summary.durationMs : 0, built: written, ...(typeof summary.builtAt === "number" ? { builtAt: summary.builtAt } : {}), style, compilation: summary.compilation === true, runFailed, ...(note !== "" ? { note } : {}), ...(test ? { test: true, ...(shown ? { shown: true } : {}) } : {}), ...(channel ? { channel } : {}) };
      })(),
      // Sent to Edit from Writer ("Send to Edit"), and whether it changed since.
      handoff: (() => {
        const mark = row.handoff as { at?: number; by?: string; rev?: number } | null | undefined;
        if (mark === null || mark === undefined || typeof mark.at !== "number") return null;
        return { at: mark.at, by: typeof mark.by === "string" ? mark.by : null, changed: Number(row.rev ?? 0) > Number(mark.rev ?? 0) };
      })(),
      project: (() => {
        const id = made[String(row.scriptId ?? "")];
        return id !== undefined && app.store.get(id) !== null ? id : null;
      })(),
    }))
    .filter((row) => row.id !== "")
    // Only scripts the signed-in person may make an edit of: a channel's to who was given the channel (kinds.ts, Nov 21),
    // else of styles they may edit; one Writer hasn't given a style yet, to anyone who edits.
    .filter((row) => (row.channel !== undefined ? kinds.mayChannel(row.channel) : row.style === null ? kinds.editsAny() : kinds.mayEdit(row.style)))
    // Those sent to Edit first, newest first.
    .sort((a, b) => Number(b.handoff !== null) - Number(a.handoff !== null) || (b.handoff?.at ?? b.updatedAt) - (a.handoff?.at ?? a.updatedAt));
}

/** A script's body: Script mode's own on this Mac (the same project in its other mode), else read from R2 (the relay presigns it). */
export async function fetchScript(id: string, home: string | null = null): Promise<WriterScript> {
  if (home !== null && writerStore.idOk(id)) {
    try {
      // With its folder cases' masters named from what this Mac shared, even if a pull from an older Edit dropped them.
      const dir = writerStore.scriptDir(writerStore.dataDir(home), id);
      return writerShare.withSharedKeys(dir, writerStore.read(dir)) as unknown as WriterScript;
    } catch {
      // Not on this Mac: the cloud's.
    }
  }
  const row = (await cloud.query("writer:getScript", { scriptId: id })) as Record<string, unknown> | null;
  if (row === null || typeof row.bodyKey !== "string") throw new Error("no such script in Writer's cloud");
  const url = await cloud.presign(row.bodyKey, "GET");
  const answer = await fetch(url);
  if (!answer.ok) throw new Error(`Writer's script didn't download (HTTP ${answer.status})`);
  return (await answer.json()) as WriterScript;
}

/**
 * The script's research (its reports and case files) and case names go to
 * the edit before its import starts, so the edit neither searches nor asks
 * for them again (Oct 29, the user: "everything if started on script side is
 * passed onto edit to save time and money"). Its footage and words are in
 * Edit's registry already (writer/handoff.ts).
 */
export function carryResearch(app: App, scriptId: string, projectId: string): void {
  const dir = writerStore.scriptDir(writerStore.dataDir(app.store.home), scriptId);
  const found = writerResearch.load(dir);
  const reports = found === null ? [] : withDocuments(dir, found).articles;
  const ours = join(app.store.home, "research", projectId, "articles.json");
  if (reports.length > 0 && !fs.existsSync(ours)) {
    fs.mkdirSync(join(app.store.home, "research", projectId), { recursive: true });
    const articles = reports.map((report) => ({ id: createHash("sha256").update(report.url).digest("hex").slice(0, 16), url: report.url, title: report.title, outlet: report.outlet, ...(report.published ? { published: report.published } : {}), summary: report.summary, text: [report.summary, ...report.facts].join("\n") }));
    writeAtomic(ours, JSON.stringify(articles, null, 2));
  }
  let names: string[] = [];
  try {
    const kept = JSON.parse(fs.readFileSync(join(dir, "names.json"), "utf8")) as { names?: unknown };
    names = Array.isArray(kept.names) ? kept.names.filter((name): name is string => typeof name === "string") : [];
  } catch {
    // None listed for the script.
  }
  const live = app.store.get(projectId);
  if (names.length > 0 && live !== null) caseNames.keep(app, live.project, names);
  if (reports.length > 0 || names.length > 0) diag.info("script", `${projectId}: the script's research came along (${reports.length} reports, ${names.length} case names)`);
}

/**
 * What an edit made from a script is for: `channel`, the channel picked in New
 * edit (its project is that channel's, V2's: channels.channelFor); none
 * picked, the script's own channel when it has one, else today's kind of edit.
 * `compilation`: the channel's unless this one differs. `form`: long or short,
 * on a channel whose `short-form` offers both (channels.frameOf).
 */
export type ImportFor = { channel?: unknown; compilation?: unknown; form?: unknown };

async function channelOfImport(given: { channel?: string }, asked: ImportFor): Promise<channels.Channel | null> {
  if (asked.channel !== undefined && asked.channel !== null && asked.channel !== "") return channels.channelFor(asked.channel);
  if (!given.channel) return null;
  return scriptsChannel(given.channel);
}

async function scriptsChannel(key: string): Promise<channels.Channel> {
  if (!agentLibrary.enabled()) throw bad("This script is a channel's: sign in to Edit on this computer, then start its edit again.");
  let channel: channels.Channel;
  try {
    // Signed in: a connection that fails is said by channels.read in its own words, with what to do.
    channel = await channels.read(key);
  } catch (error) {
    // Its 404 names the channel by its key, which means nothing to the person.
    if (error instanceof ApiError && error.status === 404) throw bad("This script's channel isn't in Edit, or isn't shown to your account: ask an admin to give it to you, then start its edit again.");
    throw error;
  }
  if (channel.archived) throw bad(`${channel.title} was put away: an admin can bring it back (add it again), then start its edit again.`);
  return channel;
}

/** Makes an Edit project from a Writer script and starts its import (footage, transcripts, voice-over, layout). */
export async function importScript(app: App, id: string, asked: ImportFor = {}): Promise<{ project: string }> {
  const data = writerStore.dataDir(app.store.home);
  // Never make an edit of a script Writer is still writing, or one whose build failed: the handoff's one
  // source-range clip is only the footage laid out for the import, not a written cut.
  const failedHere = writerStore.idOk(id) && fs.existsSync(join(writerStore.scriptDir(data, id), "script.json")) && writerStore.runFailed(writerStore.scriptDir(data, id)) !== null;
  // Footage a revision brought in and still being heard exactly (writer/exact_after.ts): the edit is made from its exact times, not the captions'.
  if (writerStore.idOk(id)) {
    await exactAfter.settle(data, id);
    // Out of credit, the script stays as it is (its cut, its clips) rather than an edit laid out from rough times that then waits for the same credit.
    if (exactAfter.waitsForCredit(data, id) && exactAfter.pending(data, id)) throw new Error("The chosen footage hasn't been heard exactly yet: the transcription plan is out of credit. The script keeps its cut and Edit tries again every 30 minutes by itself; start the edit once it says the footage was heard.");
  }
  // Its words where the edit's excerpts find them (rough ones and what was heard exactly), so nothing paid for is heard again.
  if (writerStore.idOk(id) && fs.existsSync(join(writerStore.scriptDir(data, id), "script.json"))) {
    const shared = await writerShare.shareWordsNow(data, id).catch((error: unknown) => [`not shared: ${diag.messageOf(error)}`]);
    if (shared.length > 0) diag.info("script", `${id}: before its edit: ${shared.join("; ")}`);
  }
  let given = await fetchScript(id, app.store.home);
  // The same check for a script pulled from the cloud rather than read here.
  const writtenOut = given.commentary ? given.commentary.draft !== undefined : (given.clips ?? []).some((clip) => clip.kind === "cut-in") || given.builtAt !== undefined || (!failedHere && !writerStore.importLayout(given.clips ?? [], given.durationMs));
  if (!writtenOut) throw bad(failedHere ? "This script's build failed, so it isn't written yet. Build it again first." : "This script isn't written yet. Build it first.");
  // A Drive folder case not yet in Edit's originals: its master named now and sent up behind the edit (resumable, in
  // the job table), the edit cutting from the copy here meanwhile. The request answers at once with the project (Nov
  // 20: it uploaded every recording inside this request first, the spinner up for hours on a slow line, no project).
  if (writerShare.unsharedFolder(given) && writerStore.idOk(id) && fs.existsSync(join(writerStore.scriptDir(data, id), "script.json"))) {
    diag.info("script", `${given.title}: its Drive folder cases go up to Edit's cloud behind the edit, cut from ${THIS_MACHINE}'s copies meanwhile`);
    await writerShare.nameShared(data, id);
    writerShare.shareSoon(data, id);
    given = writerShare.withSharedKeys(writerStore.scriptDir(data, id), (await fetchScript(id, app.store.home)) as never, true) as unknown as typeof given;
  }
  const channel = await channelOfImport(given, asked);
  const style = editStyleOf(given, channel);
  // A channel's edit: the channel given is all it takes, whatever its style (kinds.ts, Sphe, Nov 21: it had asked for
  // `edit.<style>` too); one given since this token was issued, a fresh token first. No channel: the kinds rule.
  if (channel !== null ? !(await channels.tokenCarries([channel.key], app.store.home)) : !kinds.mayEdit(style)) {
    throw new Error(channel !== null ? `${channel.title} isn't given to your account yet: ask an admin to give it to you on accounts.spheceo.com.` : kinds.cantMake(`edit.${style}`));
  }
  // Its frame as New edit's on the channel (Nov 21: the channel's `short-form` decides, the person's pick where it
  // offers both); 16:9 with no channel, or on a channel without it, as always.
  const frame = channel === null ? DEFAULT_SETTINGS : await channels.frameOf(channel, asked.form === undefined || asked.form === null ? null : String(asked.form), DEFAULT_SETTINGS);
  const parsed = toParsed(await resolveWriterCases(given));
  const live = app.store.createAs(given.title, style, frame);
  if (channel !== null) {
    // Made with no channel, then given it: the moment between is the channel's (kinds.ts `startingOn`).
    await kinds.startingOn(channel.key, () =>
      app.store.update(live.project.id, "channel", (project) => {
        project.channel = channel.key;
        if (typeof asked.compilation === "boolean" && asked.compilation !== channel.compilation) project.compilation = asked.compilation;
      }),
    );
  }
  await app.store.update(live.project.id, "script", (project) => script.attach(project, `writer:${id}`, parsed));
  // A commentary's evidence for the edit's research (commentary_sources.ts search_broll lists it): the script's own,
  // so an edit made from it on a channel has it too (Nov 21). No add-on answers for it: it's what the script is.
  if (isCommentary(given)) {
    const dir = join(app.store.home, "research", live.project.id);
    fs.mkdirSync(dir, { recursive: true });
    writeAtomic(join(dir, "broll.json"), JSON.stringify({ writer: { id: given.id, title: given.title, sources: (given.commentary?.sources ?? []).filter((source) => source.role === "evidence") } }, null, 2));
  }
  carryResearch(app, id, live.project.id);
  // The two kept in step from here (script_sync.ts): the script remembers its edit and each clip as both have it.
  const own = writerStore.scriptDir(writerStore.dataDir(app.store.home), id);
  if (fs.existsSync(join(own, "script.json")) && scriptSync.follows(given)) writerStore.update(own, (kept) => void (kept.edit = scriptSync.linkOf(live.project.id, kept)), true);
  void script.start(app, live.project.id, false);
  writeAtomic(join(app.store.home, "writer-imports.json"), JSON.stringify({ ...imports(app.store.home), [id]: live.project.id }));
  diag.info("script", `${given.title}: imported from Writer (${parsed.blocks.length} blocks)`);
  return { project: live.project.id };
}

function sorted(value: unknown, status = 200): Response {
  return new Response(stableStringify(value), { status, headers: { "content-type": "application/json" } });
}

export function routes(router: Router<App>): void {
  router.get("/api/writer/handoff", async ({ app }) => {
    try {
      return sorted({ scripts: await list(app) });
    } catch (error) {
      throw new ApiError(400, diag.messageOf(error));
    }
  });
  router.post("/api/writer/handoff/{id}/import", async (context) => {
    const { app, params } = context;
    try {
      const asked = (await context.request.json().catch(() => ({}))) as ImportFor | null;
      return sorted(await importScript(app, params.id ?? "", asked ?? {}));
    } catch (error) {
      throw new ApiError(400, diag.messageOf(error));
    }
  });
}
