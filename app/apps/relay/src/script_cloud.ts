/**
 * Script mode's cloud: every script's body and files on R2 under
 * `SCRIPT_KEYS` (script_names.ts), and its index in D1 (the `scripts:` ports,
 * db/ports/scripts.ts). The rules are read from the Edit sign-in: a script is seen only by who writes
 * its kind (`scripts.*`) or edits its style (`edit.*`, the handoff), as
 * Script mode and Edit's script list already hide the rest on the Mac (Nov 4,
 * Sphe: "if we've given someone X permissions, their account literally cannot
 * access anything else"; reading had been open to anyone who may use Edit).
 * Writing needs script work of the script's own kind, and the shared lessons
 * `review.lessons` (Edit's manifest lists them, ids unchanged). Sharing a
 * script for review is anyone's who may write it (Sphe, Nov 6: "anyone signed
 * in should be able to share for review"; it had needed `review.share`).
 *
 *   /v1/cloud/scripts/r2/url | multipart/create | multipart/urls | multipart/complete | multipart/abort | head | delete | list
 *   /v1/cloud/scripts/convex   {kind, path: "scripts:…" | "reviews:…" | "edit:getMedia|putMedia", args?}
 *
 * Older builds and the iPhone app call the same routes under `OLD_SCRIPT_ROUTE`
 * and the functions as `writer:…` (script_names.ts `renamedCall`): both are
 * answered as these. A script's reviews stay under the review site's app for
 * scripts (`app` is forced to `SCRIPT_APP`), and the footage registry is Edit's own (`edit:getMedia`,
 * `edit:putMedia`, and keys under `edit/originals/` and `edit/analysis/`:
 * presigned URLs, multipart and head, never delete or list). Problem reports
 * under `REPORTS` are put by anyone, read only by an admin.
 */
import { forbiddenOf, withCaller, type Caller } from "./auth";
import { holdsAnyChannel, holdsChannel, onChannel } from "./authz";
import { type CloudEnv } from "./cloud";
import { BadRequest, isObject, Upstream, json } from "./http";
import { fileRoutes, listObjects, objectUrl, r2Config, r2Fetch, wellFormedKey, type R2 } from "./r2";
import { livePortCtx, portResponse, portValue } from "./db/ports";
import { tellChanged } from "./changes";
import { renamedCall, SCRIPT_APP, SCRIPT_KEYS } from "./script_names";

const HOUR = 3600;
const MAX_DELETE = 40;
const MAX_BODY = 8 * 1024 * 1024;
const CONVEX_KINDS = new Set(["query", "mutation", "action"]);

/**
 * The functions Script mode calls, and what each needs beyond `use`: `script`
 * = the work the script is (its kind, from its summary), `any` = some kind of
 * script work, `admin`, `review` = who may write the script (its review, by
 * its sourceId), or a capability id. Nothing else is reachable.
 */
export const SCRIPT_FUNCTIONS: Record<string, string> = {
  "scripts:listScripts": "read",
  // What changed since a cursor (Dec 6): newer builds ask this, falling back to listScripts where Convex hasn't it yet.
  "scripts:scriptChanges": "read",
  "scripts:getScript": "read",
  "scripts:commitScript": "script",
  "scripts:deleteScript": "script",
  "scripts:clearRestore": "any",
  "reviews:open": "read",
  "reviews:changes": "read",
  "reviews:get": "read",
  "reviews:checkIn": "read",
  "reviews:publish": "review",
  "reviews:approve": "review",
  "reviews:unapprove": "review",
  "reviews:claim": "review",
  "reviews:release": "review",
  "reviews:resolve": "review",
  "reviews:reply": "review",
  "reviews:note": "review",
  "reviews:deleteNote": "review",
  "reviews:check": "review",
  "reviews:setMeta": "review",
  "reviews:compress": "review",
  "reviews:remove": "review",
  "edit:getMedia": "read",
  "edit:putMedia": "any",
};

export const REPORTS = `${SCRIPT_KEYS}reports/`;
/** The shared lessons Script mode's builds read: only someone who may teach writes them. */
export const LESSONS_KEY = `${SCRIPT_KEYS}lessons.json`;
/** Edit's prefixes Script mode may read and write, for the footage and transcripts it shares with Edit mode. */
const SHARED_PREFIXES = ["edit/originals/", "edit/analysis/"];

