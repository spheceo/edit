// Where each project's footage is, across the team's machines (Sphe, Nov 30: the farm prefers machines that already
// hold an export's footage, and `edit footage where|pull|evict <id>` answers and moves it by hand).
//
// - What this machine holds (`footageHeld`), per project: its originals here (at their key's place in the cache, or
//   noted as this machine's copy: cloud_media `localOriginal`), its working copies or whole proxies, and the pieces and
//   excerpts the cleaner's ledger counts as its (ledger.ts owners), each file once; `complete` when every source the
//   timeline uses has its original here, so an export or a chunk of it reads nothing over the line. Footage a farm
//   task brought down for a project this machine doesn't have (agent 3's chunks: `noteFetchedFor`) counts for that
//   project too. The farm's heartbeat sends it as the machine row's footage summary, every ~15 s, so it's kept a
//   minute (`HELD_MS`) and read off the server's thread.
// - Which machines hold a project's footage (`footageWhere`), from those summaries (agent 2's `editMachines`).
// - `pull`: a project's originals and whole proxies brought here now, as admission allows (storage.ts `admit`).
// - `evict`: a project's local footage let go now, by the cleaner's own rules (cache_cleanup.ts `evictProject`):
//   never while it's open or has work running, its originals only once R2 holds them at their size, never a person's
//   own file. Letting go of footage by itself (a project idle a week, or footage no project here uses untouched a
//   week) is the cleaner's hourly pass; nothing here deletes on its own.
// - The cloud's side (R2's "last used" per object, kept by the relay as any machine reads it, and its 14-day report
//   of what a sweep would delete; nothing is deleted: Sphe hasn't decided) is the relay's (apps/relay/src/footage_use.ts),
//   asked here for `edit footage idle`.

import * as fs from "node:fs";

import type { App } from "./app.ts";
import { evictProject } from "./cache_cleanup.ts";
import * as cloud from "./cloud.ts";
import * as cloudMedia from "./cloud_media.ts";
import * as diag from "./diag.ts";
import { writeAtomic } from "./files.ts";
import { ApiError, json } from "./http/errors.ts";
import type { Router } from "./http/router.ts";
import { ledger, type Kind } from "./ledger.ts";
import * as localPreviews from "./local_previews.ts";
import type { Project } from "./model.ts";
import { isFile, join } from "./paths.ts";
import * as relay from "./relay.ts";
import * as storage from "./storage.ts";
import { breather } from "./thread.ts";

/** What this machine holds of one project's footage. */
export interface HeldProject {
  bytes: number;
  complete: boolean;
}

export interface Held {
  projects: Record<string, HeldProject>;
  totalBytes: number;
}

/** A machine holding some of a project's footage (`footageWhere`). */
export interface Where {
  machine: string;
  bytes: number;
  complete: boolean;
  lastSeen: number;
}

/** The ledger's kinds that are footage (never renders, chunks or Edit's own state). */
const FOOTAGE_KINDS: ReadonlySet<Kind> = new Set<Kind>(["original", "proxy", "pieces", "excerpts"]);

/** `footageHeld`'s answer is kept this long: the farm's heartbeat asks every ~15 s. */
export const HELD_MS = 60_000;

/** A project's media as its saved file has it, kept by the file's stamp (size and time). */
interface Saved {
  stamp: string;
  media: Pick<Project["media"][number], "id" | "kind" | "path" | "cloud">[];
  used: Set<string>;
}

const saved = new Map<string, Saved>();
let heldCache: { at: number; home: string; value: Promise<Held> } | null = null;

/** The ids of the projects saved in `home`. */
async function projectIds(home: string): Promise<string[]> {
  try {
    return (await fs.promises.readdir(join(home, "projects"))).flatMap((name) => (/^[A-Za-z0-9_-]+\.json$/.test(name) ? [name.slice(0, -".json".length)] : []));
  } catch {
    return [];
  }
}

