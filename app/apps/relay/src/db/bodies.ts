import { editsVideo, forbidden } from "./access";
import type { D1, D1Statement } from "./d1";
import { callerOf, fail, newRowId, type Port, type PortCtx, type PortError } from "./port-kit";

/**
 * Project bodies on R2 (D1_REWRITE.md, "Project bodies"), with the protocol
 * every installed Edit speaks unchanged (server/src/cloud_projects.ts `push`):
 * `edit:uploadUrl` with `{}` gives a URL; Edit POSTs the project JSON there
 * with no sign-in of its own (the URL is the grant), gets `{storageId}` back,
 * and commits that id with its base revision.
 *
 * - `edit:uploadUrl` (a port) reserves a `_storage` id (a Convex id of that
 *   table, ids.ts) and a one-use secret, kept hashed in `_uploads`, an hour,
 *   as Convex's upload URLs last; the URL is `<relay>/v1/cloud/bodies/<id>?s=<secret>`.
 * - The POST (`receiveUpload`) spends the URL (the `_uploads` row deleted, so
 *   it takes one upload), stores the bytes as an immutable object under that
 *   opaque id (`edit/projects/uploads/<id>`, never under a project or a
 *   revision, so two saves racing from one revision can't overwrite each
 *   other's bytes; the upload names no project, so its key can't either), and
 *   writes the `_storage` row with Convex's fields (SHA-256 as base64, size,
 *   content type) and who uploaded it.
 * - The commit (step 3's `edit:commitProject` port) checks `attachRefusal`
 *   (the body is there, isn't another project's, is the committer's own and
 *   fresh) and attaches it in the commit's own batch (`attach`, guarded, so it
 *   attaches only what's still unattached or already this project's).
 * - A body is read only through its project's authorised path: `getProject`
 *   (after its access check) hands out `bodyUrl`, a presigned GET of the
 *   object, as Convex's `bodyUrl` was. The generic R2 routes refuse
 *   `edit/projects/` outright (authz.ts `bodyRefused`), admins included.
 * - Bodies Convex stored come over with their `_storage` ids (the loader), so
 *   an id handed out before the switch and committed after it finds its copy.
 * - `sweepBodies` deletes uploads never attached and never committed after a
 *   day (Convex's `edit:sweepUploads`); an attached body is kept (old
 *   revisions too, until the way back is retired).
 */

export const BODIES = "edit/projects/";
export const bodyKey = (storageId: string) => `${BODIES}uploads/${storageId}`;
export const UPLOAD_ROUTE = "/v1/cloud/bodies/";
/** How long an upload URL takes its upload. */
export const UPLOAD_MS = 60 * 60_000;
/** How long after its upload a body may still be attached by a commit; the sweep waits twice this, so it never deletes one a commit could still attach. */
export const ATTACH_MS = 12 * 3_600_000;
export const ORPHAN_MS = 2 * ATTACH_MS;
/** Far over any project's JSON (Dec: the largest on dev is ~1.7 MB). */
export const MAX_BODY_BYTES = 64 * 1024 * 1024;

/** Where bytes go: R2 through the relay's S3 credentials live (cloud.ts), the R2 binding in tests and scripts. */
export interface BodyStore {
  put(key: string, bytes: Uint8Array<ArrayBuffer>, contentType: string | null): Promise<void>;
  delete(keys: string[]): Promise<void>;
}

export type StoredBody = { _id: string; _creationTime: number; sha256: string; size: number; contentType: string | null; key: string; uploadedBy: string | null; projectId: string | null };

