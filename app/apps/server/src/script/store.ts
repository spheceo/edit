// Script mode's scripts on disk: `<home>/writer/scripts/<id>/script.json`
// beside the script's own files (footage, the preview, transcripts, research,
// versions, chat), the same body and layout Writer kept, so its cloud copies
// and this Mac's old Writer folder both read here as they are.

import * as fs from "node:fs";

import type { Script, Summary } from "@edit/types/script";

import * as diag from "../diag.ts";
import { writeAtomic } from "../files.ts";
import { breather } from "../thread.ts";
import { join } from "../paths.ts";
import { BUILD } from "../version.ts";
import { isCutIn } from "./blocks.ts";
import * as chat from "./chat.ts";
import { partLinks } from "./parts.ts";

/** Script mode's data folder in Edit's home. */
export const dataDir = (home: string): string => join(home, "writer");

export const scriptsRoot = (data: string): string => join(data, "scripts");

/** A script id is Writer's UUID (hex and hyphens). */
export function idOk(id: string): boolean {
  return id.length > 0 && id.length <= 80 && /^[0-9a-fA-F-]+$/.test(id);
}

export function scriptDir(data: string, id: string): string {
  if (!idOk(id)) throw new Error("Unknown script.");
  return join(scriptsRoot(data), id);
}

export const proxyPath = (dir: string): string => join(dir, "proxy.mp4");

/** The shared keys a save keeps (the cloud's, set when it starts). */
export const hooks = {
  withSharedKeys: (_dir: string, script: Script): Script => script,
  /** A script saved on this Mac (not a cloud pull): its edit follows (script_sync.ts). */
  written: (_script: Script): void => {},
  /** Throws when another computer holds the script's cloud lock (locks.ts: 423, saying who). */
  mayWrite: (_id: string): void => {},
};

function readBody(dir: string): Script {
  let text: string;
  try {
    text = fs.readFileSync(join(dir, "script.json"), "utf8");
  } catch {
    throw new Error("That script is missing.");
  }
  return parseBody(text);
}

function parseBody(text: string): Script {
  try {
    return JSON.parse(text) as Script;
  } catch {
    throw new Error("That script could not be read.");
  }
}

export function read(dir: string): Script {
  return completed(dir, readBody(dir));
}

/** `read`, its file read off the thread's way (only the parse is on it). */
export async function readAsync(dir: string): Promise<Script> {
  let text: string;
  try {
    text = await fs.promises.readFile(join(dir, "script.json"), "utf8");
  } catch {
    throw new Error("That script is missing.");
  }
  return completed(dir, parseBody(text));
}

function completed(dir: string, script: Script): Script {
  script.words ??= [];
  script.clips ??= [];
  script.overview ??= [];
  // A script joined before its recordings kept their links gets them from the import's own list.
  const parts = script.parts ?? [];
  if (parts.some((part) => part.url === undefined)) {
    const links = partLinks(dir, script);
    if (links !== null) parts.forEach((part, index) => (part.url ??= links[index]));
  }
  return script;
}

/**
 * Whether the script itself is written: a footage script has its narration cards (or a build saved it: one cut with no
 * narration at all is written too), a commentary its draft. A compilation's source clips before its build aren't.
 */
export function written(script: Script): boolean {
  return script.commentary ? script.commentary.draft !== undefined : script.clips.some((clip) => isCutIn(clip)) || script.builtAt !== undefined || !importLayout(script.clips, script.durationMs);
}

/**
 * Whether `clips` are only the footage as its import lays it out: no cut-in, and the clips together covering
 * (nearly) all of the footage's known length. A script built before builds were stamped (`builtAt`) that cut
 * the footage down with no narration (an interrogation, a compilation's picks) is written; one with no known
 * length isn't judged unwritten either, as nothing says it is. No clips at all is nothing written.
 */
export function importLayout(clips: readonly { startMs: number; endMs: number; kind?: string }[], durationMs: number | undefined): boolean {
  if (clips.some((clip) => clip.kind === "cut-in")) return false;
  if (clips.length === 0) return true;
  if (typeof durationMs !== "number" || durationMs <= 0) return false;
  const covered = clips.reduce((sum, clip) => sum + Math.max(0, clip.endMs - clip.startMs), 0);
  return covered >= 0.95 * durationMs;
}

