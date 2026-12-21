// Daily R2 cleanup. Inactive edits may lose disposable sound and previews
// after five full days if every owner is idle and their original is present
// at the expected size. Referenced effects, active jobs, paid analysis, and
// review playback are separate. The footage sweep handles recoverable sources.
// The queue consumer rechecks for re-uploads before deleting an object.
import { stringify } from "./db/cjson";
import { activityColumns, activityOf, type Activity as TeamActivity } from "./db/ports/activity";
import { clearedIds, DAY, identities as namedIn, INACTIVE_DAYS, lastActive, referenceParts, rotated, SWEEP_KIND, TEMPORARY_DAYS, UNTOUCHED_DAYS } from "./db/ports/footage-plan";
import type { FileStore } from "./db/port-kit";
import { SCRIPT_LOCK_PREFIX, SCRIPTS_TABLE } from "./script_names";

/** Each class's switch: off, it's a dry run (the plan logged, nothing queued). On Dec 6 after the dry run against prod (footage 36.7 GB, effects 8.0, reviews 7.0, exports 1.7; Sphe: "do what you think is best"): all but bodies, which waits for Dec 20 whatever its switch. Versions on by Sphe's decision that day; full on Dec 16. */
export const SWEEP_ON: Record<SweepClass, boolean> = { footage: true, intermediates: true, cleaned: true, effects: true, reviews: true, versions: true, full: true, exports: true, bodies: false };

export type SweepClass = "footage" | "intermediates" | "cleaned" | "effects" | "reviews" | "versions" | "full" | "exports" | "bodies";
export const CLASSES: readonly SweepClass[] = ["footage", "intermediates", "cleaned", "effects", "reviews", "versions", "full", "exports", "bodies"];

/** The day the way back to Convex is retired (D1_REWRITE.md): replaced bodies stay on R2 until then. */
export const WAY_BACK_RETIRED = Date.UTC(2026, 11, 20);

/** How old an object is before its class may take it. */
export const GRACE: Record<SweepClass, number> = { footage: 15 * DAY, intermediates: TEMPORARY_DAYS * DAY, cleaned: TEMPORARY_DAYS * DAY, effects: TEMPORARY_DAYS * DAY, reviews: 7 * DAY, versions: 7 * DAY, full: 7 * DAY, exports: 7 * DAY, bodies: DAY };
/** A deleted project's export archives, from when they were written. */
export const DELETED_EXPORTS_MS = 15 * DAY;
/** A second shared original can outlive its script archive. Require a full
 * month of inactivity and a verifiable, unchanged Drive file for every owner. */
export const SHARED_ORIGINAL_MS = 30 * DAY;
/** How long a project is Done (and untouched, nobody holding it) before its reviews keep only the newest version's 720p copy. */
export const REVIEWS_DONE_DAYS = INACTIVE_DAYS;
/** The cleanup consumer never deletes a sweep's target written this lately (it was uploaded again after the plan). */
export const FRESH_MS = 7 * DAY;
export const freshMs = (kind: string) =>
  kind === kindOf("intermediates") || kind === kindOf("cleaned") || kind === kindOf("effects") ? TEMPORARY_DAYS * DAY : FRESH_MS;
/** The cleanup queue's kind for a class's targets. */
export const kindOf = (one: SweepClass): string => `${SWEEP_KIND}${one}`;
export const isSweepKind = (kind: unknown): kind is string => typeof kind === "string" && kind.startsWith(SWEEP_KIND);

/** R2's price a GB-month (standard storage). */
const PER_GB_MONTH = 0.015;

export interface Obj {
  key: string;
  size: number;
  /** When it was written (ms). */
  at: number;
}

/** What a project's body names: footage by its source or key, and the export archives and effect renders by their key. */
export interface ProjectRefs {
  ids: Set<string>;
  exports: Set<string>;
  /** Verified against the registry and actual R2 listing before a preview may go. */
  previews?: Map<string, { original: string; size: number }>;
}

/** A body's text with its URL escapes undone (a preview's address names its key as `key=edit%2Fexports%2F…`). */
const unescaped = (text: string) => text.replace(/%([0-9A-Fa-f]{2})/g, (_, hex: string) => String.fromCharCode(parseInt(hex, 16)));