/** What the caller was granted: an admin, or their capabilities. */
export type Grants = { admin: boolean; perms: Set<string> };

export function grantsOf(found: Caller): Grants {
  if (found.kind !== "person") return { admin: false, perms: new Set() };
  return { admin: found.admin, perms: new Set(found.perms) };
}

const has = (grants: Grants, id: string) => grants.admin || grants.perms.has(id);
const anyWork = (grants: Grants) => grants.admin || [...grants.perms].some((perm) => perm.startsWith("scripts."));
/** Writes scripts at all: a `scripts.*` capability, or a channel given to them, whose scripts are theirs with it (Sphe, Nov 21). */
const writesAtAll = (grants: Grants) => anyWork(grants) || holdsAnyChannel(grants.perms);

/**
 * The channel a script's summary names, when it's a channel's (Edit V2's):
 * it is the channel's alone (Sphe, Nov 21: "a channel
 * I've given a person access to should be all they need"; Edit's script/can.ts
 * `isChannelScript`, `sees`). Who was given the channel, in full or by its
 * label, sees and writes it, whatever kinds of script they write; nobody else
 * does, whatever kinds they write (it had been judged by its kind alone here,
 * with the channel left to mamagi). Null: no channel's, the kinds rule.
 */
export function channelOfScript(summary: unknown): string | null {
  return isObject(summary) && onChannel(summary.channel) ? summary.channel : null;
}

/**
 * Whether the caller may commit or delete a script that says it is `summary`.
 * `undefined` (a commit that says nothing of what it is) needs a kind of
 * script, as before: a channel given never makes a script of no channel.
 */
export function mayDoScriptWork(summary: unknown, grants: Grants): boolean {
  if (grants.admin) return true;
  if (summary === undefined) return anyWork(grants);
  const channel = channelOfScript(summary);
  if (channel !== null) return holdsChannel(grants.perms, channel);
  const work = workOf(summary);
  return work ? has(grants, work) : anyWork(grants);
}

/** The work a script is, from its summary, as Script mode's can.ts reads it. */
export function workOf(summary: unknown): string | null {
  if (!isObject(summary)) return null;
  const kind = typeof summary.kind === "string" ? summary.kind : "interrogation";
  if (summary.compilation === true) return kind === "courtroom" ? "scripts.courtroom-compilation" : kind === "foia" ? "scripts.foia-compilation" : "scripts.interrogation-compilation";
  return ["interrogation", "foia", "courtroom"].includes(kind) ? `scripts.${kind}` : null;
}

const refuse = (what: string) => json(403, { error: `Your account can't ${what}. Ask an admin at accounts.spheceo.com.` });

export const SCRIPT_UNAVAILABLE = "This script isn't available to your account: ask an admin at accounts.spheceo.com.";

/** The work a script is, exactly as Script mode's can.ts reads it (no kind, or one it doesn't know: an interrogation). */
export function scriptWork(summary: unknown): string {
  const given = isObject(summary) ? summary : {};
  const kind = typeof given.kind === "string" ? given.kind : "interrogation";
  if (given.compilation === true) return kind === "courtroom" ? "scripts.courtroom-compilation" : kind === "foia" ? "scripts.foia-compilation" : "scripts.interrogation-compilation";
  return kind === "foia" ? "scripts.foia" : kind === "courtroom" ? "scripts.courtroom" : "scripts.interrogation";
}

/** The Edit style a script is made into, as Edit's script list reads it (script_handoff.rs); null before it has a kind. */
export function scriptEditStyle(summary: unknown): string | null {
  const given = isObject(summary) ? summary : {};
  if (typeof given.kind !== "string" || given.kind === "") return null;
  return given.kind === "courtroom" ? "courtroom" : given.kind === "foia" ? "bodycam" : "interrogation";
}

const editsAny = (grants: Grants) => [...grants.perms].some((perm) => perm.startsWith("edit."));

/**
 * Whether the caller may see a script with this summary: who writes its kind,
 * or who edits its style (Edit's list offers it to them to start the edit).
 * `undefined`: a script the cloud doesn't list yet (its first upload), seen by
 * anyone who writes or edits at all.
 */
