/**
 * Which footage the footage sweep (footage.ts) may clear, worked out from
 * what the deployment holds: pure, so the sweep and the read-only report
 * (scripts/footage-report.ts) decide alike (Sphe, Nov 15: "done projects
 * which have been inactive/not even opened for 30 days get their footage
 * deleted"; Dec 16, once cleared footage could be fetched back from Drive
 * and YouTube: 7 days, and a script's 15).
 *
 * A project's footage is each medium Edit imported from a source and made a
 * proxy of (`cloud.proxy` isn't the file itself: a Drive or YouTube video,
 * a post, a finished video of ours, a file from someone's disk). Edit's own
 * renders, sounds, pictures, library sounds and coded effects are never
 * footage here. It goes a whole source at a time (`drive:<id>` with every
 * excerpt of it), and only when nothing else names that source: no other
 * project whose footage isn't cleared and that isn't due as well (projects
 * all due clear what they share together, each recording it), no live script still
 * holding it (`holds`), idea, thumbnail or note. What goes is only ever under `edit/originals/`,
 * `edit/excerpts/`, `edit/proxies/` and `edit/pieces/`; a project's body,
 * chat, analysis, exports and review files are never touched. A master's
 * kept source goes with it once every project using it is Done and idle
 * for 30 days, and the registry confirms the master is ready.
 */

export const DAY = 86_400_000;
const KEPT_SOURCE_DAYS = 30;
/** Done and untouched (no commit, no open, no Done or undone) this long. */
export const INACTIVE_DAYS = 7;
/** A script made into an edit and untouched this long lets its footage go (`holds`). */
export const SCRIPT_IDLE_DAYS = 15;
/** Not Done but untouched this long counts as done (Sphe, Dec 16), for footage that can be fetched again only. */
export const UNTOUCHED_DAYS = 15;
/** Footage that can't be fetched again (a disk's file, an import from before media kept its origin) waits this long, Done. */
export const UNFETCHABLE_DAYS = 30;
/** The cleanup queue's kind for footage the sweep cleared. */
export const CLEANUP_KIND = "edit-footage";

const FOOTAGE_PREFIXES = ["edit/originals/", "edit/excerpts/", "edit/proxies/", "edit/pieces/"];

export type SourceKind = "drive" | "youtube" | "post" | "review" | "local" | "other";

export interface FootageMedia {
  id: string;
  name: string;
  source: string;
  original: string;
  proxy: string;
  size: number;
  /** Where Edit fetched it from (the media's `origin`: `drive:<id>`, `youtube:<id>`, `post:<…>`, an excerpt's `#…`), when it knows: a `sha256:` source names no place. */
  origin?: string;
}

/** A body's footage, and everything it names (`identities`). */
export interface Footage {
  media: FootageMedia[];
  refs: Set<string>;
}

export interface SweepProject {
  projectId: string;
  name: string;
  rev: number;
  updatedAt: number;
  /** When Edit last opened it (edit:acquireLock); null on rows from before. */
  openedAt: number | null;
  /** When it was marked Done on Home; null when it isn't Done. */
  doneAt: number | null;
  /** Archived from Repack: its footage went already. */
  archived: boolean;
  /** Its footage was cleared by this sweep before. */
  cleared: boolean;
  /** Identities already swept from this body. A later pass can clear its remaining masters. */
  clearedRefs?: string[];
  /** Its lease's end, when someone holds it. */
  lockedUntil: number | null;
  /** Null when its body couldn't be read: then it's neither cleared nor known to use nothing. */
  footage: Footage | null;
}

export interface RegistryRow {
  source: string;
  originalKey: string;
  originalReady?: boolean;
  proxyKey: string | null;
  size: number;
}

/** One source of a project's footage, and what clearing it means. */
export interface Unit {
  base: string;
  kind: SourceKind;
  media: FootageMedia[];
  /** Keys, and prefixes ending in `/`, to delete. */
  targets: string[];
  /** Registry sources to mark not ready, or forget with their kept source folder. */
  sources: string[];
  /** The originals' bytes (proxies and pieces on top). */
  bytes: number;
}

export interface Kept {
  base: string;
  kind: SourceKind;
  bytes: number;
  why: string;
}

export interface Planned {
  projectId: string;
  name: string;
  rev: number;
  lastActive: number;
  units: Unit[];
  kept: Kept[];
}

