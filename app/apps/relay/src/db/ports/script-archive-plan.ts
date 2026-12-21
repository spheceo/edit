/**
 * Which idle scripts the footage sweep archives (script-archive.ts), worked out from what the deployment holds:
 * Nine days after a team visit or Done, fifteen for older clients. Restore
 * comes from the sources checked at archive time (storage.rs `bring_back`).
 *
 * A script is archived when all of these hold: not deleted; not archived already; idle for the same grace period as an edit (its last
 * save, and its Done or undone mark on Home, as `holds` reads them); nobody holding its lease (`SCRIPT_LOCK_PREFIX` + id); ready;
 * made from YouTube, Drive or a compilation (a disk's file or a commentary's can't come back); with footage in the cloud
 * to free; and every recording its preview is made from told apart from any other, so Edit fetches the same again:
 *
 * - youtube: its `edit-shared.json` names its video (`youtube:<id>`);
 * - drive: every recording its `drive/manifest.json` lists (the person's skips, what failed, and what wasn't chosen
 *   aside) has its size listed, or its hash in Edit's originals (`edit-shared.json`), or its size as the script's own
 *   sync kept it (its row's files);
 * - compilation: every video its `compilation/videos.json` lists (skips and what failed aside: the list's `missing` and
 *   the script's) is a YouTube video or individual Drive file. Edit takes one back only when the piece it makes from
 *   it is as long as the part the words were heard on;
 * - and it has a length (its summary's `durationMs`), and every footage file its row names is one Edit fetches again
 *   or makes again (`whyNotFetched`): its preview, a compilation's kept video (`compilation/NN.ext`, by its link), a
 *   Drive case's recording (`drive/NN.ext`, told as above), or what's made from the preview (a transcription's sound, a
 *   stretch's exact cut, pieces, a download left partway).
 *
 * A reused case is a YouTube or Drive link by how it's added. What goes is only what storage.rs `is_footage` names
 * (video and sound) under the script's own `SCRIPT_KEYS` `scripts/<id>/files/`, and only what R2 still holds (a key a Mac's
 * "Go on without it" left named but the last archive deleted isn't counted): its body, transcripts,
 * `edit-shared.json` and every other small file stay. When it can't tell, it doesn't archive.
 */

import type { Activity } from "./activity";
import { DAY, idleDays } from "./footage-plan";
import { SCRIPT_KEYS } from "../../script_names";

/** Who the archive says archived it (Edit's banner, and the relay keeping it until Edit says the footage is back). */
export const ARCHIVED_BY = "the footage sweep";
/**
 * The cleanup queue's kind for a script's footage the archive let go: the name it was first queued under (nightly-143),
 * kept as it is, like the names in script_names.ts, so rows queued before the rename are still deleted (cloud.ts
 * `emptyCleanups`). Only this relay reads it.
 */
export const SCRIPT_CLEANUP_KIND = "writer-footage";
/** The kinds of script whose recordings can come back from where they came from. */
export const ARCHIVE_KINDS = new Set(["youtube", "drive", "compilation"]);

/** storage.rs `is_footage`: edit_engine's video and sound extensions, a transport stream and a part. */
const FOOTAGE_EXTENSIONS = new Set(["mp4", "mov", "m4v", "mkv", "webm", "avi", "mts", "mxf", "wav", "mp3", "m4a", "aac", "flac", "aif", "aiff", "ogg", "opus", "ts", "part"]);

export interface ScriptFile {
  name: string;
  key: string;
  size: number;
}

/** A script as the archive sees it. */
export interface ArchiveScript extends Activity {
  done?: boolean;
  scriptId: string;
  title: string;
  rev: number;
  updatedAt: number;
  /** Every write moves it: the row as the plan read it. */
  changedAt: number;
  /** Its Done or undone mark on Home (`editLater`'s `script:<id>`), when there is one. */
  laterAt: number | null;
  /** Its lease's end (`editLocks`' `SCRIPT_LOCK_PREFIX` + id), when there is one. */
  lockedUntil: number | null;
  deleted: boolean;
  archived: boolean;
  /** Its summary's `sourceKind` and `status`. */
  kind: string;
  status: string;
  /** Its summary's `durationMs` (0: none). */
  durationMs: number;
  /** Its summary's `missing`: the ids of what failed (a compilation's place, a Drive recording's id). */
  missing: string[];
  files: ScriptFile[];
}