/**
 * How the script stands as a piece of writing, separate from its footage's import state. `status` stays the
 * import's on disk ("ready" there means its footage is ready to write from); what the API, CLI and Home show for a
 * ready import is whether Writer is writing it, its build failed before anything was written, it is still to be
 * written, or it is written and ready to edit.
 */
export function writingStatus(importStatus: string, isWritten: boolean, building: boolean, failed: boolean): string {
  if (importStatus !== "ready") return importStatus;
  if (building) return "writing";
  if (!isWritten) return failed ? "failed" : "unwritten";
  return "ready";
}

export function writingState(script: Script, building: boolean, failed: boolean): string {
  return writingStatus(script.status, written(script), building, failed);
}

/** The body as saved: no `proxyPath`, `archive` or `speakerCheck` (they're this Mac's, worked out on reading). */
export function body(script: Script): Script {
  const { proxyPath: _proxy, archive: _archive, speakerCheck: _check, ...rest } = script as Script & { archive?: unknown; speakerCheck?: unknown };
  return rest as Script;
}

export function write(dir: string, script: Script): void {
  hooks.mayWrite(script.id);
  fs.mkdirSync(dir, { recursive: true });
  writeAtomic(join(dir, "script.json"), JSON.stringify(body(hooks.withSharedKeys(dir, script)), null, 2));
  hooks.written(script);
  for (const listener of savedListeners) listener(script);
}

/** Who else hears each save (cut_playback.ts: a watched script's cut renders again). */
export const savedListeners = new Set<(script: Script) => void>();

/** Relabel the saved body without normalizing it or sending changes to its linked edit. */
export function assignChannel(dir: string, channel: string): void {
  const script = readBody(dir);
  hooks.mayWrite(script.id);
  const moved = { ...script, channel, revision: (script.revision ?? 0) + 1, updatedAt: Date.now() };
  writeAtomic(join(dir, "script.json"), JSON.stringify(moved, null, 2));
}

/**
 * Claude's last run on a script, when it ended without finishing: the chat's
 * last answer marked failed ("Claude stopped: …"). Read from the chat, which
 * syncs, so a run that failed on another Mac shows here too (the user, Oct 30:
 * "projects that have failed like this deserve a needs you").
 */
export function runFailed(dir: string): { at: number; error: string } | null {
  const last = chat.read(dir).findLast((turn) => turn.role === "editor");
  return last?.failed === true ? { at: last.at, error: last.text } : null;
}

/**
 * A file still being made (a download, an encode): never synced, and never
 * left to the cloud. A preview piece is encoded as "<name>.partial.mp4"
 * (imports.ts encodePiece), which the old ".partial" test missed: Nov 1, a
 * 498 MB half-encoded piece of an 83-minute recording went up with its script.
 */
export const inTheMaking = (name: string): boolean => name.startsWith(".") || /\.(tmp|partial)$/iu.test(name) || /\.partial\.[^./]+$/iu.test(name);

