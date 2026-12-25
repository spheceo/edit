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
 *   /v1/cloud/r2/multipart/copy     {key, uploadId, part, from, start, length}  (a part taken out of another of the
 *                                   project's export or review files)      → {etag} | {gone: true}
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
 *   /v1/cloud/scripts/…             Script mode's scripts, their reviews and lessons, under its rules (script_cloud.ts;
 *                                   an older build's and the iPhone app's `OLD_SCRIPT_ROUTE` is the same)
 *
 * The dev relay reads footage its bucket hasn't got from the live relay's, read only (live_footage.ts).
 */
import { allow, burstKey, forbiddenOf, withCaller, type AuthEnv, type Caller, type Permission } from "./auth";
import { bodyRefused, channelRefused, EDIT_CALLS, ideaRefused, isAdmin, LISTABLE, maxExpires, PROJECT_BODIES, PROJECT_WRITES, projectOfKey, reportRefused, WRITABLE } from "./authz";
import { mayUseDrive, NO_DRIVE } from "./google";
import { recoveryCheck } from "./recovery_sources";
import { cancelJob, driveJob, jobStatus, type JobsEnv } from "./jobs";
import { readable as scriptReadable, scriptArgs, scriptCloud, scriptKeyRefused } from "./script_cloud";
import { OLD_SCRIPT_ROUTE, renamedCall, SCRIPT_KEYS } from "./script_names";
import { mediaUrl, type MediaEnv } from "./media";
import { channelCall, channelsLive, liveChannels, type LiveChannelsEnv } from "./live_channels";
import { liveHead, listsThrough, liveList, liveUrl, wroteHere, type LiveFootageEnv } from "./live_footage";
import { lastIdleReport, makeIdleReport, noteRead, r2Lister } from "./footage_use";
import { backendNow, backendReading, StoreUnreachable } from "./backend";
import { receiveUpload, UPLOAD_ROUTE, type BodyStore } from "./db/bodies";
import { mayUsePicture, mayWork, restricted, shapeOf, PROJECT_UNAVAILABLE as UNAVAILABLE } from "./db/access";
import type { D1 } from "./db/d1";
import { livePortCtx, type FileStore, type PortCtx } from "./db/port-kit";
import { answerOf, portResponse } from "./db/ports";
import type { FeedbackEnv } from "./feedback";
import { relayPortCtx } from "./backend/d1";
import { stringify } from "./db/cjson";
import { queueCleanup } from "./db/ports/cleanup";
import { CLEANUP_KIND, DAY } from "./db/ports/footage-plan";
import { SCRIPT_CLEANUP_KIND, scriptFootageTarget } from "./db/ports/script-archive-plan";
import { guard, isStale } from "./db/ports/rows";
import { idleOwners, referenceStamp, sameReferences } from "./db/ports/activity";
import { deletes, freshMs, gather, GRACE, isSweepKind, kindOf, LISTED, plan, planLines, REVIEWS_DONE_DAYS, SHARED_ORIGINAL_MS, type Obj, type SweepPlan } from "./r2_sweep";
import { tellChanged } from "./changes";
import { BadRequest, Forbidden, isObject, json, Upstream } from "./http";
import { encodePath, fileRoutes, importMaster, listObjects, needPartNumber, needUploadId, objectUrl, r2Config, r2Fetch, unescapeXml, wellFormedKey, xmlValue, type R2 } from "./r2";

export interface CloudEnv extends JobsEnv, MediaEnv, LiveChannelsEnv, LiveFootageEnv {
  YOUTUBE_API_KEY?: string;
  /** The environment's D1 database. */
  DB?: D1;
  /** The review links' live pages (feedback.ts), told when a write on D1 changed their review. */
  REVIEWS?: FeedbackEnv["REVIEWS"];
  /** The `Machines` object (machines.ts): told the topics a write on D1 changed, for the team's feed (db/topics.ts). */
  MACHINES?: FeedbackEnv["REVIEWS"];
  /** The day's budgets (index.ts's TranscriptionBudget). */
  BUDGET?: { idFromName(name: string): unknown; get(id: unknown): { fetch(request: Request): Promise<Response> } };
  /** Script mode's cloud calls (1200 a minute per person, wrangler.toml). */
  CLOUD_BURST?: { limit(options: { key: string }): Promise<{ success: boolean }> };
  /** "1": a project's first commit carries who started it (`actor`, from the token). */
  STAMP_CREATOR?: string;
}

const HOUR = 3600;
const DEFAULT_EXPIRES: Record<string, number> = { GET: HOUR, PUT: HOUR, HEAD: HOUR };
/** Subrequests per invocation are limited (50 on the free plan). */
const MAX_DELETE = 40;
const MAX_BODY = 8 * 1024 * 1024;
const CONVEX_KINDS = new Set(["query", "mutation", "action"]);
/** Repack's reviews (always as Edit) and script mode's scripts, read only (the handoff). */
const REVIEWS_PATH = /^reviews:[A-Za-z_][A-Za-z0-9_]*$/;
/**
 * The script reads Edit's handoff makes: the list (an older build's), what changed of it since a cursor (Dec 6),
 * and one script (an older build asks them as `writer:…`, script_names.ts `renamedCall`). `scriptChanges` is asked
 * as the relay itself, so its filter (script_cloud.ts `readable`) can name
 * a changed script the caller may no longer see (`gone`) and the handoff drop it; it sees no more than the list.
 */
