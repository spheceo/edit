/**
 * Who may do what in Edit's cloud. The audit (Oct 23): any signed-in account,
 * a subtitler's or a stolen hour-long token, could call any `edit:` function
 * (`deleteProject`, a forced `acquireLock`) and read, write, list or delete
 * any key under `edit/`. Now:
 *
 * - only the `edit:` functions Edit calls, each as its kind;
 * - reads and writes respect the channel, kind and any creator restriction
 *   (db/access.ts), judged against the saved summary and creator;
 * - a project is deleted only by who started it, or an admin;
 * - keys are written only where Edit writes them, deleted and listed beyond
 *   the analysis only by an admin, and a project's own keys (its reviews and
 *   cover) follow the project's kind.
 *
 * Footage keys are named by their content (a Drive file, a hash), shared by
 * every project that uses them, so they can't be tied to one project.
 */
import type { Caller } from "./auth";

export const isAdmin = (found: Caller) => found.kind === "person" && found.admin;

/** Whether `perms` hold any channel, in full or by its label: each is work of its own, whatever kinds they hold (kinds.ts `anyChannel`). */
export const holdsAnyChannel = (perms: Iterable<string>): boolean => {
  for (const perm of perms) if (perm.startsWith("channel.")) return true;
  return false;
};

/** The `edit:` functions Edit calls, each as its kind. */
export const EDIT_CALLS = new Map<string, string>([
  ["edit:listProjects", "query"], ["edit:getProject", "query"], ["edit:uploadUrl", "mutation"], ["edit:commitProject", "mutation"],
  ["edit:deleteProject", "mutation"], ["edit:acquireLock", "mutation"], ["edit:renewLock", "mutation"], ["edit:releaseLock", "mutation"],
  ["edit:clearRestore", "mutation"], ["edit:getMedia", "query"], ["edit:listMedia", "query"], ["edit:putMedia", "mutation"],
  // Home's Later: what someone set aside, the team's (who set it aside comes from the token).
  ["edit:listLater", "query"], ["edit:setLater", "mutation"], ["edit:clearLater", "mutation"],
  // Home's New and Changed: when each person last opened an edit, a script or an idea (whose marks they are comes from the token).
  ["edit:listSeen", "query"], ["edit:markSeen", "mutation"],
  ["edit:markActivity", "mutation"],
  // The team's own notes on an edit, left in Edit at the playhead for the agent (who left one comes from the token).
  ["edit:listNotes", "query"], ["edit:addNote", "mutation"], ["edit:editNote", "mutation"], ["edit:removeNote", "mutation"],
  ["edit:sendNotes", "mutation"], ["edit:resolveNote", "mutation"],
  // Edit V2's cloud (the library): a project's coded effects, the templates and the agent's skills, each a list of
  // versions with one in use (who saved one comes from the token; mamagi refuses a project's to who can't open it,
  // and a template's or a skill's to who isn't a teacher).
  ["edit:listLibrary", "query"], ["edit:libraryVersions", "query"], ["edit:libraryVersionsSince", "query"], ["edit:libraryVersion", "query"],
  ["edit:saveLibraryVersion", "mutation"], ["edit:setLibraryCurrent", "mutation"], ["edit:archiveLibrary", "mutation"],
  // Channels (mamagi's channels.ts): the team's YouTube channels and their lanes (who changed one comes from the token;
  // mamagi refuses a change to anyone but a teacher).
  ["channels:listChannels", "query"], ["channels:getChannel", "query"],
  ["channels:saveChannel", "mutation"], ["channels:setChannel", "mutation"], ["channels:archiveChannel", "mutation"],
  // A placeholder (a channel not on YouTube yet), and linking it to its YouTube channel once it's made.
  ["channels:addPlaceholder", "mutation"], ["channels:linkChannel", "mutation"],
  // Channel groups (mamagi's groups.ts): channels sharing one style, taught once (a teacher's to change).
  ["groups:listGroups", "query"], ["groups:makeGroup", "mutation"], ["groups:setGroup", "mutation"], ["groups:addChannel", "mutation"],
  ["groups:removeChannel", "mutation"], ["groups:archiveGroup", "mutation"], ["groups:moveIntoGroup", "mutation"],
]);