/** When a project last mattered: its last commit, open, or Done. */
export function lastActive(project: Pick<SweepProject, "updatedAt" | "openedAt" | "doneAt">): number {
  return Math.max(project.updatedAt, project.openedAt ?? 0, project.doneAt ?? 0);
}

/**
 * Done and untouched for INACTIVE_DAYS, or not Done and untouched for UNTOUCHED_DAYS (then only what can be fetched
 * again goes: `plan`); nobody holding it, and not cleared or archived already.
 */
export function due(project: SweepProject, now: number): boolean {
  if (project.archived || project.cleared || (project.lockedUntil !== null && project.lockedUntil > now)) return false;
  return now - lastActive(project) >= (project.doneAt !== null ? INACTIVE_DAYS : UNTOUCHED_DAYS) * DAY;
}

function dueForKeptSource(project: SweepProject, now: number): boolean {
  return project.doneAt !== null && now - lastActive(project) >= KEPT_SOURCE_DAYS * DAY
    && due({ ...project, cleared: project.cleared && project.clearedRefs === undefined }, now);
}

/** Revisit a partially cleared project once its remaining masters can be swept. */
export function dueForSweep(project: SweepProject, now: number): boolean {
  return due(project, now) || dueForKeptSource(project, now);
}

export const baseOf = (source: string): string => source.split("#")[0]!;

export function kindOf(source: string): SourceKind {
  const scheme = source.slice(0, source.indexOf(":"));
  if (scheme === "drive" || scheme === "youtube" || scheme === "post" || scheme === "review") return scheme;
  return scheme === "sha256" ? "local" : "other";
}

/** Where a source's link is, for the person bringing it back (none for a disk's file or a finished video of ours). */
export function linkOf(source: string): string | undefined {
  const base = baseOf(source);
  const id = base.slice(base.indexOf(":") + 1);
  switch (kindOf(base)) {
    case "drive":
      return `https://drive.google.com/file/d/${id}/view`;
    case "youtube":
      return `https://www.youtube.com/watch?v=${id}`;
    case "post":
      try {
        const url = atob(id.replace(/-/g, "+").replace(/_/g, "/"));
        return /^https:\/\//.test(url) ? url : undefined;
      } catch {
        return undefined;
      }
    default:
      return undefined;
  }
}

/** A key or a prefix (ending in `/`) of footage, deep enough to be one source's own. */
export function footageTarget(target: string): boolean {
  if (target.length > 1024 || !FOOTAGE_PREFIXES.some((prefix) => target.startsWith(prefix))) return false;
  if (/[\u0000-\u001f\u007f\\]/.test(target)) return false;
  const segments = (target.endsWith("/") ? target.slice(0, -1) : target).split("/");
  if (segments.some((segment) => segment === "" || segment === "." || segment === "..")) return false;
  return !target.endsWith("/") || segments.length >= 5;
}

/** Where a source's pieced proxy is (Edit's proxy_pieces.ts `baseKey`), as a prefix. */
export function piecesPrefix(source: string): string {
  const [scheme, ...rest] = source.split(":");
  return `edit/pieces/v3/${scheme}/${rest.join(":").replace(/[^A-Za-z0-9._-]/g, "_")}/`;
}

/** The folder cloud_media/masters.rs keeps beside a disk import's master. */
export function keptSourcePrefix(base: string): string | null {
  const hash = /^sha256:([a-f0-9]{64})$/.exec(base)?.[1];
  return hash === undefined ? null : `edit/originals/sha256/${hash}/source/`;
}

export function isMasterKey(base: string, key: string): boolean {
  const prefix = keptSourcePrefix(base);
  if (prefix === null || !footageTarget(key)) return false;
  const folder = prefix.slice(0, -"source/".length);
  return key.startsWith(folder) && !key.slice(folder.length).includes("/") && key.endsWith(".master.mp4");
}

/**
 * Everything a source's footage keeps on R2: its original, its proxy (a
 * pieced one is a prefix), the export's cells of the original
 * (`edit/excerpts/<original>/…`, Edit's export_excerpts.ts) and a whole
 * file's pieces (the registry keeps no pieced key). Include the kept
 * source folder when sweeping a confirmed master or cancelling its cleanup.
 */
