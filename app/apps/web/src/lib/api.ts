import type { ExportSteps } from "@edit/types/export_steps";
import type { EditMissing, FootageComing, FootageReady } from "@edit/types/footage_ready";
import { useEffect, useState } from "react";
import { create } from "zustand";

import { machineFetch, machinePath, selected, type Machine } from "./devices";
import { note, routeOf } from "./diagnostics";
import { early } from "./early";
import type { ExportOptions } from "./exporting";
import type { Patch } from "@edit/types/patch";
import type { PlaybackStatus } from "./store";
import type { Creator, DriveFile, MediaStatus, Project, ProjectSummary, ScriptJob, Style } from "./types";

export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number,
    readonly body: unknown,
  ) {
    super(message);
  }
}

/**
 * `down`: Edit's server can't be reached (while it restarts). `vpnDead`: this computer's VPN is connected but nothing
 * gets through it (the server's network.rs), said on every screen (Toasts.tsx).
 */
export const useConnection = create<{ down: boolean; vpnDead: boolean }>(() => ({ down: false, vpnDead: false }));

const restarting = async (response: Response) =>
  response.status === 502 ||
  (selected !== null && response.status === 503) ||
  response.status === 504 ||
  (response.status === 503 && Boolean(await response.clone().json().then((body) => body?.restarting).catch(() => false)));

/**
 * Retry reads while the server restarts. A failed network response cannot
 * tell us whether a mutation landed, so mutations are never replayed here.
 */
export async function fetchRetrying(url: string, init?: RequestInit, patienceMs = 120_000, machine?: Machine): Promise<Response> {
  const started = Date.now();
  const active = machine === undefined || machine === selected;
  const retryable = !init?.method || ["GET", "HEAD", "OPTIONS"].includes(init.method.toUpperCase());
  for (let attempt = 0; ; attempt++) {
    let response: Response | null = null;
    const route = routeOf(init?.method ?? "GET", url);
    try {
      const ask = () => machineFetch(url, init, machine);
      response = await (retryable ? early(machinePath(url, machine), ask) : ask());
      if (!retryable) return response;
      if (!(await restarting(response))) {
        if (active && useConnection.getState().down) useConnection.setState({ down: false });
        return response;
      }
    } catch (error) {
      note("warn", "http", `${route}: no response (${error})`);
      // A lost response does not mean the server didn't apply a mutation.
      // Retrying POST can duplicate paid work, projects or media imports.
      if (!retryable || init?.signal?.aborted) throw error;
    }
    if (Date.now() - started > patienceMs) {
      if (response) return response;
      throw new Error("Can't reach Edit's server");
    }
    if (active && attempt > 0) useConnection.setState({ down: true });
    await new Promise((resolve) => setTimeout(resolve, Math.min(2000, 250 * 2 ** attempt)));
  }
}

/** The server's report of a script Doc pulled again (script_pull.ts). */
export type RangesMode = "each" | "joined";

/** The server's batch of marked stretches being exported (ranges.ts `Batch`). */
export interface RangesBatch {
  mode: RangesMode;
  total: number;
  done: number;
  current: string | null;
  outputs: string[];
  error: string | null;
  cancelled: boolean;
  finished: boolean;
  /** When it ended. */
  finished_ms: number | null;
}

export interface ScriptChanges {
  doc: string;
  ranges: { clip: string | null; was: string; now: string; words: [string, string] | null; beyond?: string }[];
  narration: { clip: string | null; was: string; now: string }[];
  added: { after: string | null; block: string }[];
  removed: { clip: string | null; block: string }[];
  recut?: unknown[];
}

