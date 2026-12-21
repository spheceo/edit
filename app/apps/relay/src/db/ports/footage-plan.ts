import type { Activity } from "./activity";

/**
 * A team project settles for storage only, without moving it to Done. An
 * explicit visit or work starts the same nine-day grace period as Done.
 * Leave unmeasured projects on their more conservative fifteen-day clock.
 * The five-day pass handles only rebuildable intermediates (r2_sweep.ts).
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
export const TEMPORARY_DAYS = 5;
export const INACTIVE_DAYS = 9;
export const UNTOUCHED_DAYS = 15;

export function idleDays(record: Activity, done: boolean): number {
  return done || record.activityAt != null ? INACTIVE_DAYS : UNTOUCHED_DAYS;
}

/** The cleanup queue's kind for footage the sweep cleared. */
export const CLEANUP_KIND = "edit-footage";
/** What the R2 sweep's kinds start with (r2_sweep.ts `kindOf`). */
export const SWEEP_KIND = "edit-sweep:";

/** The sources a sweep asks Drive or YouTube about in one run (recovery_sources.ts). */
export const RECOVERY_CHECKS = 500;

/**
 * `items` in the order a run should check them. Past `limit` different keys, each day starts where the day before
 * stopped, so sources that never answer can't keep the ones after them from being checked.
 */
export function rotated<T>(items: T[], keyOf: (item: T) => string, now: number, limit = RECOVERY_CHECKS): T[] {
  const keys = [...new Set(items.map(keyOf))];
  if (keys.length <= limit) return items;
  const start = (Math.floor(now / DAY) * limit) % keys.length;
  const place = new Map(keys.map((key, at) => [key, (at - start + keys.length) % keys.length]));
  return [...items].sort((a, b) => place.get(keyOf(a))! - place.get(keyOf(b))!);
}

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
  /** Footage this project plays straight from its stored file (uploaded as itself): it has no copy to fetch again. */
  direct?: Set<string>;
}