export function mayReadScript(summary: unknown, found: Caller): boolean {
  const grants = grantsOf(found);
  if (found.kind !== "person") return false;
  if (grants.admin) return true;
  if (summary === undefined) return writesAtAll(grants) || editsAny(grants);
  const channel = channelOfScript(summary);
  if (channel !== null) return holdsChannel(grants.perms, channel);
  if (grants.perms.has(scriptWork(summary))) return true;
  const style = scriptEditStyle(summary);
  return style === null ? editsAny(grants) : grants.perms.has(`edit.${style}`);
}

/** Whether the caller may change a script with this summary (`undefined`: not in the cloud yet, anyone who writes scripts, a channel's included). */
export function mayWriteScript(summary: unknown, grants: Grants): boolean {
  if (grants.admin) return true;
  if (summary === undefined) return writesAtAll(grants);
  const channel = channelOfScript(summary);
  return channel !== null ? holdsChannel(grants.perms, channel) : grants.perms.has(scriptWork(summary));
}

/** The script a key belongs to: its body and files, or its review's. Null for Script mode's shared keys (the lessons, reports). */
export function scriptOfKey(key: string): string | null {
  if (!key.startsWith(SCRIPT_KEYS)) return null;
  return /^(?:scripts|reviews)\/([^/]+)\//.exec(key.slice(SCRIPT_KEYS.length))?.[1] ?? null;
}

/** Scripts' summaries as the cloud last said, briefly: Script mode presigns a script's files many times a minute. */
const scriptRows = new Map<string, { summary: unknown; at: number }>();
const SCRIPT_ROW_MS = 120_000;

/** A script's summary in the cloud (`undefined`: no such script yet), or null when the cloud couldn't say (refused, never guessed). */
export async function scriptSummary(env: CloudEnv, scriptId: string): Promise<{ summary: unknown } | null> {
  const id = scriptId;
  const kept = scriptRows.get(id);
  if (kept !== undefined && Date.now() - kept.at < SCRIPT_ROW_MS) return { summary: kept.summary };
  const row = await convexValue(env, "query", "scripts:getScript", { scriptId });
  if (row === undefined) return null;
  const summary = row === null || (isObject(row) && row.deletedAt !== undefined && row.deletedAt !== null) ? undefined : isObject(row) ? (row.summary ?? {}) : undefined;
  if (scriptRows.size > 5000) scriptRows.clear();
  scriptRows.set(id, { summary, at: Date.now() });
  return { summary };
}

/** Tests: forget the summaries kept. */
export function forgetScripts(): void {
  scriptRows.clear();
}

/** Why the caller may not read (or write) the script `key` belongs to, as a response; null when they may. */
export async function scriptKeyRefused(env: CloudEnv, found: Caller, key: string, write: boolean): Promise<Response | null> {
  const scriptId = scriptOfKey(key);
  if (scriptId === null) return null;
  const grants = grantsOf(found);
  if (grants.admin) return null;
  const known = await scriptSummary(env, scriptId);
  if (known === null) return json(502, { error: "Convex couldn't say whose script that is; Edit asks again." });
  const allowed = write ? mayWriteScript(known.summary, grants) : mayReadScript(known.summary, found);
  return allowed ? null : json(403, { error: SCRIPT_UNAVAILABLE });
}

/** A key Script mode may delete: under `SCRIPT_KEYS`, well formed. */
export const scriptKey = (key: unknown): key is string => typeof key === "string" && key.startsWith(SCRIPT_KEYS) && wellFormedKey(key);

/** A key Script mode may read or write: its own, or Edit's shared footage and transcripts. */
export const sharedKey = (key: unknown): key is string => typeof key === "string" && (key.startsWith(SCRIPT_KEYS) || SHARED_PREFIXES.some((prefix) => key.startsWith(prefix))) && wellFormedKey(key);

/** A listing prefix: `SCRIPT_KEYS` itself or a key-like prefix under it. */
export const scriptPrefix = (prefix: unknown): prefix is string => typeof prefix === "string" && (prefix === SCRIPT_KEYS || scriptKey(prefix.endsWith("/") ? prefix.slice(0, -1) : prefix));