const EXPORT_KEY = /edit\/exports\/[^"\\\n?&]+/g;

/**
 * What project `text` (its body) names. A project the footage sweep cleared (`cleared`: its row's `footageCleared`)
 * no longer names what was cleared: it fetches that from its sources again when it's brought back.
 */
export function projectRefs(text: string, cleared: unknown = null, body = safeJson(text) as { media?: Record<string, unknown>[] } | null): ProjectRefs {
  const ids = namedIn(text);
  const gone = clearedIds(cleared);
  for (const id of gone) ids.delete(id);
  const exports = new Set<string>();
  for (const part of referenceParts(text)) {
    for (const [key] of part.matchAll(EXPORT_KEY)) exports.add(key);
    const decoded = unescaped(part);
    if (decoded !== part) for (const [key] of decoded.matchAll(EXPORT_KEY)) exports.add(key);
  }
  const previews = new Map<string, { original: string; size: number }>();
  for (const item of Array.isArray(body?.media) ? body.media : []) {
    const cloud = item?.cloud as Record<string, unknown> | undefined;
    if (item?.kind !== "video" || item.library != null || item.effect != null || !cloud) continue;
    const { proxy, original, size } = cloud;
    if (typeof proxy === "string" && typeof original === "string" && proxy !== original && typeof size === "number" && size > 0) {
      previews.set(proxy, { original, size });
    }
  }
  return { ids, exports: structuredClone(exports), previews };
}

function safeJson(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return null;
  }
}

/** A registry row naming a key (`editMedia`). */
export interface RegistryRow {
  /** Its row's `_id`: a mark is written by it (Dec 18: by key, each mark read all ~25,000 rows, and a night's 4,700 marks overloaded D1). */
  id?: string;
  source: string;
  originalKey: string;
  proxyKey: string | null;
  originalReady?: boolean;
  proxyReady?: boolean;
  size?: number;
  updatedAt: number;
}

/** A live review version (not deleted): whose it is and every key it names (its video, its poster, its meta's keys). */
export interface LiveVersion {
  id: string;
  reviewId: string;
  n: number;
  /** Its review's app and source (an Edit review's is its project); null for a version whose review is gone. */
  app: string | null;
  sourceId: string | null;
  keys: string[];
  /** Its `meta.fullKey` (the full-quality file), and its meta as stored, which the `full` class rewrites with it null. */
  fullKey?: string | null;
  meta?: string | null;
}

/** What the footage sweep reads of a project to tell it's done (footage-plan.ts `due`). */
export interface Activity extends TeamActivity {
  updatedAt: number;
  openedAt: number | null;
  doneAt: number | null;
  lockedUntil: number | null;
}

/**
 * Whether a project has been Done and untouched (no commit, open or Done) for `days`, or not Done and untouched for
 * UNTOUCHED_DAYS (footage-plan.ts, the footage sweep's own rule: Sphe, Dec 18, "projects we haven't touched in over 2
 * weeks"; reviews of projects nobody marked Done kept every version and full-quality file for good), nobody holding
 * it, cleared or archived alike.
 */
export const doneFor = (days: number, activity: Activity, now: number): boolean =>
  (activity.openNotes ?? 0) === 0 && !(activity.lockedUntil !== null && activity.lockedUntil > now) && now - lastActive(activity) >= (activity.doneAt !== null ? days : UNTOUCHED_DAYS) * DAY;

export interface SweepInput {
  now: number;
  /** Everything under `edit/`. */
  objects: Obj[];
  /** Every project in the cloud, by id: what its body names (null: its body couldn't be read, so it may name anything). */
  projects: Map<string, ProjectRefs | null>;
  /** What live scripts (their rows and `edit-shared.json`), ideas, thumbnails, notes and library versions name. */
  others: Set<string>;
  /** Exact Drive copies owned only by archived scripts. Other files of the same source stay protected. */
  archivedCopies?: Map<string, { source: string; size: number; scriptIds: string[] }>;
  registry: RegistryRow[];
  /** Every live review version. */
  versions: LiveVersion[];
  /** Projects Done and untouched for REVIEWS_DONE_DAYS (`doneFor`): their reviews keep only their newest version's 720p copy. */
  settled: Set<string>;
  /** Only projects known to have been idle for the full temporary-file grace period. */
  idle?: Set<string>;
  /** Every key a `_storage` row keeps (a project body in use, an upload a commit may still attach). */
  stored: Set<string>;
}

export interface Planned {
  owners?: string[];
  scriptIds?: string[];
  backing?: RegistryRow;
  class: SweepClass;
  key: string;
  size: number;
  at: number;
}

export interface ClassReport {
  objects: number;
  bytes: number;
  perMonth: number;
  /** Days since the newest and the oldest of them was written. */
  newestDays: number | null;
  oldestDays: number | null;
  /** Whether it deletes (its switch on, and for bodies the way back retired); else a dry run. */
  deletes: boolean;
  biggest: { key: string; bytes: number }[];
}