export const SCRIPT_READS = new Set(["scripts:listScripts", "scripts:scriptChanges", "scripts:getScript"]);
/** Script mode's own routes (script_cloud.ts). */
const SCRIPT_ROUTE = "/v1/cloud/scripts/";
/** Asked as the relay itself, then left to what the caller may see (above). */
const callerless = (path: string, args: Record<string, unknown>): Record<string, unknown> => {
  const { caller: _sent, ...rest } = args;
  return path === "scripts:scriptChanges" ? rest : args;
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

/** Whether Edit may call Convex function `path` as `kind` through `/v1/cloud/convex` (an older build's calls are checked against it: relay-old-clients.test.ts). */
export const callable = (path: string, kind: string) =>
  EDIT_CALLS.get(path) === kind || (REVIEWS_PATH.test(path) && REVIEW_CALLS.get(path) === kind) || (SCRIPT_READS.has(renamedCall(path)) && kind === "query");

/** Each cloud route's permission: `use` for all of them (accounts' contract v2); null for a route that isn't one. */
function permissionOf(route: string): Permission | null {
  if (route === "convex" || route === "support-config" || route.startsWith("r2/") || route.startsWith("jobs/")) return "use";
  return null;
}

export async function cloud(request: Request, url: URL, env: CloudEnv & AuthEnv, ctx?: { waitUntil(promise: Promise<unknown>): void }): Promise<Response> {
  // Script mode's scripts, reviews and lessons, under its rules (script_cloud.ts), by either route's name.
  const scriptRoute = [SCRIPT_ROUTE, OLD_SCRIPT_ROUTE].find((prefix) => url.pathname.startsWith(prefix));
  if (scriptRoute !== undefined) {
    const found = await allow(request, env, "use", url.pathname.slice("/v1/".length));
    if (found instanceof Response) return found;
    if (env.CLOUD_BURST !== undefined && !(await env.CLOUD_BURST.limit({ key: `scripts:${burstKey(request, found)}` })).success) return json(429, { error: "Too many cloud requests at once; try again in a minute." });
    return scriptCloud(request, url, url.pathname.slice(scriptRoute.length), env, found);
  }
  // Retired Nov 4 (the security audit): the team's Google token no longer leaves the relay.
  if (url.pathname === "/v1/cloud/google/token") return json(410, { error: "This Edit is out of date: update it (Edit → Update) to use Google Drive." });
  // A project's JSON POSTed to the upload URL `edit:uploadUrl` gave (db/bodies.ts): the URL is the grant, as Convex's was.
  // Only D1 gives such URLs: while the backend is Convex there's no such route (one given before a freeze still lands).
  if (url.pathname.startsWith(UPLOAD_ROUTE)) {
    const r2 = r2Config(env);
    if (env.DB === undefined || r2 === null) return json(404, { error: "not found" });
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
    return await handler(body, r2, { found, env, authorization: request.headers.get("authorization") ?? "", ...(ctx === undefined ? {} : { later: (promise: Promise<unknown>) => ctx.waitUntil(promise) }) });
  } catch (error) {
    if (error instanceof BadRequest) return json(400, { error: error.message });
    if (error instanceof Forbidden) return json(403, { error: error.message });
    if (error instanceof Upstream) return json(502, { error: error.message });
    throw error;
  }
}

/** A script's key Edit may read (under `SCRIPT_KEYS` `scripts/`), with the same rules as `validKey`. */
export function scriptFileReadable(key: unknown): key is string {
  return typeof key === "string" && key.startsWith(`${SCRIPT_KEYS}scripts/`) && validKey(`edit/${key.slice(SCRIPT_KEYS.length)}`);
}

/** A key Edit may touch: under `edit/`, no empty, `.` or `..` segments, no control characters. */
export function validKey(key: unknown): key is string {
  return typeof key === "string" && key.startsWith("edit/") && wellFormedKey(key);
}

/** A listing prefix: `edit/` itself or a key-like prefix under it (may end in `/`). */
export function validPrefix(prefix: unknown): prefix is string {
  if (typeof prefix !== "string") return false;
  if (prefix === "edit/") return true;
  return validKey(prefix.endsWith("/") ? prefix.slice(0, -1) : prefix);
}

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
  /** The caller's own sign-in, as sent: the dev relay asks the live one with it (live_footage.ts). */
  authorization?: string;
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
  if (access.found.kind === "person" && !(await mayUsePicture(access.env.DB, access.found, key))) throw new Forbidden(UNAVAILABLE);
  const project = projectOfKey(key);
  if (project !== null) await mayOpen(access, project);
}