/** Project `id`'s media and the media its timeline uses, from its file (read again only when it changed). Null: unreadable. */
async function savedMedia(home: string, id: string): Promise<Saved | null> {
  const path = join(home, "projects", `${id}.json`);
  let stamp: string;
  try {
    const stat = await fs.promises.stat(path);
    stamp = `${stat.size}:${stat.mtimeMs}`;
  } catch {
    saved.delete(path);
    return null;
  }
  const known = saved.get(path);
  if (known !== undefined && known.stamp === stamp) return known;
  try {
    const value = JSON.parse(await fs.promises.readFile(path, "utf8")) as { media?: unknown; clips?: unknown };
    const media = (Array.isArray(value.media) ? value.media : []).filter((one): one is Saved["media"][number] => typeof one === "object" && one !== null && typeof (one as { id?: unknown }).id === "string");
    const used = new Set<string>();
    for (const clip of Array.isArray(value.clips) ? value.clips : []) {
      const of = (clip as { media?: unknown } | null)?.media;
      if (typeof of === "string") used.add(of);
    }
    const read: Saved = { stamp, media, used };
    saved.set(path, read);
    return read;
  } catch {
    return null;
  }
}

/** A file's size and identity (`dev:ino`, so a file under two names counts once), or null when it isn't one here. */
async function fileOf(path: string): Promise<{ file: string; bytes: number } | null> {
  try {
    const stat = await fs.promises.stat(path);
    return stat.isFile() && stat.size > 0 ? { file: `${stat.dev}:${stat.ino}`, bytes: stat.size } : null;
  } catch {
    return null;
  }
}

/** The original of cloud media `key` on this machine: at its key's place, else where it was noted (a local-first or pulled original, a Drive download). */
function originalPath(cache: string, key: string): string | null {
  const at = cloudMedia.localPath(cache, key);
  return isFile(at) ? at : cloudMedia.localOriginal(cache, key);
}

/** One project's footage here: its files (by identity) and whether every source on its timeline has its original here. */
async function heldOf(home: string, cache: string, id: string, owned: Map<string, Map<string, number>>, fetched: Record<string, FetchedFor>, breathe: () => Promise<void>): Promise<{ files: Map<string, number>; complete: boolean } | null> {
  const files = new Map<string, number>(owned.get(id) ?? []);
  const add = async (path: string | null): Promise<boolean> => {
    if (path === null) return false;
    const found = await fileOf(path);
    if (found !== null) files.set(found.file, found.bytes);
    return found !== null;
  };
  const read = await savedMedia(home, id);
  let complete = read !== null;
  for (const media of read?.media ?? []) {
    await breathe();
    if (media.kind === "image") continue;
    const original = media.cloud?.original;
    const proxy = media.cloud?.proxy;
    const valid = (key: unknown): key is string => typeof key === "string" && cloud.validKey(key);
    let here = valid(original) ? await add(originalPath(cache, original)) : false;
    if (valid(proxy) && proxy !== original) await add(cloudMedia.localPath(cache, proxy));
    // A file of this machine's disk (no cloud copy, or the person's own file it was imported from).
    if (!here && !media.path.startsWith("http") && !media.path.startsWith("/api/")) here = await add(media.path);
    if (!here && read!.used.has(media.id)) complete = false;
  }
  for (const key of fetched[id]?.keys ?? []) await add(cloudMedia.localPath(cache, key));
  if (files.size === 0) return null;
  // Brought down for farm work alone (no project file here): complete as far as what was fetched goes.
  if (read === null) complete = (fetched[id]?.keys.length ?? 0) > 0;
  return { files, complete };
}

/**
 * What this machine holds of each project's footage (see the top): kept a minute, read off the server's thread. Only
 * projects with some footage here are listed; `totalBytes` counts each file once.
 */
export function footageHeld(app: App, now = Date.now()): Promise<Held> {
  const home = app.store.home;
  if (heldCache !== null && heldCache.home === home && now - heldCache.at < HELD_MS) return heldCache.value;
  const value = heldNow(app).catch((error: unknown) => {
    heldCache = null;
    throw error;
  });
  heldCache = { at: now, home, value };
  return value;
}