export interface SweepPlan {
  at: number;
  targets: Planned[];
  /** Registry keys marked not ready with the footage they name. */
  registry: { key: string; field: "originalReady" | "proxyReady"; ids: string[] }[];
  /** Review versions retired with the `versions` class: each with its planned targets. */
  retire: { id: string; reviewId: string; projectId: string; n: number; keys: string[] }[];
  /** Live versions whose full-quality file the `full` class takes: their meta as it was (the guard) and with `fullKey` null. */
  unfull: { id: string; reviewId: string; projectId: string; key: string; meta: string; next: string }[];
  classes: Record<SweepClass, ClassReport>;
  /** Why nothing of a class was planned, when that's the case (a body unread: footage can't be known unused). */
  held: string[];
}

const FOOTAGE = ["edit/originals/", "edit/excerpts/", "edit/proxies/", "edit/pieces/", "edit/sound/"];
/**
 * What the sweep lists: only where a class can take something (Dec 18: all of `edit/` was 126,631 objects, and with
 * every body and table the plan held ~300 MB where a Worker has 128, so the nightly run stopped after its first
 * batches and never retired a review version; these are ~45,000). The reports, research, analysis, library and the
 * rest of `edit/` are never swept, so never listed.
 */
export const LISTED = [...FOOTAGE, "edit/exports/", "edit/reviews/", "edit/projects/uploads/"];
const CLEANED = / \(cleaned [a-z0-9]+\)\.[A-Za-z0-9]+$/;
const EFFECT = /^edit\/exports\/([A-Za-z0-9_-]+)\/effect-(.+)-([0-9a-f]{12})\.mp4$/;
const ARCHIVE = /^edit\/exports\/([A-Za-z0-9_-]+)\/([^/]+)$/;
const REVIEW_FOLDER = /^(edit\/reviews\/[A-Za-z0-9_-]+\/[A-Za-z0-9_-]+\/)/;
const BODY = /^edit\/projects\/uploads\/[A-Za-z0-9]+$/;

/** The sources a footage key is of: its own (`identities` of the key, a sound copy's of its original, a 720p copy's as a proxy's) and every registry row's naming it. Empty: not known, so never taken. */
function footageIds(key: string, byKey: Map<string, RegistryRow[]>): Set<string> {
  let named = key;
  if (named.startsWith("edit/sound/")) named = `edit/${named.slice("edit/sound/".length).replace(/\.mov$/, "")}`;
  if (named.startsWith("edit/proxies/v720/")) named = `edit/proxies/${named.slice("edit/proxies/v720/".length)}`;
  const ids = namedIn(named);
  for (const row of byKey.get(key) ?? []) for (const id of namedIn(row.source)) ids.add(id);
  return ids;
}

