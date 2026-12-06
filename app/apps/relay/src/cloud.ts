/**
 * Edit's cloud: footage and previews on Cloudflare R2, project files in Convex.
 * The relay holds the R2 keys and Convex's service token; Edit only ever gets
 * short-lived presigned URLs and the answers of `edit:` Convex functions.
 *
 * Every route is POST JSON and needs a signed-in person's token with the
 * route's permission (auth.ts). R2 keys must sit under `edit/` (the bucket
 * is shared with Repack).
 *
 *   /v1/cloud/r2/url                {key, method: GET|PUT|HEAD, expires?} → {url}
 *   /v1/cloud/r2/multipart/create   {key, contentType?}                    → {uploadId}
 *   /v1/cloud/r2/multipart/urls     {key, uploadId, parts: [n…]}          → {urls: {n: url}}
 *   /v1/cloud/r2/multipart/complete {key, uploadId, parts: [{partNumber, etag}]} → {ok, size?, etag?}
 *   /v1/cloud/r2/multipart/abort    {key, uploadId}                        → {ok}
 *   /v1/cloud/r2/head               {key}                                  → {exists, size?, etag?}
 *   /v1/cloud/r2/copy               {from, to}  (one project's export or review file to another) → {ok, size}
 *   /v1/cloud/r2/delete             {keys: [...]}  (at most 40)            → {ok, deleted}
 *   /v1/cloud/r2/list               {prefix, cursor?}  (a page of ≤1000)   → {objects: [{key, size}], cursor?}
 *   /v1/cloud/r2/idle               {fresh?}  (admins) footage nobody has read in 14 days: a report (footage_use.ts)
 *   /v1/cloud/convex                {kind: query|mutation|action, path: "edit:…", args?}
 *                                   → Convex's answer ({status: "success", value} | {status: "error", errorMessage})
 *   /v1/cloud/jobs/drive            {file, key}  → {id, status}: Drive file → R2 in the cloud (jobs.ts)
 *   /v1/cloud/jobs/status           {id}         → {id, status, bytes?, total?, output?, error?}
 *   /v1/cloud/jobs/cancel           {id}         → {ok}
 *   (`/v1/cloud/google/token` handed out the team's Google token until Nov 4: Drive goes through
 *   `/v1/google/…` now, google.ts, and the token never leaves the relay)
 *   /v1/cloud/writer/…              Script mode's scripts, their reviews and lessons, under Writer's rules (writer_cloud.ts)
 */
import { allow, burstKey, forbiddenOf, withCaller, type AuthEnv, type Caller, type Permission } from "./auth";
import { bodyRefused, channelRefused, EDIT_CALLS, grantedTo, ideaRefused, isAdmin, LISTABLE, maxExpires, mayWork, PROJECT_BODIES, PROJECT_WRITES, projectOfKey, reportRefused, shapeOf, UNAVAILABLE, WRITABLE } from "./authz";
import { mayUseDrive, NO_DRIVE } from "./google";
import { cancelJob, driveJob, jobStatus, type JobsEnv } from "./jobs";
import { readable as scriptReadable, scriptKeyRefused, writerCloud } from "./writer_cloud";
import { mediaUrl, type MediaEnv } from "./media";
import { channelCall, channelsLive, liveChannels, type LiveChannelsEnv } from "./live_channels";
import { lastIdleReport, makeIdleReport, noteRead, r2Lister } from "./footage_use";
import { backendNow, backendOf, backendReading, StoreUnreachable } from "./backend";
import { withoutToken } from "./backend/convex";
import { backendState, backendView, fencedAnswer, PAUSED_MESSAGE, type BackendNamespace } from "./db/backend";
import { receiveUpload, UPLOAD_ROUTE, type BodyStore } from "./db/bodies";
import type { D1 } from "./db/d1";
import { livePortCtx, type FileStore, type PortCtx } from "./db/port-kit";
import { answerOf, portResponse } from "./db/ports";
import type { FeedbackEnv } from "./feedback";
import { relayPortCtx } from "./backend/d1";
import { stringify } from "./db/cjson";
import { queueCleanup } from "./db/ports/cleanup";
import { guard } from "./db/ports/rows";
import { deletes, FRESH_MS, gather, isSweepKind, kindOf, plan, planLines, type Obj, type SweepPlan } from "./r2_sweep";
import { tellChanged } from "./changes";

export interface CloudEnv extends JobsEnv, MediaEnv, LiveChannelsEnv {
  /** The environment's D1 database (D1_REWRITE.md): bound, dormant, until the backend state is "d1". */
  DB?: D1;
  /** The backend state's Durable Object (db/backend.ts): convex, frozen or d1. */
  BACKEND?: BackendNamespace;
  /** The review links' live pages (feedback.ts), told when a write on D1 changed their review. */
  REVIEWS?: FeedbackEnv["REVIEWS"];
  /** The `Machines` object (machines.ts): told the topics a write on D1 changed, for the team's feed (db/topics.ts). */
  MACHINES?: FeedbackEnv["REVIEWS"];
  R2_ACCOUNT_ID?: string;
  R2_ACCESS_KEY_ID?: string;
  R2_SECRET_ACCESS_KEY?: string;
  R2_BUCKET?: string;
  /** The Convex deployment (https://….convex.cloud), shared with Repack. */
  CONVEX_URL?: string;
  /** "1" while the database moves to its new home: every call answers 503 (see `convexPaused`). */
  CONVEX_PAUSED?: string;
  /** Passed as `args.token` to every `edit:` function, which checks it. */
  CONVEX_SERVICE_TOKEN?: string;
  /** The day's budgets (index.ts's TranscriptionBudget). */
  BUDGET?: { idFromName(name: string): unknown; get(id: unknown): { fetch(request: Request): Promise<Response> } };
  /** Script mode's cloud calls (1200 a minute per person, wrangler.toml). */
  CLOUD_BURST?: { limit(options: { key: string }): Promise<{ success: boolean }> };
  /** "1": every forwarded Convex call says who's asking (`caller`), which Convex checks itself (auth.ts `withCaller`). */
  CONVEX_CALLER?: string;
  /** "1": a project's first commit carries who started it (`actor`, from the token); Repack's `edit:commitProject` keeps it as `createdBy`. */
  STAMP_CREATOR?: string;
}

const HOUR = 3600;
const DEFAULT_EXPIRES: Record<string, number> = { GET: HOUR, PUT: HOUR, HEAD: HOUR };
/** Subrequests per invocation are limited (50 on the free plan). */
const MAX_DELETE = 40;
const MAX_PART_URLS = 1000;
const MAX_BODY = 8 * 1024 * 1024;
const CONVEX_KINDS = new Set(["query", "mutation", "action"]);
/** Repack's reviews (always as Edit) and Writer's scripts, read only (the handoff). */
const REVIEWS_PATH = /^reviews:[A-Za-z_][A-Za-z0-9_]*$/;
/**
 * Writer's script reads Edit's handoff makes: the list (an older build's), what changed of it since a cursor (Dec 6),
 * and one script. `scriptChanges` is asked as the relay itself, so its filter (writer_cloud.ts `readable`) can name
 * a changed script the caller may no longer see (`gone`) and the handoff drop it; it sees no more than the list.
 */
export const WRITER_READS = new Set(["writer:listScripts", "writer:scriptChanges", "writer:getScript"]);
/** Asked as the relay itself, then left to what the caller may see (above). */
const callerless = (path: string, args: Record<string, unknown>): Record<string, unknown> => {
  const { caller: _sent, ...rest } = args;
  return path === "writer:scriptChanges" ? rest : args;
};
/** The reviews functions Edit calls, each as its kind (the audit, Oct 23: any reviews:* went through with the service token). */
export const REVIEW_CALLS = new Map<string, string>([
  ["reviews:changes", "query"], ["reviews:get", "query"], ["reviews:open", "query"],
  ["reviews:publish", "mutation"], ["reviews:claim", "mutation"], ["reviews:release", "mutation"], ["reviews:resolve", "mutation"],
  ["reviews:reply", "mutation"], ["reviews:status", "mutation"], ["reviews:approve", "mutation"], ["reviews:note", "mutation"], ["reviews:deleteNote", "mutation"], ["reviews:setMeta", "mutation"],
  // The person sharing makes the newest export the only version, v1 (Edit's review/compress).
  ["reviews:compress", "mutation"],
  // A computer checks in (busy or not) for accounts' Computers page. reviews:fixProgress stays while the last five
  // nightlies include nightly-110, the last with the call in it (relay-old-clients.test.ts): it may go from nightly-116.
  ["reviews:checkIn", "mutation"], ["reviews:check", "mutation"], ["reviews:fixProgress", "mutation"],
  // Deleting a review link for good (Sphe, Nov 1): anyone signed in who may work on the project.
  ["reviews:remove", "mutation"],
]);
/** The reviews calls only someone signed in makes (Sphe, Nov 6: "anyone signed in should be able to share for review"). */
const REVIEW_SHARE_CALLS = new Set(["reviews:remove"]);
const mayShareReviews = (found: Caller) => isAdmin(found) || found.kind === "person";
export { withoutToken } from "./backend/convex";