/** Projects' summaries as the cloud last said, briefly: a project's files (its chat, covers, research) are presigned many times a minute. */
const projectSummaries = new Map<string, { summary: unknown; createdBy: unknown; at: number }>();
const PROJECT_SUMMARY_MS = 120_000;

/** Tests: forget the summaries kept. */
export function forgetProjects(): void {
  projectSummaries.clear();
}

/** Refuses a project outside the caller's kinds (a project not in the cloud yet is anyone's to start). */
async function mayOpen(access: Access, projectId: string): Promise<void> {
  const found = access.found;
  if (found.kind !== "person" || found.admin) return;
  const id = projectId;
  let kept = restricted(found, "edit") ? undefined : projectSummaries.get(id);
  if (kept === undefined || Date.now() - kept.at >= PROJECT_SUMMARY_MS) {
    const row = await projectRow(access.env, projectId);
    if (!row) return;
    kept = { summary: row.summary ?? {}, createdBy: row.createdBy, at: Date.now() };
    if (projectSummaries.size > 5000) projectSummaries.clear();
    projectSummaries.set(id, kept);
  }
  if (!mayWork(found, shapeOf(kept.summary), kept.createdBy)) throw new Forbidden(UNAVAILABLE);
}

/** Multipart uploads and HEADs (r2.ts), each key checked here; a write's key is dev's from now on (live_footage.ts). */
const files = fileRoutes(async (value, operation, access: Access) => {
  const key = needKey(value);
  await mayTouch(access, operation, key);
  if (operation === "write") wroteHere(key);
  return key;
});