function needKey(key: unknown): string {
  if (!scriptKey(key)) throw new BadRequest(`key must be a path under ${SCRIPT_KEYS} (no empty, . or .. segments).`);
  return key;
}

function needSharedKey(key: unknown): string {
  if (!sharedKey(key)) throw new BadRequest(`key must be a path under ${SCRIPT_KEYS}, edit/originals/ or edit/analysis/ (no empty, . or .. segments).`);
  return key;
}

/** Script mode's routes, `route` the part after `/v1/cloud/scripts/` (or an older build's `OLD_SCRIPT_ROUTE`). */
export async function scriptCloud(request: Request, url: URL, route: string, env: CloudEnv, found: Caller): Promise<Response> {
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
  const grants = grantsOf(found);
  if (route === "convex") return convex(body, env, found, grants, url.origin);
  const handler = route.startsWith("r2/") && Object.hasOwn(R2_ROUTES, route.slice(3)) ? R2_ROUTES[route.slice(3)] : undefined;
  if (!handler) return json(404, { error: "not found" });
  // Reading is everyone's; writing needs script work, and the lessons the teaching capability.
  const writes = route === "r2/delete" || route.startsWith("r2/multipart/") || (route === "r2/url" && body.method === "PUT");
  const touched = route === "r2/delete" ? (Array.isArray(body.keys) ? body.keys : []) : route === "r2/list" ? [] : [body.key];
  const reports = touched.some((key) => typeof key === "string" && key.startsWith(REPORTS));
  const listsReports = route === "r2/list" && typeof body.prefix === "string" && (body.prefix === SCRIPT_KEYS || body.prefix.startsWith(REPORTS.slice(0, -1)));
  if ((reports || listsReports) && !grants.admin) {
    // A report is put in one request; reading, listing or deleting them is an admin's.
    if (!(route === "r2/url" && body.method === "PUT" && touched.length === 1)) return refuse("read the team's problem reports");
  } else if (writes) {
    // A teacher's (Dec 17: one Teacher switch, `agent.teach`; `review.lessons` was its Script mode half).
    if (touched.includes(LESSONS_KEY) && !has(grants, "agent.teach") && !has(grants, "review.lessons")) return refuse("change the shared lessons");
    // A channel given is script work too (Nov 21): which script's files is each key's own check below.
    if (!writesAtAll(grants)) return refuse("write scripts");
  }
  // A script's own files (its body, its review's): only for who may see it, and written only by who writes its kind.
  if (route === "r2/list" && !grants.admin) {
    const prefix = typeof body.prefix === "string" ? body.prefix : "";
    if (scriptOfKey(prefix) === null) return refuse("list Script mode's files");
    touched.push(prefix);
  }
  for (const key of new Set(touched.filter((one): one is string => typeof one === "string"))) {
    const refused = await scriptKeyRefused(env, found, key, writes);
    if (refused !== null) return refused;
  }
  const r2 = r2Config(env);
  if (!r2) return json(503, { error: "Cloud storage is not configured on the relay yet." });
  try {
    return await handler(body, r2);
  } catch (error) {
    if (error instanceof BadRequest) return json(400, { error: error.message });
    if (error instanceof Upstream) return json(502, { error: error.message });
    throw error;
  }
}

const R2_ROUTES: Record<string, (body: Record<string, unknown>, r2: R2) => Promise<Response>> = {
  async url(body, r2) {
    const key = needSharedKey(body.key);
    const method = body.method === undefined ? "GET" : body.method;
    if (method !== "GET" && method !== "PUT" && method !== "HEAD") throw new BadRequest("method must be GET, PUT or HEAD.");
    let expires = HOUR;
    if (body.expires !== undefined) {
      if (typeof body.expires !== "number" || !Number.isInteger(body.expires) || body.expires <= 0) throw new BadRequest("expires must be a whole number of seconds.");
      expires = Math.min(body.expires, HOUR);
    }
    return json(200, { url: await objectUrl(r2, method, key, {}, expires), expires });
  },

  ...fileRoutes(needSharedKey),

  async delete(body, r2) {
    if (!Array.isArray(body.keys) || body.keys.length > MAX_DELETE) throw new BadRequest(`keys must list at most ${MAX_DELETE} keys.`);
    const keys = body.keys.map(needKey);
    await Promise.all(keys.map((key) => r2Fetch(r2, "DELETE", key, {}, { allow404: true })));
    return json(200, { ok: true, deleted: keys.length });
  },

  async list(body, r2) {
    if (!scriptPrefix(body.prefix)) throw new BadRequest(`prefix must start with ${SCRIPT_KEYS}.`);
    return listObjects(r2, body.prefix, body.cursor, (key) => key.startsWith(SCRIPT_KEYS));
  },
};

