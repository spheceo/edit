/**
 * When each piece of footage on R2 was last read, by any machine (Sphe, Nov 30), and what a sweep would delete once
 * nobody has read it in 14 days. Whether to delete R2 originals after two weeks idle isn't decided: this only keeps
 * the reads and REPORTS (`idleFootage`); nothing here deletes. (The project-level sweep, Done and untouched 30 days,
 * is mamagi's footage.ts and still a dry run too.)
 *
 * A read is a GET handed out for a footage key (`/v1/cloud/r2/url`, cloud.ts) or a range of a proxy read through the
 * edge (`/v1/media/…`, media.ts): every machine's footage comes down one of those two ways. Each copy of the relay
 * notes a key at most once an hour (`NOTE_EVERY_MS`), after its answer (`waitUntil`), in the BUDGET Durable Object's
 * "footage-used" instance, which keeps `used:<key>` → the latest read (ms) and `since`, when it started counting: a
 * key never seen read counts as read then, so nothing looks idle until 14 days of reads have been kept. HEADs (the
 * cleaners asking whether R2 holds a file) aren't reads.
 *
 * Once a day (index.ts, with the footage sweep) and on an admin's ask (`/v1/cloud/r2/idle`, `edit footage idle`), the
 * footage under `FOOTAGE_PREFIXES` is listed and each object compared with its last read; the report (count, bytes,
 * by prefix, the biggest) is kept in the same instance and logged.
 */
import { r2Fetch, type R2 } from "./cloud";

/** Footage on R2: what a sweep could ever delete (a project's exports, reviews and analysis never are). */
export const FOOTAGE_PREFIXES = ["edit/originals/", "edit/proxies/", "edit/excerpts/", "edit/pieces/"] as const;
/** Unread this long: what the report counts (Sphe's two weeks). */
export const IDLE_DAYS = 14;
/** Each copy of the relay notes a key's read at most this often. */
export const NOTE_EVERY_MS = 3_600_000;
const DAY_MS = 86_400_000;

export const isFootage = (key: string): boolean => FOOTAGE_PREFIXES.some((prefix) => key.startsWith(prefix)) && !key.includes("..");

/** The Durable Object's handle, as index.ts's Env has it. */
export interface UseEnv {
  BUDGET?: { idFromName(name: string): unknown; get(id: unknown): { fetch(request: Request): Promise<Response> } };
}

const instance = (env: UseEnv) => env.BUDGET?.get(env.BUDGET.idFromName("footage-used")) ?? null;

/** Keys this copy of the relay noted, and when. */
const noted = new Map<string, number>();

/** Whether `key`'s read is to be noted now (footage, and not noted here within the hour); notes that it was. */
export function dueNote(key: string, now = Date.now()): boolean {
  if (!isFootage(key)) return false;
  const last = noted.get(key);
  if (last !== undefined && now - last < NOTE_EVERY_MS) return false;
  if (noted.size > 20_000) noted.clear();
  noted.set(key, now);
  return true;
}

/** Notes a read of `key` (when due): never fails the read it follows. */
export async function noteRead(env: UseEnv, key: string, now = Date.now()): Promise<void> {
  const used = instance(env);
  if (used === null || !dueNote(key, now)) return;
  try {
    await used.fetch(new Request("https://budget/footage/used", { method: "POST", body: JSON.stringify({ keys: [key], at: now }) }));
  } catch (error) {
    noted.delete(key);
    console.error(`footage use: ${error instanceof Error ? error.message : String(error)}`);
  }
}

/** For tests: nothing noted. */
export function forgetNoted(): void {
  noted.clear();
}

// --- The Durable Object's side ---------------------------------------------------------------------------------

/** What the object's storage gives these routes. */
export interface UseStorage {
  get<T>(key: string): Promise<T | undefined>;
  put(key: string, value: unknown): Promise<void>;
  list<T>(options: { prefix: string; startAfter?: string; limit: number }): Promise<Map<string, T>>;
}

const LIST_PAGE = 1000;

/**
 * The "footage-used" instance's routes (index.ts TranscriptionBudget sends `/footage/*` here):
 *   POST /footage/used   {keys, at}           each key's last read kept (the later of the two)
 *   POST /footage/list   {after?}             a page of reads: {reads: [[key, at]…], next, since}
 *   POST /footage/report {set?}               the last report, or `set` kept as it
 */
export async function useRoute(request: Request, storage: UseStorage, now = Date.now()): Promise<Response> {
  const path = new URL(request.url).pathname;
  const body = (await request.json().catch(() => ({}))) as Record<string, unknown>;
  if (path === "/footage/used") {
    const at = typeof body.at === "number" && Number.isFinite(body.at) ? Math.min(body.at, now) : now;
    const keys = Array.isArray(body.keys) ? body.keys.filter((key): key is string => typeof key === "string" && key.length <= 1024 && isFootage(key)).slice(0, 100) : [];
    if ((await storage.get<number>("since")) === undefined) await storage.put("since", now);
    for (const key of keys) {
      const was = await storage.get<number>(`used:${key}`);
      if (was === undefined || was < at) await storage.put(`used:${key}`, at);
    }
    return Response.json({ ok: true, noted: keys.length });
  }
  if (path === "/footage/list") {
    const after = typeof body.after === "string" ? `used:${body.after}` : undefined;
    const page = await storage.list<number>({ prefix: "used:", ...(after === undefined ? {} : { startAfter: after }), limit: LIST_PAGE });
    const reads = [...page].map(([key, at]) => [key.slice("used:".length), at] as const);
    return Response.json({ reads, next: page.size === LIST_PAGE ? (reads[reads.length - 1]?.[0] ?? null) : null, since: (await storage.get<number>("since")) ?? null });
  }
  if (path === "/footage/report") {
    if (body.set !== undefined) await storage.put("report", body.set);
    return Response.json({ report: (await storage.get("report")) ?? null });
  }
  return Response.json({ error: "not found" }, { status: 404 });
}