const R2_ROUTES: Record<string, (body: Record<string, unknown>, r2: R2, access: Access) => Promise<Response>> = {
  async url(body, r2, access) {
    const method = body.method === undefined ? "GET" : body.method;
    if (method !== "GET" && method !== "PUT" && method !== "HEAD") throw new BadRequest("method must be GET, PUT or HEAD.");
    // Script mode's scripts (bodies and their files) are read here for the handoff, never written.
    const key = method !== "PUT" && scriptFileReadable(body.key) ? body.key : needKey(body.key);
    if (!key.startsWith(SCRIPT_KEYS)) await mayTouch(access, method === "PUT" ? "write" : "read", key);
    // A script's files, for the handoff: only a script the caller may see (script_cloud.ts).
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
    // The dev relay: footage only prod's bucket has, read from there (live_footage.ts); a PUT is dev's from now on.
    if (method === "PUT") wroteHere(key);
    else if (!key.startsWith(SCRIPT_KEYS)) {
      const live = await liveUrl(access.env, r2, key, body, access.authorization ?? "");
      if (live !== null) return live;
    }
    // A proxy through the relay's edge cache when it's set up and asked for (media.ts), else straight to R2.
    const edge = method === "GET" && body.edge === true ? await mediaUrl(access.env, key, expires) : null;
    // A machine reading footage: its last read kept (footage_use.ts), after the answer.
    if (method === "GET") access.later?.(noteRead(access.env, key));
    const signed = method === "PUT" && importMaster(key) && body.createOnly === true
      ? { "if-none-match": "*" } : undefined;
    return json(200, { url: edge ?? (await objectUrl(r2, method, key, {}, expires, signed)), expires, ...(edge === null ? {} : { edge: true }) });
  },

  ...files,

  // Whether R2 has a key: on the dev relay, prod's word when only prod has it (live_footage.ts).
  async head(body, r2, access) {
    return liveHead(access.env, needKey(body.key), await files.head!(body, r2, access), access.authorization ?? "");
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

  // One part of an upload copied out of a file the project has here already (Dec 25): an edit exported again after a
  // change is nearly all the last one's bytes, moved along a little, and all of it went up again (8 GB is 15 minutes at
  // the team's 8.7 MB/s). The caller knows by the ETag, the part's MD5, whether it's what it asked for. The keys are
  // checked as `copy` checks them. `gone`: the file isn't here any more.
  async "multipart/copy"(body, r2, access) {
    const from = needKey(body.from);
    const key = needKey(body.key);
    if (copyProject(from, key) === null) throw new BadRequest("Only a project's own exports and review files are copied, within that project.");
    const uploadId = needUploadId(body.uploadId);
    const part = needPartNumber(body.part);
    const { start, length } = body;
    if (typeof start !== "number" || typeof length !== "number" || !Number.isSafeInteger(start) || !Number.isSafeInteger(length) || start < 0 || length < 1 || length > COPY_PART) throw new BadRequest("start and length must be a stretch of the file.");
    await mayTouch(access, "read", from);
    await mayTouch(access, "write", from);
    await mayTouch(access, "write", key);
    const signed = { "x-amz-copy-source": `/${encodePath(r2.bucket)}/${encodePath(from)}`, "x-amz-copy-source-range": `bytes=${start}-${start + length - 1}` };
    const answer = await r2Fetch(r2, "PUT", key, { partNumber: String(part), uploadId }, { signed, allow404: true });
    if (answer.status === 404) return json(200, { gone: true });
    const text = await answer.text();
    const etag = xmlValue(text, "ETag");
    if (text.includes("<Error>") || etag === undefined) throw new Upstream(`R2: ${xmlValue(text, "Code") ?? "Error"}: ${xmlValue(text, "Message") ?? text.slice(0, 300)}`);
    return json(200, { etag: unescapeXml(etag) });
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
    if (!isAdmin(access.found) && !body.prefix.startsWith(LISTABLE) && !(await projectFonts(access, body.prefix)) && !(await deletedReviewFiles(access, [body.prefix]))) throw new Forbidden(`Only ${LISTABLE} can be listed.`);
    const prefix = body.prefix;
    const own = (cursor: unknown) => listObjects(r2, prefix, cursor, (key) => key.startsWith("edit/") && !key.startsWith(PROJECT_BODIES));
    // The dev relay: a source's analysis prod has listed after dev's own (live_footage.ts).
    return listsThrough(access.env, prefix, body.cursor) ? liveList(access.env, prefix, body.cursor, own, access.authorization ?? "") : own(body.cursor);
  },
};

/** What R2 copies in one request (5 GiB less a little), and the parts a bigger file is copied in. */
const COPY_WHOLE = 5 * 1024 ** 3 - 1024 ** 2;
const COPY_PART = 1024 ** 3;

/**
 * The project both keys of a copy are files of (its exports, `edit/exports/<p>/<name>` or in a folder named by a hash,
 * as the Rust server keeps them, or its review's, `edit/reviews/<p>/…`), or null.
 */
export function copyProject(from: string, to: string): string | null {
  const of = (key: string) => /^edit\/exports\/(?!playback\/|results\/)([^/]+)\/(?:[0-9a-f]{32}\/|[0-9a-f]{64}\/)?[^/]+$/.exec(key)?.[1] ?? /^edit\/reviews\/([^/]+)\/.+$/.exec(key)?.[1] ?? null;
  const project = of(from);
  return project !== null && project === of(to) && from !== to ? project : null;
}

export function needKey(key: unknown): string {
  if (!validKey(key)) throw new BadRequest("key must be a path under edit/ (no empty, . or .. segments).");
  return key;
}

// --- Convex ---------------------------------------------------------------------

/**
 * Calls an `edit:` function (or a `reviews:` one, as Edit, or one of
 * script mode's reads) with the service token added to its args.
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
  async exists(key) {
    return (await r2Fetch(r2, "HEAD", key, {}, { allow404: true })).status !== 404;
  },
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
  body.path = renamedCall(body.path);
  if (typeof body.path !== "string" || !callable(body.path, kind)) {
    return json(403, { error: "Only the edit: and reviews: functions Edit calls, and script mode's reads, can be called." });
  }
  if (body.args !== undefined && !isObject(body.args)) return json(400, { error: "args must be an object." });
  if (env.DB === undefined) return json(503, { error: "This relay has no D1 database bound." });
  // A project outside the caller's kinds isn't changed, and only who started it (or an admin) deletes it.
  if (PROJECT_WRITES.has(body.path)) {
    const args = (body.args ?? {}) as Record<string, unknown>;
    if (typeof args.projectId !== "string") return json(400, { error: "args.projectId must be a string." });
    if (found.kind !== "person") return json(403, { error: UNAVAILABLE });
    let row: Record<string, unknown> | null;
    try {
      row = found.admin ? null : await projectRow(env, args.projectId);
    } catch (error) {
      return json(502, { error: error instanceof Error ? error.message : String(error) });
    }
    if (row !== null && !mayWork(found, shapeOf(row.summary), row.createdBy)) return json(403, { error: UNAVAILABLE });
    if (body.path === "edit:commitProject" && !mayWork(found, shapeOf(args.summary), row ? row.createdBy : found)) return json(403, { error: UNAVAILABLE });
    if (body.path === "edit:deleteProject" && row !== null && !isAdmin(found) && creatorOf(row) !== found.sub) {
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
    const actor = env.STAMP_CREATOR === "1" || (found.kind === "person" && restricted(found, "edit")) ? actorOf(found) : null;
    body.args = actor === null ? args : { ...args, actor };
  }
  // Who set something aside on Home or left a note on an edit comes from the token too.
  if (body.path === "edit:setLater" || body.path === "edit:addNote" || body.path === "edit:saveLibraryVersion" || body.path === "edit:setLibraryCurrent" || body.path === "edit:archiveLibrary" || body.path === "channels:saveChannel" || body.path === "channels:setChannel" || body.path === "channels:archiveChannel" || body.path === "channels:addPlaceholder" || body.path === "channels:linkChannel" || (body.path.startsWith("groups:") && body.path !== "groups:listGroups")) {
    const { actor: _sent, ...args } = (body.args ?? {}) as Record<string, unknown>;
    const actor = actorOf(found);
    body.args = actor === null ? args : { ...args, actor };
  }
  const ctx = portCtx(env.DB, origin, r2Config(env));
  const args = (body.args ?? {}) as Record<string, unknown>;
  const signed = SCRIPT_READS.has(body.path) ? callerless(body.path, scriptArgs(body.path, found, args)) : withCaller(found, args);
  const answer = await portResponse(body.path, kind, ctx, signed);
  if (answer.status !== 200) return answer;
  await tellChanged(env, ctx.notices);
  const text = await answer.text();
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    parsed = undefined;
  }
  if (isObject(parsed) && parsed.status === "success") {
    // The D1 project ports already checked the row before returning a card or signing its body.
    let value: unknown = parsed.value ?? null;
    if ((body.path === "edit:commitProject" || body.path === "edit:deleteProject") && isObject(body.args)) projectSummaries.delete(String(body.args.projectId));
    // Script mode's scripts (the handoff's reads): only those the caller may see.
    if (SCRIPT_READS.has(body.path)) {
      const left = await scriptReadable(body.path, value, env, found);
      if (left instanceof Response) return left;
      value = left;
    }
    return json(200, { status: "success", value });
  }
  const forbidden = forbiddenOf(parsed);
  if (forbidden !== null) return forbidden;
  if (isObject(parsed) && parsed.status === "error") {
    return json(200, { status: "error", errorMessage: String(parsed.errorMessage ?? "unknown error").trim(), errorData: parsed.errorData });
  }
  const message = isObject(parsed) && parsed.code
    ? `${parsed.code}: ${parsed.message ?? ""}`
    : text.slice(0, 500) || `HTTP ${answer.status}`;
  return json(answer.ok ? 502 : answer.status, { error: `D1: ${message}` });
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
 * Whether `prefix` is the fonts of a project the caller may work on (fonts/project.rs `prefix`). Dec 21: only admins
 * could list them, so for anyone else a shared project's own fonts never came down and its text was drawn in another.
 */
async function projectFonts(access: Access, prefix: string): Promise<boolean> {
  const project = /^edit\/exports\/(?!playback\/|results\/)([^/]+)\/fonts\/$/.exec(prefix)?.[1];
  if (project === undefined) return false;
  await mayOpen(access, project);
  return true;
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

/** Edit's review of a project (`reviews:get`, on D1), or null when there's none. */
async function reviewOf(env: CloudEnv, projectId: string): Promise<unknown> {
  if (env.DB === undefined) throw new Upstream("This relay has no D1 database bound.");
  const answer = await d1Answer(env.DB, "reviews:get", { app: "edit", sourceId: projectId });
  if (answer.status !== "success") throw new Upstream(`D1: reviews:get: ${String(answer.errorMessage ?? "unknown error")}`);
  return answer.value ?? null;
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
    const live = await readyAgain(env.DB, due.filter((row) => isSweepKind(row.kind)).map((row) => row.target));
    for (const row of due) {
      if (deleted >= RUN_DELETES) break;
      if (live.has(row.target)) {
        await backend.settleCleanup(row.id, null);
        continue;
      }
      let error: string | null = null;
      try {
        if (row.target.endsWith("/")) {
          if (!validPrefix(row.target) || row.target.split("/").length < 6 || !FOLDER_PREFIXES.some((prefix) => row.target.startsWith(prefix))) throw new Error("not a footage folder under edit/");
          const listed = await (await r2Fetch(r2, "GET", "", { "list-type": "2", prefix: row.target, "max-keys": String(Math.min(1000, RUN_DELETES - deleted)) })).text();
          const entries = [...listed.matchAll(/<Contents>([\s\S]*?)<\/Contents>/g)].map(([, item]) => ({
            key: unescapeXml(xmlValue(item!, "Key") ?? ""),
            at: Date.parse(xmlValue(item!, "LastModified") ?? ""),
            etag: unescapeXml(xmlValue(item!, "ETag") ?? ""),
          }));
          if (entries.some(({ key }) => !key.startsWith(row.target) || !validKey(key))) throw new Error("unexpected key in footage folder");
          // A restored source may already have recreated the same folder.
          // In that case leave it to a future plan, even on a retried page.
          if (entries.every(({ at }) => at < Math.floor(row.createdAt / 1000) * 1000)) {
            const removed = await atMost(R2_AT_ONCE, entries, ({ key, etag }) => removeGeneration(r2, key, etag));
            deleted += removed.filter(Boolean).length;
            if (removed.every(Boolean) && xmlValue(listed, "IsTruncated") === "true") continue;
          }
        } else {
          if (!validKey(row.target)) throw new Error("not a key under edit/");
          // A review file a live version names again since it was queued stays (Dec 17: a re-share replaced in place wrote
          // `languages` without their `fullKey`s, which queued es/full.mp4 and de/full.mp4; Edit copied the new files to
          // the same keys minutes later and named them again, and this deleted them, so the page's Download found nothing).
          if (row.target.startsWith("edit/reviews/") && env.DB !== undefined && (await namedByLiveReview(env.DB, row.target))) {
            await backend.settleCleanup(row.id, null);
            continue;
          }
          if (row.kind === CLEANUP_KIND || isSweepKind(row.kind)) {
            // Wanted again since this batch was read (media.ts `keepFootage` drops its row).
            if (env.DB !== undefined && !(await stillQueued(env.DB, row.id))) continue;
            if (await removeOldCopy(r2, row.target, row.kind, row.createdAt)) deleted += 1;
          } else {
            await r2Fetch(r2, "DELETE", row.target, {}, { allow404: true });
            deleted += 1;
          }
        }
      } catch (thrown) {
        error = thrown instanceof Error ? thrown.message : String(thrown);
        failed += 1;
      }
      await backend.settleCleanup(row.id, error);
    }
    if (due.length < 50) break;
  }
  // An archived script's footage (db/ports/script-archive.ts): only what the archive queued, each a footage file under
  // a script's own `SCRIPT_KEYS` `scripts/<id>/files/`, never a folder, a body or a small file.
  for (let page = 0; page < 4 && deleted < RUN_DELETES; page++) {
    const due = await backend.cleanupsDue(50, `${SCRIPT_KEYS}scripts/`);
    if (due === null || due.length === 0) break;
    for (const row of due) {
      if (deleted >= RUN_DELETES) break;
      let error: string | null = null;
      try {
        if (row.kind !== SCRIPT_CLEANUP_KIND || !scriptFootageTarget(row.target)) throw new Error("not an archived script's footage");
        if (await removeOldCopy(r2, row.target, row.kind, row.createdAt)) deleted += 1;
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

/** Whether a cleanup is still waiting: bringing its footage back drops it. */
async function stillQueued(db: D1, id: string): Promise<boolean> {
  return (await db.prepare('SELECT 1 FROM "cleanup" WHERE "_id" = ?').bind(id).first()) !== null;
}

/**
 * Which of `keys` the registry says are ready: queueing one marks it not ready (`sweepStorage`), so somebody has used
 * it since, with the same object still there (its time and ETag unchanged, so `removeOldCopy` can't tell).
 */
async function readyAgain(db: D1 | undefined, keys: string[]): Promise<Set<string>> {
  if (db === undefined || keys.length === 0) return new Set();
  const rows = await db
    .prepare(`SELECT "value" AS "key" FROM json_each(?) WHERE "value" IN (SELECT "proxyKey" FROM "editMedia" WHERE "proxyReady" = 1) OR "value" IN (SELECT "originalKey" FROM "editMedia" WHERE "originalReady" = 1)`)
    .bind(JSON.stringify(keys))
    .all<{ key: string }>();
  return new Set(rows.results.map((row) => row.key));
}

/** Whether a live review version names `key`: its video, its poster, or any key in its meta (a language's included). */
async function namedByLiveReview(db: D1, key: string): Promise<boolean> {
  const row = await db
    .prepare('SELECT 1 FROM "reviewVersions" WHERE "deletedAt" IS NULL AND ("key" = ? OR "posterKey" = ? OR instr("meta", ?) > 0) LIMIT 1')
    .bind(key, key, JSON.stringify(key))
    .first();
  return row !== null;
}

/** Compare against the original queue time, even after a long outage.
 * R2 timestamps have second precision. Keep an ambiguous same-second upload. */
async function removeOldCopy(r2: R2, key: string, kind: string, queued: number): Promise<boolean> {
  const head = await r2Fetch(r2, "HEAD", key, {}, { allow404: true });
  if (head.status === 404) return false;
  const at = Date.parse(head.headers.get("last-modified") ?? "");
  if (!(at < Math.floor(queued / 1000) * 1000) || (isSweepKind(kind) && Date.now() - at < freshMs(kind))) return false;
  return removeGeneration(r2, key, head.headers.get("etag"));
}

/** Deletes `key` only while it's still the file `etag` names. */
export async function removeGeneration(r2: R2, key: string, etag: string | null): Promise<boolean> {
  if (!etag) throw new Error("R2 returned no ETag for the queued file.");
  const answer = await r2Fetch(r2, "DELETE", key, {}, {
    allow404: true, allow412: true, signed: { "if-match": etag },
  });
  return answer.ok;
}

/** What the sweep may take under `edit/` (r2_sweep.ts `LISTED`) with when it was written, a listing page at a time. */
async function listEdit(r2: R2): Promise<Obj[]> {
  const out: Obj[] = [];
  let pages = 0;
  for (const prefix of LISTED) {
    for (let cursor: string | undefined; ; pages++) {
      if (pages >= 600) throw new Error("edit/ listed past 600 pages: stopped, nothing planned");
      const query: Record<string, string> = { "list-type": "2", prefix, "max-keys": "1000", ...(cursor === undefined ? {} : { "continuation-token": cursor }) };
      const text = await (await r2Fetch(r2, "GET", "", query)).text();
      for (const [, item] of text.matchAll(/<Contents>([\s\S]*?)<\/Contents>/g)) {
        out.push({ key: unescapeXml(xmlValue(item!, "Key") ?? ""), size: Number(xmlValue(item!, "Size") ?? 0), at: Date.parse(xmlValue(item!, "LastModified") ?? "") || Date.now() });
      }
      if (xmlValue(text, "IsTruncated") !== "true") break;
      cursor = unescapeXml(xmlValue(text, "NextContinuationToken") ?? "");
    }
  }
  return out;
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
  if (r2 === null || db === undefined) return null;
  const stamp = await referenceStamp(db);
  const swept = plan(
    await gather(
      {
        objects: () => listEdit(r2),
        canRestore: recoveryCheck(env),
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
  const queued = swept.targets.filter((target) => target.class !== "versions" && target.class !== "full" && deletes(target.class, now));
  const ctx = relayPortCtx(db);
  for (let at = 0; at < queued.length; at += SWEEP_BATCH) {
    const some = queued.slice(at, at + SWEEP_BATCH);
    const keys = new Set(some.map((target) => target.key));
    const marks = swept.registry.filter((mark) => keys.has(mark.key));
    const owners = [...new Set(some.flatMap((target) => target.owners ?? []))];
    const scriptIds = [...new Set(some.flatMap((target) => target.scriptIds ?? []))];
    const retained = some.flatMap(({ backing: row, scriptIds }) => row ? [[row.id, row.originalKey, row.size, row.proxyKey, scriptIds ? row.updatedAt : null]] : []);
    try {
      await db.batch([
        sameReferences(db, stamp),
        ...(owners.length ? [idleOwners(db, "edit", owners, now - GRACE.intermediates, now)] : []),
        ...(scriptIds.length ? [idleOwners(db, "script", scriptIds, now - SHARED_ORIGINAL_MS, now)] : []),
        // The source must still be complete. Updating a neighbouring preview
        // in an earlier queue batch can change updatedAt on the same row.
        ...(retained.length ? [guard(db, `NOT EXISTS (SELECT 1 FROM json_each(?) j WHERE NOT EXISTS (
          SELECT 1 FROM "editMedia" WHERE "_id" = json_extract(j.value, '$[0]') AND "originalReady" = 1
            AND "originalKey" = json_extract(j.value, '$[1]') AND "size" = json_extract(j.value, '$[2]')
            AND "proxyKey" IS json_extract(j.value, '$[3]')
            AND (json_extract(j.value, '$[4]') IS NULL OR ("updatedAt" = json_extract(j.value, '$[4]') AND "proxyReady" = 0))))`, JSON.stringify(retained))] : []),
        ...(await Promise.all(some.map((target) => queueCleanup(ctx, kindOf(target.class), target.key)))),
        // By primary key and still naming the object, to avoid scanning all media for each mark.
        ...marks.map((mark) => db.prepare(`UPDATE "editMedia" SET "${mark.field}" = 0, "updatedAt" = ? WHERE "_id" IN (SELECT "value" FROM json_each(?)) AND "${mark.field === "originalReady" ? "originalKey" : "proxyKey"}" = ?`).bind(now, JSON.stringify(mark.ids), mark.key)),
      ]);
    } catch (error) {
      if (!isStale(error)) throw error;
      console.log(`r2 sweep: references or activity changed. Queued ${at} objects, deferring the rest.`);
      return swept;
    }
  }
  if (queued.length > 0) console.log(`r2 sweep: ${queued.length} objects queued for deleting`);
  const changed = new Set<string>();
  if (deletes("versions", now)) {
    for (const version of swept.retire) {
      // As an approval retires the others (review-store.ts `retireOthers`): marked deleted, its meta gone, its files
      // queued, in one batch, and only while it's live and not its review's newest (a share or an approval since the
      // plan refuses it: the next run plans again). Through D1's own writes, so the change log keeps the way back.
      try {
        await db.batch([
          sameReferences(db, stamp),
          idleOwners(db, "edit", [version.projectId], now - REVIEWS_DONE_DAYS * DAY, now),
          guard(db, 'EXISTS (SELECT 1 FROM "reviewVersions" AS "v" WHERE "_id" = ? AND "deletedAt" IS NULL AND "n" < (SELECT max("n") FROM "reviewVersions" WHERE "reviewId" = "v"."reviewId" AND "deletedAt" IS NULL))', version.id),
          db.prepare('UPDATE "reviewVersions" SET "deletedAt" = ?, "meta" = ? WHERE "_id" = ?').bind(now, stringify(null), version.id),
          ...(await Promise.all(version.keys.map((key) => queueCleanup(ctx, kindOf("versions"), key)))),
        ]);
        changed.add(version.reviewId);
      } catch (error) {
        console.error(`r2 sweep: review version ${version.id} (v${version.n}) not retired: ${error instanceof Error ? error.message : String(error)}`);
      }
    }
  }
  if (deletes("full", now)) {
    for (const version of swept.unfull) {
      // Its meta rewritten with `fullKey` null and its full-quality file queued, in one batch, only while the version is
      // live and its meta is still what the plan read (a share or a late full upload since refuses it: the next run plans again).
      try {
        await db.batch([
          sameReferences(db, stamp),
          idleOwners(db, "edit", [version.projectId], now - REVIEWS_DONE_DAYS * DAY, now),
          guard(db, 'EXISTS (SELECT 1 FROM "reviewVersions" WHERE "_id" = ? AND "deletedAt" IS NULL AND "meta" = ?)', version.id, version.meta),
          db.prepare('UPDATE "reviewVersions" SET "meta" = ? WHERE "_id" = ?').bind(version.next, version.id),
          await queueCleanup(ctx, kindOf("full"), version.key),
        ]);
        changed.add(version.reviewId);
      } catch (error) {
        console.error(`r2 sweep: review version ${version.id}'s full-quality file not let go: ${error instanceof Error ? error.message : String(error)}`);
      }
    }
  }
  if (changed.size > 0) {
    console.log(`r2 sweep: review versions retired or let go of their full-quality file on ${changed.size} reviews`);
    // Their open pages read them again (feedback.ts), and every Edit its reviews (the team's feed, changes.ts).
    const tokens = await db.prepare('SELECT "token" FROM "reviews" WHERE "_id" IN (SELECT "value" FROM json_each(?))').bind(JSON.stringify([...changed])).all<{ token: string }>();
    await tellChanged(env, new Set([...tokens.results.map((row) => `review:${row.token}`), "changed:reviews"]));
  }
  return swept;
}

/**
 * The footage sweep, once a day (mamagi footage.ts, Sphe, Nov 15): what
 * live scripts keep in Edit's originals is named in their
 * `edit-shared.json` on R2, read here and sent along, since Convex can't read
 * R2. One that can't be read stops the sweep: nothing is cleared on a guess.
 * Off until mamagi's switch is on, it only says what it would clear.
 */
export async function sweepFootage(env: CloudEnv): Promise<unknown> {
  const r2 = r2Config(env);
  const backend = r2 === null ? null : await backendNow(env, { ...fileStore(r2), canRestore: recoveryCheck(env) });
  if (!r2 || backend === null) return null;
  const scripts = await backend.scripts();
  if (scripts === null) throw new Error("The scripts couldn't be listed");
  const wanted: { scriptId: string; key: string }[] = [];
  for (const script of scripts as { scriptId?: unknown; deletedAt?: unknown; files?: unknown }[]) {
    if (script.deletedAt !== null && script.deletedAt !== undefined) continue;
    for (const file of Array.isArray(script.files) ? (script.files as { name?: unknown; key?: unknown }[]) : []) {
      if (file.name !== "edit-shared.json" || typeof file.key !== "string" || !scriptFileReadable(file.key)) continue;
      wanted.push({ scriptId: String(script.scriptId), key: file.key });
    }
  }
  // Read `R2_AT_ONCE` at a time (Dec 6: 148 of them, one after another), kept in the scripts' order.
  const scriptShared = await atMost(R2_AT_ONCE, wanted, async ({ scriptId, key }) => {
    const text = await (await r2Fetch(r2, "GET", key, {})).text();
    if (!Array.isArray(JSON.parse(text))) throw new Error("Unreadable shared footage list.");
    return { scriptId, text };
  });
  const answer = await backend.sweepFootage(scriptShared);
  if (answer === undefined) throw new Error("mamagi's footage:sweep didn't answer");
  return answer;
}

/** Where the script archive keeps, between runs, why each script it read waits (db/ports/script-archive.ts `known`). */
const ARCHIVE_KNOWN = `${SCRIPT_KEYS}archive/known.json`;

/**
 * Idle scripts' footage archived, once a day beside the footage sweep (db/ports/script-archive.ts): its report, or
 * null when there's no D1 or R2 here. What it learned of the scripts that wait is kept on R2 for the next run.
 */
export async function archiveScripts(env: CloudEnv): Promise<unknown> {
  const r2 = r2Config(env);
  const backend = r2 === null ? null : await backendNow(env, { ...fileStore(r2), canRestore: recoveryCheck(env) });
  if (!r2 || backend === null) return null;
  let known: unknown = [];
  try {
    const kept = await r2Fetch(r2, "GET", ARCHIVE_KNOWN, {}, { allow404: true });
    if (kept.status !== 404) known = JSON.parse(await kept.text()) as unknown;
  } catch {
    known = [];
  }
  const fits = (one: unknown) => {
    const entry = one as Record<string, unknown> | null;
    return typeof entry === "object" && entry !== null && typeof entry.scriptId === "string" && typeof entry.changedAt === "number" && typeof entry.why === "string" && Object.keys(entry).length === 3;
  };
  const answer = await backend.archiveScripts(Array.isArray(known) ? known.filter(fits) : []);
  if (answer === undefined) throw new Error("footage:archiveScripts didn't answer");
  const { known: next, ...report } = (answer ?? {}) as Record<string, unknown>;
  if (Array.isArray(next)) await r2Fetch(r2, "PUT", ARCHIVE_KNOWN, {}, { body: JSON.stringify(next), headers: { "content-type": "application/json" } });
  return report;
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

/** A project's card from D1 (`edit:getProject`). */
async function projectRow(env: CloudEnv, projectId: string): Promise<Record<string, unknown> | null> {
  const backend = await backendReading(env);
  if (backend === null) throw new Upstream("This relay has no D1 database bound.");
  return storeAnswer(() => backend.project(projectId));
}