/** Whether Edit may call Convex function `path` as `kind` through `/v1/cloud/convex` (an older build's calls are checked against it: relay-old-clients.test.ts). */
export const callable = (path: string, kind: string) =>
  EDIT_CALLS.get(path) === kind || (REVIEWS_PATH.test(path) && REVIEW_CALLS.get(path) === kind) || (WRITER_READS.has(path) && kind === "query");

/** Each cloud route's permission: `use` for all of them (accounts' contract v2); null for a route that isn't one. */
function permissionOf(route: string): Permission | null {
  if (route === "convex" || route === "support-config" || route.startsWith("r2/") || route.startsWith("jobs/")) return "use";
  return null;
}

export async function cloud(request: Request, url: URL, env: CloudEnv & AuthEnv, ctx?: { waitUntil(promise: Promise<unknown>): void }): Promise<Response> {
  // Script mode's scripts, reviews and lessons, under Writer's rules (writer_cloud.ts).
  if (url.pathname.startsWith("/v1/cloud/writer/")) {
    const found = await allow(request, env, "use", url.pathname.slice("/v1/".length));
    if (found instanceof Response) return found;
    if (env.CLOUD_BURST !== undefined && !(await env.CLOUD_BURST.limit({ key: `writer:${burstKey(request, found)}` })).success) return json(429, { error: "Too many cloud requests at once; try again in a minute." });
    return writerCloud(request, url, env, found);
  }
  // Retired Nov 4 (the security audit): the team's Google token no longer leaves the relay.
  if (url.pathname === "/v1/cloud/google/token") return json(410, { error: "This Edit is out of date: update it (Edit → Update) to use Google Drive." });
  // A project's JSON POSTed to the upload URL `edit:uploadUrl` gave (db/bodies.ts): the URL is the grant, as Convex's was.
  // Only D1 gives such URLs: while the backend is Convex there's no such route (one given before a freeze still lands).
  if (url.pathname.startsWith(UPLOAD_ROUTE)) {
    const r2 = r2Config(env);
    if (env.DB === undefined || r2 === null || (await backendState(env)) === "convex") return json(404, { error: "not found" });
    return receiveUpload(request, url, env.DB, bodyStore(r2), { now: () => Date.now(), random: (length) => crypto.getRandomValues(new Uint8Array(length)) });
  }
  const permission = permissionOf(url.pathname.slice("/v1/cloud/".length));
  if (permission === null) return json(404, { error: "not found" });
  const found = await allow(request, env, permission, url.pathname.slice("/v1/".length));
  if (found instanceof Response) return found;
  if (request.method !== "POST") return json(405, { error: `POST JSON to ${url.pathname}` });
  if (Number(request.headers.get("content-length") ?? 0) > MAX_BODY) return json(413, { error: "Request too large." });
  let body: Record<string, unknown>;
  try {
    const parsed: unknown = await request.json();
    if (!isObject(parsed)) throw new Error("not an object");
    body = parsed;
  } catch {
    return json(400, { error: "Send a JSON object." });
  }
  const route = url.pathname.slice("/v1/cloud/".length);
  // The dev relay: channels and groups, and a channel's files, are the live relay's (one list for dev and prod, live_channels.ts).
  if (channelsLive(env) && channelCall(route, body)) return liveChannels(request, route, body, env, found);
  if (route === "support-config") {
    if (found.kind !== "person") return json(403, { error: "Sign in to Edit." });
    if (!env.CONVEX_URL || !env.CONVEX_URL.startsWith("https://")) return json(503, { error: "Remote support is not configured." });
    return json(200, { url: env.CONVEX_URL });
  }
  if (route === "convex") return convex(body, env, found, url.origin);
  if (route.startsWith("jobs/")) {
    const r2 = r2Config(env);
    if (!r2) return json(503, { error: "Cloud storage is not configured on the relay yet." });
    try {
      if (route === "jobs/drive") {
        // The copy reads the team's Drive: the same people as /v1/google (Nov 5: `use` alone could copy any file it sees, then read it from R2).
        if (!mayUseDrive(found)) throw new Forbidden(NO_DRIVE);
        await mayTouch({ found, env }, "write", needKey(body.key));
        const started = await driveJob(body, env, r2);
        if (found.kind === "person" && typeof started.id === "string") await jobOwner(env, started.id, found.sub);
        return json(200, started);
      }
      if (route === "jobs/cancel") {
        // A Drive copy two projects share is one job: only who started it (or an admin) stops it, and its upload.
        const owner = typeof body.id === "string" ? await jobOwner(env, body.id) : null;
        if (owner !== null && !(found.kind === "person" && (found.sub === owner || found.admin))) throw new Forbidden("Only who started this copy, or an admin, can cancel it.");
      }
      if (route === "jobs/status") return json(200, await jobStatus(body, env, r2));
      if (route === "jobs/cancel") return json(200, await cancelJob(body, env, r2));
    } catch (error) {
      if (error instanceof BadRequest) return json(400, { error: error.message });
      if (error instanceof Forbidden) return json(403, { error: error.message });
      if (error instanceof Upstream) return json(502, { error: error.message });
      throw error;
    }
    return json(404, { error: "not found" });
  }
  const handler = route.startsWith("r2/") && Object.hasOwn(R2_ROUTES, route.slice(3)) ? R2_ROUTES[route.slice(3)] : undefined;
  if (!handler) return json(404, { error: "not found" });
  const r2 = r2Config(env);
  if (!r2) return json(503, { error: "Cloud storage is not configured on the relay yet." });
  try {
    return await handler(body, r2, { found, env, ...(ctx === undefined ? {} : { later: (promise: Promise<unknown>) => ctx.waitUntil(promise) }) });
  } catch (error) {
    if (error instanceof BadRequest) return json(400, { error: error.message });
    if (error instanceof Forbidden) return json(403, { error: error.message });
    if (error instanceof Upstream) return json(502, { error: error.message });
    throw error;
  }
}

/** A Writer script's key Edit may read (`writer/scripts/…`), with the same rules as `validKey`. */
export function writerReadable(key: unknown): key is string {
  return typeof key === "string" && key.startsWith("writer/scripts/") && validKey(`edit/${key.slice("writer/".length)}`);
}

/** A key Edit may touch: under `edit/`, no empty, `.` or `..` segments, no control characters. */
export function validKey(key: unknown): key is string {
  if (typeof key !== "string" || key.length > 1024 || !key.startsWith("edit/")) return false;
  if (/[\u0000-\u001f\u007f\\]/.test(key)) return false;
  return key.split("/").every((segment) => segment !== "" && segment !== "." && segment !== "..");
}

/** A listing prefix: `edit/` itself or a key-like prefix under it (may end in `/`). */
export function validPrefix(prefix: unknown): prefix is string {
  if (typeof prefix !== "string") return false;
  if (prefix === "edit/") return true;
  return validKey(prefix.endsWith("/") ? prefix.slice(0, -1) : prefix);
}

// --- R2 (S3 API, SigV4) -------------------------------------------------------

export interface R2 { host: string; bucket: string; accessKeyId: string; secret: string }

