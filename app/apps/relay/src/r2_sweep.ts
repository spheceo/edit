// Edit's R2 kept to what a record still uses (Dec 6, Sphe: "we need to clean up local but also r2 so the bill goes
// down"). The bucket is Repack's too: only `edit/` is ever looked at. Audited that day (read only, prod D1 and the
// project bodies against a listing): `edit/` held 1,831 GB in 91,571 objects, about $27.50 a month at R2's
// $0.015/GB-month: originals 890 GB, reviews 497, exports 164, proxies 111, excerpts 80, pieces 58, sound 17, the rest
// under 15. Most of it is used (live projects, projects done less than 30 days ago, Script mode's recordings) and goes
// by the rules that already run: the footage sweep (db/ports/footage.ts: a project Done and untouched 30 days), the
// upload sweep (db/bodies.ts `sweepBodies`), the Macs' own deletes (effect_cloud.ts, cache_cleanup.ts
// `cleanSupersededCloudExports`) and a review's approval. What nothing ever took is what this sweep is for, a class at a
// time, each with its own switch (`SWEEP_ON`, all off: a dry run that only says what it would delete, until Sphe has
// read one and turns a class on):
//
// - footage: an original, proxy, excerpt, pieced proxy or sound copy no record names (no project body, live Writer
//   script, idea, thumbnail, note or library version names its source or its key), written 30 days ago or more, with
//   no registry row naming it written in that time: a deleted project's footage, a deleted script's recordings, a
//   render no project uses. A cleaned copy (`… (cleaned <stamp>).<ext>`, edit-clean's render) a week after it was
//   written, as the Mac lets one go two hours after a later clean replaced it. A project whose footage the footage
//   sweep cleared no longer names what was cleared (its `footageCleared`), so what that sweep leaves behind of it (its
//   sound copies, an H.265 master's kept source) goes too; everything else such a project names stays (its own
//   renders, sounds and pictures can't be fetched again). Registry rows naming a key that goes are marked not ready in
//   the same batch, as the footage sweep does, so an import uploads it again.
// - cleaned: edit-clean's renders as above, counted apart (they're most of what's unnamed: 68 GB on Dec 6).
// - effects: an effect's render (`edit/exports/<project>/effect-<name>-<key>.mp4`) its project's body doesn't name, a
//   week old, beyond the newest such one of that effect (kept as the undo, effect_cloud.ts `KEPT`): renders made on
//   another computer (the farm's) never reached the Mac's list that deletes the rest. A deleted project's go too.
// - reviews: files under `edit/reviews/<project>/<folder>/` in a folder no live version of any review names (its
//   video, poster or a meta key), a week old: a share that failed before its version was written, a deleted review's.
//   Every live version stays, older ones included: a review link still plays them (a review's approval already deletes
//   the others').
// - exports: a project's export archives (`edit/exports/<project>/<file>`) but its newest, once that newest is a week
//   old (the Mac's own rule, `cleanSupersededCloudExports`, kept from every Mac whatever exported it); never one its
//   body names. A deleted project's archives a month after they were written.
// - bodies: a project body's bytes no `_storage` row keeps (`edit/projects/uploads/<id>`: a body a commit replaced, a
//   deleted project's), a day old, and only from Dec 20 (`WAY_BACK_RETIRED`): until the way back to Convex is retired
//   it needs every body (D1_REWRITE.md). Before then it's always a dry run, switch or not.
//
// Never anything outside `edit/`, a key a live record names, nor a folder of review files a live version names. The
// paid analysis (`edit/analysis/`, 1.7 GB, $0.03 a month on Dec 6) is never swept: it costs far more to make again than
// to keep, and the Macs let their copies of an unused media's folder go only because R2 keeps it (cache_cleanup.ts).
//
// Deleting goes through the cleanup queue (db/ports/cleanup.ts, kind `edit-sweep:<class>`): the relay's consumer
// (cloud.ts `emptyCleanups`) deletes a due row's object, and for this sweep's rows first asks R2 when it was written:
// one written in the last week (uploaded again since it was planned: keys are content's, so a re-import writes the same
// key) is settled without being deleted. The relay runs it once a day (index.ts `R2_SWEEP`), on D1 only and never
// while frozen; `scripts/r2-sweep.ts` runs the same plan, read only, against prod from a terminal.