/** The plan: what each class would delete now, and why nothing of one would. Pure, so the relay and the terminal plan alike. */
export function plan(input: SweepInput): SweepPlan {
  const { now } = input;
  const targets: Planned[] = [];
  const held: string[] = [];
  const unread = [...input.projects].filter(([, refs]) => refs === null).map(([id]) => id);
  if (unread.length > 0) held.push(`footage, effects and exports: ${unread.length} project bodies couldn't be read (${unread.slice(0, 3).join(", ")}), so nothing they might name is known unused`);
  // Who names what: every project's body, and the rest.
  const named = new Set(input.others);
  const exportKeys = new Set<string>();
  const owners = new Map<string, Set<string>>();
  const sizes = new Map<string, number>();
  for (const object of input.objects) {
    if (object.key.startsWith("edit/originals/") || object.key.startsWith("edit/excerpts/")) sizes.set(object.key, object.size);
  }
  for (const [project, refs] of input.projects) {
    for (const id of refs?.ids ?? []) {
      named.add(id);
      const users = owners.get(id) ?? new Set<string>();
      users.add(project);
      owners.set(id, users);
    }
    for (const key of refs?.exports ?? []) exportKeys.add(key);
  }
  const byKey = new Map<string, RegistryRow[]>();
  for (const row of input.registry) {
    for (const key of [row.originalKey, row.proxyKey]) if (key) byKey.set(key, [...(byKey.get(key) ?? []), row]);
  }
  // Only standalone previews the current player can rebuild at their original
  // keys and extracted sound with a retained full-size file. No partial piece
  // sets, live scripts, other dependants or unconfirmed uploads.
  function intermediate(key: string, ids: Set<string>): Pick<Planned, "owners" | "backing"> | null {
    if (!input.idle || !ids.size || [...ids].some((id) => input.others.has(id))) return null;
    const projects = new Set<string>();
    for (const id of ids) for (const project of owners.get(id) ?? []) projects.add(project);
    if (!projects.size || [...projects].some((id) => !input.idle!.has(id))) return null;
    const sound = /^edit\/sound\/((?:originals|excerpts)\/.+)\.mov$/.exec(key);
    const preview = key.startsWith("edit/proxies/") && key.endsWith(".mp4");
    if (!sound && !preview) return null;
    const original = sound ? `edit/${sound[1]}` : null;
    const records = byKey.get(original ?? key) ?? [];
    const row = records[0];
    if (!row?.id || records.length !== 1 || !row.originalReady || !row.size || sizes.get(row.originalKey) !== row.size
        || now - row.updatedAt < GRACE.intermediates) return null;
    const eligible = { owners: [...projects], backing: row };
    if (sound) return row.originalKey === original && !byKey.has(key) ? eligible : null;
    if (!row.proxyReady || row.proxyKey !== key) return null;
    for (const id of projects) {
      const media = input.projects.get(id)?.previews?.get(key);
      if (media?.original !== row.originalKey || media.size !== row.size) return null;
    }
    return eligible;
  }
  // An Edit review whose project is done keeps its newest live version; the others retire, and what only they name goes.
  const newest = new Map<string, number>();
  for (const version of input.versions) newest.set(version.reviewId, Math.max(version.n, newest.get(version.reviewId) ?? -Infinity));
  const retiring = (version: LiveVersion) => version.app === "edit" && version.sourceId !== null && input.settled.has(version.sourceId) && version.n < newest.get(version.reviewId)!;
  const keptKeys = new Set<string>();
  const keptFolders = new Set<string>();
  const goneKeys = new Map<string, string[]>();
  const goneFolders = new Map<string, string[]>();
  const retire = new Map<string, SweepPlan["retire"][number]>();
  // A done project's live versions that stay (its newest) let their full-quality file go.
  const fullOf = new Map<string, LiveVersion>();
  for (const version of input.versions) {
    const gone = retiring(version);
    const full = version.fullKey;
    if (!gone && version.app === "edit" && version.sourceId !== null && input.settled.has(version.sourceId) && typeof full === "string" && REVIEW_FOLDER.test(full) && typeof version.meta === "string") fullOf.set(full, version);
    if (gone) retire.set(version.id, { id: version.id, reviewId: version.reviewId, projectId: version.sourceId!, n: version.n, keys: [] });
    for (const key of version.keys) {
      const folder = REVIEW_FOLDER.exec(key)?.[1];
      if (!gone) {
        keptKeys.add(key);
        if (folder !== undefined) keptFolders.add(folder);
        continue;
      }
      goneKeys.set(key, [...(goneKeys.get(key) ?? []), version.id]);
      if (folder !== undefined) goneFolders.set(folder, [...(goneFolders.get(folder) ?? []), version.id]);
    }
  }
  // Each effect's renders and each project's archives, newest first: the newest unnamed render (the undo) and the newest archive stay.
  const effects = new Map<string, Obj[]>();
  const archives = new Map<string, Obj[]>();
  const unfull: SweepPlan["unfull"] = [];
  const registry: SweepPlan["registry"] = [];
  const take = (one: SweepClass, object: Obj) => targets.push({ class: one, key: object.key, size: object.size, at: object.at });
  for (const object of input.objects) {
    const { key } = object;
    if (!key.startsWith("edit/")) continue;
    const age = now - object.at;
    if (FOOTAGE.some((prefix) => key.startsWith(prefix))) {
      if (unread.length > 0 || key.startsWith("edit/proxies/jobs/") || key.startsWith("edit/proxies/review/")) continue;
      const cleaned = CLEANED.test(key);
      const one: SweepClass = cleaned ? "cleaned" : "footage";
      if (age < GRACE.intermediates || keptKeys.has(key)) continue;
      const ids = footageIds(key, byKey);
      // Not known whose it is, or a finished video's (a review's, a post's): never taken.
      if (ids.size === 0 || [...ids].some((id) => id.startsWith("review:") || id.startsWith("posts:"))) continue;
      const copy = input.archivedCopies?.get(key);
      if (copy && age >= SHARED_ORIGINAL_MS && ids.size === 1 && ids.has(copy.source) && !owners.has(copy.source)) {
        const rows = byKey.get(key) ?? [];
        const row = rows[0];
        if (rows.length === 1 && row?.id && row.source === copy.source && row.originalKey === key && row.originalReady && !row.proxyReady
          && row.size === copy.size && object.size === copy.size && now - row.updatedAt >= SHARED_ORIGINAL_MS) {
          targets.push({ class: "footage", ...object, backing: row, scriptIds: copy.scriptIds });
          registry.push({ field: "originalReady", key, ids: [row.id] });
        }
        continue;
      }
      if ([...ids].some((id) => named.has(id))) {
        const eligible = intermediate(key, ids);
        if (eligible) {
          targets.push({ class: "intermediates", key, size: object.size, at: object.at, ...eligible });
          const row = byKey.get(key)?.[0];
          if (row?.id && row.proxyKey === key) registry.push({ key, field: "proxyReady", ids: [row.id] });
        }
        continue;
      }
      if (age < GRACE[one]) continue;
      const rows = byKey.get(key) ?? [];
      if (rows.some((row) => now - row.updatedAt < GRACE[one])) continue;
      take(one, object);
      const naming = (field: "originalKey" | "proxyKey") => rows.flatMap((row) => (row[field] === key && row.id !== undefined ? [row.id] : []));
      if (rows.some((row) => row.originalKey === key)) registry.push({ key, field: "originalReady", ids: naming("originalKey") });
      if (rows.some((row) => row.proxyKey === key)) registry.push({ key, field: "proxyReady", ids: naming("proxyKey") });
      continue;
    }
    if (key.startsWith("edit/exports/")) {
      if (unread.length > 0 || exportKeys.has(key) || keptKeys.has(key)) continue;
      // Only the exact layout emitted by playback.rs. A cache miss renders
      // the picture again. Export archives and shared videos use other paths.
      const playback = /^edit\/exports\/playback\/([A-Za-z0-9_-]+)\/[a-f0-9]{16}\.mp4$/.exec(key);
      if (playback && input.idle?.has(playback[1]!) && age >= GRACE.intermediates) {
        targets.push({ class: "intermediates", ...object, owners: [playback[1]!] });
        continue;
      }
      const effect = EFFECT.exec(key);
      if (effect !== null) {
        const group = `${effect[1]}\n${effect[2]}`;
        effects.set(group, [...(effects.get(group) ?? []), object]);
        continue;
      }
      const archive = ARCHIVE.exec(key);
      // Smooth playback's renders and cloud exports' results are neither a project's archive.
      if (archive !== null && archive[1] !== "playback" && archive[1] !== "results") archives.set(archive[1]!, [...(archives.get(archive[1]!) ?? []), object]);
      continue;
    }
    if (key.startsWith("edit/reviews/")) {
      if (key.startsWith("edit/reviews/tmp/")) {
        if (age >= 2 * DAY) take("reviews", object);
        continue;
      }
      const folder = REVIEW_FOLDER.exec(key)?.[1];
      const fullFor = fullOf.get(key);
      if (fullFor !== undefined) {
        // Named by no other staying version (a replace in place keeps one folder): only then is it this one's alone.
        const elsewhere = input.versions.some((other) => other.id !== fullFor.id && !retiring(other) && other.keys.includes(key));
        if (!elsewhere && age >= GRACE.full) {
          take("full", object);
          unfull.push({ id: fullFor.id, reviewId: fullFor.reviewId, projectId: fullFor.sourceId!, key, meta: fullFor.meta!, next: withoutFull(fullFor.meta!) });
        }
        continue;
      }
      if (keptKeys.has(key)) continue;
      const of = goneKeys.get(key) ?? (folder === undefined || keptFolders.has(folder) ? undefined : goneFolders.get(folder));
      if (of !== undefined) {
        if (age < GRACE.versions) continue;
        take("versions", object);
        for (const id of new Set(of)) retire.get(id)!.keys.push(key);
        continue;
      }
      if (folder !== undefined && !keptFolders.has(folder) && age >= GRACE.reviews) take("reviews", object);
      continue;
    }
    if (BODY.test(key) && !input.stored.has(key) && age >= GRACE.bodies) take("bodies", object);
  }
  const newestFirst = (a: Obj, b: Obj) => b.at - a.at || (a.key < b.key ? 1 : -1);
  for (const [group, renders] of effects) {
    const project = group.split("\n")[0]!;
    const live = input.projects.has(project);
    if (live && !input.idle?.has(project)) continue;
    // A live project keeps its newest unnamed render (the undo of the last swap); a deleted project's all go.
    for (const render of renders.sort(newestFirst).slice(live ? 1 : 0)) {
      if (now - render.at >= GRACE.effects) targets.push({ class: "effects", ...render, ...(live ? { owners: [project] } : {}) });
    }
  }
  for (const [project, files] of archives) {
    files.sort(newestFirst);
    if (!input.projects.has(project)) {
      for (const file of files) if (now - file.at >= DELETED_EXPORTS_MS) take("exports", file);
      continue;
    }
    // Superseded once the newest is a week old (cache_cleanup.ts `cleanSupersededCloudExports`).
    if (now - files[0]!.at < GRACE.exports) continue;
    for (const file of files.slice(1)) take("exports", file);
  }
  const classes = Object.fromEntries(CLASSES.map((one) => [one, report(one, targets.filter((target) => target.class === one), now)])) as Record<SweepClass, ClassReport>;
  return { at: now, targets, registry, retire: [...retire.values()], unfull, classes, held };
}

