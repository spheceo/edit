import { byIndex, snapshot, transact, type Doc, type Docs } from "../docs";
import { decode } from "../ids";
import { PortError, tableNumber, type Port, type PortCtx } from "../port-kit";
import { parse, type Parsed, type Shape } from "../validate";
import { GUEST_NAME_MAX, guestName, isReviewApp, REVIEW_FILE_CLEANUP, reviewKeyAllowed, reviewPath, THUMBNAIL_APP, type ReviewApp, type SuggestionOutcome } from "./review-rules";
import { SCRIPT_APP } from "../../script_names";

/**
 * accounts' convex/reviewStore.ts on D1 (D1_REWRITE.md, step 3, reviews): what the apps' review ports (reviews.ts)
 * and the review site's (review-page.ts) share, function for function, over `Docs` (docs.ts: one Convex
 * transaction's reads and writes, committed as one guarded batch).
 *
 * - The review counter (`nextSeq`): one `reviewSeq` row per app, made on the first note write; every note written,
 *   changed or deleted takes the next number, so `reviews:changes` misses none.
 * - The parent counts: `noteCount` (every note and reply, against the cap) and `openCount` (open notes, not replies,
 *   not deleted), moved by `insertNote` and `patchNote` exactly as Convex moves them, and never below 0.
 * - Approval (`approveVersion`) and `retireOthers`: every other version's files queued for cleanup (unless the kept
 *   version names them too), its row kept, marked deleted, its meta gone; notes untouched.
 *
 * What Convex read from its deployment's environment is fixed here, as dev's and prod's were on Dec 6: reviews open
 * at feedback.spheceo.com, sign-in is required on the review page, and approving doesn't wait for confirmed fixes.
 */

/** Both review clients validate once before taking a snapshot or retrying a write.
 * Announce changed reviews to live pages only after the batch commits. */
export function reviewPort<S extends Shape>(kind: "query" | "mutation", shape: S, run: (docs: Docs, args: Parsed<S>) => Promise<unknown>): Port {
  return {
    kind,
    async run(ctx, raw) {
      const args = parse(shape, raw);
      const work = (docs: Docs) => run(docs, args);
      return kind === "query" ? snapshot(ctx, work) : transact(ctx, work, noticeReviews);
    },
  };
}

/** Convex's `REVIEW_SITE_URL` (dev and prod, Dec 6). */
export const REVIEW_SITE = "https://feedback.spheceo.com";
/** Convex's `REVIEW_PAGE_SIGNIN` is "required" (dev and prod, Dec 6): no guests read or write. */
export const SIGN_IN_REQUIRED = true;
/** Convex's `REVIEW_APPROVE_NEEDS_CONFIRMED` is unset (dev and prod, Dec 6): an approval doesn't wait for confirmed fixes. */
export const APPROVE_NEEDS_CONFIRMED = false;
/** Whose tokens for the review site are the review page's people (Convex's `ACCOUNTS_ISSUER`, unset: the default), unless the relay says its own (`PortCtx.issuer`). */
export const ACCOUNTS_ISSUER = "https://accounts.spheceo.com";

export type ReviewError = "invalid" | "missing" | "closed" | "limited" | "unconfirmed" | "signin";
export const fail = (code: ReviewError, message: string) => new PortError({ code, message });

export function appOf(value: string): ReviewApp {
  if (!isReviewApp(value)) throw fail("invalid", `app must be "edit", "${SCRIPT_APP}" or "${THUMBNAIL_APP}".`);
  return value;
}

/** Long and random enough that a link cannot be guessed (16 bytes of `ctx.random`, as Convex's of crypto). */
export function newLinkToken(ctx: PortCtx) {
  const bytes = ctx.random(16);
  return btoa(String.fromCharCode(...bytes))
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/, "");
}
export const isLinkToken = (value: string) => /^[\w-]{16,64}$/.test(value);

export const reviewUrl = (token: string) => `${REVIEW_SITE.replace(/\/$/, "")}${reviewPath(token)}`;

/** `ctx.db.normalizeId(table, id)`: the id when it is one of that table's, else null. */
export async function normalizeId(docs: Docs, table: string, id: string): Promise<string | null> {
  const decoded = decode(id);
  return decoded !== null && decoded.table === (await tableNumber(docs.ctx.db, table)) ? id : null;
}