export function r2Config(env: CloudEnv): R2 | null {
  if (!env.R2_ACCOUNT_ID || !env.R2_ACCESS_KEY_ID || !env.R2_SECRET_ACCESS_KEY || !env.R2_BUCKET) return null;
  return { host: `${env.R2_ACCOUNT_ID}.r2.cloudflarestorage.com`, bucket: env.R2_BUCKET, accessKeyId: env.R2_ACCESS_KEY_ID, secret: env.R2_SECRET_ACCESS_KEY };
}

export class BadRequest extends Error {}
/** Not this person's to do (403). */
export class Forbidden extends Error {}
export class Upstream extends Error {}

/** Who started cloud job `id` (with `sub`: keeps them as its starter unless it has one). Null when nobody's kept. */
async function jobOwner(env: CloudEnv, id: string, sub?: string): Promise<string | null> {
  if (env.BUDGET === undefined) return null;
  const owners = env.BUDGET.get(env.BUDGET.idFromName("owners"));
  const answer = await owners.fetch(new Request("https://budget/owner", { method: "POST", body: JSON.stringify(sub === undefined ? { id, phase: "get" } : { id, sub, phase: "set" }) }));
  if (sub !== undefined || !answer.ok) return null;
  const found = (await answer.json()) as { sub?: unknown };
  return typeof found.sub === "string" ? found.sub : null;
}

/** Who's asking, for the key rules (authz.ts). */
interface Access {
  found: Caller;
  env: CloudEnv;
  /** Work done after the answer (a footage read noted: footage_use.ts). */
  later?: (promise: Promise<unknown>) => void;
}

/**
 * Whether the caller may read or write `key`: writes only where Edit writes
 * (an admin anywhere under edit/), and a project's own keys only within its kind.
 */
async function mayTouch(access: Access, op: "read" | "write", key: string): Promise<void> {
  if (op === "write" && !isAdmin(access.found) && !WRITABLE.some((prefix) => key.startsWith(prefix))) throw new Forbidden("Edit doesn't write there.");
  const refused = bodyRefused(key) ?? (op === "read" ? reportRefused(access.found, key) : null) ?? ideaRefused(access.found, key) ?? channelRefused(access.found, op, key);
  if (refused !== null) throw new Forbidden(refused);
  const project = projectOfKey(key);
  if (project !== null) await mayOpen(access, project);
}

/** Projects' summaries as the cloud last said, briefly: a project's files (its chat, covers, research) are presigned many times a minute. */
const projectSummaries = new Map<string, { summary: unknown; at: number }>();
const PROJECT_SUMMARY_MS = 120_000;

/** Tests: forget the summaries kept. */
export function forgetProjects(): void {
  projectSummaries.clear();
}

/** Refuses a project outside the caller's kinds (a project not in the cloud yet is anyone's to start). */
async function mayOpen(access: Access, projectId: string): Promise<void> {
  const given = grantedTo(access.found);
  if (given === null) return;
  const id = `${access.env.CONVEX_URL ?? ""}\n${projectId}`;
  let kept = projectSummaries.get(id);
  if (kept === undefined || Date.now() - kept.at >= PROJECT_SUMMARY_MS) {
    const row = await projectRow(access.env, projectId);
    kept = { summary: row === null ? null : (row.summary ?? {}), at: Date.now() };
    if (projectSummaries.size > 5000) projectSummaries.clear();
    projectSummaries.set(id, kept);
  }
  if (kept.summary !== null && !mayWork(shapeOf(kept.summary), given)) throw new Forbidden(UNAVAILABLE);
}