async function heldNow(app: App): Promise<Held> {
  const home = app.store.home;
  const cache = app.store.cacheDir();
  const breathe = breather();
  // The ledger's word on whose each piece and excerpt is (the cleaner's last pass), by project.
  const owned = new Map<string, Map<string, number>>();
  for (const entry of ledger.all()) {
    await breathe();
    if (!FOOTAGE_KINDS.has(entry.kind)) continue;
    for (const owner of entry.owners) {
      let files = owned.get(owner);
      if (files === undefined) owned.set(owner, (files = new Map()));
      files.set(entry.file, entry.bytes);
    }
  }
  const fetched = readFetchedFor(cache);
  const ids = new Set([...(await projectIds(home)), ...Object.keys(fetched)]);
  const projects: Record<string, HeldProject> = {};
  const all = new Map<string, number>();
  for (const id of ids) {
    const held = await heldOf(home, cache, id, owned, fetched, breathe);
    if (held === null) continue;
    let bytes = 0;
    for (const [file, size] of held.files) {
      bytes += size;
      all.set(file, size);
    }
    projects[id] = { bytes, complete: held.complete };
  }
  let totalBytes = 0;
  for (const size of all.values()) totalBytes += size;
  return { projects, totalBytes };
}

/** For tests: nothing kept. */
export function reset(): void {
  heldCache = null;
  listed = null;
  saved.clear();
  pulling.clear();
}

// ---------------------------------------------------------------------------
// Footage a farm task brought here for a project this machine doesn't have.

interface FetchedFor {
  keys: string[];
  at: number;
}

const fetchedFile = (cache: string): string => join(cache, "cloud", "fetched-for.json");

/** Kept this long after the last note: the cleaner lets nobody's footage go a week untouched (cache_cleanup.ts). */
const FETCHED_KEPT_MS = 7 * 24 * 3_600_000;

function readFetchedFor(cache: string): Record<string, FetchedFor> {
  try {
    const value = JSON.parse(fs.readFileSync(fetchedFile(cache), "utf8")) as Record<string, FetchedFor>;
    return typeof value === "object" && value !== null && !Array.isArray(value) ? value : {};
  } catch {
    return {};
  }
}

/**
 * Notes that `keys` (R2 keys of originals or proxies, at their place in the cache) were brought here for farm work
 * on `projectId` (agent 3's `renderChunk` calls it once its footage is down), so this machine's footage summary says
 * it holds them and placement sends that project's next chunks here.
 */
export function noteFetchedFor(cache: string, projectId: string, keys: string[], now = Date.now()): void {
  const known = readFetchedFor(cache);
  for (const [id, one] of Object.entries(known)) if (now - one.at > FETCHED_KEPT_MS) delete known[id];
  const valid = keys.filter((key) => cloud.validKey(key));
  known[projectId] = { keys: [...new Set([...(known[projectId]?.keys ?? []), ...valid])], at: now };
  try {
    fs.mkdirSync(join(cache, "cloud"), { recursive: true });
    writeAtomic(fetchedFile(cache), JSON.stringify(known));
    heldCache = null;
  } catch (error) {
    diag.warn("cloud", `couldn't note the footage fetched for ${projectId}: ${diag.messageOf(error)}`);
  }
}

// ---------------------------------------------------------------------------
// Which machines hold a project's footage.

/** A machine row as agent 2's `editMachines` keeps it, the parts read here. */
export interface MachineRow {
  machineId: string;
  label: string;
  kind?: "own" | "boat";
  status?: string;
  lastSeen: number;
  /** Its `footageHeld` as its last heartbeat sent it. */
  footage?: Held | null;
  /** The farm tasks it's running now. */
  tasks?: string[];
}

/**
 * The signed-in person's machines as the farm's Convex has them (`editFarm:machines`), each with the footage summary
 * its last heartbeat sent (farm/index.ts `beatArgs`: a list of the projects it holds most of). Tests set `list`.
 */