/** Calls that change a project, or read its notes (refused outside the caller's kinds). */
export const PROJECT_WRITES = new Set([
  "edit:commitProject", "edit:deleteProject", "edit:acquireLock", "edit:clearRestore",
  // A project's notes, read or written, are its own: only for who may work on it.
  "edit:listNotes", "edit:addNote", "edit:editNote", "edit:removeNote", "edit:sendNotes", "edit:resolveNote",
]);

/**
 * Problem reports sent from Edit's Report a problem (the error, the log, how
 * long things took): anyone signed in writes one, only an admin reads or
 * lists them (they hold another person's log).
 */
export const REPORTS = "edit/reports/";

/** Why `found` may not read `key` when it's a problem report (null: they may). */
export function reportRefused(found: Caller, key: string): string | null {
  return key.startsWith(REPORTS) && !isAdmin(found) ? "Only an admin reads problem reports." : null;
}

/** An idea's pictures (ideas/images.ts): read and written only by someone who works on ideas. */
export const IDEAS = "edit/ideas/";

/** A thumbnail's pictures and the team's overlays (Nov 2): the same people as ideas, the repackagers. */
export const THUMBNAILS = "edit/thumbnails/";

/**
 * Why `found` may not touch `key` when it's an idea's or a thumbnail's picture
 * (null: they may). Who works on ideas at all: an `ideas.*` capability, or a
 * channel given to them, whose ideas and thumbnails are theirs with it (Sphe,
 * Nov 21; Edit's ideas/routes.ts `mayIdeas`). A picture's key names its idea
 * or thumbnail, not a channel or a workspace, so it's judged as `ideas.*`
 * always was. The individual row check follows in cloud.ts.
 */
export function ideaRefused(found: Caller, key: string): string | null {
  if ((!key.startsWith(IDEAS) && !key.startsWith(THUMBNAILS)) || found.kind !== "person" || found.admin || found.perms.some((perm) => perm.startsWith("ideas.")) || holdsAnyChannel(found.perms)) return null;
  return "Your account can't work on ideas yet: ask an admin for a channel at accounts.spheceo.com.";
}

/**
 * A channel's own files (Nov 16: its watermark, uploaded on its page, at
 * `edit/channels/<key>/watermark/<sha256>.<ext>`): read by who sees the
 * channel in full, written by a teacher who does (mamagi's channels.ts rules:
 * someone given only its label never sees its logo, which says whose it is).
 */
export const CHANNELS = "edit/channels/";

/** Why `found` may not touch `key` when it's a channel's file (null: they may). */
export function channelRefused(found: Caller, op: "read" | "write", key: string): string | null {
  if (!key.startsWith(CHANNELS) || isAdmin(found)) return null;
  const channel = /^edit\/channels\/([a-z0-9][a-z0-9-]{0,39})\//.exec(key)?.[1];
  if (channel === undefined) return "That isn't a channel's file.";
  const perms = found.kind === "person" ? found.perms : [];
  if (!perms.includes(`channel.${channel}`) || perms.includes(`channel.${channel}.label`)) return "That channel isn't shown to your account in full: an admin can give it to you at accounts.spheceo.com.";
  if (op === "write" && !perms.includes("agent.teach")) return "Only a teacher changes a channel's watermark: an admin can make you one at accounts.spheceo.com.";
  return null;
}

/** The farm's snapshots of an export (`<prefix><project>/<sha256>.json`, and its watermark's picture beside it): a project's own keys. */
export const FARM_SNAPSHOTS = "edit/farm-snapshots/";
export const FOOTAGE_RECOVERY = "edit/footage-recovery/";

/** Older installed builds can still read their subtitle model. */
export const READ_ONLY = ["edit/models/"];