/** The small files the check reads, as text (null: the script has none, or it couldn't be read). */
export interface ArchiveSmall {
  shared: string | null;
  manifest: string | null;
  videos: string | null;
}

export const isFootage = (name: string): boolean => {
  const at = name.lastIndexOf(".");
  return at >= 0 && FOOTAGE_EXTENSIONS.has(name.slice(at + 1).toLowerCase());
};

const SCRIPT_ID = /^[0-9A-Fa-f-]{1,80}$/;

/** A key the archive may delete: a footage file under some script's own `SCRIPT_KEYS` `scripts/<id>/files/`, nothing else. */
export function scriptFootageTarget(target: string, scriptId?: string): boolean {
  if (target.length > 1024 || /[\u0000-\u001f\u007f\\]/.test(target)) return false;
  if (!target.startsWith(SCRIPT_KEYS)) return false;
  const segments = target.slice(SCRIPT_KEYS.length).split("/");
  if (segments.some((segment) => segment === "" || segment === "." || segment === "..")) return false;
  const [scripts, id, files, ...rest] = segments;
  if (scripts !== "scripts" || files !== "files" || id === undefined || !SCRIPT_ID.test(id) || rest.length === 0) return false;
  if (scriptId !== undefined && id !== scriptId) return false;
  return isFootage(rest[rest.length - 1]!);
}

/** A script's footage in the cloud: what its row names that's video or sound, at a key of its own. */
export function footageOf(script: Pick<ArchiveScript, "scriptId" | "files">): ScriptFile[] {
  const seen = new Set<string>();
  return script.files.filter((file) => {
    if (!isFootage(file.name) || !scriptFootageTarget(file.key, script.scriptId) || seen.has(file.key)) return false;
    seen.add(file.key);
    return true;
  });
}

/** A real visit supersedes the legacy save clock. Review work also extends the grace period. */
export const lastTouched = (script: Activity & Pick<ArchiveScript, "updatedAt" | "laterAt">): number => Math.max(script.activityAt ?? Math.max(script.updatedAt, script.legacySeenAt ?? 0), script.laterAt ?? 0, script.reviewAt ?? 0);

/** Why it isn't archived on what the database alone says (null: it may be, once its recordings are told). */
export function whyNotYet(script: ArchiveScript, now: number): string | null {
  if (script.deleted) return "deleted";
  if (script.archived) return "archived already";
  if (!ARCHIVE_KINDS.has(script.kind)) return script.kind === "file" ? "a file from someone's disk" : `a ${script.kind || "script with no footage kind"}`;
  if (script.status !== "ready") return "not ready";
  if (!(script.durationMs > 0)) return "no length to check it by";
  if ((script.openNotes ?? 0) > 0) return "unresolved feedback";
  const days = idleDays(script, !!script.done);
  if (now - lastTouched(script) < days * DAY) return `touched in the last ${days} days`;
  if (script.lockedUntil !== null && script.lockedUntil > now) return "someone has it open";
  if (footageOf(script).length === 0) return "no footage in the cloud";
  return null;
}

/** The small files `whyNotBack` reads for it, by their names in the script's folder. */
export function smallOf(script: Pick<ArchiveScript, "kind">): (keyof ArchiveSmall)[] {
  return script.kind === "drive" ? ["shared", "manifest"] : script.kind === "compilation" ? ["shared", "videos"] : ["shared"];
}

export const SMALL_NAMES: Record<keyof ArchiveSmall, string> = { shared: "edit-shared.json", manifest: "drive/manifest.json", videos: "compilation/videos.json" };

const parsed = (text: string | null): unknown => {
  if (text === null) return undefined;
  try {
    return JSON.parse(text) as unknown;
  } catch {
    return undefined;
  }
};

const record = (value: unknown): Record<string, unknown> | null => (typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, unknown>) : null);