/** A script's row in the lists; with its folder, also whether Claude's last run on it failed. */
export function summary(script: Script, dir?: string): Summary {
  const cutIns = script.clips.filter(isCutIn).length;
  const failed = dir === undefined ? null : runFailed(dir);
  return {
    id: script.id,
    title: script.title,
    status: script.status,
    stage: script.stage,
    progress: script.progress,
    // Kept short: the cloud refuses a summary over 64 KB, and one long error kept a script out of it (diag.gist).
    error: script.error !== null && script.error.length > 2000 ? diag.gist(script.error, 2000) : script.error,
    durationMs: script.durationMs,
    updatedAt: script.updatedAt,
    wordCount: script.words.length,
    clipCount: script.clips.length - cutIns,
    cutInCount: cutIns,
    building: false,
    sourceKind: script.sourceKind,
    ...(script.decision ? { decision: script.decision } : {}),
    ...((script.missing ?? []).length > 0 ? { missing: script.missing } : {}),
    ...(script.dismissedAt ? { dismissedAt: script.dismissedAt } : {}),
    ...(script.firstBuild ? { firstBuild: true } : {}),
    ...(script.builtAt !== undefined ? { builtAt: script.builtAt } : {}),
    ...(script.status === "error" && script.stuckOn === BUILD ? { retryHelps: false as const } : {}),
    draftWords: 0,
    compilation: script.compilation ?? false,
    // Said either way once the folder's read (null: its last run finished), so the cloud's row shows it was looked at.
    ...(dir === undefined ? {} : { runFailed: failed }),
    ...(script.docExport ? { docExportedAt: script.docExport.exportedAt } : {}),
    docBehind: script.docExport !== undefined && script.docExport.revision < script.revision,
    createdAt: script.createdAt,
    kind: script.kind ?? "interrogation",
    ...(script.channel ? { channel: script.channel } : {}),
    ...(script.trello ? { trello: script.trello } : {}),
    ...(script.createdBy ? { createdBy: script.createdBy } : {}),
    ...(() => {
      const note = dir === undefined ? "" : readNote(dir);
      return note === "" ? {} : { note };
    })(),
    ...(() => {
      const mark = dir === undefined ? NOT_TEST : readTest(dir);
      return mark.test ? { test: true, ...(mark.shown ? { shown: true } : {}) } : {};
    })(),
  };
}

/**
 * Whether it's a test script (Sphe, Nov 14: "there are a lot of dev scripts that also need to go through the hiding"):
 * one a person didn't start (a coding agent, a script, the teaching loop's L7 rounds), hidden on Home as test
 * projects are (dev_projects.ts), and `shown` when brought forth. A file of its own, as the note is: an import or a
 * build writes back the script it holds whole. It syncs with the script's other files.
 */
export const TEST_FILE = "test.json";
const NOT_TEST = { test: false, shown: false };

export function readTest(dir: string): { test: boolean; shown: boolean } {
  try {
    const kept = JSON.parse(fs.readFileSync(join(dir, TEST_FILE), "utf8")) as { test?: unknown; shown?: unknown };
    return { test: kept.test === true, shown: kept.test === true && kept.shown === true };
  } catch {
    return NOT_TEST;
  }
}

/** Marks it (or, `test` false, clears the mark: kept as a file saying so, so the clearing syncs too). */
export function writeTest(dir: string, test: boolean, shown = false): void {
  if (!fs.existsSync(join(dir, "script.json"))) throw new Error("That script isn't on this computer.");
  if (!test && !fs.existsSync(join(dir, TEST_FILE))) return;
  writeAtomic(join(dir, TEST_FILE), JSON.stringify({ test, shown: test && shown, at: Date.now() }));
}

/**
 * A note left on a script from Home's ⋯ (JJ, Nov 8: "to make it easier for one
 * to write a note to self when we're at scale"). Its own file, not a field of
 * script.json: an import or a build writes the script it holds back whole, and
 * would take a note left meanwhile away. It syncs as the script's other files do.
 */
export const NOTE_FILE = "note.json";
export const NOTE_LIMIT = 500;

export function readNote(dir: string): string {
  try {
    const kept = JSON.parse(fs.readFileSync(join(dir, NOTE_FILE), "utf8")) as { note?: unknown };
    return typeof kept.note === "string" ? kept.note : "";
  } catch {
    return "";
  }
}

/** Sets (or, empty, clears) the note; kept as an empty note rather than deleted, so the clearing syncs too. */
export function writeNote(dir: string, note: string): string {
  const given = note.replace(/\p{Cc}+/gu, " ").trim();
  if ([...given].length > NOTE_LIMIT) throw new Error(`Keep a note to ${NOTE_LIMIT} characters.`);
  if (!fs.existsSync(join(dir, "script.json"))) throw new Error("That script isn't on this computer.");
  if (given === "" && !fs.existsSync(join(dir, NOTE_FILE))) return given;
  writeAtomic(join(dir, NOTE_FILE), JSON.stringify({ note: given, at: Date.now() }));
  return given;
}

/** Every script here, newest change first; footage a commentary was written from carries that commentary's title. */
/**
 * A script's row and the scripts its commentary uses, read again only when
 * its script.json or chat.json has changed (inode, size, mtime in ns). Every
 * list parsed every script (Nov 7, Sphe's Mac: 89 scripts, 217 MB of JSON),
 * and Home asks for it every few seconds (the scripts and the handoff): with
 * Edit's other state it held the server 7–20 s at a time.
 */