const R2_ROUTES: Record<string, (body: Record<string, unknown>, r2: R2, access: Access) => Promise<Response>> = {
  async url(body, r2, access) {
    const method = body.method === undefined ? "GET" : body.method;
    if (method !== "GET" && method !== "PUT" && method !== "HEAD") throw new BadRequest("method must be GET, PUT or HEAD.");
    // Writer's scripts (bodies and their files) are read for the handoff, never written.
    const key = method !== "PUT" && writerReadable(body.key) ? body.key : needKey(body.key);
    if (!key.startsWith("writer/")) await mayTouch(access, method === "PUT" ? "write" : "read", key);
    // A script's files, for the handoff: only a script the caller may see (writer_cloud.ts).
    else {
      const refused = await scriptKeyRefused(access.env, access.found, key, false);
      if (refused !== null) return refused;
    }
    let expires = DEFAULT_EXPIRES[method];
    if (body.expires !== undefined) {
      if (typeof body.expires !== "number" || !Number.isInteger(body.expires) || body.expires <= 0) throw new BadRequest("expires must be a whole number of seconds.");
      expires = body.expires;
    }
    expires = Math.min(expires, maxExpires(method, key));
    // A proxy through the relay's edge cache when it's set up and asked for (media.ts), else straight to R2.
    const edge = method === "GET" && body.edge === true ? await mediaUrl(access.env, key, expires) : null;
    // A machine reading footage: its last read kept (footage_use.ts), after the answer.
    if (method === "GET") access.later?.(noteRead(access.env, key));
    return json(200, { url: edge ?? (await objectUrl(r2, method, key, {}, expires)), expires, ...(edge === null ? {} : { edge: true }) });
  },

  async "multipart/create"(body, r2, access) {
    const key = needKey(body.key);
    await mayTouch(access, "write", key);
    const headers: Record<string, string> = {};
    if (body.contentType !== undefined) {
      if (typeof body.contentType !== "string" || !/^[\w.+-]+\/[\w.+-]+(; ?[\w.+-]+=[\w.+-]+)*$/.test(body.contentType) || body.contentType.length > 200) throw new BadRequest("Invalid contentType.");
      headers["content-type"] = body.contentType;
    }
    const answer = await r2Fetch(r2, "POST", key, { uploads: "" }, { headers });
    const uploadId = xmlValue(await answer.text(), "UploadId");
    if (!uploadId) throw new Upstream("R2 gave no upload id.");
    return json(200, { uploadId });
  },

  async "multipart/urls"(body, r2, access) {
    const key = needKey(body.key);
    await mayTouch(access, "write", key);
    const uploadId = needUploadId(body.uploadId);
    if (!Array.isArray(body.parts) || body.parts.length === 0 || body.parts.length > MAX_PART_URLS) throw new BadRequest(`parts must list 1 to ${MAX_PART_URLS} part numbers.`);
    const urls: Record<string, string> = {};
    for (const part of body.parts) {
      urls[String(needPartNumber(part))] = await objectUrl(r2, "PUT", key, { partNumber: String(part), uploadId }, DEFAULT_EXPIRES.PUT);
    }
    return json(200, { urls });
  },

  async "multipart/complete"(body, r2, access) {
    const key = needKey(body.key);
    await mayTouch(access, "write", key);
    const uploadId = needUploadId(body.uploadId);
    if (!Array.isArray(body.parts) || body.parts.length === 0 || body.parts.length > 10000) throw new BadRequest("parts must list the uploaded parts.");
    const parts = body.parts.map((part: unknown) => {
      if (!isObject(part) || typeof part.etag !== "string" || !part.etag || part.etag.length > 200) throw new BadRequest("Each part needs partNumber and etag.");
      return { number: needPartNumber(part.partNumber), etag: part.etag };
    }).sort((a, b) => a.number - b.number);
    const xml = `<CompleteMultipartUpload>${parts.map((part) => `<Part><PartNumber>${part.number}</PartNumber><ETag>${escapeXml(part.etag)}</ETag></Part>`).join("")}</CompleteMultipartUpload>`;
    const answer = await r2Fetch(r2, "POST", key, { uploadId }, { body: xml, headers: { "content-type": "application/xml" } });
    const text = await answer.text();
    // S3 can answer 200 and still fail, with an <Error> body.
    if (text.includes("<Error>")) throw new Upstream(`R2: ${xmlValue(text, "Code") ?? "Error"}: ${xmlValue(text, "Message") ?? text.slice(0, 300)}`);
    const head = await r2Fetch(r2, "HEAD", key, {}, { allow404: true });
    const size = head.status === 200 ? Number(head.headers.get("content-length")) : undefined;
    return json(200, { ok: true, size, etag: unescapeXml(xmlValue(text, "ETag") ?? head.headers.get("etag") ?? "") || undefined });
  },

  async "multipart/abort"(body, r2, access) {
    const key = needKey(body.key);
    await mayTouch(access, "write", key);
    await r2Fetch(r2, "DELETE", key, { uploadId: needUploadId(body.uploadId) }, { allow404: true });
    return json(200, { ok: true });
  },

  async head(body, r2, access) {
    const key = needKey(body.key);
    await mayTouch(access, "read", key);
    const answer = await r2Fetch(r2, "HEAD", key, {}, { allow404: true });
    if (answer.status === 404) return json(200, { exists: false });
    return json(200, { exists: true, size: Number(answer.headers.get("content-length")), etag: answer.headers.get("etag") ?? undefined, contentType: answer.headers.get("content-type") ?? undefined });
  },

  // One of a project's exports or review files copied to another of its keys inside R2 (Nov 22): a share of an export
  // already archived, or one that followed a plain export's upload, sent the same gigabytes up a second time (JJ's
  // 2 Mbit/s up: a 5 GB file is hours). Both keys are checked as writes, so it copies only where the caller could
  // upload, and only within one project's own exports and reviews, never footage or another project's files.
  async copy(body, r2, access) {
    const from = needKey(body.from);
    const to = needKey(body.to);
    const project = copyProject(from, to);
    if (project === null) throw new BadRequest("Only a project's own exports and review files are copied, within that project.");
    await mayTouch(access, "read", from);
    await mayTouch(access, "write", from);
    await mayTouch(access, "write", to);
    const head = await r2Fetch(r2, "HEAD", from, {}, { allow404: true });
    if (head.status === 404) return json(404, { error: "Nothing is at that key to copy." });
    const size = Number(head.headers.get("content-length"));
    const source = { "x-amz-copy-source": `/${encodePath(r2.bucket)}/${encodePath(from)}` };
    if (size <= COPY_WHOLE) {
      const text = await (await r2Fetch(r2, "PUT", to, {}, { signed: source })).text();
      if (text.includes("<Error>")) throw new Upstream(`R2: ${xmlValue(text, "Code") ?? "Error"}: ${xmlValue(text, "Message") ?? text.slice(0, 300)}`);
    } else {
      // Past what one copy takes (5 GiB): copied a part at a time from the source's ranges.
      const uploadId = xmlValue(await (await r2Fetch(r2, "POST", to, { uploads: "" }, { headers: { "content-type": head.headers.get("content-type") ?? "video/mp4" } })).text(), "UploadId");
      if (!uploadId) throw new Upstream("R2 gave no upload id.");
      try {
        const parts: string[] = [];
        for (let at = 0, number = 1; at < size; at += COPY_PART, number++) {
          const range = { ...source, "x-amz-copy-source-range": `bytes=${at}-${Math.min(at + COPY_PART, size) - 1}` };
          const text = await (await r2Fetch(r2, "PUT", to, { partNumber: String(number), uploadId }, { signed: range })).text();
          const etag = xmlValue(text, "ETag");
          if (text.includes("<Error>") || etag === undefined) throw new Upstream(`R2: ${xmlValue(text, "Code") ?? "Error"}: ${xmlValue(text, "Message") ?? text.slice(0, 300)}`);
          parts.push(`<Part><PartNumber>${number}</PartNumber><ETag>${etag}</ETag></Part>`);
        }
        const text = await (await r2Fetch(r2, "POST", to, { uploadId }, { body: `<CompleteMultipartUpload>${parts.join("")}</CompleteMultipartUpload>`, headers: { "content-type": "application/xml" } })).text();
        if (text.includes("<Error>")) throw new Upstream(`R2: ${xmlValue(text, "Code") ?? "Error"}: ${xmlValue(text, "Message") ?? text.slice(0, 300)}`);
      } catch (error) {
        await r2Fetch(r2, "DELETE", to, { uploadId }, { allow404: true }).catch(() => undefined);
        throw error;
      }
    }
    const landed = await r2Fetch(r2, "HEAD", to, {}, { allow404: true });
    const copied = landed.status === 200 ? Number(landed.headers.get("content-length")) : -1;
    if (copied !== size) throw new Upstream(`R2 copied ${copied} bytes of ${size}.`);
    return json(200, { ok: true, size });
  },

  async delete(body, r2, access) {
    if (!Array.isArray(body.keys) || body.keys.length > MAX_DELETE) throw new BadRequest(`keys must list at most ${MAX_DELETE} keys.`);
    const keys = body.keys.map(needKey);
    // Project bodies are immutable: only the upload endpoint and its sweep remove them (authz.ts PROJECT_BODIES).
    const immutable = keys.map(bodyRefused).find((refused) => refused !== null);
    if (immutable !== undefined && immutable !== null) throw new Forbidden(immutable);
    // Footage is shared by every project using it: only an admin deletes from the cloud. A deleted review
    // link's own files are the exception: whoever may share reviews deletes them once Repack's review is gone
    // (Nov 1: a non-admin's delete left them for a cleanup that never runs on dev).
    if (!isAdmin(access.found) && !(await deletedReviewFiles(access, keys)) && !(await ownExports(access, keys))) throw new Forbidden("Only an admin can delete from Edit's cloud.");
    await Promise.all(keys.map((key) => r2Fetch(r2, "DELETE", key, {}, { allow404: true })));
    return json(200, { ok: true, deleted: keys.length });
  },

  // What a sweep would delete: footage nobody has read in 14 days (footage_use.ts). Only a report; admins only.
  async idle(body, r2, access) {
    if (!isAdmin(access.found)) throw new Forbidden("Only an admin can see the footage report.");
    const kept = body.fresh === true ? null : await lastIdleReport(access.env);
    return json(200, kept ?? (await makeIdleReport(access.env, r2Lister(r2))));
  },

  async list(body, r2, access) {
    if (!validPrefix(body.prefix)) throw new BadRequest("prefix must start with edit/.");
    const refused = bodyRefused(body.prefix);
    if (refused !== null) throw new Forbidden(refused);
    if (!isAdmin(access.found) && !body.prefix.startsWith(LISTABLE) && !(await deletedReviewFiles(access, [body.prefix]))) throw new Forbidden(`Only ${LISTABLE} can be listed.`);
    const query: Record<string, string> = { "list-type": "2", prefix: body.prefix, "max-keys": "1000" };
    if (body.cursor !== undefined) {
      if (typeof body.cursor !== "string" || !body.cursor || body.cursor.length > 2048) throw new BadRequest("Invalid cursor.");
      query["continuation-token"] = body.cursor;
    }
    const text = await (await r2Fetch(r2, "GET", "", query)).text();
    const objects = [...text.matchAll(/<Contents>([\s\S]*?)<\/Contents>/g)].map(([, item]) => ({
      key: unescapeXml(xmlValue(item, "Key") ?? ""),
      size: Number(xmlValue(item, "Size") ?? 0),
    })).filter((object) => object.key.startsWith("edit/") && !object.key.startsWith(PROJECT_BODIES));
    const truncated = xmlValue(text, "IsTruncated") === "true";
    const cursor = truncated ? unescapeXml(xmlValue(text, "NextContinuationToken") ?? "") || undefined : undefined;
    return json(200, { objects, cursor });
  },
};

/** What R2 copies in one request (5 GiB less a little), and the parts a bigger file is copied in. */
const COPY_WHOLE = 5 * 1024 ** 3 - 1024 ** 2;
const COPY_PART = 1024 ** 3;

/** The project both keys of a copy are files of (its exports, `edit/exports/<p>/<name>`, or its review's, `edit/reviews/<p>/…`), or null. */
export function copyProject(from: string, to: string): string | null {
  const of = (key: string) => /^edit\/exports\/(?!playback\/|results\/)([^/]+)\/[^/]+$/.exec(key)?.[1] ?? /^edit\/reviews\/([^/]+)\/.+$/.exec(key)?.[1] ?? null;
  const project = of(from);
  return project !== null && project === of(to) && from !== to ? project : null;
}

export function needKey(key: unknown): string {
  if (!validKey(key)) throw new BadRequest("key must be a path under edit/ (no empty, . or .. segments).");
  return key;
}

function needUploadId(id: unknown): string {
  if (typeof id !== "string" || !id || id.length > 1024 || /[\u0000-\u001f\u007f]/.test(id)) throw new BadRequest("Invalid uploadId.");
  return id;
}