/** A version's meta (Convex-JSON text) with its `fullKey` null, as Edit's `setMeta` would leave it. */
function withoutFull(meta: string): string {
  const value = safeJson(meta);
  return stringify(value !== null && typeof value === "object" && !Array.isArray(value) ? { ...(value as Record<string, unknown>), fullKey: null } : value);
}

function report(one: SweepClass, planned: Planned[], now: number): ClassReport {
  const bytes = planned.reduce((sum, target) => sum + target.size, 0);
  const ages = planned.map((target) => (now - target.at) / DAY);
  return {
    objects: planned.length,
    bytes,
    perMonth: Math.round((bytes / 1e9) * PER_GB_MONTH * 100) / 100,
    newestDays: ages.length === 0 ? null : Math.floor(Math.min(...ages)),
    oldestDays: ages.length === 0 ? null : Math.floor(Math.max(...ages)),
    deletes: deletes(one, now),
    biggest: [...planned].sort((a, b) => b.size - a.size).slice(0, 5).map((target) => ({ key: target.key, bytes: target.size })),
  };
}

/** Whether a class deletes now: its switch on, and replaced bodies only once the way back is retired. */
export function deletes(one: SweepClass, now: number): boolean {
  return SWEEP_ON[one] && (one !== "bodies" || now >= WAY_BACK_RETIRED);
}