export function targetsOf(source: string, original: string, proxy: string | null, includeKeptSource = false): string[] {
  const out = [original, `edit/excerpts/${original.slice("edit/".length)}/`, piecesPrefix(source)];
  if (proxy !== null) out.push(proxy.startsWith("edit/pieces/") && proxy.endsWith("/proxy.mp4") ? proxy.slice(0, -"proxy.mp4".length) : proxy);
  if (includeKeptSource) {
    const prefix = keptSourcePrefix(baseOf(source));
    if (prefix !== null && (isMasterKey(source, original) || (source.endsWith("#source") && original.startsWith(prefix)))) out.push(prefix);
  }
  return [...new Set(out.filter(footageTarget))];
}

const TOKEN = /\b(drive|youtube|sha256|post):([A-Za-z0-9_=-]{6,200})/g;
const REVIEW = /\breview:(p\d+-\d+\/\d+)/g;
const KEY = /\bedit\/(?:originals|excerpts|proxies|pieces|analysis)\/(?:v3\/)?(?:originals\/|excerpts\/)?(drive|youtube|sha256|post|posts|review)\/([A-Za-z0-9_=-]+)(?:\/(\d+))?/g;
const YOUTUBE = /(?:youtube\.com\/(?:watch\?v=|shorts\/|live\/)|youtu\.be\/)([A-Za-z0-9_-]{11})/g;
const DRIVE = /drive\.google\.com\/(?:file\/d\/|open\?id=|uc\?(?:export=download&)?id=)([A-Za-z0-9_-]{20,})/g;

/**
 * The footage sources a text names, in any of the ways Edit and script mode
 * write them: a registry source (`drive:<id>`, an excerpt's `#…` left
 * off), a key under `edit/` (also URL-encoded, as a preview's address is),
 * a Drive or YouTube link. A post's original is named by its folder
 * (`posts:<hash>`), its proxy by the post.
 */
export function identities(text: string): Set<string> {
  const all = `${text}\n${text.replace(/%2F/gi, "/").replace(/%3A/gi, ":").replace(/%23/g, "#")}`;
  const out = new Set<string>();
  for (const [, scheme, id] of all.matchAll(TOKEN)) out.add(`${scheme}:${id}`);
  for (const [, at] of all.matchAll(REVIEW)) out.add(`review:${at}`);
  for (const [, scheme, id, version] of all.matchAll(KEY)) {
    if (scheme === "review") {
      if (version !== undefined) out.add(`review:${id}/${version}`);
    } else if (scheme === "posts") out.add(`posts:${id}`);
    // A piece's folder names an excerpt as `<id>_<from>-<to>`.
    else out.add(`${scheme}:${id!.replace(/_\d+-\d+$/, "")}`);
  }
  for (const [, id] of all.matchAll(YOUTUBE)) out.add(`youtube:${id}`);
  for (const [, id] of all.matchAll(DRIVE)) out.add(`drive:${id}`);
  return out;
}

/** A project body's footage (null when it isn't a project), and what it names. */
export function footageOf(text: string): Footage | null {
  let body: unknown;
  try {
    body = JSON.parse(text);
  } catch {
    return null;
  }
  const media = (body as { media?: unknown } | null)?.media;
  if (!Array.isArray(media)) return null;
  const out: FootageMedia[] = [];
  for (const one of media as Record<string, unknown>[]) {
    const cloud = one?.cloud as Record<string, unknown> | undefined;
    if (!cloud || typeof cloud.source !== "string" || typeof cloud.original !== "string" || typeof cloud.proxy !== "string") continue;
    // Uploaded as itself (a render, a sound, a picture): no source to fetch it from again.
    if (cloud.proxy === cloud.original || one.library != null || one.effect != null) continue;
    if (one.kind !== "video" && one.kind !== "audio") continue;
    out.push({
      id: String(one.id ?? ""),
      name: String(one.name ?? ""),
      source: cloud.source,
      original: cloud.original,
      proxy: cloud.proxy,
      size: typeof cloud.size === "number" && cloud.size > 0 ? cloud.size : 0,
      ...(typeof one.origin === "string" && one.origin !== "" ? { origin: one.origin } : {}),
    });
  }
  return { media: out, refs: identities(text) };
}

/** A live script as the sweep sees it. */
export interface SweepScript {
  scriptId: string;
  title: string;
  updatedAt: number;
  /** Its own Done or undone mark on Home (`editLater`'s `script:<id>`), when there is one. */
  laterAt: number | null;
  /** Marked Done on Home. */
  done: boolean;
  /** Sent to Edit (its row's `handoff`). */
  handoff: boolean;
  /** What it names: its row, and its `edit-shared.json`. */
  refs: Set<string>;
}