/** Who started a script, from the verified sign-in: what commitScript records on its first commit. */
function actorOf(found: Caller): Record<string, string> | null {
  if (found.kind !== "person") return null;
  const actor: Record<string, string> = { sub: found.sub, name: found.name ?? found.email?.split("@")[0] ?? "", email: found.email ?? "" };
  if (found.picture) actor.picture = found.picture;
  return actor;
}

/**
 * Calls a `scripts:` function (an older build's `writer:` one under its new name, a `reviews:` one as script mode, or
 * Edit's footage registry) on the store the backend
 * state names (db/backend.ts): Convex with the service token added to its args, as always; while frozen, writes wait
 * (PAUSED_MESSAGE) and reads still come from Convex; on D1, the function's port (db/ports/scripts.ts and the other
 * areas') answers in Convex's own shape, its change log written in the same transaction, and everything after treats
 * it as Convex's answer.
 */
async function convex(body: Record<string, unknown>, env: CloudEnv, found: Caller, grants: Grants, origin: string): Promise<Response> {
  const kind = body.kind;
  if (typeof kind !== "string" || !CONVEX_KINDS.has(kind)) return json(400, { error: "kind must be query, mutation or action." });
  body.path = renamedCall(body.path);
  if (typeof body.path !== "string" || !Object.hasOwn(SCRIPT_FUNCTIONS, body.path)) return json(403, { error: "That function isn't one Script mode calls." });
  if (body.args !== undefined && !isObject(body.args)) return json(400, { error: "args must be an object." });
  if (env.DB === undefined) return json(503, { error: "This relay has no D1 database bound." });
  const needs = SCRIPT_FUNCTIONS[body.path]!;
  const args = { ...((body.args as Record<string, unknown> | undefined) ?? {}) };
  // Footage (putMedia) is for who writes scripts at all, a channel's included (Nov 21); clearing a script's restore is
  // for who writes scripts of any kind, or that script's channel.
  if (needs === "any" && !grants.admin && body.path === "scripts:clearRestore" && !anyWork(grants)) {
    if (typeof args.scriptId !== "string") return json(400, { error: "args.scriptId must be a string." });
    const known = await scriptSummary(env, args.scriptId);
    if (known === null) return json(502, { error: "Convex: couldn't look the script up." });
    const channel = channelOfScript(known.summary);
    if (channel === null || !holdsChannel(grants.perms, channel)) return refuse("write scripts");
  } else if (needs === "any" && !writesAtAll(grants)) return refuse("write scripts");
  if (needs === "admin" && !grants.admin) return refuse("do that: it's for admins");
  if (needs.includes(".") && !has(grants, needs)) return refuse("do that");
  if (needs === "script" && !grants.admin) {
    // A commit says what it is; a delete is checked against what the script is in the cloud.
    let summary: unknown = args.summary;
    if (body.path === "scripts:deleteScript") {
      const row = await convexValue(env, "query", "scripts:getScript", { scriptId: args.scriptId });
      if (row === undefined) return json(502, { error: "Convex: couldn't look the script up." });
      summary = row === null ? undefined : isObject(row) ? row.summary : null;
    }
    // A delete of a script the cloud doesn't have has nothing to judge, and deletes nothing: anyone who writes scripts at all.
    const allowed = summary === undefined && body.path === "scripts:deleteScript" ? writesAtAll(grants) : mayDoScriptWork(summary, grants);
    if (!allowed) return refuse(summary === undefined ? "write scripts" : "change scripts of that kind");
    // A commit over a script already in the cloud: only one of the committer's own kind (never another kind's, retitled as theirs).
    if (body.path === "scripts:commitScript") {
      if (typeof args.scriptId !== "string") return json(400, { error: "args.scriptId must be a string." });
      const known = await scriptSummary(env, args.scriptId);
      if (known === null) return json(502, { error: "Convex: couldn't look the script up." });
      if (!mayWriteScript(known.summary, grants)) return refuse("change scripts of that kind");
    }
  }
  // A script's review, by its script: seen by who may see the script, shared and fixed by who writes it.
  if (body.path.startsWith("reviews:") && !grants.admin && typeof args.sourceId === "string") {
    const known = await scriptSummary(env, args.sourceId);
    if (known === null) return json(502, { error: "Convex: couldn't look the script up." });
    const allowed = needs === "read" ? mayReadScript(known.summary, found) : mayWriteScript(known.summary, grants);
    if (!allowed) return json(403, { error: SCRIPT_UNAVAILABLE });
  }
  if (body.path === "scripts:getScript" && typeof args.scriptId !== "string") return json(400, { error: "args.scriptId must be a string." });
  // A script's review is always under the scripts' app from here, whatever the caller says.
  if (body.path.startsWith("reviews:")) args.app = SCRIPT_APP;
  // Who started a script comes from the verified sign-in, never from the caller (commitScript keeps it on create only).
  if (body.path === "scripts:commitScript") {
    delete args.actor;
    const actor = env.STAMP_CREATOR === "1" ? actorOf(found) : null;
    if (actor !== null) args.actor = actor;
  }
  const ctx = livePortCtx(env.DB, origin);
  const answer = await portResponse(body.path, kind, ctx, withCaller(found, args));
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
    const value = await readable(body.path, parsed.value ?? null, env, found);
    return value instanceof Response ? value : json(200, { status: "success", value });
  }
  const forbidden = forbiddenOf(parsed);
  if (forbidden !== null) return forbidden;
  if (isObject(parsed) && parsed.status === "error") return json(200, { status: "error", errorMessage: String(parsed.errorMessage ?? "unknown error").trim(), errorData: parsed.errorData });
  const message = isObject(parsed) && parsed.code ? `${parsed.code}: ${parsed.message ?? ""}` : text.slice(0, 500) || `HTTP ${answer.status}`;
  return json(answer.ok ? 502 : answer.status, { error: `D1: ${message}` });
}