export async function request<T>(method: string, url: string, body?: unknown, machine?: Machine): Promise<T> {
  const response = await fetchRetrying(url, {
    method,
    headers: body === undefined ? undefined : { "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  }, undefined, machine);
  const data = response.headers.get("content-type")?.includes("json") ? await response.json() : await response.text();
  if (!response.ok) {
    const message = typeof data === "object" && data && "error" in data ? String(data.error) : String(data);
    note(response.status >= 500 ? "error" : "warn", "http", `${method} ${url} → ${response.status}: ${message}`);
    throw new ApiError(message, response.status, data);
  }
  return data as T;
}

/** How the YouTube sign-in from Chrome stands (server youtube_auth.rs). */
export interface YoutubeSignIn {
  /** The person turned it on; an older Edit, which always used it, doesn't say. */
  on?: boolean;
  chrome: boolean;
  profile: { dir: string; name: string; signedIn: boolean } | null;
  allowed: boolean | null;
  problem: string | null;
}

export interface Live {
  rev: number;
  project: Project;
}

/** An export file on the Mac running Edit (local_files.ts `StoredExport`). */
export interface StoredExport {
  path: string;
  shown: string;
  name: string;
  bytes: number;
  at: number;
  project: string | null;
  projectName: string | null;
  newest: boolean;
  inCloud: boolean;
  busy: boolean;
}

export interface FsEntry {
  name: string;
  path: string;
  dir: boolean;
  size: number;
}

export interface FsListing {
  path: string;
  parent: string | null;
  entries: FsEntry[];
  /** Finder's folders, Home, then each drive plugged in (`drive`). */
  places: { name: string; path: string; drive?: boolean }[];
  /** Edit may not open this folder (the server's 403): macOS's privacy settings keep it, or its permissions do. No entries then. */
  refused?: "privacy" | "permission";
}

/** A finished export of a project (apps/server/src/exports.ts ExportRecord). */
export interface ExportRecord {
  path: string;
  name: string;
  finished_ms: number;
  seconds: number;
  bytes: number | null;
  frames: number;
  whole: boolean;
  format: string;
  /** Its file is gone from the machine. */
  missing: boolean;
}

/** Where this Mac writes exports (apps/server/src/export_folder.ts). */
export interface ExportFolder {
  path: string;
  /** `path` with the home folder as `~`. */
  shown: string;
  /** False until someone saves a folder. `path` is then only the suggestion. */
  chosen: boolean;
  suggested: string;
  suggestedShown: string;
  /** This Mac's home, so other folders can be shown as `~/…`. */
  home: string;
}

/** An export on this computer whose file is still here (the server's exports_view.ts). */
export interface Exported {
  project: string;
  name: string;
  path: string;
  shown: string;
  finished_ms: number;
  seconds: number;
  whole: boolean;
  bytes: number;
  channel: string | null;
  on_review: boolean;
}

/** Jobs on this Mac, independent of the project open in the editor. */
export interface ExportActivity {
  id: string;
  name: string;
  path: string;
  state: "queued" | "running" | "done" | "failed" | "cancelled";
  progress: number;
  updated_ms: number;
  error?: string;
  /** Said beside it: "Trying again after the update". */
  note?: string;
  /** Queued: its place and what it waits behind, then what it waits for. */
  waiting?: string;
  /** Running or queued: seconds left at the export's own pace where the server can tell. */
  eta_s?: number;
  /** Queued: its place in the encoder order (the running export #1), what export is ahead, and the order's length. */
  queue_position?: number;
  queue_behind?: string;
  queue_length?: number;
  /** Running, before frames encode: "cutting the footage, 12 of 225". */
  phase?: string;
  /** A script share in the same queue. Absent on an edit's export. */
  kind?: "edit" | "script";
  /** A script share's stage ("uploading the footage 42%"). */
  stage?: string;
  /** A script share with no bytes counted yet: its step in words, no number (its row on Home says it so). */
  uncounted?: true;
  /** The file is still on this Mac. Set once the export is done. */
  onDisk?: boolean;
  /** Where that file is, with home as `~` (`~/Movies/Edit/Name.mp4`). Set only while `onDisk`. */
  saved?: string;
  /** When it was asked for. */
  started_ms?: number;
  /** Queued or running: its steps and their times (the server's export_steps.ts), what the Export dialog and the queue show; just done, its steps done with their times, for the dialog's Done. */
  steps?: ExportSteps;
}

/**
 * What the app's own pages start (a project, a script) is a person's, so it isn't a test one (dev_projects.ts,
 * script/store.ts TEST_FILE): anything else that asks the server is. A browser an agent drives says it's automated
 * (`navigator.webdriver`): what it makes is a test one, as an API call's is.
 */
export const byPerson = (): { person?: true } => (navigator.webdriver ? {} : { person: true });

/** Work under way in the background (a channel's end-of-turn check), for the chat's waiting row (the server's background.ts). */
export interface Background {
  /** Each under way, the older first: the chat's waiting row (BackgroundRow.tsx) says each. */
  lines: BackgroundLine[];
}

export interface BackgroundLine {
  /** Its kind ("end-check"): its Stop's address. */
  key: string;
  label: string;
  done: number;
  /** 0: nothing to count, so no count and no bar. */
  total: number;
  started_at: number;
  /** What's counted ("pieces" when not said). */
  unit?: string;
}

export const api = {
  projects: () => request<{ projects: ProjectSummary[] }>("GET", "/api/projects"),
  /** Home's New project: a person's (`byPerson`). */
  /** On a channel, its frame is the server's to decide (its add-ons), from `form` where it offers both; no frame is sent. */
  createProject: (body: { name: string; style?: Style; channel?: string; compilation?: boolean; form?: "long" | "short"; width?: number; height?: number; fps?: number }, machine?: Machine) =>
    request<Live>("POST", "/api/projects", { ...body, ...byPerson() }, machine),
  project: (id: string, machine?: Machine) => request<Live>("GET", `/api/projects/${id}`, undefined, machine),
  saveProject: (id: string, baseRev: number, project: Project, origin: string) =>
    request<{ rev: number }>("PUT", `/api/projects/${id}`, { base_rev: baseRev, project, origin }),
  /** Saves only what changed since `baseRev` (patch.ts). */
  saveChanges: (id: string, baseRev: number, patch: Patch, origin: string) =>
    request<{ rev: number }>("PUT", `/api/projects/${id}`, { base_rev: baseRev, patch, origin }),
  deleteProject: (id: string, machine?: Machine) => request<{ ok: boolean }>("DELETE", `/api/projects/${id}`, undefined, machine),
  importMedia: (id: string, paths: string[], place: boolean, origin: string) =>
    request<{ rev: number; added: string[]; errors: string[]; project: Project }>("POST", `/api/projects/${id}/import`, {
      paths,
      place,
      origin,
    }),
  /** Footage from a Google Drive folder or file link: downloaded on the machine running Edit, then imported. */
  importDrive: (id: string, url: string, place: boolean, origin: string) =>
    request<{ rev: number; added: string[]; errors: string[]; project: Project }>("POST", `/api/projects/${id}/import-drive`, { url, place, origin }),
  mediaStatus: (id: string) => request<{ media: Record<string, MediaStatus> }>("GET", `/api/projects/${id}/media-status`),
  /** What changed in the script Doc since the edit was made from it (read at most once a minute). */
  scriptChanges: (id: string) => request<ScriptChanges>("GET", `/api/projects/${id}/script/pull`),
  /** Takes the Doc's changed ranges and cuts their clips again; the rest is left for the agent. */
  pullScript: (id: string) => request<ScriptChanges>("POST", `/api/projects/${id}/script/pull`, { apply: true }),
  /** What runs on in the background (a channel's end-of-turn check): the chat's waiting row. */
  background: (id: string) => request<Background>("GET", `/api/projects/${id}/background`),
  /** A waiting row's Stop: nothing more is done (what's done stays), and nobody is woken for it. */
  stopBackground: (id: string, key: string) => request<Background>("POST", `/api/projects/${id}/background/${key}/stop`),
  /** The footage the timeline plays that isn't on this machine and can't be fetched. */
  /** Footage the timeline uses that isn't here (missing_media.ts): Edit tries it again by itself meanwhile. */
  missingFootage: (id: string) => request<EditMissing>("GET", `/api/projects/${id}/missing`),
  retryMissingFootage: (id: string) => request<EditMissing>("POST", `/api/projects/${id}/missing/retry`),
  /** A folder on the machine running Edit: its folders and media, or (`extensions`) its files with those extensions. */
  browse: (path?: string, extensions: string[] = []) => {
    const query = new URLSearchParams();
    if (path) query.set("path", path);
    if (extensions.length) query.set("ext", extensions.join(","));
    const asked = query.toString();
    return request<FsListing>("GET", `/api/fs${asked ? `?${asked}` : ""}`).catch((error: unknown) => {
      // A folder Edit may not open is still where the picker is: it stays there and says so.
      const body = error instanceof ApiError && error.status === 403 ? (error.body as Partial<FsListing> | null) : null;
      if (body?.refused && typeof body.path === "string") return { path: body.path, parent: body.parent ?? null, entries: [], places: body.places ?? [], refused: body.refused };
      throw error;
    });
  },
  /** A new folder `name` in `path` (inside home) on the machine running Edit; its path. */
  newFolder: (path: string, name: string) => request<{ path: string }>("POST", "/api/fs/folder", { path, name }),
  /** Opens macOS's Files and Folders settings on the Mac running Edit. */
  privacySettings: () => request<{ ok: boolean }>("POST", "/api/fs/privacy"),
  /** `drive`: upload the finished file to Drive (by default only a whole subtitled video is). */
  /** Exports to this computer only (the Share dialog's Export): into the exports folder, no review link, no Drive, no copy for the cloud. */
  exportHere: (id: string, options: ExportOptions, watermark: string | null, language = "en") =>
    request<{ path: string }>("POST", `/api/projects/${id}/export`, { options, drive: false, keepLocal: true, ...(watermark === null ? {} : { watermark }), ...(language === "en" ? {} : { language }) }),
  /** The project's languages being made now, and why one failed (the server's languages.ts). */
  languages: (id: string) => request<{ running: string[]; failed: Record<string, string> }>("GET", `/api/projects/${id}/languages`),
  /** Makes the edit in `language` (or brings it up to date): in the background, the page told as it goes. */
  addLanguage: (id: string, language: string) => request<{ running: string[]; failed: Record<string, string> }>("POST", `/api/projects/${id}/languages`, { language }),
  /** The folder exports are written into (export_folder.ts). `chosen` is false until someone picks one. */
  exportFolder: () => request<ExportFolder>("GET", "/api/exports/folder"),
  /** Saves that folder. Later exports go there. */
  setExportFolder: (path: string) => request<ExportFolder>("POST", "/api/exports/folder", { path }),
  /** Shows a finished export in Finder on the machine running Edit. */
  /** The project's Drive link, checked that the file is still there (null once it's gone). */
  driveLink: (id: string) => request<{ drive: DriveFile | null }>("GET", `/api/projects/${id}/drive`),
  /** Uploads a finished export of a subtitled video to Drive again. */
  driveUpload: (id: string, path: string) => request<{ ok: boolean }>("POST", `/api/projects/${id}/drive`, { path }),
  /** Shows a file Edit made on this Mac (an export, a saved picture) in Finder. */
  reveal: (path: string) => request<{ ok: boolean }>("POST", "/api/files/reveal", { path }),
  /** Copies an export to a folder on this Mac; the copy's path. */
  copyExport: (path: string, folder: string) => request<{ path: string }>("POST", "/api/exports/copy", { path, folder }),
  /** Every export file Edit knows of on this Mac (Settings → Storage), largest first, and the disk's free bytes. */
  storedExports: () => request<{ exports: StoredExport[]; free: number | null }>("GET", "/api/storage/exports"),
  deleteStored: (paths: string[]) => request<{ files: number; bytes: number; refused: string[] }>("POST", "/api/storage/exports/delete", { paths }),
  /** What Edit can delete here and have again (host_ops.rs `space`): the bytes, and the disk's free. */
  storageSpace: () => request<{ bytes: number; free: number | null }>("GET", "/api/storage/space"),
  /** Deletes it: the bytes freed, and the disk's free now. */
  freeSpace: () => request<{ bytes: number; free: number | null }>("POST", "/api/storage/space"),
  /** The project's exports on the machine running Edit, newest first. */
  exports: (id: string) => request<ExportRecord[]>("GET", `/api/projects/${id}/exports`),
  exportActivity: () => request<ExportActivity[]>("GET", "/api/exports/activity"),
  /** Every export on this computer whose file is still here, newest first, and when its Exports view was last opened (exports_view.ts). */
  exportsHere: () => request<{ viewed_ms: number; exports: Exported[] }>("GET", "/api/exports/list"),
  /** The Exports view opened (or left): what finished before isn't new any more. */
  exportsViewed: () => request<{ viewed_ms: number }>("POST", "/api/exports/viewed"),
  youtubeSignIn: () => request<YoutubeSignIn>("GET", "/api/youtube/sign-in"),
  /** Turns it on, or checks it again. */
  checkYoutubeSignIn: () => request<YoutubeSignIn>("POST", "/api/youtube/sign-in/check"),
  turnOffYoutubeSignIn: () => request<YoutubeSignIn>("POST", "/api/youtube/sign-in/off"),
  /** Deletes one of them (its file too); the list after. */
  deleteExport: (id: string, path: string) => request<ExportRecord[]>("POST", `/api/projects/${id}/exports/delete`, { path }),
  cancelExport: (id: string) => request<{ cancelled: boolean }>("POST", `/api/projects/${id}/export/cancel`),
  /** Exports the edit's marked stretches (the agent's set_ranges) to this computer: a video each, or one of them joined (ranges.ts). */
  exportRanges: (id: string, mode: RangesMode, options: ExportOptions, watermark: string | null) =>
    request<RangesBatch>("POST", `/api/projects/${id}/export-ranges`, { mode, options, watermark }),
  /** How the marked stretches' export is going; a finished one only while no export of the edit has come after it, else null. */
  rangesExport: (id: string) => request<RangesBatch | null>("GET", `/api/projects/${id}/export-ranges`),
  cancelRanges: (id: string) => request<{ cancelled: boolean }>("DELETE", `/api/projects/${id}/export-ranges`),
  /** Runs a failed or cancelled export again, the way it was started. A share's export is shared again. */
  retryExport: (id: string) => request<{ path?: string; started?: boolean }>("POST", `/api/projects/${id}/export/retry`),
  /** Stops a share, and this project's export when one is running. */
  cancelShare: (id: string) => request<{ cancelled: boolean }>("POST", `/api/projects/${id}/share/cancel`),
  /** Smooth playback (playback_render.ts): what's rendered, and asking for the edit as it is now. */
  playback: (id: string) => request<PlaybackStatus>("GET", `/api/projects/${id}/playback`),
  /** What Edit.app's native preview decodes each picture from and reads each sound from, the local excerpts of streamed ones, the media cache, what each media named is in the server's edit (`of`: kind and file), and whether a file it names still comes down here (`coming`: ask again) (routes.ts `nativeSources`). */
  nativeSources: (id: string) =>
    request<{ cache: string; sources: Record<string, string>; sounds?: Record<string, string>; excerpts?: Record<string, { from: number; to: number; path: string }[]>; of?: Record<string, string>; unavailable?: Record<string, string>; coming?: boolean }>("GET", `/api/projects/${id}/native-sources`),
  /**
   * The viewer is at `frame` (an open, a jump, a play under way): its footage from there comes first. `playing`
   * (true while a play runs, false at its pause): the server's background work gives way to it (playing.ts).
   * `holding`: that play is held on its spinner for its footage, so the footage's own downloads don't give way to it
   * (Nov 20: nothing is shown, so the fills run as at rest).
   */
  warmPlayback: (id: string, frame: number, playing?: boolean, holding?: boolean) =>
    request<{ ok: boolean }>("POST", `/api/projects/${id}/playback/warm`, playing === undefined ? { frame } : holding === true ? { frame, playing, holding } : { frame, playing }),
  /**
   * The stretches of the timeline (frames) whose every picture and sound is here to play from, and whether this Mac
   * can keep footage at all (`keeping` false: its disk is at Edit's floor, so a play waits for nothing).
   */
  playbackReady: (id: string) => request<{ ready: [number, number][]; keeping?: boolean }>("GET", `/api/projects/${id}/playback/ready`),
  /**
   * Whether the project's footage is here enough to play smoothly from the start, and how far its coming here has
   * got (footage_ready.ts). `waiting`: its dialog is up, so the edit's first minutes come first.
   */
  footageReady: (id: string, waiting: boolean) => request<FootageReady>("GET", `/api/projects/${id}/footage/ready${waiting ? "?waiting=1" : ""}`),
  /** `frame`: the playhead, whose chunk is rendered first. */
  renderPlayback: (id: string, frame?: number) => request<PlaybackStatus>("POST", `/api/projects/${id}/playback`, frame === undefined ? undefined : { frame }),
  /** Reads a Google Doc script (on the server, as its public link) without importing it. */
  scriptPreview: (url: string, machine?: Machine) =>
    request<{
      title: string;
      footage: number;
      narration: number;
      files: number;
      seconds: number;
      whole?: number;
      /** The reused scripts it pulls in (any Doc linked in it), at any depth. */
      reused?: { doc: string; title?: string; footage: number }[];
      /** Linked Docs left out, and why. */
      skipped?: { doc: string; title?: string; why: string }[];
      /** The kind of video its heading names ("COURT …"). */
      style?: Style;
      /** Finished videos of ours put in by their review link, by name. */
      finished?: string[];
      /** A Trello card's own script, followed: its name and how many of the card's cases it covers. */
      cardScript?: { title: string; covered: number; cases: number };
    }>("POST", "/api/scripts/preview", { url }, machine),
  /** Attaches a Doc's script to a project and starts downloading its footage. */
  attachScript: (id: string, url: string, recordingError?: string, machine?: Machine) => request<{ rev: number; project: Project; job: ScriptJob | null }>("POST", `/api/projects/${id}/script`, { url, recording_error: recordingError }, machine),
  scriptJob: (id: string) => request<{ job: ScriptJob | null; unfinished: boolean }>("GET", `/api/projects/${id}/script/job`),
  /** Picks up a stopped import; `recut` lays the script out again from fresh transcript cuts. */
  /** Footage the import couldn't fetch: another link for it, or go on without it. */
  answerFootage: (id: string, file: string, answer: { url: string } | { skip: true }) =>
    request<{ job: ScriptJob | null }>("POST", `/api/projects/${id}/script/footage`, { file, ...answer }),
  resumeScript: (id: string, recut = false) => request<{ job: ScriptJob | null }>("POST", `/api/projects/${id}/script/job${recut ? "?recut=true" : ""}`),
  /** Per project: open review notes, a finished edit, and whether what it is now is exported. */
  projectStatus: () => request<Record<string, ProjectStatus>>("GET", "/api/projects/status"),
  /** A new project's first message to its agent, sent when its import is done. */
  firstPrompt: (id: string, text: string, machine?: Machine) => request<{ ok: boolean }>("POST", `/api/projects/${id}/first-prompt`, { text }, machine),
  /** The team's own notes on the edit, left at the playhead (never on the review), with where each is now. */
  notes: (id: string) => request<AppNote[]>("GET", `/api/projects/${id}/notes`),
  /** Leaves a note at `frame` (the In–Out span when the frame is in it), queued for the agent. */
  addNote: (id: string, note: { text: string; frame: number; box?: NoteBox | null }) => request<AppNote>("POST", `/api/projects/${id}/notes`, note),
  editNote: (id: string, note: string, text: string) => request<AppNote>("PUT", `/api/projects/${id}/notes/${note}`, { text }),
  removeNote: (id: string, note: string) => request<{ removed: boolean }>("DELETE", `/api/projects/${id}/notes/${note}`),
  /** The project's Repack review: its link, its notes with their frames, the agent's fixes. */
  review: (id: string) => request<Review>("GET", `/api/projects/${id}/review`),
  /** Shares a whole export for review (the newest without `path`); `started` while it uploads. */
  shareReview: (id: string, path?: string) =>
    request<{ started?: boolean; url?: string; version?: number }>("POST", `/api/projects/${id}/review/share`, path === undefined ? {} : { path }),
  /** Approves the latest shared version: the review closes and the other versions' files (and their exports here) are deleted. */
  /** Share: exports the whole edit, then puts it on the project's review link. */
  /** The latest version is replaced when it has no comments, and the next version is added when it has any. `replace` and `byRule` are ignored. */
  /** `options` null: the last Share's settings. `watermark`: a channel's picture id, or null for none; left out, the last Share's. */
  /** `languages`: the languages it goes up in, the version's own first (languages.ts); left out, the edit's own alone. */
  shareProject: (id: string, options: ExportOptions | null, replace = false, byRule = false, watermark?: string | null, languages?: string[]) =>
    request<{ started?: boolean; url?: string; version?: number }>("POST", `/api/projects/${id}/share`, { ...(options === null ? {} : { options }), replace, byRule, ...(watermark === undefined ? {} : { watermark }), ...(languages === undefined ? {} : { languages }) }),
  /**
   * The watermarks `project`'s Export offers (channel_marks.ts): a channel's
   * project its channel's logo alone, or none (`channel` set); a project of
   * no channel, or none given, every picture in the team's Watermarks folder,
   * and the one to start on (`usual`).
   */
  watermarks: (project?: string) =>
    request<{ channel: { key: string; name: string } | null; channels: { id: string; code: string; name: string }[]; usual?: string | null }>("GET", `/api/watermarks${project ? `?project=${encodeURIComponent(project)}` : ""}`),
  /** A reset the agent is asking about (`reset_edit`), and the user's answer to it. */
  resetAsked: (id: string) => request<{ pending: { asked_ms: number } | null }>("GET", `/api/projects/${id}/reset`),
  answerReset: (id: string, accept: boolean) => request<{ answered: boolean }>("POST", `/api/projects/${id}/reset`, { accept }),
  approveReview: (id: string) => request<{ version: number; deleted: string[] }>("POST", `/api/projects/${id}/review/approve`),
  /** Deletes the project's review link for good: the page, every version and every note go (the exports here stay). */
  deleteReview: (id: string) => request<{ removed: boolean; versions: number; notes: number; files: number }>("DELETE", `/api/projects/${id}/review`),
  /** Brings an archived project's footage back from Drive and YouTube. */
  restoreProject: (id: string) => request<{ started: boolean }>("POST", `/api/projects/${id}/restore`),
  /** Whether the footage sweep cleared the project's footage (Done and left untouched), and its bringing back if that's going here. */
  footageCleared: (id: string) => request<{ cleared: { at: number; media: { id: string; name: string }[] } | null; job: ScriptJob | null }>("GET", `/api/projects/${id}/footage`),
  /** Fetches footage gone from the cloud again, each source from where it came from or the link given for it. */
  bringFootageBack: (id: string, replacements: Record<string, string> = {}) => request<{ started: boolean }>("POST", `/api/projects/${id}/footage/back`, { replacements }),
  /** script mode's scripts in the cloud, newest first, each with the project made from it here. */
  scriptRows: (machine?: Machine) => request<{ scripts: ScriptRow[] }>("GET", "/api/script/handoff", undefined, machine),
  /** Makes an Edit project from a script and starts its import: the channel's (V2) when one is given, else the script's own channel's while V2 is on. `prompt`: its agent's first message, sent once the import is in. */
  importScript: (id: string, made: { channel?: string; compilation?: boolean; form?: "long" | "short"; prompt?: string } = {}, machine?: Machine) => request<{ project: string }>("POST", `/api/script/handoff/${id}/import`, made, machine),
};

/** The first message of an edit that starts by itself once its import is in (the server's agent/first_prompt.rs). */
export const START_EDITING = "Start the editing workflow.";

/** Whether a written script is ready to edit (script/ready.rs): its check still running, or what's left and why. */
export interface Readiness {
  state: "writing" | "attention" | "ready";
  reasons: string[];
}

export interface ScriptRow {
  id: string;
  title: string;
  rev: number;
  updatedAt: number;
  updatedBy: string | null;
  /** Who started it. */
  createdBy?: Creator | null;
  project: string | null;
  /** Sent to Edit from script mode ("Send to Edit"): when, by whom, and whether the script changed since. */
  handoff: { at: number; by: string | null; changed: boolean } | null;
  /** Its footage clips and running time; `built` when it has clips to edit (not a source still being researched). */
  clips: number;
  durationMs: number;
  built: boolean;
  /** When its first build was saved (Home's New; absent on scripts built before Nov 18). */
  builtAt?: number;
  /** Its kind of video, once it has one. */
  style: Style | null;
  /** The channel it's for. */
  channel?: string;
  /** Written over several videos (from this Mac's copy until the server's list says). */
  compilation?: boolean;
  /** Its last Claude run ended without finishing (an API error, Edit closing, stopped): when, and what it said. */
  runFailed?: { at: number; error: string } | null;
  /** Absent on a script not written yet, or written before there were checks. */
  readiness?: Readiness | null;
  /** Its note, left from Home's ⋯. */
  note?: string;
  /** A test script (script/store.ts TEST_FILE): hidden on Home unless `shown`. */
  test?: boolean;
  shown?: boolean;
}

export interface ProjectStatus {
  feedback: number;
  complete: boolean;
  exported: boolean;
  /** The version approved on its review (the others' files deleted), or null. */
  approved: number | null;
  /** Archived on Repack (its big files freed), with a restore under way or failed. */
  archived: { restoring: boolean; error: string | null } | null;
  /** Its import while it runs: files ready of all, the share of their bytes in (null: sizes not known yet), what it's doing. */
  importing: {
    state: string;
    ready: number;
    files: number;
    share: number | null;
    error: string | null;
    preparing?: ScriptJob["preparing"] | null;
    waiting_on?: ScriptJob["waiting_on"] | null;
    retry_at?: number | null;
  } | null;
  /** Its agent is on a turn. */
  working: boolean;
  /** That turn in words: how long, waiting on renders, the agent's latest words (optional: statuses Home kept from before lack it). */
  working_line?: string | null;
  /** How its share is going, while it runs. */
  sharing: string | null;
  /** How far its footage has got coming down to this machine, while it does (optional: statuses Home kept from before lack it). */
  footage?: FootageComing | null;
  /** When its import got to done here (Home's New; null: none known here). */
  imported_ms?: number | null;
  /** A whole export finished here since the Exports view was last opened: "Exported" on its row. */
  exported_new?: boolean;
}

/** A box drawn on the picture, as fractions of the frame from its top left. */
export interface NoteBox {
  x: number;
  y: number;
  w: number;
  h: number;
}

/** One of the team's own notes on an edit (edit_notes.ts): queued, with the agent, done or left. */
export interface AppNote {
  id: string;
  text: string;
  /** The frame it was written at, and where that moment is now (its clip moved, it moved with it). */
  frame: number;
  endFrame: number | null;
  now: number;
  nowEnd: number | null;
  box: NoteBox | null;
  source: string | null;
  status: "queued" | "sent" | "done" | "left";
  fix: { summary: string; clips: string[]; ranges: number[][] } | null;
  reason: string | null;
  at: number;
  by: { sub: string; name: string; picture: string | null } | null;
}

/** A note on a project's Repack review, as Edit has it. */
export interface ReviewNote {
  id: string;
  version: number;
  author: string;
  text: string;
  status: "open" | "done";
  reply_to: string | null;
  /** Written from Edit, not by a reviewer. It does not keep the version from being replaced. */
  from_app?: boolean;
  /** Its moment on the timeline now (null: no moment). */
  frame: number | null;
  /** What the agent changed for it: its words, and the stretches (frames) on the timeline now. */
  fix: { summary: string; ranges: [number, number][] } | null;
  unfixed: string | null;
  fixing: boolean;
}

/** How a project's last share stands (its job on the server): running (its step), done (published: up on the link), or failed (why). */
export interface ShareState {
  state: "running" | "done" | "failed";
  step: string | null;
  at: number;
  version?: number;
  url?: string;
  error?: string;
  languageFailures?: Record<string, string>;
  /** The version it puts up and whether over the one there (the server's, as it goes); `unchanged`: the latest version again, the edit as it was. */
  target?: { version: number; replace: boolean; unchanged?: true };
}

export interface Review {
  /** Where its share is while it runs: the same line Home and the Exports panel show. */
  sharing: string | null;
  /** How the last share stands; "Up on the link" only once it's `done`. */
  share?: ShareState | null;
  /** The watermark this project's shares carry (a picture id in the Watermarks folder; a channel's project its channel's), or none. */
  watermark?: string | null;
  review: { url: string; versions: { n: number; path: string }[]; approved: { version: number; by: string; at: number } | null } | null;
  /** What the next share makes: its version, and whether it replaces the latest (no reviewer comments on it). Null before the first. */
  next?: { version: number; replace: boolean; unchanged?: true } | null;
  notes: ReviewNote[];
}

/**
 * Media bytes are read from the other loopback name of Edit's server, so
 * they get their own six connections and slow media can never queue the
 * API behind them (nightly-50; the server allows
 * these sibling reads, http/host.ts `mediaPath`). Pure, for tests: the
 * page's hostname and port in, the address to read from out. Off this Mac
 * (a Tailscale name: no second name answers there) and on the Vite dev UI
 * (port 5173, proxied without cross-origin answers) the page's own host
 * serves them, as before.
 */
export function mediaHostFor(path: string, hostname: string, port: string): string {
  // No port in the page's address (a default-port serve): the sibling's
  // address can't be named for certain, so the page's own host serves it.
  if (port === "" || port === "5173") return path;
  const sibling = hostname === "127.0.0.1" ? "localhost" : hostname === "localhost" || hostname.endsWith(".localhost") || hostname === "::1" || hostname === "[::1]" ? "127.0.0.1" : null;
  if (sibling === null) return path;
  return `http://${sibling}${port === "" ? "" : `:${port}`}${path}`;
}

/** `path` on the media host (above), when this page has one. */
export function mediaHost(path: string): string {
  if (selected !== null) return machinePath(path);
  if (typeof location === "undefined") return path;
  return mediaHostFor(path, location.hostname, location.port);
}

export const mediaUrl = (project: string, media: string, kind: "proxy" | "light" | "audio" | "thumbs" | "peaks") =>
  mediaHost(`/api/projects/${project}/media/${media}/${kind}`);

let machine: Promise<string> | null = null;

/** The page is open on the machine running Edit (the desktop app, or a browser there). */
export const isLocal = selected === null && typeof location !== "undefined" && ["localhost", "127.0.0.1", "[::1]", "::1"].includes(location.hostname);

/** Name of the computer running Edit (e.g. "kenobi"), for labels like "Files on kenobi". */
export function useMachine() {
  const [name, setName] = useState("server");
  useEffect(() => {
    machine ??= fetchRetrying("/api/health")
      .then((response) => response.json())
      .then((health) => String(health.machine ?? "server"))
      .catch(() => "server");
    void machine.then(setName);
  }, []);
  return name;
}