/** A YouTube video's id in a link, as Edit's `sources::video_id` reads it. */
export function youtubeId(url: string): string | null {
  let parsedUrl: URL;
  try {
    parsedUrl = new URL(url.trim());
  } catch {
    return null;
  }
  const host = parsedUrl.hostname.toLowerCase().replace(/^(www\.|m\.|music\.)/, "");
  const parts = parsedUrl.pathname.split("/").filter((part) => part !== "");
  let id: string | null | undefined = null;
  if (host === "youtu.be") id = parts[0];
  else if (host === "youtube.com" || host === "youtube-nocookie.com") {
    if (parts[0] === "watch") id = parsedUrl.searchParams.get("v");
    else if (parts[0] === "shorts" || parts[0] === "live" || parts[0] === "embed" || parts[0] === "v") id = parts[1];
  }
  return typeof id === "string" && /^[A-Za-z0-9_-]{11}$/.test(id) ? id : null;
}

/** A Drive link's file or folder, as Edit's `trello::drive_link` and `drive_import::file_id` read it. */
export function driveOf(url: string): { folder: boolean; id: string } | null {
  const given = url.trim();
  const rest = given.replace(/^https?:\/\//, "");
  if (rest === given) return null;
  const slash = rest.indexOf("/");
  const host = slash < 0 ? rest : rest.slice(0, slash);
  if (host !== "drive.google.com" && host !== "drive.usercontent.google.com") return null;
  const ok = (id: string | undefined) => id !== undefined && id.length > 10 && id.length <= 200 && /^[A-Za-z0-9_-]+$/.test(id);
  const folder = /\/folders\/([^/?#]+)/.exec(rest)?.[1];
  if (host === "drive.google.com" && folder !== undefined) return ok(folder) ? { folder: true, id: folder } : null;
  const file = /\/file\/d\/([A-Za-z0-9_-]+)/.exec(rest)?.[1] ?? /[?&]id=([A-Za-z0-9_-]+)/.exec(rest)?.[1];
  return ok(file) ? { folder: false, id: file! } : null;
}

/** imports.rs `extension`: a recording's extension as its file in the case keeps it. */
const extensionOf = (name: string): string => {
  const at = name.lastIndexOf(".");
  const ext = at < 0 ? "" : name.slice(at + 1).toLowerCase();
  return ext !== "" && ext.length <= 5 && /^[a-z0-9]+$/.test(ext) ? ext : "mp4";
};

const strings = (value: unknown): string[] => (Array.isArray(value) ? value.filter((one): one is string => typeof one === "string") : []);

/** What isn't in the preview (storage.rs `left_out`): the person's skips, and what failed, the list's and the script's. */
const leftOut = (kept: Record<string, unknown>, script: Pick<ArchiveScript, "missing">): Set<string> => new Set([...strings(kept.skipped), ...strings(kept.missing), ...script.missing]);

/** Footage made from the preview (storage.rs `made_from_preview`): made again when it's needed, never fetched. */
export const madeFromPreview = (name: string): boolean => ["exact/", "pieces/", "transcript/"].some((folder) => name.startsWith(folder)) || name.endsWith(".part") || name.includes(".partial.");

/** The `edit-shared.json` entries: each source in Edit's originals, its key, and its file in the folder. */
function sharedOf(text: string | null): { source: string; key: string; file: string | null }[] | null {
  const value = parsed(text);
  if (!Array.isArray(value)) return null;
  return value.flatMap((entry) => {
    const one = record(entry);
    if (one === null || typeof one.source !== "string" || typeof one.key !== "string") return [];
    return [{ source: one.source, key: one.key, file: typeof one.file === "string" ? one.file : null }];
  });
}

/** Why its recordings can't all be told to come back the same (null: they can). */
export interface RestoreSource { source: string; size?: number }

export function whyNotBack(script: Pick<ArchiveScript, "scriptId" | "kind" | "files" | "missing">, small: ArchiveSmall, sources: RestoreSource[] = []): string | null {
  return whyNotTold(script, small, sources) ?? whyNotFetched(script, small);
}

/** Why a footage file its row names isn't one Edit fetches again or makes again (null: every one is). */
export function whyNotFetched(script: Pick<ArchiveScript, "scriptId" | "kind" | "files" | "missing">, small: ArchiveSmall): string | null {
  const videos = record(parsed(small.videos));
  const manifest = record(parsed(small.manifest));
  for (const file of footageOf(script)) {
    const name = file.name;
    if (name === "proxy.mp4" || madeFromPreview(name)) continue;
    const kept = /^(compilation|drive)\/(\d{2})\.[A-Za-z0-9]{1,5}$/.exec(name);
    if (kept?.[1] === "compilation" && script.kind === "compilation") {
      const entry = record((Array.isArray(videos?.videos) ? (videos.videos as unknown[]) : [])[Number(kept[2])]);
      const url = typeof entry?.url === "string" ? entry.url : "";
      if (youtubeId(url) !== null || driveOf(url) !== null) continue;
    }
    if (kept?.[1] === "drive" && script.kind === "drive" && Array.isArray(manifest?.recordings) && Number(kept[2]) < manifest.recordings.length) continue;
    return `${name} isn't a file Edit fetches again`;
  }
  return null;
}

function whyNotTold(script: Pick<ArchiveScript, "kind" | "files" | "missing">, small: ArchiveSmall, sources: RestoreSource[]): string | null {
  const shared = sharedOf(small.shared);
  if (script.kind === "youtube") {
    if (shared === null) return "its edit-shared.json couldn't be read";
    const videos = shared.filter((one) => /^youtube:[A-Za-z0-9_-]{11}$/.test(one.source));
    if (!videos.length) return "it names no YouTube video";
    for (const video of videos) sources.push({ source: video.source });
    return null;
  }
  if (script.kind === "drive") {
    const manifest = record(parsed(small.manifest));
    const recordings = Array.isArray(manifest?.recordings) ? (manifest.recordings as unknown[]) : null;
    if (manifest === null || recordings === null || recordings.length === 0) return "its drive/manifest.json couldn't be read";
    const skipped = leftOut(manifest, script);
    const chosen = Array.isArray(manifest.chosen) ? new Set(strings(manifest.chosen)) : null;
    const hashed = new Set((shared ?? []).filter((one) => /^edit\/originals\/sha256\/[0-9a-fA-F]{64}\//.test(one.key) && one.file !== null).map((one) => one.file!));
    const kept = new Map(script.files.map((file) => [file.name, file.size]));
    let left = 0;
    for (const [index, entry] of recordings.entries()) {
      const one = record(entry);
      const id = typeof one?.id === "string" ? one.id : "";
      if (id === "") return "a recording its manifest lists has no Drive id";
      if (skipped.has(id) || (chosen !== null && !chosen.has(id))) continue;
      left += 1;
      const name = `drive/${String(index).padStart(2, "0")}.${extensionOf(typeof one!.name === "string" ? one!.name : "")}`;
      const size = typeof one!.size === "number" ? one!.size : 0;
      const bytes = size || kept.get(name);
      sources.push({ source: `drive:${id}`, ...(bytes ? { size: bytes } : {}) });
      if (size > 0 || hashed.has(name) || (kept.get(name) ?? 0) > 0) continue;
      return "a recording is listed with no size or hash, so Drive's file can't be told from another";
    }
    return left > 0 ? null : "every recording was skipped";
  }
  if (script.kind === "compilation") {
    const videos = record(parsed(small.videos));
    const listed = Array.isArray(videos?.videos) ? (videos.videos as unknown[]) : null;
    if (videos === null || listed === null || listed.length === 0) return "its compilation/videos.json couldn't be read";
    const skipped = leftOut(videos, script);
    let left = 0;
    for (const [index, entry] of listed.entries()) {
      if (skipped.has(String(index))) continue;
      const url = typeof record(entry)?.url === "string" ? (record(entry)!.url as string) : "";
      const youtube = youtubeId(url);
      const drive = driveOf(url);
      if (youtube) sources.push({ source: `youtube:${youtube}` });
      else if (drive?.folder) return "a Drive folder alone cannot verify its recordings";
      else if (drive) sources.push({ source: `drive:${drive.id}` });
      else return "a video isn't a YouTube or Drive link";
      left += 1;
    }
    return left > 0 ? null : "every video was skipped";
  }
  return `a ${script.kind} script`;
}

/** What the archive writes on the row. */
export const archivedOf = (now: number, freedBytes: number) => ({ at: now, by: ARCHIVED_BY, freedBytes });
