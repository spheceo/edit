// Dev reads prod's footage, read only (Sphe, Dec 16: `just copy-to-dev` had copied 99 GB of prod's footage into dev's
// bucket in a week, and a compilation took hours). Dev keeps its own relay, D1 and bucket, so a trial can never change
// prod's records; but footage is named by what it holds (a Drive file, a hash, a YouTube id), so the same key is the
// same bytes on both, and dev needn't hold a copy of what prod has.
//
// On the dev relay (the one with `LIVE_RELAY`, the live relay bound: wrangler.toml [env.dev]) a read of a footage key
// dev's bucket hasn't got is answered by the live relay, asked with the caller's own sign-in, which checks it as it
// does any of the team's Edits:
//   /v1/cloud/r2/url   GET or HEAD (a proxy's edge URL too: prod's media host, signed by prod, so dev's /v1/media
//                      never needs prod)
//   /v1/cloud/r2/head  {exists: false} on dev → prod's answer
//   /v1/cloud/r2/list  under `edit/analysis/` (Edit lists a source's analysis before fetching it): dev's listing, then
//                      prod's, its cursors marked `live:` so the next page is asked of the same side
// Dev's own copy always wins (checked first, HEAD on dev's bucket). Nothing else ever reaches prod: PUT, multipart,
// copy, delete, every other listing and every sweep (cleanups, the footage and R2 sweeps, the idle report, uploads)
// run on dev's bucket with dev's keys, and a delete of a key only prod has is a 404 there. Prod notes the reads it
// answers (footage_use.ts), dev doesn't. Where a key is found is kept a few minutes per copy of the relay
// (`WHERE_MS`); "neither has it" never is, so an upload to dev is read at once.
//
// Only keys shared by content (`READ_THROUGH`, the same list in scripts/copy_to_dev.py): a project's own files (its
// chat, research, exports, reviews) are dev's to have and change, and `just copy-to-dev` copies the few a project needs.
import { isObject, json } from "./http";
import { r2Fetch, type R2 } from "./r2";

export interface LiveFootageEnv {
  /** The live relay, bound (the dev relay only). */
  LIVE_RELAY?: { fetch(request: Request): Promise<Response> };
}

/** Keys named by what they hold, the same bytes in every bucket: footage, its analysis and what's made from it. */
export const READ_THROUGH = ["edit/originals/", "edit/proxies/", "edit/excerpts/", "edit/pieces/", "edit/analysis/", "edit/cleaned/", "edit/scrub/", "edit/sound/", "edit/library/", "edit/render-chunks/"] as const;
/** The listing read through (what Edit lists before fetching: a source's analysis). */
const LIST_THROUGH = "edit/analysis/";
/** A next page's cursor that is prod's. */
const LIVE_CURSOR = "live:";
/** How long where a key was found is kept. */
export const WHERE_MS = 5 * 60_000;

/** Whether this relay reads footage it hasn't got from the live relay (the dev relay). */
export const footageLive = (env: LiveFootageEnv): boolean => env.LIVE_RELAY !== undefined;

/** Whether `key` may be read from the live relay when dev hasn't got it. */
export const readsThrough = (key: string): boolean => READ_THROUGH.some((prefix) => key.startsWith(prefix)) && !key.includes("..");

/** Where each key was last found ("dev": dev's bucket has it; "live": only prod's), and when. */
const where = new Map<string, { at: number; side: "dev" | "live" }>();

/** Tests: nothing kept. */
export function forgetWhere(): void {
  where.clear();
}

/** A write to `key` on dev (its PUT URL, a multipart upload begun): read from dev from now on. */
export function wroteHere(key: string): void {
  where.delete(key);
}

/** One read on the live relay, with the caller's own sign-in: its JSON, or null when it refused or failed. */
async function askLive(env: LiveFootageEnv, route: "r2/url" | "r2/head" | "r2/list", body: Record<string, unknown>, authorization: string): Promise<Record<string, unknown> | null> {
  try {
    const answer = await env.LIVE_RELAY!.fetch(new Request(`https://edit-relay/v1/cloud/${route}`, { method: "POST", headers: { "content-type": "application/json", authorization }, body: JSON.stringify(body) }));
    const value = (await answer.json().catch(() => null)) as unknown;
    if (answer.ok && isObject(value)) return value;
    console.log(JSON.stringify({ at: "live footage", route, key: body.key ?? body.prefix, status: answer.status, error: isObject(value) ? String(value.error ?? "").slice(0, 200) : "" }));
  } catch (error) {
    console.log(JSON.stringify({ at: "live footage", route, key: body.key ?? body.prefix, error: error instanceof Error ? error.message : String(error) }));
  }
  return null;
}