function needPartNumber(part: unknown): number {
  if (typeof part !== "number" || !Number.isInteger(part) || part < 1 || part > 10000) throw new BadRequest("Part numbers run from 1 to 10000.");
  return part;
}

/** A presigned URL for `key` in the bucket (path-style; `key` "" is the bucket); `signed`: headers the request must send as they are. */
export function objectUrl(r2: R2, method: string, key: string, query: Record<string, string>, expires: number, signed?: Record<string, string>) {
  const path = `/${encodePath(r2.bucket)}${key ? `/${encodePath(key)}` : ""}`;
  return presign({ method, url: `https://${r2.host}${path}`, query, accessKeyId: r2.accessKeyId, secret: r2.secret, region: "auto", expires, ...(signed === undefined ? {} : { headers: signed }) });
}

/** One S3 call from the relay itself, through a minute-long presigned URL (`signed`: headers signed into it and sent). */
export async function r2Fetch(r2: R2, method: string, key: string, query: Record<string, string>, options: { body?: string | Uint8Array<ArrayBuffer>; headers?: Record<string, string>; allow404?: boolean; signed?: Record<string, string> } = {}) {
  const answer = await fetch(await objectUrl(r2, method, key, query, 60, options.signed), { method, body: options.body, headers: { ...options.headers, ...options.signed } });
  if (answer.ok || (options.allow404 && answer.status === 404)) return answer;
  const text = method === "HEAD" ? "" : await answer.text();
  throw new Upstream(`R2 ${answer.status}: ${xmlValue(text, "Code") ?? ""} ${xmlValue(text, "Message") ?? text.slice(0, 300)}`.trim());
}

export interface PresignInput {
  method: string;
  /** Scheme, host and canonical (already encoded) path. */
  url: string;
  query?: Record<string, string>;
  accessKeyId: string;
  secret: string;
  region: string;
  service?: string;
  expires: number;
  date?: Date;
  /** Headers signed beside `host` (lower-case names), which the request must then send as they are (a copy's `x-amz-copy-source`). */
  headers?: Record<string, string>;
}

/** AWS SigV4 query-string signing (the host header and any `headers` given, unsigned payload). */
export async function presign(input: PresignInput): Promise<string> {
  const target = new URL(input.url);
  const service = input.service ?? "s3";
  const stamp = (input.date ?? new Date()).toISOString().replace(/[-:]/g, "").replace(/\.\d{3}/, "");
  const day = stamp.slice(0, 8);
  const scope = `${day}/${input.region}/${service}/aws4_request`;
  const params: Record<string, string> = {
    ...input.query,
    "X-Amz-Algorithm": "AWS4-HMAC-SHA256",
    "X-Amz-Credential": `${input.accessKeyId}/${scope}`,
    "X-Amz-Date": stamp,
    "X-Amz-Expires": String(input.expires),
    "X-Amz-SignedHeaders": "",
  };
  const signed: [string, string][] = [["host", target.host] as [string, string], ...Object.entries(input.headers ?? {}).map(([name, value]): [string, string] => [name.toLowerCase(), value.trim()])].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  const names = signed.map(([name]) => name).join(";");
  params["X-Amz-SignedHeaders"] = names;
  const query = Object.entries(params)
    .map(([key, value]) => [rfc3986(key), rfc3986(value)])
    .sort(([a, x], [b, y]) => (a < b ? -1 : a > b ? 1 : x < y ? -1 : x > y ? 1 : 0))
    .map(([key, value]) => `${key}=${value}`)
    .join("&");
  const canonical = [input.method, target.pathname, query, signed.map(([name, value]) => `${name}:${value}\n`).join(""), names, "UNSIGNED-PAYLOAD"].join("\n");
  const toSign = ["AWS4-HMAC-SHA256", stamp, scope, hex(await sha256(canonical))].join("\n");
  let signing: ArrayBuffer = new TextEncoder().encode(`AWS4${input.secret}`).buffer as ArrayBuffer;
  for (const part of [day, input.region, service, "aws4_request"]) signing = await hmac(signing, part);
  const signature = hex(new Uint8Array(await hmac(signing, toSign)));
  return `${target.origin}${target.pathname}?${query}&X-Amz-Signature=${signature}`;
}