/** The plan in a line a class, for the log: "footage: 3,592 objects, 27.9 GB ($0.42/mo), 30–51 days old (dry run)". */
export function planLines(swept: SweepPlan): string[] {
  return [
    ...CLASSES.map((one) => {
      const it = swept.classes[one];
      return `${one}: ${it.objects.toLocaleString("en-US")} objects, ${(it.bytes / 1e9).toFixed(1)} GB ($${it.perMonth.toFixed(2)}/mo)${it.objects > 0 ? `, ${it.newestDays}–${it.oldestDays} days old` : ""} (${it.deletes ? "queued for deleting" : "dry run"})`;
    }),
    ...(swept.retire.length > 0 ? [`versions: ${swept.retire.length} review versions retired with them (${swept.classes.versions.deletes ? "queued" : "dry run"})`] : []),
    ...(swept.unfull.length > 0 ? [`full: ${swept.unfull.length} review versions lose their Download (${swept.classes.full.deletes ? "queued" : "dry run"})`] : []),
    ...swept.held,
  ];
}

// ---------------------------------------------------------------------------
// Gathering what the plan reads, from wherever it's run: the relay (D1 and R2 bound) or a terminal (wrangler and S3).

/** Where the sweep reads from. */
export interface SweepSource {
  /** Every object under `edit/`. */
  objects(): Promise<Obj[]>;
  /** A read-only SELECT's rows. */
  rows(sql: string): Promise<Record<string, unknown>[]>;
  /** An object's text, or null when it isn't there. */
  text(key: string): Promise<string | null>;
  canRestore?: FileStore["canRestore"];
}

/**
 * Every project with its body's key and what tells it's done, read as the footage sweep reads them (footage.ts
 * `clear`): its Later mark's and its lease's first rows.
 */
const PROJECTS = `SELECT "projectId", "footageCleared", "updatedAt", "openedAt", ${activityColumns("edit")},
  (SELECT "key" FROM "_storage" WHERE "_storage"."_id" = "editProjects"."body") AS "bodyKey",
  (SELECT CASE WHEN "done" = 1 THEN "at" END FROM "editLater" WHERE "key" = 'edit:' || "editProjects"."projectId" ORDER BY "_creationTime", rowid LIMIT 1) AS "doneAt",
  (SELECT "until" FROM "editLocks" WHERE "editLocks"."projectId" = "editProjects"."projectId" ORDER BY "_creationTime", rowid LIMIT 1) AS "lockedUntil"
FROM "editProjects"`;

/** Bodies and scripts' shared files read at once. */
const AT_ONCE = 6;

async function eachAtOnce<T>(items: T[], work: (item: T) => Promise<void>): Promise<void> {
  let next = 0;
  await Promise.all(Array.from({ length: Math.min(AT_ONCE, items.length) }, async () => {
    for (let at = next++; at < items.length; at = next++) await work(items[at]!);
  }));
}

/** Keep a single page of raw D1 rows at a time. A failed or incomplete scan
 * must never make referenced footage look unused. */
async function* pages(source: SweepSource, limit: number, query: (after: number) => string) {
  let after = -1;
  for (;;) {
    const page = await source.rows(`${query(after)} LIMIT ${limit}`);
    yield page;
    if (page.length < limit) return;
    const next = Number(page[page.length - 1]!.cursor);
    if (!Number.isSafeInteger(next) || next <= after) throw new Error("Storage scan did not advance.");
    after = next;
  }
}