export const machinesHook = {
  list: async (home: string): Promise<MachineRow[]> => {
    // One read serves a whole `edit projects` listing (a project each asks), for 10 s.
    if (listed !== null && Date.now() - listed.at < 10_000) return listed.rows;
    const { farm } = await import("./farm/backend.ts");
    type Row = { machineId: string; name: string; kind?: "own" | "boat"; status?: string; lastSeen: number; footage?: { totalBytes: number; projects: { id: string; bytes: number; complete: boolean }[] } | null; running?: { shortId: string }[] };
    const rows = await farm(home).query<Row[]>("machines", {});
    const out = rows.map((row) => ({
      machineId: row.machineId,
      label: row.name,
      kind: row.kind,
      status: row.status,
      lastSeen: row.lastSeen,
      footage: row.footage ? { totalBytes: row.footage.totalBytes, projects: Object.fromEntries(row.footage.projects.map((p) => [p.id, { bytes: p.bytes, complete: p.complete }])) } as Held : null,
      tasks: (row.running ?? []).map((t) => t.shortId),
    }));
    listed = { at: Date.now(), rows: out };
    return out;
  },
};
let listed: { at: number; rows: MachineRow[] } | null = null;

/** The machines holding some of project `projectId`'s footage, the most first; a machine that's down or kicked isn't one. */
export async function footageWhere(projectId: string, home: string): Promise<Where[]> {
  const rows = await machinesHook.list(home);
  return rows
    .flatMap((row) => {
      const held = row.footage?.projects?.[projectId];
      if (held === undefined || !(held.bytes > 0) || row.status === "kicked") return [];
      return [{ machine: row.label || row.machineId, bytes: held.bytes, complete: held.complete === true, lastSeen: row.lastSeen }];
    })
    .sort((a, b) => b.bytes - a.bytes);
}

// ---------------------------------------------------------------------------
// Pulling a project's footage here by hand.

interface Pulling {
  total: number;
  done: number;
  files: number;
  error: string | null;
  finished: boolean;
  /** Room it will leave under what Edit keeps free, when `--force` was taken anyway. */
  warning?: string;
}

const pulling = new Map<string, Pulling>();

/** What `pull` is doing for `id` (null: nothing asked since the server started). */
export const pullState = (id: string): Pulling | null => pulling.get(id) ?? null;

/** The disk-floor warning a footage pull of `total` bytes would need on the disk holding `cache`, or null. */
export function pullFloorWarning(cache: string, total: number): string | null {
  const gb = (bytes: number) => (Math.max(0, bytes) / 1e9).toFixed(bytes < 10e9 ? 1 : 0);
  const free = storage.freeBytes(cache);
  const after = free - storage.claimedBytes() - total;
  const floor = storage.keepFreeBytes(cache);
  if (!Number.isFinite(free) || total <= 0 || after >= floor) return null;
  return `Bringing this footage here (about ${gb(total)} GB) would leave about ${gb(after)} GB free, under the ${gb(floor)} GB Edit keeps free`;
}

/** Seams for tests: the pull's downloads and the proxies fetched beside them. */
export const pullHooks = {
  fetchKey: cloudMedia.fetchKey,
  fetchPreviews: localPreviews.fetchAll,
};

/**
 * Brings project `id`'s footage here: the original of each source its timeline uses (noted as this machine's copy, so
 * exports read it from the disk: cloud_media `localOriginal`), then every whole proxy it plays (local_previews.ts, as
 * an open does). Refused at once when the disk can't take the originals (storage.ts `admit`). Answers at once; the
 * originals come one at a time behind it (`pullState`).
 */