/** Where Edit writes in R2 (cloud_media.ts, reviews.ts, reports, ideas). */
export const WRITABLE = [
  "edit/originals/", "edit/proxies/", "edit/excerpts/", "edit/analysis/", "edit/sound/",
  // A long video's proxy in pieces (proxy_pieces.ts): its layout, head and each piece's picture and sound.
  "edit/pieces/",
  // A project's chat (chat_sync.ts), its finished exports (exports.ts), scrub strips (cloud_media.ts) and
  // research (research_cloud.ts). Only admins could write them before Nov 4, so a teammate's never went up.
  "edit/chats/", "edit/exports/", "edit/scrub/", "edit/research/",
  // A project's teaching draft (teaching_draft.ts): what its agent may be asked to teach later, kept as its chat is.
  "edit/drafts/",
  "edit/reviews/",
  // A long recording to be heard by link (transcribe_jobs.ts); the relay deletes it once heard.
  "edit/transcribe/",
  // Edit V2's cloud: the library's files (effects' and templates'), each by its content (library.ts).
  "edit/library/",
  // Footage with a re-uploader's text taken out (text_removal.ts), by file and seconds: never paid for twice.
  "edit/cleaned/",
  // An agent chat's pictures (chat_pictures.ts), by project and content, so another computer shows them.
  "edit/chat-pictures/",
  // An export's chunks in the shared encoder profile (export_farm.ts), by content: any machine reuses any machine's.
  "edit/render-chunks/",
  // A split export's frozen edit and its watermark's picture (export_farm.ts), by project: one prefix, so an R2
  // lifecycle rule expires them (Nov 30; they were under the project's exports).
  FARM_SNAPSHOTS, FOOTAGE_RECOVERY,
  REPORTS, IDEAS, THUMBNAILS, CHANNELS,
];

/**
 * Project bodies (db/bodies.ts, D1_REWRITE.md "Project bodies"): each
 * project's JSON, every revision, under `edit/projects/`. Read only through
 * the project's own authorised path (`edit:getProject`'s `bodyUrl`, after its
 * access check), never by key through the generic R2 routes, admins included:
 * those checked no project for this prefix (`projectOfKey` names none), so
 * anyone signed in could have presigned a read of any project's body by its
 * key. Nor written, listed, copied or deleted there: bodies are immutable and
 * only the upload endpoint and the sweep touch them (Dec 6).
 */
export const PROJECT_BODIES = "edit/projects/";

/** Why the generic R2 routes refuse `key` (or a listing prefix) as a project body's (null: they don't). A wider listing leaves bodies out. */
export function bodyRefused(key: string): string | null {
  return key.startsWith(PROJECT_BODIES) ? "A project's file is read only by opening the project in Edit." : null;
}

/** What a non-admin may list: the analysis beside a source (cloud_media's fetchAnalysisOf). */
export const LISTABLE = "edit/analysis/";

/**
 * The project a key belongs to: its review's files, its cover, its chat, its
 * exports and smooth-playback renders, its research, the farm's snapshots of it. Null for shared keys
 * (footage, named by what it holds). Nov 4 (Sphe: "if we've given someone X
 * permissions, their account literally cannot access anything else"): a
 * project's chat, exports and research were readable by anyone signed in who
 * knew its id.
 */
export function projectOfKey(key: string): string | null {
  const patterns = [
    /^edit\/reviews\/([^/]+)\//,
    // Home's old card covers: Edit no longer writes them, but those still in R2 stay its project's.
    /^edit\/covers\/([^/]+)\.jpg$/,
    /^edit\/chats\/([^/]+)\.json$/,
    /^edit\/drafts\/([^/]+)\.json$/,
    /^edit\/chat-pictures\/([^/]+)\//,
    /^edit\/exports\/playback\/([^/]+)\//,
    /^edit\/exports\/(?!playback\/)([^/]+)\//,
    /^edit\/research\/projects\/([^/]+)\//,
    /^edit\/farm-snapshots\/([^/]+)\//,
    /^edit\/footage-recovery\/([^/]+)\//,
  ];
  for (const pattern of patterns) {
    const found = pattern.exec(key)?.[1];
    if (found !== undefined) return found;
  }
  return null;
}

const HOUR = 3600;
/** Presigned URLs last at most an hour; a GET of footage up to 6 h (FFmpeg reads an original through one URL for a whole excerpt or export). */
export const MAX_EXPIRES = HOUR;
export const MAX_FOOTAGE_GET = 6 * HOUR;
const FOOTAGE = /^edit\/(originals|proxies|excerpts|sound)\//;

export function maxExpires(method: string, key: string): number {
  return method === "GET" && FOOTAGE.test(key) ? MAX_FOOTAGE_GET : MAX_EXPIRES;
}