export interface SweepProject extends Activity {
  projectId: string;
  name: string;
  rev: number;
  updatedAt: number;
  /** Legacy lease stamp, used only until the first measured visit. */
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

/** Revisions and legacy lease stamps are a fallback, never evidence of a real visit. */
export function lastActive(project: Activity & Pick<SweepProject, "updatedAt" | "openedAt" | "doneAt">): number {
  return Math.max(project.activityAt ?? Math.max(project.updatedAt, project.openedAt ?? 0, project.legacySeenAt ?? 0), project.doneAt ?? 0, project.reviewAt ?? 0);
}

export function due(project: SweepProject, now: number): boolean {
  if (project.archived || (project.cleared && project.clearedRefs === undefined) || (project.openNotes ?? 0) > 0 || (project.lockedUntil ?? 0) > now) return false;
  return now - lastActive(project) >= idleDays(project, project.doneAt !== null) * DAY;
}

export function dueForKeptSource(project: SweepProject, now: number): boolean {
  return project.doneAt !== null && now - lastActive(project) >= KEPT_SOURCE_DAYS * DAY
    && due(project, now);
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
  if (source !== base) {
    const cut = /^#(\d+(?:\.\d+)?)-(\d+(?:\.\d+)?)$/.exec(source.slice(base.length));
    if (!cut || !Number.isFinite(Number(cut[2])) || Number(cut[2]) <= Number(cut[1])) return undefined;
  }
  switch (kindOf(base)) {
    case "drive":
      if (!/^[A-Za-z0-9_-]{10,200}$/.test(id)) return undefined;
      return `https://drive.google.com/file/d/${id}/view`;
    case "youtube":
      if (!/^[A-Za-z0-9_-]{11}$/.test(id)) return undefined;
      return `https://www.youtube.com/watch?v=${id}`;
    case "post":
      if (!/^[A-Za-z0-9_-]+$/.test(id)) return undefined;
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

// Large edit bodies contain entire timelines. Decode URLs in small sections,
// cutting at a literal quote so a key or a percent escape is never split.
// A V8 regexp capture can retain its whole input, even for a short key.
const SECTION = 64 * 1024;
export function* referenceParts(text: string) {
  let start = 0;
  while (start + SECTION < text.length) {
    const end = text.indexOf('"', start + SECTION);
    if (end < 0) break;
    yield text.slice(start, end + 1);
    start = end + 1;
  }
  yield text.slice(start);
}

/**
 * The footage sources a text names, in any of the ways Edit and script mode
 * write them: a registry source (`drive:<id>`, an excerpt's `#…` left
 * off), a key under `edit/` (also URL-encoded, as a preview's address is),
 * a Drive or YouTube link. A post's original is named by its folder
 * (`posts:<hash>`), its proxy by the post.
 */
export function identities(text: string): Set<string> {
  const out = new Set<string>();
  for (const part of referenceParts(text)) {
    collect(part, out);
    const decoded = part.replace(/%2F/gi, "/").replace(/%3A/gi, ":").replace(/%23/g, "#");
    if (decoded !== part) collect(decoded, out);
  }
  return text.length > SECTION ? structuredClone(out) : out;
}

function collect(text: string, out: Set<string>) {
  for (const [, scheme, id] of text.matchAll(TOKEN)) out.add(`${scheme}:${id}`);
  for (const [, at] of text.matchAll(REVIEW)) out.add(`review:${at}`);
  for (const [, scheme, id, version] of text.matchAll(KEY)) {
    if (scheme === "review") {
      if (version !== undefined) out.add(`review:${id}/${version}`);
    } else if (scheme === "posts") out.add(`posts:${id}`);
    // A piece's folder names an excerpt as `<id>_<from>-<to>`.
    else out.add(`${scheme}:${id!.replace(/_\d+-\d+$/, "")}`);
  }
  for (const [, id] of text.matchAll(YOUTUBE)) out.add(`youtube:${id}`);
  for (const [, id] of text.matchAll(DRIVE)) out.add(`drive:${id}`);
}

/** The sources a footage sweep's `footageCleared` says went (its media's keys and sources, and its targets). */
export function clearedIds(cleared: unknown): Set<string> {
  if (cleared === null || cleared === undefined) return new Set();
  let value = cleared;
  if (typeof value === "string") {
    try {
      value = JSON.parse(value);
    } catch {
      return new Set();
    }
  }
  if (value === null || typeof value !== "object") return new Set();
  const { media, targets } = value as { media?: { key?: unknown; source?: { id?: unknown } }[]; targets?: unknown[] };
  const named: string[] = [];
  for (const one of Array.isArray(media) ? media : []) {
    if (typeof one?.key === "string") named.push(one.key);
    if (typeof one?.source?.id === "string") named.push(one.source.id);
  }
  for (const one of Array.isArray(targets) ? targets : []) if (typeof one === "string") named.push(one);
  return identities(named.join("\n"));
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
  const direct = new Set<string>();
  for (const one of media as Record<string, unknown>[]) {
    const cloud = one?.cloud as Record<string, unknown> | undefined;
    if (!cloud || typeof cloud.source !== "string" || typeof cloud.original !== "string" || typeof cloud.proxy !== "string") continue;
    // Uploaded as itself (a render, a sound, a picture): no source to fetch it from again,
    // so another project sharing the same original must never release it.
    if (cloud.proxy === cloud.original || one.library != null || one.effect != null) {
      direct.add(baseOf(cloud.source));
      for (const ref of identities(cloud.original)) direct.add(ref);
      continue;
    }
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
  return { media: out, refs: identities(text), direct };
}

/** A live script as the sweep sees it. */
export interface SweepScript extends Activity {
  lockedUntil?: number | null;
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

/** A script still in development can be the only thing protecting its shared footage. */
export function holds(script: SweepScript, projectRefs: Set<string>, now: number): boolean {
  if ((script.lockedUntil ?? 0) > now || (script.openNotes ?? 0) > 0) return true;
  const madeIntoEdit = script.handoff || script.done || [...script.refs].some((ref) => projectRefs.has(ref));
  const last = Math.max(script.activityAt ?? Math.max(script.updatedAt, script.legacySeenAt ?? 0), script.laterAt ?? 0, script.reviewAt ?? 0);
  return !madeIntoEdit || now - last < idleDays(script, script.done) * DAY;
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
    if (!due(project, now) || project.footage === null) continue;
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
  const unrecoverable = new Set<string>();
  const users = new Map<string, Set<string>>();
  for (const project of input.projects) {
    if (project.footage === null || (project.cleared && project.clearedRefs === undefined)) continue;
    const cleared = new Set(project.clearedRefs);
    for (const medium of project.footage.media) {
      const base = baseOf(medium.source);
      if (!refetchable({ kind: kindOf(base), media: [medium] })) unrecoverable.add(base);
    }
    // Every owner of an original must be able to restore it: one that plays it directly cannot.
    for (const ref of project.footage.direct ?? []) if (!cleared.has(ref)) unrecoverable.add(ref);
    for (const ref of project.footage.refs) {
      if (!cleared.has(ref)) {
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
  const unreadProject = input.projects.find((project) => project.footage === null);
  const dueIds = new Set(input.projects.filter((project) => project.footage !== null && due(project, input.now)).map((project) => project.projectId));
  const keptSourceDueIds = new Set(input.projects.filter((project) =>
    project.footage !== null && dueForKeptSource(project, input.now),
  ).map((project) => project.projectId));
  const out: Planned[] = [];
  for (const project of input.projects) {
    if (!due(project, input.now) || project.footage === null) continue;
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
      const originals = new Map(media.map((one) => [one.original, one.size]));
      if (whole !== null && !originals.has(whole.originalKey)) originals.set(whole.originalKey, Math.max(0, whole.size));
      const bytes = [...originals.values()].reduce((sum, size) => sum + size, 0);
      const targets = new Set<string>();
      for (const one of media) for (const target of targetsOf(one.source, one.original, one.proxy)) targets.add(target);
      if (whole !== null) for (const target of targetsOf(base, whole.originalKey, whole.proxyKey, keepsSource && master && whole.originalReady === true)) targets.add(target);
      else targets.add(piecesPrefix(base));
      const eligible = keepsSource ? keptSourceDueIds : dueIds;
      const named = identities([base, ...targets].join("\n"));
      let why: string | null = kind === "other" ? "a kind of source the sweep doesn't know" : unreadProject !== undefined ? `a project the sweep couldn't read (${unreadProject.name})` : null;
      for (const ref of named) {
        if (why !== null) break;
        const holder = held.get(ref);
        if (holder !== undefined) why = holder;
        // Another project that's due too clears it with this one (Sphe, Nov 15: shared footage of finished projects goes together).
        const other = [...(users.get(ref) ?? [])].find((id) => id !== project.projectId && !eligible.has(id));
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
      // Never discard a sole copy, even if Done. All users of this source
      // must have enough information to restore their own media.
      if (unrecoverable.has(base) || [...named].some((ref) => unrecoverable.has(ref)) || !refetchable({ kind, media })) {
        planned.kept.push({ base, kind, bytes, why: "no recoverable source link" });
        continue;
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
  if (unit.kind === "review" || unit.kind === "other") return false;
  return unit.media.length > 0 && unit.media.every((media) => {
    const source = unit.kind === "local" ? media.origin : media.source;
    return source !== undefined && linkOf(source) !== undefined;
  });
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