async function readRegistry(source: SweepSource): Promise<RegistryRow[]> {
  const out: RegistryRow[] = [];
  const query = (after: number) => `SELECT rowid AS "cursor", "_id", "source", "originalKey", "proxyKey",
    "originalReady", "proxyReady", "size", "updatedAt" FROM "editMedia" WHERE rowid > ${after} ORDER BY rowid`;
  for await (const page of pages(source, 1500, query)) {
    for (const row of page) out.push({
      id: String(row._id), source: String(row.source), originalKey: String(row.originalKey),
      proxyKey: typeof row.proxyKey === "string" ? row.proxyKey : null, originalReady: row.originalReady === 1,
      proxyReady: row.proxyReady === 1, size: Number(row.size), updatedAt: Number(row.updatedAt),
    });
  }
  return out;
}

/** A script review can contain a whole script. Keep all referenced keys,
 * and only retain the raw document if the cleanup might need to rewrite it. */
async function readVersions(source: SweepSource): Promise<LiveVersion[]> {
  const out: LiveVersion[] = [];
  const query = (after: number) => `SELECT v.rowid AS "cursor", v."_id", v."reviewId", v."n", v."key", v."posterKey", v."meta", r."app", r."sourceId"
    FROM "reviewVersions" AS v LEFT JOIN "reviews" AS r ON r."_id" = v."reviewId"
    WHERE v."deletedAt" IS NULL AND v.rowid > ${after} ORDER BY v.rowid`;
  for await (const page of pages(source, 25, query)) {
    for (const version of page) {
      const meta = typeof version.meta === "string" ? safeJson(version.meta) : version.meta;
      const fullKey = meta !== null && typeof meta === "object" ? (meta as { fullKey?: unknown }).fullKey : null;
      out.push({
        id: String(version._id),
        reviewId: String(version.reviewId),
        n: Number(version.n),
        app: typeof version.app === "string" ? version.app : null,
        sourceId: typeof version.sourceId === "string" ? version.sourceId : null,
        keys: [version.key, version.posterKey, ...metaKeyValues(meta)].filter((key): key is string => typeof key === "string"),
        fullKey: typeof fullKey === "string" ? fullKey : null,
        meta: typeof fullKey === "string" && version.app === "edit" && typeof version.meta === "string" ? version.meta : null,
      });
    }
  }
  return out;
}