/** Whether only the live relay has `key` (dev's bucket hasn't, prod's has), as last found or asked now. */
async function onlyLive(env: LiveFootageEnv, r2: R2, key: string, authorization: string, now = Date.now()): Promise<boolean> {
  const kept = where.get(key);
  if (kept !== undefined && now - kept.at < WHERE_MS) return kept.side === "live";
  if (where.size > 20_000) where.clear();
  // Dev's bucket not answering: dev's own URL, as before this.
  const mine = await r2Fetch(r2, "HEAD", key, {}, { allow404: true }).catch(() => null);
  if (mine === null) return false;
  if (mine.status !== 404) {
    where.set(key, { at: now, side: "dev" });
    return false;
  }
  const head = await askLive(env, "r2/head", { key }, authorization);
  if (head?.exists !== true) return false;
  where.set(key, { at: now, side: "live" });
  return true;
}

/**
 * The live relay's answer to a GET or HEAD URL for `key` (`body` as Edit sent it) when only prod has it; null: dev
 * answers (a relay that isn't dev's, a key not read through, one dev has, one neither has, or prod refusing).
 */
export async function liveUrl(env: LiveFootageEnv, r2: R2, key: string, body: Record<string, unknown>, authorization: string): Promise<Response | null> {
  if (!footageLive(env) || !readsThrough(key) || (body.method !== undefined && body.method !== "GET" && body.method !== "HEAD")) return null;
  if (!(await onlyLive(env, r2, key, authorization))) return null;
  const asked: Record<string, unknown> = { key, method: body.method ?? "GET" };
  if (body.expires !== undefined) asked.expires = body.expires;
  if (body.edge === true) asked.edge = true;
  const answer = await askLive(env, "r2/url", asked, authorization);
  return answer === null || typeof answer.url !== "string" ? null : json(200, answer);
}

/** `r2/head`'s answer on dev, or prod's when dev hasn't got a key prod has. */
export async function liveHead(env: LiveFootageEnv, key: string, own: Response, authorization: string, now = Date.now()): Promise<Response> {
  if (!footageLive(env) || !readsThrough(key)) return own;
  const mine = (await own.clone().json().catch(() => null)) as unknown;
  if (!isObject(mine) || mine.exists !== false) {
    if (isObject(mine) && mine.exists === true) where.set(key, { at: now, side: "dev" });
    return own;
  }
  const head = await askLive(env, "r2/head", { key }, authorization);
  if (head?.exists !== true) return own;
  where.set(key, { at: now, side: "live" });
  return json(200, head);
}

/** Whether a listing (its prefix and cursor) is read through: a source's analysis, or a page of prod's. */
export const listsThrough = (env: LiveFootageEnv, prefix: string, cursor: unknown): boolean =>
  footageLive(env) && prefix.startsWith(LIST_THROUGH) && (cursor === undefined || typeof cursor === "string");

/**
 * A page of an analysis listing on dev: a `live:` cursor's page is prod's; otherwise dev's own page (`own`), and once
 * dev's pages end, prod's first page beside its last (a key both have listed once), prod's next pages after it.
 */
export async function liveList(env: LiveFootageEnv, prefix: string, cursor: unknown, own: (cursor: unknown) => Promise<Response>, authorization: string): Promise<Response> {
  const livePage = async (from: string | undefined) => {
    const page = await askLive(env, "r2/list", from === undefined ? { prefix } : { prefix, cursor: from }, authorization);
    const objects = Array.isArray(page?.objects) ? page.objects.filter((one): one is { key: string; size: number } => isObject(one) && typeof one.key === "string" && one.key.startsWith(prefix)) : [];
    return { objects, cursor: typeof page?.cursor === "string" && page.cursor !== "" ? `${LIVE_CURSOR}${page.cursor}` : undefined };
  };
  if (typeof cursor === "string" && cursor.startsWith(LIVE_CURSOR)) return json(200, await livePage(cursor.slice(LIVE_CURSOR.length)));
  const answer = await own(cursor);
  const mine = (await answer.clone().json().catch(() => null)) as unknown;
  if (!answer.ok || !isObject(mine) || !Array.isArray(mine.objects) || (typeof mine.cursor === "string" && mine.cursor !== "")) return answer;
  const theirs = await livePage(undefined);
  const seen = new Set((mine.objects as { key?: unknown }[]).map((one) => one.key));
  return json(200, { objects: [...mine.objects, ...theirs.objects.filter((one) => !seen.has(one.key))], cursor: theirs.cursor });
}