export function pull(app: App, id: string, opts: { force?: boolean } = {}): Pulling {
  const running = pulling.get(id);
  if (running !== undefined && !running.finished) return running;
  const live = app.store.get(id);
  if (live === null) throw new ApiError(404, "No such project here.");
  const cache = app.store.cacheDir();
  const used = new Set(live.project.clips.flatMap((clip) => ("media" in clip && typeof clip.media === "string" ? [clip.media] : [])));
  const wanted = new Map<string, number>();
  for (const media of live.project.media) {
    const key = media.cloud?.original;
    if (!used.has(media.id) || typeof key !== "string" || !cloud.validKey(key) || originalPath(cache, key) !== null) continue;
    wanted.set(key, Math.max(0, media.cloud?.size ?? 0));
  }
  const total = [...wanted.values()].reduce((sum, bytes) => sum + bytes, 0);
  const refused = storage.admit(cache, total, "Bringing this project's footage here");
  if (refused !== null) throw new ApiError(507, refused);
  if (wanted.size > 0 && !cloud.enabled()) throw new ApiError(409, "Sign in to Edit to bring footage from the cloud.");
  // Footage pulled by hand is kept footage, not a write that may squeeze into the work floor: say before it starts
  // when it would take the disk under the 15 GB Edit keeps free, and refuse unless the person passed --force (#123).
  const warning = pullFloorWarning(cache, total);
  if (warning !== null && opts.force !== true) throw new ApiError(507, `${warning}. Free some space, or use --force to pull it anyway.`);
  const state: Pulling = { total, done: 0, files: wanted.size, error: null, finished: false, ...(warning === null ? {} : { warning: `${warning}.` }) };
  pulling.set(id, state);
  pullHooks.fetchPreviews(cache, live.project);
  void (async () => {
    for (const [key, bytes] of wanted) {
      const at = cloudMedia.localPath(cache, key);
      const claim = storage.claim(bytes);
      try {
        await pullHooks.fetchKey(key, at);
        cloudMedia.rememberLocalOriginal(cache, key, at);
        state.done += bytes;
      } finally {
        claim.release();
      }
    }
  })()
    .catch((error: unknown) => {
      state.error = diag.messageOf(error);
      diag.warn("cloud", `${id}: bringing its footage here: ${state.error}`);
    })
    .finally(() => {
      state.finished = true;
      heldCache = null;
    });
  return state;
}

// ---------------------------------------------------------------------------
// The cloud's side: what a sweep would delete (the relay's report, footage_use.ts).

/** The relay's last report of footage nobody has read in 14 days (admins only); `fresh` makes it again now. */
export function idleReport(fresh = false): Promise<unknown> {
  return relay.json("POST", "/v1/cloud/r2/idle", { fresh }, "the footage report", 120);
}

export function routes(router: Router<App>): void {
  router
    .get("/api/footage/held", async ({ app }) => json(await footageHeld(app)))
    .get("/api/footage/idle", async ({ url }) => json(await idleReport(url.searchParams.get("fresh") === "1")))
    // (`/api/projects/{id}/footage` itself is archive.ts's: whether an archived project's footage can come back.)
    .get("/api/projects/{id}/footage/where", async ({ app, params }) => {
      const id = params.id ?? "";
      const held = (await footageHeld(app)).projects[id] ?? { bytes: 0, complete: false };
      let where: Where[] | null = null;
      let whereError: string | null = null;
      try {
        where = await footageWhere(id, app.store.home);
      } catch (error) {
        whereError = diag.messageOf(error);
      }
      return json({ here: held, where, whereError, pulling: pullState(id) });
    })
    // A cloud project not on this machine yet is brought here first, as opening it does (#89: "No such project here"
    // until it was opened in the web page).
    .post("/api/projects/{id}/footage/pull", async ({ app, params, url }) => {
      const id = params.id ?? "";
      if (app.store.get(id) === null) await (await import("./seams.ts")).cloudProjects.fetch(app, id).catch((error: unknown) => diag.warn("cloud", `bringing ${id} here for its footage: ${diag.messageOf(error)}`));
      return json(pull(app, id, { force: url.searchParams.get("force") === "1" }));
    })
    .post("/api/projects/{id}/footage/evict", async ({ app, params }) => {
      const answer = await evictProject(app, params.id ?? "");
      heldCache = null;
      return json(answer);
    });
}