/**
 * What a read gives back, left to what the caller may see: the scripts list
 * (and what changed of it) without other kinds' scripts, a script of another kind refused, and the
 * script reviews' lists (`reviews:open`, `reviews:changes`) without other
 * kinds' reviews and notes. An admin sees everything. Also Edit's route's
 * (cloud.ts: the handoff's script reads).
 */
export async function readable(path: string, value: unknown, _env: CloudEnv, found: Caller): Promise<unknown> {
  if (grantsOf(found).admin) return value;
  if (path === "scripts:listScripts") return Array.isArray(value) ? value.filter((row) => isObject(row) && mayReadScript(row.summary ?? {}, found)) : value;
  if (path === "scripts:scriptChanges") {
    if (!isObject(value) || !Array.isArray(value.scripts)) return value;
    const seen = (row: unknown) => isObject(row) && mayReadScript(row.summary ?? {}, found);
    // A changed script the caller may no longer see (moved to a channel they weren't given): its id alone, so a list
    // kept from changes drops it (the handoff's). Only where it was asked as the relay itself (Edit's route); the
    // whole list needs none.
    const gone = value.full === true ? [] : value.scripts.flatMap((row) => (!seen(row) && isObject(row) && typeof row.scriptId === "string" ? [row.scriptId] : []));
    return { ...value, scripts: value.scripts.filter(seen), ...(gone.length > 0 ? { gone } : {}) };
  }
  if (path === "scripts:getScript") return isObject(value) && !mayReadScript(value.summary ?? {}, found) ? json(403, { error: SCRIPT_UNAVAILABLE }) : value;
  return value;
}

/** One call's value from D1 as the relay itself (undefined when it failed). */
async function convexValue(env: CloudEnv, kind: string, path: string, args: Record<string, unknown>): Promise<unknown> {
  return env.DB === undefined ? undefined : portValue(env.DB, kind, path, args);
}