/**
 * Whether a live script still holds its footage (Sphe, Nov 15: "once the
 * edit is done, and script is done (its considered done when it has been
 * moved to an edit) so when both have been done and idle for 30 days we
 * then remove the footage"): it lets go once it's been made into an edit
 * (Sent to Edit, Done on Home, or an Edit project names some of the same
 * footage) and nobody has touched it (a save, its Done or undone) for
 * SCRIPT_IDLE_DAYS. The edit's own footage still waits for the edit's rule.
 */
export function holds(script: SweepScript, projectRefs: Set<string>, now: number): boolean {
  const madeIntoEdit = script.handoff || script.done || [...script.refs].some((ref) => projectRefs.has(ref));
  const idle = now - Math.max(script.updatedAt, script.laterAt ?? 0) >= SCRIPT_IDLE_DAYS * DAY;
  return !(madeIntoEdit && idle);
}

export interface PlanInput {
  now: number;
  projects: SweepProject[];
  /** The live scripts: each holds what it names while `holds` says so. */
  scripts: SweepScript[];
  /** What the ideas, thumbnails and notes name, each with who names it. */
  held: Map<string, string>;
  registry: Map<string, RegistryRow>;
}

/** The registry sources a plan needs: every due project's footage and the whole files of its excerpts. */
export function registrySources(projects: SweepProject[], now: number): string[] {
  const out = new Set<string>();
  for (const project of projects) {
    if (!dueForSweep(project, now) || project.footage === null) continue;
    for (const media of project.footage.media) {
      out.add(media.source);
      const base = baseOf(media.source);
      out.add(base);
      if (keptSourcePrefix(base) !== null) out.add(`${base}#source`);
    }
  }
  return [...out];
}