// --- The report ------------------------------------------------------------------------------------------------

export interface IdleReport {
  at: number;
  idleDays: number;
  /** When reads started being kept (null: none kept yet, so nothing counts as idle). */
  trackingSince: number | null;
  /** Footage objects on R2, and those unread `idleDays`. */
  objects: number;
  count: number;
  bytes: number;
  byPrefix: Record<string, { count: number; bytes: number }>;
  /** The biggest unread objects, with their last read (null: never seen read since `trackingSince`). */
  biggest: { key: string; bytes: number; lastUsed: number | null }[];
}

/** Every footage read kept, and since when. */
async function allReads(env: UseEnv): Promise<{ reads: Map<string, number>; since: number | null }> {
  const used = instance(env);
  const reads = new Map<string, number>();
  if (used === null) return { reads, since: null };
  let since: number | null = null;
  for (let after: string | null | undefined = undefined, pages = 0; after !== null && pages < 500; pages++) {
    const answer = await used.fetch(new Request("https://budget/footage/list", { method: "POST", body: JSON.stringify(after === undefined ? {} : { after }) }));
    const page = (await answer.json()) as { reads: [string, number][]; next: string | null; since: number | null };
    for (const [key, at] of page.reads) reads.set(key, at);
    since = page.since;
    after = page.next;
  }
  return { reads, since };
}

/** A page of R2's listing under `prefix`. */
export type Lister = (prefix: string, cursor?: string) => Promise<{ objects: { key: string; size: number }[]; cursor?: string }>;

/** R2's own listing (the S3 API through `r2Fetch`). */
export function r2Lister(r2: R2): Lister {
  return async (prefix, cursor) => {
    const query: Record<string, string> = { "list-type": "2", prefix, "max-keys": "1000", ...(cursor === undefined ? {} : { "continuation-token": cursor }) };
    const text = await (await r2Fetch(r2, "GET", "", query)).text();
    const value = (item: string, tag: string) => new RegExp(`<${tag}>([\\s\\S]*?)</${tag}>`).exec(item)?.[1];
    const unescape = (raw: string) => raw.replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&quot;/g, '"').replace(/&apos;/g, "'").replace(/&amp;/g, "&");
    const objects = [...text.matchAll(/<Contents>([\s\S]*?)<\/Contents>/g)].map(([, item]) => ({ key: unescape(value(item!, "Key") ?? ""), size: Number(value(item!, "Size") ?? 0) }));
    const next = value(text, "IsTruncated") === "true" ? value(text, "NextContinuationToken") : undefined;
    return { objects, ...(next === undefined ? {} : { cursor: unescape(next) }) };
  };
}

/** What a sweep of footage unread `IDLE_DAYS` would delete, as of `now`. Only a report. */
export async function idleFootage(env: UseEnv, list: Lister, now = Date.now()): Promise<IdleReport> {
  const { reads, since } = await allReads(env);
  const cut = now - IDLE_DAYS * DAY_MS;
  const report: IdleReport = { at: now, idleDays: IDLE_DAYS, trackingSince: since, objects: 0, count: 0, bytes: 0, byPrefix: {}, biggest: [] };
  const idle: { key: string; bytes: number; lastUsed: number | null }[] = [];
  for (const prefix of FOOTAGE_PREFIXES) {
    const into = (report.byPrefix[prefix] = { count: 0, bytes: 0 });
    for (let cursor: string | undefined, pages = 0; pages < 400; pages++) {
      const page = await list(prefix, cursor);
      for (const object of page.objects) {
        report.objects += 1;
        const last = reads.get(object.key) ?? null;
        // Never seen read: as if read when counting began (none kept yet: not idle).
        if ((last ?? since ?? now) >= cut) continue;
        into.count += 1;
        into.bytes += object.size;
        idle.push({ key: object.key, bytes: object.size, lastUsed: last });
      }
      cursor = page.cursor;
      if (cursor === undefined) break;
    }
    report.count += into.count;
    report.bytes += into.bytes;
  }
  report.biggest = idle.sort((a, b) => b.bytes - a.bytes).slice(0, 20);
  return report;
}

/** The report made now and kept (the daily run, or an admin's `fresh`). */
export async function makeIdleReport(env: UseEnv, list: Lister, now = Date.now()): Promise<IdleReport> {
  const report = await idleFootage(env, list, now);
  await instance(env)?.fetch(new Request("https://budget/footage/report", { method: "POST", body: JSON.stringify({ set: report }) }));
  return report;
}

/** The last report kept (null: none made yet). */
export async function lastIdleReport(env: UseEnv): Promise<IdleReport | null> {
  const used = instance(env);
  if (used === null) return null;
  const answer = (await (await used.fetch(new Request("https://budget/footage/report", { method: "POST", body: "{}" }))).json()) as { report: IdleReport | null };
  return answer.report;
}