/** The plan's input, read from `source` (each body read and let go: only what it names is kept). */
export async function gather(source: SweepSource, now: number): Promise<SweepInput> {
  // Parse the large timelines before loading the object list, registry and
  // review metadata. Only the references survive into the rest of the scan.
  const projectRows = await source.rows(PROJECTS);
  const projects = new Map<string, ProjectRefs | null>();
  await eachAtOnce(projectRows, async (row) => {
    const key = typeof row.bodyKey === "string" ? row.bodyKey : null;
    const text = key === null ? null : await source.text(key).catch(() => null);
    const body = text === null ? null : safeJson(text) as { media?: Record<string, unknown>[] } | null;
    projects.set(String(row.projectId), text !== null && Array.isArray(body?.media) ? projectRefs(text, row.footageCleared ?? null, body) : null);
  });
  const [objects, storage, registry, versions, scripts] = await Promise.all([
    source.objects(),
    source.rows('SELECT "key" FROM "_storage"'),
    readRegistry(source),
    readVersions(source),
    source.rows(`SELECT *, ${activityColumns("script")},
      (SELECT max("until") FROM "editLocks" WHERE "projectId" = '${SCRIPT_LOCK_PREFIX}' || "${SCRIPTS_TABLE}"."scriptId") AS "lockedUntil",
      (SELECT max("at") FROM "editLater" WHERE "key" = 'script:' || "${SCRIPTS_TABLE}"."scriptId") AS "laterAt"
      FROM "${SCRIPTS_TABLE}" WHERE "deletedAt" IS NULL`),
  ]);
  const others = new Set<string>();
  const hold = (text: string) => {
    for (const id of namedIn(text)) others.add(id);
  };
  for (const table of ["ideas", "thumbnails", "thumbnailAssets"]) for (const row of await source.rows(`SELECT * FROM "${table}" WHERE "deletedAt" IS NULL`)) hold(JSON.stringify(row));
  for (const row of await source.rows('SELECT * FROM "editNotes"')) hold(JSON.stringify(row));
  const library = (after: number) => `SELECT rowid AS "cursor", "files", "source", "text" FROM "editLibraryVersions" WHERE rowid > ${after} ORDER BY rowid`;
  for await (const page of pages(source, 1000, library)) for (const row of page) hold(JSON.stringify(row));
  const blocked = new Set(others);
  const copies = new Map<string, { source: string; key: string; size: number; scriptIds: string[]; saved: number }>();
  let unreadShared = 0;
  const parse = (value: unknown) => typeof value === "string" ? safeJson(value) : value;
  await eachAtOnce(scripts, async (script) => {
    const refs = namedIn(JSON.stringify(script));
    const files = parse(script.files) as { name?: unknown; key?: unknown }[];
    if (!Array.isArray(files)) { unreadShared++; return; }
    const names = new Map<string, string>();
    for (const file of files.filter((f) => f?.name === "edit-shared.json")) {
      const text = typeof file.key === "string" ? await source.text(file.key).catch(() => null) : null;
      const entries = text === null ? null : safeJson(text);
      if (text === null || !Array.isArray(entries)) { unreadShared++; return; }
      for (const id of namedIn(text)) refs.add(id);
      for (const entry of entries) {
        if (typeof entry?.source !== "string" || typeof entry.key !== "string") { unreadShared++; return; }
        names.set(entry.source, names.has(entry.source) ? "" : entry.key);
      }
    }
    const manifest = files.find((f) => f?.name === "drive/manifest.json")?.key;
    const summary = parse(script.summary) as Record<string, unknown> | null;
    const last = Math.max(Number(script.activityAt ?? Math.max(Number(script.updatedAt), Number(script.legacySeenAt ?? 0))), Number(script.laterAt ?? 0), Number(script.reviewAt ?? 0));
    const sizes = new Map<string, number>();
    if (source.canRestore && parse(script.archived) && !parse(script.restore) && summary?.sourceKind === "drive"
      && summary.status === "ready" && Number(summary.durationMs) > 0 && typeof manifest === "string"
      && Number(script.lockedUntil ?? 0) <= now && !script.openNotes && now - last >= SHARED_ORIGINAL_MS) {
      const data = parse(await source.text(manifest).catch(() => null)) as { recordings?: unknown[] } | null;
      if (Array.isArray(data?.recordings)) for (const recording of data.recordings) {
        const { id, size } = (recording ?? {}) as { id?: string; size?: number };
        if (typeof id === "string" && typeof size === "number" && size > 0) sizes.set("drive:" + id, size);
      }
    }
    for (const ref of refs) {
      others.add(ref);
      const key = names.get(ref);
      const size = sizes.get(ref);
      if (!size || !key || !/^drive:[a-zA-Z0-9_-]{10,200}$/.test(ref)
        || !key.startsWith("edit/originals/drive/" + ref.slice(6) + "/") || key.split("/").length !== 5) {
        blocked.add(ref);
        continue;
      }
      const copy = copies.get(ref) ?? { source: ref, key, size, saved: Number(script.updatedAt), scriptIds: [] };
      if (copy.size !== size || copy.key !== key) blocked.add(ref);
      copy.scriptIds.push(String(script.scriptId));
      copy.saved = Math.min(copy.saved, Number(script.updatedAt));
      copies.set(ref, copy);
    }
  });
  if (unreadShared > 0) projects.set(`(${unreadShared} script shared files unread)`, null);
  const archivedCopies: SweepInput["archivedCopies"] = new Map();
  if (copies.size && unreadShared === 0 && source.canRestore) {
    const candidates = new Map([...copies.values()].filter((copy) => !blocked.has(copy.source)).map((copy) => [copy.key, copy]));
    await eachAtOnce(rotated(objects.filter((o) => candidates.has(o.key)), (o) => candidates.get(o.key)!.source, now), async (object) => {
      const copy = candidates.get(object.key)!;
      if (object.size === copy.size && now - object.at >= SHARED_ORIGINAL_MS
        && await source.canRestore!(copy.source, copy.size, Math.min(copy.saved, object.at)).catch(() => false)) {
        archivedCopies.set(object.key, copy);
      }
    });
  }
  const num = (value: unknown) => (typeof value === "number" ? value : null);
  const settled = new Set<string>();
  const idle = new Set<string>();
  for (const row of projectRows) {
    const activity = { ...activityOf(row), updatedAt: Number(row.updatedAt), openedAt: num(row.openedAt), doneAt: num(row.doneAt), lockedUntil: num(row.lockedUntil) };
    if (doneFor(REVIEWS_DONE_DAYS, activity, now)) settled.add(String(row.projectId));
    if (!activity.openNotes && (activity.lockedUntil ?? 0) <= now && now - lastActive(activity) >= GRACE.intermediates) idle.add(String(row.projectId));
  }
  return {
    now,
    objects,
    projects,
    idle,
    others,
    archivedCopies,
    registry,
    versions,
    settled,
    stored: new Set(storage.map((row) => String(row.key))),
  };
}

/** Every string under a key-like name (`…key`, any case) in a review version's meta, at any depth (review-store.ts `keyValues`, wider). */
function metaKeyValues(meta: unknown): string[] {
  if (Array.isArray(meta)) return meta.flatMap(metaKeyValues);
  if (meta === null || typeof meta !== "object") return [];
  return Object.entries(meta).flatMap(([name, value]) => (/key$/i.test(name) && typeof value === "string" ? [value] : metaKeyValues(value)));
}