const listedCache = new Map<string, { stamp: string; row: Summary; title: string; sources: string[] }>();

function stampOf(path: string): string {
  try {
    const stats = fs.statSync(path, { bigint: true });
    return `${stats.ino}:${stats.size}:${stats.mtimeNs}`;
  } catch {
    return "none";
  }
}

type Listed = { stamp: string; row: Summary; title: string; sources: string[] };

const INDEX_VERSION = 1;
const indexLoaded = new Set<string>();

const indexPath = (data: string): string => join(data, "scripts-index.json");

/** Loads the persisted summary index into memory once per `data` dir (<3 ms for 200 scripts). */
function loadIndex(data: string): void {
  if (indexLoaded.has(data)) return;
  indexLoaded.add(data);
  try {
    const raw = JSON.parse(fs.readFileSync(indexPath(data), "utf8")) as { v?: unknown; entries?: Record<string, Listed> };
    if (raw.v !== INDEX_VERSION || typeof raw.entries !== "object" || raw.entries === null) return;
    const root = scriptsRoot(data);
    for (const [name, entry] of Object.entries(raw.entries)) {
      if (typeof entry?.stamp !== "string" || typeof entry?.row?.id !== "string") continue;
      const dir = join(root, name);
      if (!listedCache.has(dir)) listedCache.set(dir, entry);
    }
  } catch {
    // No index yet or corrupted: rebuilt cleanly by `prime` / `list`.
  }
}

/** Persists `data`'s current cached script summaries so restarts skip re-parsing unchanged multi-MB scripts. */
function saveIndex(data: string, names: string[]): void {
  const root = scriptsRoot(data);
  const entries: Record<string, Listed> = {};
  for (const name of names) {
    const kept = listedCache.get(join(root, name));
    if (kept !== undefined) entries[name] = kept;
  }
  try {
    fs.mkdirSync(data, { recursive: true });
    writeAtomic(indexPath(data), JSON.stringify({ v: INDEX_VERSION, entries }));
  } catch {
    // Non-fatal: the index is purely a startup cache.
  }
}

const stampIn = (dir: string): string => `${stampOf(join(dir, "script.json"))}|${stampOf(join(dir, "chat.json"))}|${stampOf(join(dir, NOTE_FILE))}|${stampOf(join(dir, TEST_FILE))}`;

function keepListed(dir: string, stamp: string, script: Script): Listed {
  const sources = (script.commentary?.sources ?? []).flatMap((source) => (source.origin.startsWith("writer:") ? [source.origin.slice("writer:".length)] : []));
  const kept = { stamp, row: summary(script, dir), title: script.title, sources };
  listedCache.set(dir, kept);
  return kept;
}

function listedIn(dir: string): Listed | null {
  const stamp = stampIn(dir);
  const had = listedCache.get(dir);
  if (had !== undefined && had.stamp === stamp) return had;
  let script: Script;
  try {
    script = read(dir);
  } catch {
    listedCache.delete(dir);
    return null;
  }
  return keepListed(dir, stamp, script);
}

/**
 * A script's row as last read, while its files are as they were then (only their stamps are looked at), else null:
 * for passes over every script that need only its state or when it last changed (writer/storage.ts), after `prime`.
 */
export function rowOf(dir: string): Summary | null {
  const had = listedCache.get(dir);
  return had !== undefined && had.stamp === stampIn(dir) ? had.row : null;
}

/**
 * Reads every script here not read since it last changed, one at a time, each file read asynchronously and a breath
 * between, into what `list` keeps (Dec 1, #26: a list on a just-started Edit parsed every script in one go, 0.9 s for
 * 41 scripts on mandalorian and GET /api/writer/scripts held an 8 GB Mac 15 s; a start also parsed every script
 * once more, all at once, to name old folder cases' masters). `each` is given each script read (the stamping of
 * those masters, writer/index.ts). `list` afterwards only looks at the files' stamps.
 */
