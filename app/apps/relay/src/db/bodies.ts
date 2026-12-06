import { editsVideo, forbidden } from "./access";
import type { D1, D1Statement } from "./d1";
import { callerOf, fail, newRowId, only, type BodyStore, type Port, type PortCtx, type PortError } from "./port-kit";

export type { BodyStore };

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
 * - The commit (`edit:commitProject`, ports/projects.ts) checks
 *   `attachRefusal` (the body is there, is the committer's own and fresh)
 *   and attaches it in the commit's own batch (`attach`), after Convex's own
 *   checks (lease, owner, base revision), all guarded on what it read
 *   (occ.ts), so two commits racing for one revision can't both land.
 * - A body is read only through its project's authorised path: `getProject`
 *   (after its access check) hands out `bodyUrl`, a presigned GET of the
 *   object, as Convex's `bodyUrl` was. The generic R2 routes refuse
 *   `edit/projects/` outright (authz.ts `bodyRefused`), admins included.
 * - A body a commit replaces, or a deleted project's, loses its `_storage` row
 *   in that commit's batch, as Convex deleted the file: nothing hands it out
 *   again and the change log records it. Its bytes stay on R2 under their
 *   opaque key until the way back is retired (D1_REWRITE.md, "The way back").
 * - Bodies Convex stored come over with their `_storage` ids (the loader), so
 *   an id Convex handed out before the switch and committed after it finds
 *   its copy: the copy map is the id itself, and a copied body has no
 *   uploader, so `attachRefusal`'s freshness doesn't apply to it; one never
 *   attached is swept a day after its upload like any other (the window). An
 *   upload POSTed to Convex after the switch's last copy isn't here: its
 *   commit is refused `missing_body`, and Edit's next save uploads again,
 *   here.
 * - `sweepBodies` (the relay's daily cron on D1) is Convex's `edit:sweepUploads`
 *   (ports/projects.ts) page after page: uploads a day old that no project
 *   keeps, their rows first, then their bytes; and spent or expired upload URLs.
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


export type StoredBody = { _id: string; _creationTime: number; sha256: string; size: number; contentType: string | null; key: string; uploadedBy: string | null; projectId: string | null };

const hex = (bytes: Uint8Array) => Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
const sha256 = async (bytes: Uint8Array<ArrayBuffer>) => new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
const base64 = (bytes: Uint8Array) => btoa(String.fromCharCode(...bytes));
const uuid = (bytes: Uint8Array) => {
  const h = hex(bytes);
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-4${h.slice(13, 16)}-${((parseInt(h.slice(16, 17), 16) & 3) | 8).toString(16)}${h.slice(17, 20)}-${h.slice(20, 32)}`;
};

/** `edit:uploadUrl`: where to POST a project's JSON before committing it. */
export const uploadUrlPort: [string, Port] = [
  "edit:uploadUrl",
  {
    kind: "mutation",
    async run(ctx, args) {
      only(args, ["caller"]);
      const caller = callerOf(args);
      if (caller && !editsVideo(caller)) throw forbidden("Your account doesn't edit video: an admin can give you a kind of video at accounts.spheceo.com.");
      return await uploadUrl(ctx, caller?.sub ?? "");
    },
  },
];

export async function uploadUrl(ctx: PortCtx, by: string): Promise<string> {
  const storageId = await newRowId(ctx, "_storage");
  const secret = hex((ctx.own ?? ctx.random)(32));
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
  if (body === null) return uploadRefusal(body, commit);
  return ownedElsewhere(body, commit.projectId) ? fail("invalid", "That upload already belongs to another project.") : uploadRefusal(body, commit);
}

/** Whether a body is attached to a project other than `projectId` (Convex's "already belongs to another project", with its `by_body` owner). */
export const ownedElsewhere = (body: StoredBody, projectId: string) => body.projectId !== null && body.projectId !== projectId;

/**
 * Why a commit may not take this upload, as the commit checks it where Convex
 * checks the file is there: none stored (`missing_body`, Convex's own), or
 * one not attached yet that someone else uploaded, or uploaded longer ago
 * than a commit follows its upload (D1's: a URL is the only grant, so its
 * body is only for who asked for it, and only while fresh). Null: it may.
 */
export function uploadRefusal(body: StoredBody | null, commit: { projectId: string; sub: string; now: number }): PortError | null {
  if (body === null) return fail("missing_body", "The uploaded body was not found.");
  if (body.projectId === null && body.uploadedBy !== null && body.uploadedBy !== commit.sub) return fail("invalid", "That upload is someone else's.");
  if (body.projectId === null && body.uploadedBy !== null && commit.now - body._creationTime > ATTACH_MS) return fail("missing_body", "The uploaded body was not found.");
  return null;
}

/** The commit's statement attaching a body: only one unattached or already this project's (the commit's `unless` has checked it is). */
export function attach(db: D1, storageId: string, projectId: string, now: number): D1Statement {
  return db.prepare('UPDATE "_storage" SET "projectId" = ?, "attachedAt" = coalesce("attachedAt", ?) WHERE "_id" = ? AND ("projectId" IS NULL OR "projectId" = ?)').bind(projectId, now, storageId, projectId);
}

/** How many stored files a sweep page looks at (Convex's `edit:sweepUploads`). */
export const SWEEP_PAGE = 200;

/**
 * One page of Convex's `edit:sweepUploads`: of the stored files made before
 * `cutoff`, in creation order after `cursor`, the project JSON no project
 * keeps (an upload never committed, or one that lost a conflict) is deleted:
 * its row first, guarded so a body attached since stays, then its bytes. A
 * row gone with its bytes left (R2 failed) is never handed out again; bytes
 * gone with a row left would be. `continueCursor`: where the next page starts.
 */
export async function sweepPage(db: D1, store: Pick<BodyStore, "delete">, page: { cutoff: number; numItems: number; cursor: string | null }): Promise<{ removed: number; isDone: boolean; continueCursor: string }> {
  const after = page.cursor === null ? null : /^(-?[\d.e+]+)\|([0-9a-z]+)$/.exec(page.cursor);
  const rows = (
    await db
      .prepare(`SELECT "_id", "_creationTime", "contentType", "key" FROM "_storage" WHERE "_creationTime" < ?${after === null ? "" : ' AND ("_creationTime" > ? OR ("_creationTime" = ? AND "_id" > ?))'} ORDER BY "_creationTime", "_id" LIMIT ?`)
      .bind(page.cutoff, ...(after === null ? [] : [Number(after[1]), Number(after[1]), after[2]]), page.numItems + 1)
      .all<{ _id: string; _creationTime: number; contentType: string | null; key: string }>()
  ).results;
  const isDone = rows.length <= page.numItems;
  const looked = rows.slice(0, page.numItems);
  const last = looked[looked.length - 1];
  const continueCursor = last === undefined ? (page.cursor ?? "") : `${last._creationTime}|${last._id}`;
  const json = looked.filter((row) => row.contentType?.startsWith("application/json"));
  if (json.length === 0) return { removed: 0, isDone, continueCursor };
  const gone = await db.batch<{ key: string }>(
    json.map((row) => db.prepare('DELETE FROM "_storage" WHERE "_id" = ? AND "projectId" IS NULL AND NOT EXISTS (SELECT 1 FROM "editProjects" WHERE "editProjects"."body" = "_storage"."_id") RETURNING "key"').bind(row._id)),
  );
  const keys = gone.flatMap((result) => result.results.map((row) => row.key));
  if (keys.length > 0) await store.delete(keys);
  return { removed: keys.length, isDone, continueCursor };
}

/**
 * The relay's daily sweep on D1: spent or expired upload URLs, then the
 * uploads a day old no project keeps, as Convex's cron ran `edit:sweepUploads`,
 * at most `pages` of them a run. It asks for orphans alone, not every stored
 * file in order as the port pages them (Convex's page boundaries), so bodies
 * kept, however many, never use up a run before the orphans after them. Each
 * row goes before its bytes, guarded as `sweepPage`'s.
 */
export async function sweepBodies(db: D1, store: Pick<BodyStore, "delete">, now: number, pages = 50): Promise<{ deleted: number }> {
  await db.prepare('DELETE FROM "_uploads" WHERE "expiresAt" <= ?').bind(now).run();
  let deleted = 0;
  for (let page = 0; page < pages; page++) {
    const orphans = (
      await db
        .prepare('SELECT "_id" FROM "_storage" WHERE "_creationTime" < ? AND substr("contentType", 1, 16) = \'application/json\' AND "projectId" IS NULL AND NOT EXISTS (SELECT 1 FROM "editProjects" WHERE "editProjects"."body" = "_storage"."_id") ORDER BY "_creationTime", "_id" LIMIT ?')
        .bind(now - ORPHAN_MS, SWEEP_PAGE)
        .all<{ _id: string }>()
    ).results;
    if (orphans.length === 0) break;
    const gone = await db.batch<{ key: string }>(orphans.map((row) => db.prepare('DELETE FROM "_storage" WHERE "_id" = ? AND "projectId" IS NULL AND NOT EXISTS (SELECT 1 FROM "editProjects" WHERE "editProjects"."body" = "_storage"."_id") RETURNING "key"').bind(row._id)));
    const keys = gone.flatMap((result) => result.results.map((row) => row.key));
    if (keys.length > 0) await store.delete(keys);
    deleted += keys.length;
    if (orphans.length < SWEEP_PAGE) break;
  }
  return { deleted };
}