import { identities as namedIn } from "./db/ports/footage-plan";

/** Each class's switch: off, it's a dry run (the plan logged, nothing queued). On Dec 6 after the dry run against prod (footage 36.7 GB, effects 8.0, reviews 7.0, exports 1.7; Sphe: "do what you think is best"): all but bodies, which waits for Dec 20 whatever its switch. */
export const SWEEP_ON: Record<SweepClass, boolean> = { footage: true, cleaned: true, effects: true, reviews: true, exports: true, bodies: false };

export type SweepClass = "footage" | "cleaned" | "effects" | "reviews" | "exports" | "bodies";
export const CLASSES: readonly SweepClass[] = ["footage", "cleaned", "effects", "reviews", "exports", "bodies"];

/** The day the way back to Convex is retired (D1_REWRITE.md): replaced bodies stay on R2 until then. */
export const WAY_BACK_RETIRED = Date.UTC(2026, 11, 20);

const DAY = 86_400_000;

/** How old an object is before its class may take it. */
export const GRACE: Record<SweepClass, number> = { footage: 30 * DAY, cleaned: 7 * DAY, effects: 7 * DAY, reviews: 7 * DAY, exports: 7 * DAY, bodies: DAY };
/** A deleted project's export archives, from when they were written. */
export const DELETED_EXPORTS_MS = 30 * DAY;
/** The cleanup consumer never deletes a sweep's target written this lately (it was uploaded again after the plan). */
export const FRESH_MS = 7 * DAY;
/** The cleanup queue's kind for a class's targets. */
export const kindOf = (one: SweepClass): string => `edit-sweep:${one}`;
export const isSweepKind = (kind: unknown): boolean => typeof kind === "string" && kind.startsWith("edit-sweep:");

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
}

/** A body's text with its URL escapes undone (a preview's address names its key as `key=edit%2Fexports%2F…`). */
const unescaped = (text: string) => text.replace(/%([0-9A-Fa-f]{2})/g, (_, hex: string) => String.fromCharCode(parseInt(hex, 16)));