/** A `.unique()` read: the one document, null for none, Convex's error for more. */
function unique(table: string, found: Doc[]): Doc | null {
  if (found.length > 1) throw new Error(`unique() query returned more than one result from table ${table}`);
  return found[0] ?? null;
}

export const reviewByToken = async (docs: Docs, token: string) =>
  isLinkToken(token) ? unique("reviews", await docs.query("reviews", 'SELECT * FROM "reviews" WHERE "token" = ?', [token], (doc) => doc.token === token, byIndex(["token"]))) : null;

export const reviewBySource = async (docs: Docs, app: ReviewApp, sourceId: string) =>
  unique("reviews", await docs.query("reviews", 'SELECT * FROM "reviews" WHERE "app" = ? AND "sourceId" = ?', [app, sourceId], (doc) => doc.app === app && doc.sourceId === sourceId, byIndex(["app", "sourceId"])));

export const versionOf = async (docs: Docs, reviewId: string, n: number) =>
  unique("reviewVersions", await docs.query("reviewVersions", 'SELECT * FROM "reviewVersions" WHERE "reviewId" = ? AND "n" = ?', [reviewId, n], (doc) => doc.reviewId === reviewId && doc.n === n, byIndex(["reviewId", "n"])));

/** Every version, by `n`. */
export const versionsOf = (docs: Docs, reviewId: string) =>
  docs.query("reviewVersions", 'SELECT * FROM "reviewVersions" WHERE "reviewId" = ? ORDER BY "n", "_creationTime", "_id"', [reviewId], (doc) => doc.reviewId === reviewId, byIndex(["reviewId", "n"]));

/** Every note and reply, oldest first: at most the review's cap. */
export const notesOf = (docs: Docs, reviewId: string) =>
  docs.query("reviewNotes", 'SELECT * FROM "reviewNotes" WHERE "reviewId" = ? ORDER BY "createdAt", "_creationTime", "_id"', [reviewId], (doc) => doc.reviewId === reviewId, byIndex(["reviewId", "createdAt"]));

/**
 * The review `named` finds (`reviewByToken`'s or `reviewBySource`'s read), with its versions and notes as
 * `versionsOf` and `notesOf` read them, in one batch: one round trip and one moment's state, for the reads that
 * answer with all three (reviewPage:page, reviews:get). The versions and notes are of whichever review that read
 * finds (none: empty). For a read (`snapshot`) only: a write's own changes to them aren't merged in.
 */
export async function reviewWhole(docs: Docs, named: { token: string } | { app: ReviewApp; sourceId: string }): Promise<{ review: Doc | null; versions: Doc[]; notes: Doc[] }> {
  const [where, binds, match, index] =
    "token" in named
      ? (['"token" = ?', [named.token], (doc: Doc) => doc.token === named.token, ["token"]] as const)
      : (['"app" = ? AND "sourceId" = ?', [named.app, named.sourceId], (doc: Doc) => doc.app === named.app && doc.sourceId === named.sourceId, ["app", "sourceId"]] as const);
  const ids = `SELECT "_id" FROM "reviews" WHERE ${where}`;
  const [reviews, versions, notes] = await docs.queries([
    { table: "reviews", sql: `SELECT * FROM "reviews" WHERE ${where}`, binds: [...binds], match, order: byIndex([...index]) },
    { table: "reviewVersions", sql: `SELECT * FROM "reviewVersions" WHERE "reviewId" IN (${ids}) ORDER BY "n", "_creationTime", "_id"`, binds: [...binds], match: () => true, order: byIndex(["reviewId", "n"]) },
    { table: "reviewNotes", sql: `SELECT * FROM "reviewNotes" WHERE "reviewId" IN (${ids}) ORDER BY "createdAt", "_creationTime", "_id"`, binds: [...binds], match: () => true, order: byIndex(["reviewId", "createdAt"]) },
  ]);
  const review = unique("reviews", reviews!);
  return { review, versions: review === null ? [] : versions!, notes: review === null ? [] : notes! };
}

// ---- Who is reading or writing on the review page ----

/** A person signed in on the feedback site: their accounts id, their account's name, their photo. */
export type SignedIn = { person: string; name: string; image?: string };