const hex = (bytes: Uint8Array) => Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
const sha256 = async (bytes: Uint8Array<ArrayBuffer>) => new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
const base64 = (bytes: Uint8Array) => btoa(String.fromCharCode(...bytes));
const uuid = (bytes: Uint8Array) => {
  const h = hex(bytes);
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-4${h.slice(13, 16)}-${((parseInt(h.charAt(16), 16) & 3) | 8).toString(16)}${h.slice(17, 20)}-${h.slice(20, 32)}`;
};

/** `edit:uploadUrl`: where to POST a project's JSON before committing it. */
export const uploadUrlPort: [string, Port] = [
  "edit:uploadUrl",
  {
    kind: "mutation",
    async run(ctx, args) {
      const caller = callerOf(args);
      if (caller && !editsVideo(caller)) throw forbidden("Your account doesn't edit video: an admin can give you a kind of video at accounts.spheceo.com.");
      return await uploadUrl(ctx, caller?.sub ?? "");
    },
  },
];

export async function uploadUrl(ctx: PortCtx, by: string): Promise<string> {
  const storageId = await newRowId(ctx, "_storage");
  const secret = hex(ctx.random(32));
  const now = ctx.now();
  await ctx.db
    .prepare('INSERT INTO "_uploads" ("storageId", "secretHash", "by", "createdAt", "expiresAt") VALUES (?, ?, ?, ?, ?)')
    .bind(storageId, hex(await sha256(new TextEncoder().encode(secret))), by, now, now + UPLOAD_MS)
    .run();
  return `${ctx.origin}${UPLOAD_ROUTE}${storageId}?s=${secret}`;
}

const answer = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

/** The POST to an upload URL: the bytes stored once, as `{storageId}` (Convex's answer). */
export async function receiveUpload(request: Request, url: URL, db: D1, store: BodyStore, ctx: { now(): number; random(length: number): Uint8Array }): Promise<Response> {
  if (request.method !== "POST") return answer(405, { error: "POST the project's JSON to its upload URL." });
  const storageId = url.pathname.slice(UPLOAD_ROUTE.length);
  const secret = url.searchParams.get("s") ?? "";
  if (!/^[0-9a-z]{31,37}$/.test(storageId) || !/^[0-9a-f]{64}$/.test(secret)) return answer(404, { error: "Not an upload URL." });
  const length = Number(request.headers.get("content-length") ?? "0");
  if (length > MAX_BODY_BYTES) return answer(413, { error: "That project is too large to upload." });
  const now = ctx.now();
  // The URL is spent here, whatever happens next: one upload each.
  const claimed = await db
    .prepare('DELETE FROM "_uploads" WHERE "storageId" = ? AND "secretHash" = ? AND "expiresAt" > ? RETURNING "by"')
    .bind(storageId, hex(await sha256(new TextEncoder().encode(secret))), now)
    .first<{ by: string }>();
  if (claimed === null) return answer(404, { error: "This upload URL has expired or was used already: ask for another." });
  const bytes = new Uint8Array(await request.arrayBuffer());
  if (bytes.length > MAX_BODY_BYTES) return answer(413, { error: "That project is too large to upload." });
  const contentType = request.headers.get("content-type");
  const key = bodyKey(storageId);
  await store.put(key, bytes, contentType);
  await db
    .prepare('INSERT INTO "_storage" ("_id", "_creationTime", "sha256", "size", "contentType", "internalId", "key", "uploadedBy", "projectId", "attachedAt") VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL, NULL)')
    .bind(storageId, now, base64(await sha256(bytes)), bytes.length, contentType, uuid(ctx.random(16)), key, claimed.by === "" ? null : claimed.by)
    .run();
  return answer(200, { storageId });
}

export async function storedBody(db: D1, storageId: string): Promise<StoredBody | null> {
  return db.prepare('SELECT "_id", "_creationTime", "sha256", "size", "contentType", "key", "uploadedBy", "projectId" FROM "_storage" WHERE "_id" = ?').bind(storageId).first<StoredBody>();
}

/**
 * Why a commit of `projectId` by `sub` may not take this body (null: it may):
 * none stored (`missing_body`, as Convex), another project's, someone else's
 * upload, or uploaded longer ago than a commit follows its upload.
 */
export function attachRefusal(body: StoredBody | null, commit: { projectId: string; sub: string; now: number }): PortError | null {
  if (body === null) return fail("missing_body", "The uploaded body was not found.");
  if (body.projectId !== null && body.projectId !== commit.projectId) return fail("invalid", "That upload already belongs to another project.");
  if (body.projectId === null && body.uploadedBy !== null && body.uploadedBy !== commit.sub) return fail("invalid", "That upload is someone else's.");
  if (body.projectId === null && body.uploadedBy !== null && commit.now - body._creationTime > ATTACH_MS) return fail("missing_body", "The uploaded body was not found.");
  return null;
}

/** The commit's statement attaching a body: only one unattached or already this project's (0 rows changed: lost a race; the commit's later statements guard on it). */
export function attach(db: D1, storageId: string, projectId: string, now: number): D1Statement {
  return db.prepare('UPDATE "_storage" SET "projectId" = ?, "attachedAt" = coalesce("attachedAt", ?) WHERE "_id" = ? AND ("projectId" IS NULL OR "projectId" = ?)').bind(projectId, now, storageId, projectId);
}

/** A project's body to download: a presigned GET of its object (`getProject`'s `bodyUrl`, after its access check). */
export async function bodyUrl(body: StoredBody, presign: (key: string, seconds: number) => Promise<string>): Promise<string> {
  return presign(body.key, 3600);
}

/** Uploads never attached nor committed after `ORPHAN_MS`, and spent or expired upload URLs: deleted, the bytes first. */
export async function sweepBodies(db: D1, store: BodyStore, now: number, most = 100): Promise<{ deleted: number }> {
  await db.prepare('DELETE FROM "_uploads" WHERE "expiresAt" <= ?').bind(now).run();
  const orphan = '"projectId" IS NULL AND "_creationTime" < ? AND NOT EXISTS (SELECT 1 FROM "editProjects" WHERE "editProjects"."body" = "_storage"."_id")';
  const found = await db.prepare(`SELECT "_id", "key" FROM "_storage" WHERE ${orphan} LIMIT ?`).bind(now - ORPHAN_MS, most).all<{ _id: string; key: string }>();
  if (found.results.length === 0) return { deleted: 0 };
  // Bytes first: a row whose bytes are gone is still an orphan the next sweep finds; bytes without a row nobody would.
  await store.delete(found.results.map((row) => row.key));
  const ids = found.results.map((row) => row._id);
  await db.batch(ids.map((id) => db.prepare(`DELETE FROM "_storage" WHERE "_id" = ? AND ${orphan}`).bind(id, now - ORPHAN_MS)));
  return { deleted: ids.length };
}