const rfc3986 = (value: string) => encodeURIComponent(value).replace(/[!'()*]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`);
const encodePath = (path: string) => path.split("/").map(rfc3986).join("/");

async function hmac(key: ArrayBuffer, data: string): Promise<ArrayBuffer> {
  const imported = await crypto.subtle.importKey("raw", key, { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return crypto.subtle.sign("HMAC", imported, new TextEncoder().encode(data));
}

async function sha256(text: string) {
  return new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)));
}

const hex = (bytes: Uint8Array) => Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");

export function xmlValue(xml: string, tag: string): string | undefined {
  return xml.match(new RegExp(`<${tag}>([\\s\\S]*?)</${tag}>`))?.[1];
}

export const escapeXml = (text: string) => text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&apos;");
export const unescapeXml = (text: string) => text
  .replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&quot;/g, "\"").replace(/&apos;/g, "'")
  .replace(/&#(\d+);/g, (_, code) => String.fromCodePoint(Number(code)))
  .replace(/&#x([0-9a-fA-F]+);/g, (_, code) => String.fromCodePoint(parseInt(code, 16)))
  .replace(/&amp;/g, "&");

// --- Convex ---------------------------------------------------------------------

/**
 * Calls an `edit:` function (or a `reviews:` one, as Edit, or one of
 * Writer's script reads) with the service token added to its args.
 */
/**
 * Who started a project, for `edit:commitProject` (Convex keeps it on the
 * row it creates and never changes it): always the verified token's person,
 * never what the caller sent. Null for no person.
 */
export function actorOf(found: Caller): Record<string, string> | null {
  if (found.kind !== "person") return null;
  const actor: Record<string, string> = { sub: found.sub, name: found.name ?? found.email?.split("@")[0] ?? "" };
  if (found.email !== undefined) actor.email = found.email;
  if (found.picture !== undefined) actor.picture = found.picture;
  return actor;
}

/** Project bodies on R2 through the relay's S3 credentials (db/bodies.ts). */
export const bodyStore = (r2: R2): BodyStore => ({
  async put(key, bytes, contentType) {
    await r2Fetch(r2, "PUT", key, {}, { body: bytes, headers: contentType === null ? {} : { "content-type": contentType } });
  },
  async delete(keys) {
    await Promise.all(keys.map((key) => r2Fetch(r2, "DELETE", key, {}, { allow404: true })));
  },
});

/** `_storage`'s files on R2 for the D1 ports (db/port-kit.ts `FileStore`): read, deleted (a missing one is no error), linked for an hour. */
export const fileStore = (r2: R2): FileStore => ({
  async text(key) {
    const answer = await r2Fetch(r2, "GET", key, {}, { allow404: true });
    return answer.status === 404 ? null : answer.text();
  },
  async delete(keys) {
    await Promise.all(keys.map((key) => r2Fetch(r2, "DELETE", key, {}, { allow404: true })));
  },
  url: (key) => objectUrl(r2, "GET", key, {}, HOUR),
});

/**
 * A port's context live (db/port-kit.ts `livePortCtx`), with R2 when it's set up: `_storage`'s files, and project
 * bodies (a body's download link an hour-long presigned GET, as Convex's `getUrl` was; bodies.ts).
 */
export const portCtx = (db: D1, origin: string, r2: R2 | null = null): PortCtx & { notices: Set<string> } => ({
  ...livePortCtx(db, origin),
  ...(r2 === null ? {} : { files: fileStore(r2), bodies: { url: (key: string) => objectUrl(r2, "GET", key, {}, HOUR), store: bodyStore(r2) } }),
});

async function convex(body: Record<string, unknown>, env: CloudEnv, found: Caller, origin: string): Promise<Response> {
  const kind = body.kind;
  if (typeof kind !== "string" || !CONVEX_KINDS.has(kind)) return json(400, { error: "kind must be query, mutation or action." });
  if (typeof body.path !== "string" || !callable(body.path, kind)) {
    return json(403, { error: "Only the edit: and reviews: functions Edit calls, and Writer's script reads, can be called." });
  }
  if (body.args !== undefined && !isObject(body.args)) return json(400, { error: "args must be an object." });
  if (!env.CONVEX_URL || !env.CONVEX_SERVICE_TOKEN) return json(503, { error: "Convex is not configured on the relay yet." });
  const paused = convexPaused(env);
  if (paused !== null) return paused;
  // A project outside the caller's kinds isn't changed, and only who started it (or an admin) deletes it.
  if (PROJECT_WRITES.has(body.path)) {
    const args = (body.args ?? {}) as Record<string, unknown>;
    if (typeof args.projectId !== "string") return json(400, { error: "args.projectId must be a string." });
    const given = grantedTo(found);
    let row: Record<string, unknown> | null;
    try {
      row = given === null && (body.path !== "edit:deleteProject" || isAdmin(found)) ? null : await projectRow(env, args.projectId);
    } catch (error) {
      return json(502, { error: error instanceof Error ? error.message : String(error) });
    }
    if (row !== null && !mayWork(shapeOf(row.summary), given)) return json(403, { error: UNAVAILABLE });
    if (body.path === "edit:commitProject" && !mayWork(shapeOf(args.summary), given)) return json(403, { error: UNAVAILABLE });
    if (body.path === "edit:deleteProject" && row !== null && !isAdmin(found) && creatorOf(row) !== (found.kind === "person" ? found.sub : null)) {
      return json(403, { error: "Only who started this project, or an admin, can delete it." });
    }
  }
  if (REVIEW_SHARE_CALLS.has(body.path) && !mayShareReviews(found)) return json(403, { error: "Sign in to delete review links." });
  // An edit's review, by its project: only for who may work on that project (Nov 4: any review was anyone's by its project id).
  if (REVIEWS_PATH.test(body.path) && isObject(body.args) && typeof body.args.sourceId === "string") {
    try {
      await mayOpen({ found, env }, body.args.sourceId);
    } catch (error) {
      if (error instanceof Forbidden) return json(403, { error: error.message });
      return json(502, { error: error instanceof Error ? error.message : String(error) });
    }
  }
  // A review is always Edit's from here, whatever the caller says.
  if (REVIEWS_PATH.test(body.path)) body.args = { ...(body.args as object | undefined), app: "edit" };
  // Who started a project comes from the token, never the caller.
  if (body.path === "edit:commitProject") {
    const { actor: _sent, ...args } = (body.args ?? {}) as Record<string, unknown>;
    const actor = env.STAMP_CREATOR === "1" ? actorOf(found) : null;
    body.args = actor === null ? args : { ...args, actor };
  }
  // Who set something aside on Home or left a note on an edit comes from the token too.
  if (body.path === "edit:setLater" || body.path === "edit:addNote" || body.path === "edit:saveLibraryVersion" || body.path === "edit:setLibraryCurrent" || body.path === "edit:archiveLibrary" || body.path === "channels:saveChannel" || body.path === "channels:setChannel" || body.path === "channels:archiveChannel" || body.path === "channels:addPlaceholder" || body.path === "channels:linkChannel" || (body.path.startsWith("groups:") && body.path !== "groups:listGroups")) {
    const { actor: _sent, ...args } = (body.args ?? {}) as Record<string, unknown>;
    const actor = actorOf(found);
    body.args = actor === null ? args : { ...args, actor };
  }
  // The backend state (db/backend.ts): Convex as always; while frozen, writes wait as when the database moved, and
  // reads come from the store it was frozen from; on D1, the function's port answers in Convex's own shape, and
  // everything below treats it as Convex's answer.
  const backend = await backendView(env);
  if (backend.state === "frozen" && kind !== "query") return json(503, { error: PAUSED_MESSAGE });
  let answer: Response;
  if (backend.reads === "d1") {
    if (env.DB === undefined) return json(503, { error: "This relay has no D1 database bound." });
    // A port always knows who's asking (Convex learned it only with CONVEX_CALLER). A failure that isn't the
    // function's own answer (D1 unreachable, a write that kept losing its race) is a 502, as Convex unreachable is,
    // never a thrown Worker. A review it changed is told to that link's open pages (feedback.ts), which on Convex
    // heard of it from their own subscription.
    const ctx = portCtx(env.DB, origin, r2Config(env));
    answer = await portResponse(body.path, kind, ctx, callerless(body.path, withCaller({ CONVEX_CALLER: "1" }, found, body.path, (body.args ?? {}) as Record<string, unknown>)));
    if (answer.status !== 200) return answer;
    await tellChanged(env, ctx.notices);
  } else {
    try {
      answer = await fetch(`${env.CONVEX_URL.replace(/\/+$/, "")}/api/${kind}`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ path: body.path, args: { ...callerless(body.path, withCaller(env, found, body.path, (body.args ?? {}) as Record<string, unknown>)), token: env.CONVEX_SERVICE_TOKEN }, format: "json" }),
      });
    } catch (error) {
      return json(502, { error: `Convex: ${error instanceof Error ? error.message : String(error)}` });
    }
  }
  const text = withoutToken(await answer.text(), env);
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    parsed = undefined;
  }
  // Convex answered (the function ran, or isn't there): its own shape, as 200
  // ({status: "success", value} | {status: "error", errorMessage, errorData}).
  if (isObject(parsed) && parsed.status === "success") {
    // Reads leave out what isn't the caller's kind of video.
    const given = grantedTo(found);
    let value: unknown = parsed.value ?? null;
    if (given !== null && body.path === "edit:listProjects" && Array.isArray(value)) value = value.filter((card) => mayWork(shapeOf(isObject(card) ? card.summary : null), given));
    if (given !== null && body.path === "edit:getProject" && isObject(value) && !mayWork(shapeOf(value.summary), given)) return json(403, { error: UNAVAILABLE });
    // The edits' reviews and notes: only those of projects the caller may work on.
    // With CONVEX_CALLER=1, Convex's reviews:open and reviews:changes already filter by caller (`onlyTheirs`),
    // so skipping the relay's fallback edit:listProjects scan avoids a full table read on every review poll. A port
    // always has the caller, so on D1 they always do.
    if (given !== null && env.CONVEX_CALLER !== "1" && backend.reads !== "d1" && (body.path === "reviews:open" || body.path === "reviews:changes")) {
      const cards = (await backendOf(env)?.projects()) ?? null;
      if (cards === null) return json(502, { error: "Convex couldn't list the projects to see whose reviews these are; Edit asks again." });
      const shapes = new Map(cards.filter(isObject).map((card) => [String(card.projectId ?? ""), card.summary ?? {}]));
      // A review whose project isn't in the cloud (local, or deleted since) stays, as a project not in the cloud is anyone's (mayOpen).
      const seen = (item: unknown) => !isObject(item) || typeof item.sourceId !== "string" || !shapes.has(item.sourceId) || mayWork(shapeOf(shapes.get(item.sourceId)), given);
      if (body.path === "reviews:open" && Array.isArray(value)) value = value.filter(seen);
      if (body.path === "reviews:changes" && isObject(value) && Array.isArray(value.notes)) value = { ...value, notes: value.notes.filter(seen) };
    }
    // Writer's scripts (the handoff's reads): only those the caller may see.
    if (WRITER_READS.has(body.path)) {
      const left = await scriptReadable(body.path, value, env, found);
      if (left instanceof Response) return left;
      value = left;
    }
    return json(200, { status: "success", value });
  }
  const forbidden = forbiddenOf(parsed);
  if (forbidden !== null) return forbidden;
  if (fencedAnswer(parsed)) return json(503, { error: PAUSED_MESSAGE });
  if (isObject(parsed) && parsed.status === "error") {
    return json(200, { status: "error", errorMessage: String(parsed.errorMessage ?? "unknown error").trim(), errorData: parsed.errorData });
  }
  // Anything else (a request Convex refused as {code, message}, a gateway
  // error) comes back as a relay error with Convex's status.
  const message = isObject(parsed) && parsed.code
    ? `${parsed.code}: ${parsed.message ?? ""}`
    : text.slice(0, 500) || `HTTP ${answer.status}`;
  return json(answer.ok ? 502 : answer.status, { error: `Convex: ${message}` });
}