/** The person behind a call, from accounts' token for the feedback site (what the relay checked); null for anyone else. */
export function signedIn(ctx: PortCtx): SignedIn | null {
  const identity = ctx.identity;
  if (!identity || identity.issuer !== (ctx.issuer ?? ACCOUNTS_ISSUER) || identity.app_id !== "feedback") return null;
  const email = typeof identity.email === "string" ? identity.email : undefined;
  const name = guestName(typeof identity.name === "string" ? identity.name : "") || email?.split("@")[0] || "Someone";
  const image = identity.pictureUrl ?? identity.picture;
  return {
    person: identity.subject,
    name: name.slice(0, GUEST_NAME_MAX),
    ...(typeof image === "string" && /^https:\/\//.test(image) ? { image: image.slice(0, 1000) } : {}),
  };
}

export const signInRequired = () => SIGN_IN_REQUIRED;

/** Who writes a note: the signed-in person, or, until sign-in is required, a guest by mark and typed name. */
export function writerOf(ctx: PortCtx, args: { guest?: string; author?: string }) {
  const me = signedIn(ctx);
  if (me) return { author: me.name, person: me.person, ...(me.image ? { image: me.image } : {}) };
  if (signInRequired()) throw fail("signin", "Sign in to write on this review.");
  if (!args.guest || !/^[0-9a-f]{64}$/.test(args.guest)) throw fail("invalid", "Unknown guest.");
  const author = guestName(args.author ?? "");
  if (!author || author.length > GUEST_NAME_MAX) throw fail("invalid", `Sign with a name of 1 to ${GUEST_NAME_MAX} characters.`);
  return { author, guest: args.guest };
}

/** Each write's `reviewSeq` row per app, once it has read or made it: a write moving many notes reads it once. */
const counters = new WeakMap<Docs, Map<string, string>>();

/** The app's next change number: every note write takes one. */
async function nextSeq(docs: Docs, app: string) {
  let held = counters.get(docs);
  if (held === undefined) counters.set(docs, (held = new Map()));
  const id = held.get(app);
  const row = id !== undefined ? await docs.get("reviewSeq", id) : unique("reviewSeq", await docs.query("reviewSeq", 'SELECT * FROM "reviewSeq" WHERE "app" = ?', [app], (doc) => doc.app === app, byIndex(["app"])));
  const seq = ((row?.seq as number | undefined) ?? 0) + 1;
  if (row) await docs.patch("reviewSeq", row._id, { seq });
  else held.set(app, await docs.insert("reviewSeq", { app, seq }));
  if (row) held.set(app, row._id);
  return seq;
}

/** A note's fields as it's made (`insertNote` adds its number and times). */
export type NewNote = Record<string, unknown> & { reviewId: string; app: string; parentId?: string };

export async function insertNote(docs: Docs, note: NewNote) {
  const now = docs.ctx.now();
  const id = await docs.insert("reviewNotes", { ...note, seq: await nextSeq(docs, note.app), createdAt: now, updatedAt: now });
  const review = await docs.get("reviews", note.reviewId);
  if (review)
    await docs.patch("reviews", review._id, {
      noteCount: (review.noteCount as number) + 1,
      openCount: (review.openCount as number) + (note.parentId ? 0 : 1),
      updatedAt: now,
    });
  return id;
}

export async function patchNote(docs: Docs, note: Doc, fields: Record<string, unknown>) {
  const now = docs.ctx.now();
  await docs.patch("reviewNotes", note._id, { ...fields, seq: await nextSeq(docs, note.app as string), updatedAt: now });
  const open = (status: unknown, deletedAt?: unknown) => status === "open" && !note.parentId && !deletedAt;
  const before = open(note.status, note.deletedAt);
  const after = open(fields.status ?? note.status, "deletedAt" in fields ? fields.deletedAt : note.deletedAt);
  if (before !== after) {
    const review = await docs.get("reviews", note.reviewId as string);
    if (review) await docs.patch("reviews", review._id, { openCount: Math.max(0, (review.openCount as number) + (after ? 1 : -1)), updatedAt: now });
  }
}

/** A note's optional details and its review state, the same for the apps and the page. */
export const detailsView = (note: Doc) => ({
  intent: note.intent ?? null,
  scope: (note.scope as "here" | "everywhere" | undefined) ?? null,
  box: note.box ?? null,
  /** Drawn on the picture (arrows, squares, circles), and the timeline's blocks it's about (review-rules.ts). */
  marks: note.marks ?? null,
  layers: note.layers ?? null,
  suggestion: note.suggestion ?? null,
  replacement: note.replacement ?? null,
  outcome: (note.outcome as SuggestionOutcome | undefined) ?? null,
  context: note.context ?? null,
  group: note.group ?? null,
  action: (note.action as "cut" | "extend" | "restore" | undefined) ?? null,
  general: note.general ?? false,
  pin: note.pin ?? null,
  /** Only about this one of the version's languages ("es"); null, about every language. */
  language: note.language ?? null,
  confirmed: note.confirmed ?? null,
  notFixed: note.notFixed ?? null,
});

/** A note as the apps read it. */
export const noteView = (note: Doc) => ({
  noteId: note._id,
  reviewId: note.reviewId,
  sourceId: note.sourceId,
  version: note.version,
  parentId: note.parentId ?? null,
  anchor: note.anchor ?? null,
  text: note.text,
  author: note.author,
  person: note.person ?? null,
  image: note.image ?? null,
  fromApp: note.fromApp,
  status: note.status as "open" | "done",
  doneInVersion: note.doneInVersion ?? null,
  changedRanges: note.changedRanges ?? null,
  fixSummary: note.fixSummary ?? null,
  attempt: note.attempt ?? null,
  deleted: !!note.deletedAt,
  ...detailsView(note),
  seq: note.seq,
  createdAt: note.createdAt,
  updatedAt: note.updatedAt,
});

/** The note a reply belongs under: a reply to a reply joins its note. */
export async function rootOf(docs: Docs, note: Doc) {
  return note.parentId ? ((await docs.get("reviewNotes", note.parentId as string)) ?? note) : note;
}

/** A note, and its replies when it is a note, marked deleted. */
export async function deleteNote(docs: Docs, note: Doc) {
  const now = docs.ctx.now();
  const replies = note.parentId ? [] : (await notesOf(docs, note.reviewId as string)).filter((row) => row.parentId === note._id && !row.deletedAt);
  for (const row of [note, ...replies]) await patchNote(docs, row, { deletedAt: now, attempt: undefined });
}

/** Whether a review is approved, as the apps and the page read it. */
export const approvalView = (review: Doc) => (review.approved as { version: number; by: string; at: number } | undefined) ?? null;

/**
 * Approves one version: the review takes no new notes, and every other version's files go to the cleanup queue.
 * Their rows stay, marked deleted, with their meta gone; every note stays. Approving the approved version again
 * changes nothing.
 */
export async function approveVersion(docs: Docs, review: Doc, n: number, by: string) {
  const versions = await versionsOf(docs, review._id);
  const chosen = versions.find((row) => row.n === n);
  if (!chosen) throw fail("missing", `v${n} is not on this review.`);
  if (chosen.deletedAt) throw fail("invalid", `v${n}'s files were deleted; approve a version that still has them.`);
  if (APPROVE_NEEDS_CONFIRMED) {
    const waiting = (await notesOf(docs, review._id)).filter((note) => !note.parentId && !note.deletedAt && note.status === "done" && !note.confirmed).length;
    if (waiting) throw fail("unconfirmed", `${waiting} fix${waiting === 1 ? " is" : "es are"} not confirmed yet. Confirm ${waiting === 1 ? "it" : "them"} before approving.`);
  }
  const current = approvalView(review);
  if (current?.version === n) return { approved: current, deletedVersions: [] as number[], cleanup: [] as { id: string; target: string }[] };
  const now = docs.ctx.now();
  const approved = { version: n, by, at: now };
  const { deletedVersions, cleanup } = await retireOthers(docs, review, versions, n, now);
  await docs.patch("reviews", review._id, { approved, updatedAt: now });
  return { approved, deletedVersions, cleanup };
}

/**
 * Every version but `n` retired: its files (its video or script, poster, and the files its meta names) to the
 * cleanup queue, unless version `n` names them too; its row kept, marked deleted, its meta gone; every note stays.
 */
export async function retireOthers(docs: Docs, review: Doc, versions: Doc[], n: number, now: number) {
  const filesOf = (row: Doc) => [row.key as string, row.posterKey as string | undefined, ...Object.values(metaKeys(row.meta)).filter((key) => reviewKeyAllowed(review.app as ReviewApp, key))];
  const chosen = versions.find((row) => row.n === n);
  const kept = new Set(chosen ? filesOf(chosen).filter(Boolean) : []);
  const deletedVersions: number[] = [];
  const cleanup: { id: string; target: string }[] = [];
  for (const row of versions) {
    if (row.n === n || row.deletedAt) continue;
    for (const key of filesOf(row)) if (key && !kept.has(key)) cleanup.push({ id: await queueCleanup(docs, REVIEW_FILE_CLEANUP, key), target: key });
    await docs.patch("reviewVersions", row._id, { deletedAt: now, meta: null });
    deletedVersions.push(row.n as number);
  }
  return { deletedVersions, cleanup };
}

/** A key-like name in a version's meta: an R2 key the public page must not see. */
export const isKeyName = (name: string) => /key$/i.test(name);

/**
 * The R2 keys named in a version's meta, by where they sit: "transcriptKey", "preview.key", and each of its other
 * languages' files (Edit's `languages`, Dec 9: one link, the edit in several languages) as "languages.es.key".
 */
export function metaKeys(meta: unknown, path = ""): Record<string, string> {
  if (!meta || typeof meta !== "object" || Array.isArray(meta)) return {};
  const found: Record<string, string> = {};
  for (const [name, value] of Object.entries(meta)) {
    const at = path ? `${path}.${name}` : name;
    if (isKeyName(name) && typeof value === "string") found[at] = value;
    else if (name === "languages" && Array.isArray(value) && !path) Object.assign(found, ...value.map((entry) => metaKeys(entry, `languages.${languageCode(entry)}`)));
    else if (value && typeof value === "object" && !Array.isArray(value) && !path) Object.assign(found, metaKeys(value, at));
  }
  return found;
}

/** A version's language entry's code ("es"), or "?" for one without. */
function languageCode(entry: unknown): string {
  const code = entry && typeof entry === "object" ? (entry as { code?: unknown }).code : undefined;
  return typeof code === "string" && /^[a-z]{2,3}$/.test(code) ? code : "?";
}

/** What sits under a key-like name anywhere in a value, at any depth or in a list: the R2 keys to check. */
export function keyValues(value: unknown): unknown[] {
  if (Array.isArray(value)) return value.flatMap(keyValues);
  if (!value || typeof value !== "object") return [];
  return Object.entries(value).flatMap(([name, child]) => {
    if (child === null || child === undefined) return [];
    if (typeof child === "object") return keyValues(child);
    return isKeyName(name) ? [child] : [];
  });
}

/** A done note opened again by a reviewer: its fix in this version did not hold. */
export async function reopenNote(docs: Docs, note: Doc, by: string, current: number) {
  await patchNote(docs, note, {
    status: "open",
    attempt: undefined,
    confirmed: undefined,
    outcome: undefined,
    notFixed: { by, at: docs.ctx.now(), version: (note.doneInVersion as number | undefined) ?? current },
  });
}

/** Queues a stored-files cleanup, once per target (accounts' convex/records.ts `queueCleanup`). */
export async function queueCleanup(docs: Docs, kind: string, target: string) {
  const existing = unique("cleanup", await docs.query("cleanup", 'SELECT * FROM "cleanup" WHERE "kind" = ? AND "target" = ?', [kind, target], (doc) => doc.kind === kind && doc.target === target, byIndex(["kind", "target"])));
  if (existing) return String(existing._id);
  const now = docs.ctx.now();
  return String(await docs.insert("cleanup", { kind, target, attempts: 0, lastError: null, nextAt: now, createdAt: now }));
}

/**
 * After a review write: each review it changed is named in `ctx.notices` ("review:<link>"), so the relay tells
 * that link's `Review` object (feedback.ts), whose open pages read it again. A review deleted is named too: its
 * pages then read that it's gone.
 */
export async function noticeReviews(docs: Docs): Promise<void> {
  const notices = docs.ctx.notices;
  if (notices === undefined) return;
  const ids = new Set<string>();
  for (const doc of docs.written("reviews")) ids.add(doc._id);
  for (const table of ["reviewNotes", "reviewVersions"]) for (const doc of docs.written(table)) ids.add(doc.reviewId as string);
  for (const id of ids) {
    const token = (docs.seen(id)?.token as string | undefined) ?? (await docs.ctx.db.prepare('SELECT "token" FROM "reviews" WHERE "_id" = ?').bind(id).first<{ token: string }>())?.token;
    if (token !== undefined) notices.add(`review:${token}`);
  }
}