const EXPORT_KEY = /edit\/exports\/[^"\\\n?&]+/g;

/**
 * What project `text` (its body) names. A project the footage sweep cleared (`cleared`: its row's `footageCleared`)
 * no longer names what was cleared: it fetches that from its sources again when it's brought back.
 */
export function projectRefs(text: string, cleared: unknown = null): ProjectRefs {
  const ids = namedIn(text);
  const gone = clearedIds(cleared);
  for (const id of gone) ids.delete(id);
  const exports = new Set<string>();
  for (const [key] of unescaped(text).matchAll(EXPORT_KEY)) exports.add(key);
  for (const [key] of text.matchAll(EXPORT_KEY)) exports.add(key);
  return { ids, exports };
}

/** The sources a footage sweep's `footageCleared` says went (its media's keys and sources, and its targets). */
function clearedIds(cleared: unknown): Set<string> {
  if (cleared === null || cleared === undefined) return new Set();
  const value = typeof cleared === "string" ? safeJson(cleared) : cleared;
  if (value === null || typeof value !== "object") return new Set();
  const { media, targets } = value as { media?: { key?: unknown; source?: { id?: unknown } }[]; targets?: unknown[] };
  const named: string[] = [];
  for (const one of Array.isArray(media) ? media : []) {
    if (typeof one?.key === "string") named.push(one.key);
    if (typeof one?.source?.id === "string") named.push(one.source.id);
  }
  for (const one of Array.isArray(targets) ? targets : []) if (typeof one === "string") named.push(one);
  return namedIn(named.join("\n"));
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
  source: string;
  originalKey: string;
  proxyKey: string | null;
  updatedAt: number;
}

export interface SweepInput {
  now: number;
  /** Everything under `edit/`. */
  objects: Obj[];
  /** Every project in the cloud, by id: what its body names (null: its body couldn't be read, so it may name anything). */
  projects: Map<string, ProjectRefs | null>;
  /** What live Writer scripts (their rows and `edit-shared.json`), ideas, thumbnails, notes and library versions name. */
  others: Set<string>;
  registry: RegistryRow[];
  /** Every key a live review version names (its video, its poster, its meta's keys). */
  reviewKeys: Set<string>;
  /** Every key a `_storage` row keeps (a project body in use, an upload a commit may still attach). */
  stored: Set<string>;
}

export interface Planned {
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
  registry: { key: string; field: "originalReady" | "proxyReady" }[];
  classes: Record<SweepClass, ClassReport>;
  /** Why nothing of a class was planned, when that's the case (a body unread: footage can't be known unused). */
  held: string[];
}

const FOOTAGE = ["edit/originals/", "edit/excerpts/", "edit/proxies/", "edit/pieces/", "edit/sound/"];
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
  for (const refs of input.projects.values()) {
    for (const id of refs?.ids ?? []) named.add(id);
    for (const key of refs?.exports ?? []) exportKeys.add(key);
  }
  const byKey = new Map<string, RegistryRow[]>();
  for (const row of input.registry) {
    for (const key of [row.originalKey, row.proxyKey]) if (key) byKey.set(key, [...(byKey.get(key) ?? []), row]);
  }
  const reviewFolders = new Set<string>();
  for (const key of input.reviewKeys) {
    const folder = REVIEW_FOLDER.exec(key)?.[1];
    if (folder !== undefined) reviewFolders.add(folder);
  }
  // Each effect's renders and each project's archives, newest first: the newest unnamed render (the undo) and the newest archive stay.
  const effects = new Map<string, Obj[]>();
  const archives = new Map<string, Obj[]>();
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
      if (age < GRACE[one]) continue;
      const ids = footageIds(key, byKey);
      // Not known whose it is, or a finished video's (a review's, a post's): never taken.
      if (ids.size === 0 || [...ids].some((id) => id.startsWith("review:") || id.startsWith("posts:"))) continue;
      if ([...ids].some((id) => named.has(id))) continue;
      const rows = byKey.get(key) ?? [];
      if (rows.some((row) => now - row.updatedAt < GRACE[one])) continue;
      take(one, object);
      if (rows.some((row) => row.originalKey === key)) registry.push({ key, field: "originalReady" });
      if (rows.some((row) => row.proxyKey === key)) registry.push({ key, field: "proxyReady" });
      continue;
    }
    if (key.startsWith("edit/exports/")) {
      if (unread.length > 0 || exportKeys.has(key)) continue;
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
      if (folder !== undefined && !reviewFolders.has(folder) && !input.reviewKeys.has(key) && age >= GRACE.reviews) take("reviews", object);
      continue;
    }
    if (BODY.test(key) && !input.stored.has(key) && age >= GRACE.bodies) take("bodies", object);
  }
  const newestFirst = (a: Obj, b: Obj) => b.at - a.at || (a.key < b.key ? 1 : -1);
  for (const [group, renders] of effects) {
    const project = group.split("\n")[0]!;
    const live = input.projects.has(project);
    // A live project keeps its newest unnamed render (the undo of the last swap); a deleted project's all go.
    for (const render of renders.sort(newestFirst).slice(live ? 1 : 0)) if (now - render.at >= GRACE.effects) take("effects", render);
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
  return { at: now, targets, registry, classes, held };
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
}

/** Bodies and scripts' shared files read at once. */
const AT_ONCE = 6;

async function eachAtOnce<T>(items: T[], work: (item: T) => Promise<void>): Promise<void> {
  let next = 0;
  await Promise.all(Array.from({ length: Math.min(AT_ONCE, items.length) }, async () => {
    for (let at = next++; at < items.length; at = next++) await work(items[at]!);
  }));
}