export function prime(data: string, each?: (dir: string, script: Script) => void): Promise<void> {
  // One at a time: Home asks every few seconds, and a second read of the same scripts meanwhile is all waste.
  const going = priming.get(data);
  if (going !== undefined && each === undefined) return going;
  const run = (going ?? Promise.resolve()).then(() => primeNow(data, each)).finally(() => {
    if (priming.get(data) === run) priming.delete(data);
  });
  priming.set(data, run);
  return run;
}

const priming = new Map<string, Promise<void>>();

async function primeNow(data: string, each: ((dir: string, script: Script) => void) | undefined): Promise<void> {
  loadIndex(data);
  const root = scriptsRoot(data);
  let entries: fs.Dirent[];
  try {
    entries = await fs.promises.readdir(root, { withFileTypes: true });
  } catch {
    return;
  }
  const breathe = breather();
  const names: string[] = [];
  let dirty = false;
  for (const entry of entries) {
    if (!entry.isDirectory()) continue;
    names.push(entry.name);
    const dir = join(root, entry.name);
    const stamp = stampIn(dir);
    // Skip parsing unchanged scripts already present in memory or the persisted index.
    if (listedCache.get(dir)?.stamp === stamp) continue;
    let script: Script;
    try {
      script = await readAsync(dir);
    } catch {
      // Not a script (any more): the list leaves it out.
      continue;
    }
    await breathe();
    each?.(dir, script);
    try {
      const after = stampIn(dir);
      // If `each` rewrote the script on disk, re-read it once so the persisted summary matches the updated stamp.
      const latest = after === stamp ? script : await readAsync(dir);
      if (stampIn(dir) === after) {
        keepListed(dir, after, latest);
        dirty = true;
      }
    } catch {
      // A body its row can't be made from: the list says why, as it did before.
    }
    await breathe();
  }
  if (dirty || !fs.existsSync(indexPath(data))) saveIndex(data, names);
}

/** `list`, every script that changed since it was last read read first, off the thread's way (`prime`). */
export async function listAsync(data: string, archived?: (id: string) => Summary["archive"] | undefined): Promise<Summary[]> {
  await prime(data);
  return list(data, archived);
}

export function list(data: string, archived: (id: string) => Summary["archive"] | undefined = () => undefined): Summary[] {
  loadIndex(data);
  const root = scriptsRoot(data);
  fs.mkdirSync(root, { recursive: true });
  const rows: Summary[] = [];
  const usedBy = new Map<string, string>();
  for (const entry of fs.readdirSync(root, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue;
    const dir = join(root, entry.name);
    const listed = listedIn(dir);
    if (listed === null) continue;
    for (const id of listed.sources) if (!usedBy.has(id)) usedBy.set(id, listed.title);
    // A copy: callers add to their rows.
    const row = { ...listed.row };
    const archive = archived(row.id);
    if (archive) row.archive = archive;
    rows.push(row);
  }
  for (const row of rows) {
    const title = usedBy.get(row.id);
    if (title !== undefined) row.inCommentary = title;
  }
  return rows.sort((a, b) => b.updatedAt - a.updatedAt);
}

/** The files scripts here play from (their originals), wherever they are. */
export function originals(data: string): Set<string> {
  const out = new Set<string>();
  for (const id of ids(data)) {
    try {
      const script = read(scriptDir(data, id));
      if (script.originalPath) out.add(script.originalPath);
    } catch {
      // Not a script any more.
    }
  }
  return out;
}

/** Every script's id here. */
export function ids(data: string): string[] {
  try {
    return fs.readdirSync(scriptsRoot(data), { withFileTypes: true }).flatMap((entry) => (entry.isDirectory() && idOk(entry.name) ? [entry.name] : []));
  } catch {
    return [];
  }
}

export function remove(data: string, id: string): void {
  fs.rmSync(scriptDir(data, id), { recursive: true, force: true });
}

/** Saves a change to a script read fresh from disk: `change` edits it; the revision goes up unless `keepRevision`. */
export function update(dir: string, change: (script: Script) => void, keepRevision = false): Script {
  const script = read(dir);
  change(script);
  if (!keepRevision) script.revision++;
  script.updatedAt = Date.now();
  write(dir, script);
  return script;
}