/** Each due project with the sources it would clear and the ones kept (and why). */
export function plan(input: PlanInput): Planned[] {
  const users = new Map<string, Set<string>>();
  const masterUsers = new Map<string, Set<string>>();
  for (const project of input.projects) {
    if (project.footage === null || (project.cleared && project.clearedRefs === undefined)) continue;
    const cleared = new Set(project.clearedRefs);
    for (const ref of project.footage.refs) {
      if (!cleared.has(ref)) {
        const set = masterUsers.get(ref) ?? new Set<string>();
        set.add(project.projectId);
        masterUsers.set(ref, set);
      }
      if (!project.cleared) {
        const set = users.get(ref) ?? new Set<string>();
        set.add(project.projectId);
        users.set(ref, set);
      }
    }
  }
  const names = new Map(input.projects.map((project) => [project.projectId, project.name]));
  // What every project in the cloud names (cleared ones too): a script naming any of it was made into an edit.
  const projectRefs = new Set(input.projects.flatMap((project) => [...(project.footage?.refs ?? [])]));
  const held = new Map(input.held);
  for (const script of input.scripts) {
    if (!holds(script, projectRefs, input.now)) continue;
    for (const ref of script.refs) if (!held.has(ref)) held.set(ref, `a script (${script.title})`);
  }
  // A project whose body couldn't be read may use anything: then nothing is cleared.
  const unread = input.projects.filter((project) => project.footage === null && !project.cleared);
  const unreadMasterUser = input.projects.find((project) => project.footage === null);
  const dueIds = new Set(input.projects.filter((project) => project.footage !== null && due(project, input.now)).map((project) => project.projectId));
  const keptSourceDueIds = new Set(input.projects.filter((project) =>
    project.footage !== null && dueForKeptSource(project, input.now),
  ).map((project) => project.projectId));
  const out: Planned[] = [];
  for (const project of input.projects) {
    if (!dueForSweep(project, input.now) || project.footage === null) continue;
    const cleared = new Set(project.clearedRefs);
    const groups = new Map<string, FootageMedia[]>();
    for (const media of project.footage.media) groups.set(baseOf(media.source), [...(groups.get(baseOf(media.source)) ?? []), media]);
    const planned: Planned = { projectId: project.projectId, name: project.name, rev: project.rev, lastActive: lastActive(project), units: [], kept: [] };
    for (const [base, media] of groups) {
      if (cleared.has(base)) continue;
      const kind = kindOf(base);
      const whole = input.registry.get(base) ?? null;
      const sourceId = `${base}#source`;
      const prefix = keptSourcePrefix(base);
      const copy = input.registry.get(sourceId);
      const master = whole !== null && isMasterKey(base, whole.originalKey);
      const keepsSource = prefix !== null && (master || copy?.originalKey.startsWith(prefix) === true
        || media.some((one) => isMasterKey(base, one.original) || one.original.startsWith(prefix)));
      if (project.cleared && !keepsSource) continue;
      const originals = new Map(media.map((one) => [one.original, one.size]));
      if (whole !== null && !originals.has(whole.originalKey)) originals.set(whole.originalKey, Math.max(0, whole.size));
      const bytes = [...originals.values()].reduce((sum, size) => sum + size, 0);
      const targets = new Set<string>();
      for (const one of media) for (const target of targetsOf(one.source, one.original, one.proxy)) targets.add(target);
      if (whole !== null) for (const target of targetsOf(base, whole.originalKey, whole.proxyKey, keepsSource && master && whole.originalReady === true)) targets.add(target);
      else targets.add(piecesPrefix(base));
      const eligible = keepsSource ? keptSourceDueIds : dueIds;
      const named = identities([base, ...targets].join("\n"));
      const holders = keepsSource ? masterUsers : users;
      const unreadProject = keepsSource ? unreadMasterUser : unread[0];
      let why: string | null = kind === "other" ? "a kind of source the sweep doesn't know" : unreadProject !== undefined ? `a project the sweep couldn't read (${unreadProject.name})` : null;
      for (const ref of named) {
        if (why !== null) break;
        const holder = held.get(ref);
        if (holder !== undefined) why = holder;
        // Another project that's due too clears it with this one (Sphe, Nov 15: shared footage of finished projects goes together).
        const other = [...(holders.get(ref) ?? [])].find((id) => id !== project.projectId && !eligible.has(id));
        if (other !== undefined) why = `another project (${names.get(other) ?? other})`;
      }
      if (why === null && keepsSource) {
        if (!master || whole.originalReady !== true) why = "its master isn't confirmed";
        else if (!eligible.has(project.projectId)) why = `its source stays until the project is Done and untouched for ${KEPT_SOURCE_DAYS} days`;
      }
      if (why !== null) {
        planned.kept.push({ base, kind, bytes, why });
        continue;
      }
      // What couldn't come back (a disk's file, or an import from before media kept its origin) goes only as it did
      // before Dec 16: Done, and untouched UNFETCHABLE_DAYS.
      if (!refetchable({ kind, media })) {
        if (project.doneAt === null) {
          planned.kept.push({ base, kind, bytes, why: "a file from someone's disk, in a project that isn't Done" });
          continue;
        }
        if (input.now - lastActive(project) < UNFETCHABLE_DAYS * DAY) {
          planned.kept.push({ base, kind, bytes, why: `a file that can't be fetched again, kept ${UNFETCHABLE_DAYS} days` });
          continue;
        }
      }
      const sources = new Set(media.map((one) => one.source));
      if (whole !== null) sources.add(base);
      if (keepsSource) sources.add(sourceId);
      planned.units.push({ base, kind, media, targets: [...targets].filter(footageTarget).sort(), sources: [...sources].sort(), bytes });
    }
    if (planned.units.length > 0 || planned.kept.length > 0) out.push(planned);
  }
  return out;
}

/** Whether a unit's footage can be fetched again: from its source, or (a `sha256:` one) from where each medium came from. */
export function refetchable(unit: Pick<Unit, "kind" | "media">): boolean {
  return unit.kind !== "local" || (unit.media.length > 0 && unit.media.every((media) => media.origin !== undefined && linkOf(media.origin) !== undefined));
}

/** What a project's row keeps of its cleared footage: each medium, where its original was, its source, and where it came from. */
export function clearedMedia(planned: Planned) {
  return planned.units.flatMap((unit) =>
    unit.media.map((media) => {
      const url = linkOf(media.source) ?? (media.origin !== undefined ? linkOf(media.origin) : undefined);
      return {
        id: media.id,
        name: media.name,
        key: media.original,
        size: media.size,
        source: { kind: unit.kind as string, id: media.source, ...(url !== undefined ? { url } : {}), ...(media.origin !== undefined ? { origin: media.origin } : {}) },
      };
    }),
  );
}