/** Who started a project, as its Convex card says (`createdBy.sub`); null for an older one. */
function creatorOf(row: Record<string, unknown>): string | null {
  const by = row.createdBy;
  return isObject(by) && typeof by.sub === "string" ? by.sub : null;
}

/**
 * Whether every key (or prefix) is one project's review files (`edit/reviews/<project>/…`), the caller may share
 * reviews and work on that project, and Repack has no review for it any more (`reviews:get` is null): what's
 * left of a deleted link, which nothing else reads.
 */
async function deletedReviewFiles(access: Access, keys: string[]): Promise<boolean> {
  const projects = new Set(keys.map((key) => projectOfKey(key)));
  const [project] = [...projects];
  if (projects.size !== 1 || project === null || project === undefined || !keys.every((key) => key.startsWith(`edit/reviews/${project}/`))) return false;
  if (!mayShareReviews(access.found)) return false;
  await mayOpen(access, project);
  return (await reviewOf(access.env, project)) === null;
}

/**
 * A project's own exports (`edit/exports/<project>/<name>`: never footage,
 * never another project's): whoever may work on the project deletes them.
 * Edit drops an export's archive once its review holds the same file as its
 * full-quality download (Sphe, Nov 11: 111 GB of exports were stored twice).
 */
async function ownExports(access: Access, keys: string[]): Promise<boolean> {
  const projects = new Set(keys.map((key) => projectOfKey(key)));
  const [project] = [...projects];
  if (projects.size !== 1 || project === null || project === undefined) return false;
  if (!keys.every((key) => key.startsWith(`edit/exports/${project}/`) && !key.slice(`edit/exports/${project}/`.length).includes("/"))) return false;
  if (project === "playback" || project === "results") return false;
  for (const key of keys) await mayTouch(access, "write", key);
  return true;
}

/** Edit's review of a project (`reviews:get`, as Edit, through the backend; its port on D1), or null when there's none. */
async function reviewOf(env: CloudEnv, projectId: string): Promise<unknown> {
  if (env.DB !== undefined && (await backendView(env)).reads === "d1") {
    const answer = await d1Answer(env.DB, "reviews:get", { app: "edit", sourceId: projectId });
    if (answer.status !== "success") throw new Upstream(`D1: reviews:get: ${String(answer.errorMessage ?? "unknown error")}`);
    return answer.value ?? null;
  }
  const backend = backendOf(env);
  if (backend === null || !env.CONVEX_SERVICE_TOKEN) throw new Upstream("Convex is not configured on the relay yet.");
  return storeAnswer(() => backend.review(projectId));
}

/** A query's port answered as the relay itself (no caller), D1 failing to answer as `Upstream` (502), as Convex unreachable is. */
async function d1Answer(db: D1, path: string, args: Record<string, unknown>): Promise<Record<string, unknown>> {
  try {
    return await answerOf(path, "query", livePortCtx(db, ""), args);
  } catch (error) {
    throw new Upstream(`D1: ${error instanceof Error ? error.message : String(error)}`);
  }
}

/** The backend's answer, its `StoreUnreachable` as this file's `Upstream` (502). */
async function storeAnswer<T>(work: () => Promise<T>): Promise<T> {
  try {
    return await work();
  } catch (error) {
    if (error instanceof StoreUnreachable) throw new Upstream(error.message);
    throw error;
  }
}

/** Footage a whole folder of which may be queued (the footage sweep's: a pieced proxy, an export's cells). */
const FOLDER_PREFIXES = ["edit/originals/", "edit/excerpts/", "edit/proxies/", "edit/pieces/"];
/** Deletes a run makes at most, inside a Worker's subrequests with the queue's own calls beside them. */
const RUN_DELETES = 500;

/** R2 calls a job makes at once: Workers keep six connections open at a time (more only wait), and a job is one invocation. */
const R2_AT_ONCE = 6;

/** `work` on every item, at most `limit` at once, the answers in the items' order; the first failure fails it all (as Promise.all). */
export async function atMost<T, U>(limit: number, items: T[], work: (item: T) => Promise<U>): Promise<U[]> {
  const out: U[] = new Array(items.length);
  let next = 0;
  const worker = async () => {
    for (let at = next++; at < items.length; at = next++) out[at] = await work(items[at]!);
  };
  await Promise.all(Array.from({ length: Math.min(limit, items.length) }, worker));
  return out;
}

/**
 * Empties Edit's own entries from mamagi's cleanup queue (Sphe, Nov 11: old
 * review versions are retired when a new one is shared, and their files were
 * queued for a cleanup only Repack's server ever ran): each due file under
 * `edit/` deleted from R2, then settled; a failure is settled with its error,
 * so the queue tries it again later. A target ending in `/` is a footage
 * folder (the footage sweep's, mamagi footage.ts), emptied a listing at a
 * time and settled once nothing's left. Runs on the relay's schedule.
 *
 * The queue is the backend's now (backend/index.ts `backendNow`: Convex, or
 * D1's `cleanup:due` and `cleanup:settle`; none while frozen): the order holds
 * either way, R2 first and the row after, so a run cut short leaves a row to
 * try again, never files without their row.
 */
export async function emptyCleanups(env: CloudEnv): Promise<{ deleted: number; failed: number }> {
  const r2 = r2Config(env);
  const backend = r2 === null ? null : await backendNow(env, fileStore(r2));
  if (!r2 || backend === null) return { deleted: 0, failed: 0 };
  let deleted = 0;
  let failed = 0;
  // A few pages a run, so a long queue empties over a few runs and a run stays short.
  for (let page = 0; page < 4 && deleted < RUN_DELETES; page++) {
    const due = await backend.cleanupsDue(50, "edit/");
    if (due === null || due.length === 0) break;
    for (const row of due) {
      if (deleted >= RUN_DELETES) break;
      let error: string | null = null;
      try {
        if (row.target.endsWith("/")) {
          if (!validPrefix(row.target) || row.target.split("/").length < 6 || !FOLDER_PREFIXES.some((prefix) => row.target.startsWith(prefix))) throw new Error("not a footage folder under edit/");
          const listed = await (await r2Fetch(r2, "GET", "", { "list-type": "2", prefix: row.target, "max-keys": String(Math.min(1000, RUN_DELETES - deleted)) })).text();
          const keys = [...listed.matchAll(/<Key>([\s\S]*?)<\/Key>/g)].map(([, key]) => unescapeXml(key!)).filter((key) => key.startsWith(row.target) && validKey(key));
          await atMost(R2_AT_ONCE, keys, (key) => r2Fetch(r2, "DELETE", key, {}, { allow404: true }));
          deleted += keys.length;
          if (keys.length === 0 && /<Contents>/.test(listed)) throw new Error("what's under it isn't Edit's footage");
          // More under it: left due, not settled, so the next listing carries on.
          if (xmlValue(listed, "IsTruncated") === "true") continue;
        } else {
          if (!validKey(row.target)) throw new Error("not a key under edit/");
          // The R2 sweep's (r2_sweep.ts): one written since it was planned (uploaded again: keys are their content's) stays.
          if (isSweepKind(row.kind) && (await writtenLately(r2, row.target))) {
            await backend.settleCleanup(row.id, null);
            continue;
          }
          await r2Fetch(r2, "DELETE", row.target, {}, { allow404: true });
          deleted += 1;
        }
      } catch (thrown) {
        error = thrown instanceof Error ? thrown.message : String(thrown);
        failed += 1;
      }
      await backend.settleCleanup(row.id, error);
    }
    if (due.length < 50) break;
  }
  return { deleted, failed };
}

/** Whether `key` was written in the last `FRESH_MS` (null: it's gone already, nothing to keep). */
async function writtenLately(r2: R2, key: string): Promise<boolean> {
  const head = await r2Fetch(r2, "HEAD", key, {}, { allow404: true });
  if (head.status === 404) return false;
  const at = Date.parse(head.headers.get("last-modified") ?? "");
  // Not known when: kept, as one written lately would be.
  return !Number.isFinite(at) || Date.now() - at < FRESH_MS;
}