/** The plan's input, read from `source` (each body read and let go: only what it names is kept). */
export async function gather(source: SweepSource, now: number): Promise<SweepInput> {
  const [objects, projectRows, storage, media, versions, scripts] = await Promise.all([
    source.objects(),
    source.rows('SELECT "projectId", "footageCleared", (SELECT "key" FROM "_storage" WHERE "_storage"."_id" = "editProjects"."body") AS "bodyKey" FROM "editProjects"'),
    source.rows('SELECT "key" FROM "_storage"'),
    source.rows('SELECT "source", "originalKey", "proxyKey", "updatedAt" FROM "editMedia"'),
    source.rows('SELECT "key", "posterKey", "meta" FROM "reviewVersions" WHERE "deletedAt" IS NULL'),
    source.rows('SELECT * FROM "writerScripts" WHERE "deletedAt" IS NULL'),
  ]);
  const others = new Set<string>();
  const hold = (text: string) => {
    for (const id of namedIn(text)) others.add(id);
  };
  for (const table of ["ideas", "thumbnails", "thumbnailAssets"]) for (const row of await source.rows(`SELECT * FROM "${table}" WHERE "deletedAt" IS NULL`)) hold(JSON.stringify(row));
  for (const row of await source.rows('SELECT * FROM "editNotes"')) hold(JSON.stringify(row));
  for (const row of await source.rows('SELECT "files", "source", "text" FROM "editLibraryVersions"')) hold(JSON.stringify(row));
  const shared: string[] = [];
  for (const script of scripts) {
    hold(JSON.stringify(script));
    const files = typeof script.files === "string" ? safeJson(script.files) : script.files;
    for (const file of Array.isArray(files) ? (files as { name?: unknown; key?: unknown }[]) : []) if (file?.name === "edit-shared.json" && typeof file.key === "string") shared.push(file.key);
  }
  // A live script's shared file that can't be read: what it names isn't known, so this run plans nothing of footage.
  let unreadShared = 0;
  await eachAtOnce(shared, async (key) => {
    const text = await source.text(key).catch(() => null);
    if (text === null) unreadShared += 1;
    else hold(text.slice(0, 2_000_000));
  });
  const projects = new Map<string, ProjectRefs | null>();
  await eachAtOnce(projectRows, async (row) => {
    const key = typeof row.bodyKey === "string" ? row.bodyKey : null;
    const text = key === null ? null : await source.text(key).catch(() => null);
    projects.set(String(row.projectId), text === null ? null : projectRefs(text, row.footageCleared ?? null));
  });
  if (unreadShared > 0) projects.set(`(${unreadShared} Writer shared files unread)`, null);
  const reviewKeys = new Set<string>();
  for (const version of versions) {
    for (const key of [version.key, version.posterKey]) if (typeof key === "string") reviewKeys.add(key);
    for (const key of metaKeyValues(typeof version.meta === "string" ? safeJson(version.meta) : version.meta)) reviewKeys.add(key);
  }
  return {
    now,
    objects,
    projects,
    others,
    registry: media.map((row) => ({ source: String(row.source), originalKey: String(row.originalKey), proxyKey: typeof row.proxyKey === "string" ? row.proxyKey : null, updatedAt: Number(row.updatedAt) })),
    reviewKeys,
    stored: new Set(storage.map((row) => String(row.key))),
  };
}

/** Every string under a key-like name (`…key`, any case) in a review version's meta, at any depth (review-store.ts `keyValues`, wider). */
function metaKeyValues(meta: unknown): string[] {
  if (Array.isArray(meta)) return meta.flatMap(metaKeyValues);
  if (meta === null || typeof meta !== "object") return [];
  return Object.entries(meta).flatMap(([name, value]) => (/key$/i.test(name) && typeof value === "string" ? [value] : metaKeyValues(value)));
}