/** Everything under `edit/` with when it was written, a listing page at a time. */
async function listEdit(r2: R2): Promise<Obj[]> {
  const out: Obj[] = [];
  for (let cursor: string | undefined, pages = 0; pages < 600; pages++) {
    const query: Record<string, string> = { "list-type": "2", prefix: "edit/", "max-keys": "1000", ...(cursor === undefined ? {} : { "continuation-token": cursor }) };
    const text = await (await r2Fetch(r2, "GET", "", query)).text();
    for (const [, item] of text.matchAll(/<Contents>([\s\S]*?)<\/Contents>/g)) {
      out.push({ key: unescapeXml(xmlValue(item!, "Key") ?? ""), size: Number(xmlValue(item!, "Size") ?? 0), at: Date.parse(xmlValue(item!, "LastModified") ?? "") || Date.now() });
    }
    if (xmlValue(text, "IsTruncated") !== "true") return out;
    cursor = unescapeXml(xmlValue(text, "NextContinuationToken") ?? "");
  }
  throw new Error("edit/ listed past 600 pages: stopped, nothing planned");
}

/** Targets and registry marks queued a batch. */
const SWEEP_BATCH = 50;

/**
 * The R2 sweep, once a day (r2_sweep.ts): everything under `edit/` no record still uses, planned on D1 and the project
 * bodies, logged a line a class; a class whose switch is on has its targets queued for the cleanup consumer, with the
 * registry rows naming its footage marked not ready in the same batch. Only on D1 (`d1`, never while frozen): Convex
 * has no part in it. Null: it didn't run.
 */
export async function sweepStorage(env: CloudEnv, now = Date.now()): Promise<SweepPlan | null> {
  const r2 = r2Config(env);
  const db = env.DB;
  if (r2 === null || db === undefined || (await backendState(env)) !== "d1") return null;
  const swept = plan(
    await gather(
      {
        objects: () => listEdit(r2),
        rows: async (sql) => (await db.prepare(sql).all<Record<string, unknown>>()).results,
        text: async (key) => {
          const answer = await r2Fetch(r2, "GET", key, {}, { allow404: true });
          return answer.status === 404 ? null : answer.text();
        },
      },
      now,
    ),
  );
  for (const line of planLines(swept)) console.log(`r2 sweep: ${line}`);
  // A retired review version's files are queued with its row (below), never apart from it.
  const queued = swept.targets.filter((target) => target.class !== "versions" && deletes(target.class, now));
  const ctx = relayPortCtx(db);
  for (let at = 0; at < queued.length; at += SWEEP_BATCH) {
    const some = queued.slice(at, at + SWEEP_BATCH);
    const keys = new Set(some.map((target) => target.key));
    const marks = swept.registry.filter((mark) => keys.has(mark.key));
    await db.batch([
      ...(await Promise.all(some.map((target) => queueCleanup(ctx, kindOf(target.class), target.key)))),
      ...marks.map((mark) => db.prepare(`UPDATE "editMedia" SET "${mark.field}" = 0, "updatedAt" = ? WHERE "${mark.field === "originalReady" ? "originalKey" : "proxyKey"}" = ?`).bind(now, mark.key)),
    ]);
  }
  if (queued.length > 0) console.log(`r2 sweep: ${queued.length} objects queued for deleting`);
  if (deletes("versions", now)) {
    const changed = new Set<string>();
    for (const version of swept.retire) {
      // As an approval retires the others (review-store.ts `retireOthers`): marked deleted, its meta gone, its files
      // queued, in one batch, and only while it's live and not its review's newest (a share or an approval since the
      // plan refuses it: the next run plans again). Through D1's own writes, so the change log keeps the way back.
      try {
        await db.batch([
          guard(db, 'EXISTS (SELECT 1 FROM "reviewVersions" AS "v" WHERE "_id" = ? AND "deletedAt" IS NULL AND "n" < (SELECT max("n") FROM "reviewVersions" WHERE "reviewId" = "v"."reviewId" AND "deletedAt" IS NULL))', version.id),
          db.prepare('UPDATE "reviewVersions" SET "deletedAt" = ?, "meta" = ? WHERE "_id" = ?').bind(now, stringify(null), version.id),
          ...(await Promise.all(version.keys.map((key) => queueCleanup(ctx, kindOf("versions"), key)))),
        ]);
        changed.add(version.reviewId);
      } catch (error) {
        console.error(`r2 sweep: review version ${version.id} (v${version.n}) not retired: ${error instanceof Error ? error.message : String(error)}`);
      }
    }
    if (changed.size > 0) {
      console.log(`r2 sweep: older review versions retired on ${changed.size} reviews`);
      // Their open pages read them again (feedback.ts), and every Edit its reviews (the team's feed, changes.ts).
      const tokens = await db.prepare('SELECT "token" FROM "reviews" WHERE "_id" IN (SELECT "value" FROM json_each(?))').bind(JSON.stringify([...changed])).all<{ token: string }>();
      await tellChanged(env, new Set([...tokens.results.map((row) => `review:${row.token}`), "changed:reviews"]));
    }
  }
  return swept;
}

/**
 * The footage sweep, once a day (mamagi footage.ts, Sphe, Nov 15): what
 * Writer's live scripts keep in Edit's originals is named in their
 * `edit-shared.json` on R2, read here and sent along, since Convex can't read
 * R2. One that can't be read stops the sweep: nothing is cleared on a guess.
 * Off until mamagi's switch is on, it only says what it would clear.
 */
export async function sweepFootage(env: CloudEnv): Promise<unknown> {
  const r2 = r2Config(env);
  const backend = r2 === null ? null : await backendNow(env, fileStore(r2));
  if (!r2 || backend === null) return null;
  const scripts = await backend.scripts();
  if (scripts === null) throw new Error("Writer's scripts couldn't be listed");
  const wanted: { scriptId: string; key: string }[] = [];
  for (const script of scripts as { scriptId?: unknown; deletedAt?: unknown; files?: unknown }[]) {
    if (script.deletedAt !== null && script.deletedAt !== undefined) continue;
    for (const file of Array.isArray(script.files) ? (script.files as { name?: unknown; key?: unknown }[]) : []) {
      if (file.name !== "edit-shared.json" || typeof file.key !== "string" || !writerReadable(file.key)) continue;
      wanted.push({ scriptId: String(script.scriptId), key: file.key });
    }
  }
  // Read `R2_AT_ONCE` at a time (Dec 6: 148 of them, one after another), kept in the scripts' order.
  const writerShared = await atMost(R2_AT_ONCE, wanted, async ({ scriptId, key }) => ({ scriptId, text: (await (await r2Fetch(r2, "GET", key, {})).text()).slice(0, 200_000) }));
  const answer = await backend.sweepFootage(writerShared);
  if (answer === undefined) throw new Error("mamagi's footage:sweep didn't answer");
  return answer;
}

/**
 * Project uploads no commit kept, once a day (Convex's cron "edit orphaned
 * uploads", `edit:sweepUploads`): the relay's to run once the backend is D1
 * (Convex runs its own until then, so this does nothing there). Null: nothing
 * ran.
 */
export async function sweepUploads(env: CloudEnv): Promise<{ removed: number } | null> {
  const r2 = r2Config(env);
  const backend = r2 === null ? null : await backendNow(env, fileStore(r2));
  return backend === null ? null : backend.sweepUploads();
}

/** A project's card from the store the backend state reads (Convex until "d1", then D1's `edit:getProject`). */
async function projectRow(env: CloudEnv, projectId: string): Promise<Record<string, unknown> | null> {
  const backend = await backendReading(env);
  if (backend === null) throw new Upstream("Convex is not configured on the relay yet.");
  return storeAnswer(() => backend.project(projectId));
}

export function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function json(status: number, body: unknown) {
  return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
}

/** What Edit is told while the database moves (db/backend.ts): it reads as offline there, so work is kept and saved after. */
export { PAUSED_MESSAGE };

/**
 * While the database moves to its new home (`CONVEX_PAUSED` "1", Oct 30: off
 * Repack's deployment): every call waits as if offline, so nothing is written
 * to the old one after its data was copied.
 */
export function convexPaused(env: { CONVEX_PAUSED?: string }): Response | null {
  return env.CONVEX_PAUSED === "1" ? json(503, { error: PAUSED_MESSAGE }) : null;
}
