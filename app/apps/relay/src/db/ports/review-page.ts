import { byIndex, type Doc } from "../docs";
import { normalizeId, type Port } from "../port-kit";
import { v } from "../validate";
import { cleanText, guestLimit, parseAnchor, parseDetails, REVIEW_LIMITS, reviewBlocks, reviewDuration, suggestionText, type ReviewApp, type ReviewKind } from "./review-rules";
import {
  approvalView,
  approveVersion,
  deleteNote as markDeleted,
  detailsView,
  fail,
  insertNote,
  isKeyName,
  isLinkToken,
  metaKeys,
  reviewPort,
  patchNote,
  reopenNote as reopen,
  reviewByToken,
  reviewUrl,
  reviewWhole,
  rootOf,
  signedIn,
  signInRequired,
  versionOf,
  writerOf,
} from "./review-store";

/**
 * accounts' convex/reviewPage.ts on D1 (D1_REWRITE.md, step 3, reviews): the review site's side of reviews, the
 * page at /r/<link> and its reviewers' writes, which feedback.spheceo.com's Worker reaches through the relay's
 * `/v1/feedback/call` and its pages through the `Review` object's socket (feedback.ts). Each with Convex's contract:
 * the same arguments, answers and typed refusals (`invalid`, `missing`, `closed`, `limited`, `signin`).
 *
 * Every call here is the site's: the relay answers only the site's service token (feedback.ts `SERVICE_HEADER`) and
 * never passes it on, so what Convex allowed "the serving site (its token)" a port always allows (`mayRead`). A
 * reviewer's own writes come with who they are (`ctx.identity`, their accounts token for the site, checked by the
 * relay), as Convex had them from `ctx.auth`; with sign-in required (review-store.ts), there are no guests.
 */

/** Who may read a link: the serving site, always (see above). */
const mayRead = () => true;

/** What a version shows on the page: never its R2 keys, which only the server reads. */
function pageMeta(kind: unknown, meta: unknown) {
  const replacedAt =
    meta && typeof meta === "object" && typeof (meta as { replacedAt?: unknown }).replacedAt === "number"
      ? { replacedAt: (meta as { replacedAt: number }).replacedAt }
      : {};
  if (kind === "image") return { ...replacedAt, ...pagePictures(meta) };
  return kind === "video"
    ? { durationMs: reviewDuration(meta), ...replacedAt, ...pageLanguages(meta) }
    : { blocks: reviewBlocks(meta) ?? [], ...replacedAt };
}

/**
 * What a thumbnail's link shows (Edit's thumbnails/review.rs `pictures`): each of the thumbnail's versions by its name,
 * the review's version its picture is, and the ones it was before, whose comments are its own.
 */
function pagePictures(meta: unknown): { pictures?: { name: string; n: number; was: number[] }[] } {
  const list = meta && typeof meta === "object" ? (meta as { pictures?: unknown }).pictures : undefined;
  if (!Array.isArray(list)) return {};
  const pictures = list.flatMap((entry) => {
    const { name, n, was } = (entry ?? {}) as { name?: unknown; n?: unknown; was?: unknown };
    return typeof name === "string" && typeof n === "number" ? [{ name, n, was: Array.isArray(was) ? was.filter((one): one is number => typeof one === "number") : [] }] : [];
  });
  return pictures.length ? { pictures } : {};
}

/**
 * A video version's languages as the page lists them (Edit's `languages`): each one's code, the edit's own marked
 * `original`, and which files it has of its own ("key", "transcriptKey"), never the keys.
 */
function pageLanguages(meta: unknown): { languages?: { code: string; original?: true; files: string[] }[] } {
  const list = meta && typeof meta === "object" ? (meta as { languages?: unknown }).languages : undefined;
  if (!Array.isArray(list)) return {};
  const languages = list.flatMap((entry) => {
    if (!entry || typeof entry !== "object" || typeof (entry as { code?: unknown }).code !== "string") return [];
    const { code, original } = entry as { code: string; original?: unknown };
    return [{ code, ...(original === true ? { original: true as const } : {}), files: Object.keys(metaKeys(entry)) }];
  });
  return languages.length > 1 ? { languages } : {};
}

/** A BCP 47 tag as Edit writes one: "es", "pt-BR", "zh-Hant" (as the feedback site checks it). */
const LANGUAGE_TAG = /^[a-z]{2,3}(-[a-z0-9]{2,8}){0,3}$/i;

/** The one language a note is about, as the version lists it: none asked is every language; else the reason it can't be. */
function noteLanguage(asked: string | undefined, kind: unknown, meta: unknown): { language?: string } | string {
  if (asked === undefined) return {};
  const code = asked.trim();
  if (code.length > 35 || !LANGUAGE_TAG.test(code)) return "A language is a code like es or pt-BR.";
  const listed = pageLanguages(kind === "video" ? meta : null).languages ?? [];
  const found = listed.find((row) => row.code.trim().toLowerCase() === code.toLowerCase());
  return found ? { language: found.code.trim() } : "That version has no such language.";
}

const pageNote = (note: Doc) => ({
  id: note._id,
  version: note.version,
  parentId: note.parentId ?? null,
  anchor: note.anchor ?? null,
  text: note.text,
  author: note.author,
  guest: note.guest ?? null,
  person: note.person ?? null,
  image: note.image ?? null,
  fromApp: note.fromApp,
  status: note.status as "open" | "done",
  doneInVersion: note.doneInVersion ?? null,
  fixSummary: note.fixSummary ?? null,
  ...detailsView(note),
  createdAt: note.createdAt,
});

type Attempt = { by: string; at: number };
type Report = { state: string; reason: string; details: string; version: number; at: number };

/**
 * The page's notes with the agent's state on each: `working` while a claim is live, `left` when the app's reply is
 * the last word on a note it left open (not for questions or FYIs), and the stretches its fix changed.
 */
function liveNotes(notes: Doc[], now: number) {
  const kept = notes.filter((note) => !note.deletedAt);
  const lastReply = new Map<string, Doc>();
  for (const note of kept)
    if (note.parentId) {
      const before = lastReply.get(note.parentId as string);
      if (!before || (note.createdAt as number) >= (before.createdAt as number)) lastReply.set(note.parentId as string, note);
    }
  return kept.map((note) => {
    const attempt = note.attempt as Attempt | undefined;
    const live = !note.parentId && note.status === "open" && attempt && attempt.at > now - REVIEW_LIMITS.claimMs ? attempt : null;
    const last = lastReply.get(note._id);
    const statusReport = note.statusReport as Report | undefined;
    const report = statusReport?.state === "left" ? statusReport : null;
    // A later human reply clears an unresolved result. A live claim shows working.
    const humanAfter = !!last && !last.fromApp && (!report || (last.createdAt as number) >= report.at);
    const openResult = !note.parentId && note.status === "open" && !live && !humanAfter && note.intent !== "question" && note.intent !== "fyi";
    const left = !openResult ? null : report ? { reason: report.reason, details: report.details, at: report.at, version: report.version } : last?.fromApp ? { reason: last.text, at: last.createdAt } : null;
    return {
      ...pageNote(note),
      working: live ? { by: live.by, at: live.at, until: live.at + REVIEW_LIMITS.claimMs } : null,
      left,
      statusHistory: note.statusHistory ?? null,
      changedRanges: note.changedRanges ?? null,
    };
  });
}

/** An object without its R2 keys. */
function withoutKeys(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(withoutKeys);
  if (!value || typeof value !== "object") return value;
  return Object.fromEntries(
    Object.entries(value)
      .filter(([name]) => !isKeyName(name))
      .map(([name, child]) => [name, withoutKeys(child)]),
  );
}

/** A version's meta as anyone holding the link may read it: no R2 keys, no clip map. */
function publicMeta(meta: unknown) {
  if (!meta || typeof meta !== "object") return {};
  const { clipMap: _clipMap, clips: _clips, ...rest } = meta as Record<string, unknown>;
  // Each language's clip map is as private as the version's own.
  if (Array.isArray(rest.languages)) {
    rest.languages = rest.languages.map((entry) => {
      if (!entry || typeof entry !== "object") return entry;
      const { clipMap: _map, clips: _its, ...kept } = entry as Record<string, unknown>;
      return kept;
    });
  }
  return withoutKeys(rest) as Record<string, unknown>;
}

const page = reviewPort("query", { link: v.string() }, async (docs, args) => {
  if (!mayRead()) return { access: "signin" as const };
  if (!isLinkToken(args.link)) return null;
  const { review, versions, notes } = await reviewWhole(docs, { token: args.link });
  if (!review) return null;
  if (review.access !== "open") return { access: "closed" as const, app: review.app as ReviewApp };
  return {
    access: "open" as const,
    app: review.app as ReviewApp,
    title: review.title,
    currentVersion: review.currentVersion,
    open: review.openCount,
    approved: approvalView(review),
    versions: versions.map((row) => ({
      n: row.n,
      kind: row.kind as ReviewKind,
      deleted: !!row.deletedAt,
      hasPoster: !!row.posterKey && !row.deletedAt,
      sizeBytes: row.sizeBytes ?? null,
      meta: pageMeta(row.kind, row.deletedAt ? null : row.meta),
      createdAt: row.createdAt,
    })),
    notes: liveNotes(notes, docs.ctx.now()),
  };
});

const media = reviewPort("query", { link: v.string(), version: v.number() }, async (docs, args) => {
  const review = await reviewByToken(docs, args.link);
  if (review?.access !== "open") return null;
  const row = await versionOf(docs, review._id, args.version);
  return row && !row.deletedAt
    ? { kind: row.kind as ReviewKind, key: row.key, posterKey: row.posterKey ?? null, title: review.title, keys: metaKeys(row.meta), meta: row.meta, sizeBytes: row.sizeBytes ?? null }
    : null;
});

const note = reviewPort("mutation", {
  link: v.string(), guest: v.optional(v.string()), author: v.optional(v.string()), text: v.string(), version: v.optional(v.number()), anchor: v.optional(v.any()), parentId: v.optional(v.string()), reopen: v.optional(v.boolean()), language: v.optional(v.string()),
  intent: v.optional(v.any()), scope: v.optional(v.any()), box: v.optional(v.any()), marks: v.optional(v.any()), layers: v.optional(v.any()), suggestion: v.optional(v.any()), replacement: v.optional(v.any()), context: v.optional(v.any()), group: v.optional(v.any()), action: v.optional(v.any()), general: v.optional(v.any()), pin: v.optional(v.any()),
}, async (docs, args) => {
  const writer = writerOf(docs.ctx, args);
  const review = await reviewByToken(docs, args.link);
  if (!review) throw fail("missing", "This link opens nothing.");
  if (review.access !== "open") throw fail("closed", "This review is closed to new notes.");
  const approved = approvalView(review);
  if (approved) throw fail("closed", `v${approved.version} is approved; this review takes no new notes.`);
  const author = writer.author;
  // A suggestion may come without words: it is then said for it.
  const suggesting = args.intent === "suggestion" && !args.parentId;
  const text = cleanText(args.text, REVIEW_LIMITS.text);
  if (!text && !(suggesting && !args.text?.trim())) throw fail("invalid", `A note is 1 to ${REVIEW_LIMITS.text} characters.`);
  if ((review.noteCount as number) >= REVIEW_LIMITS.notesPerReview) throw fail("limited", "This review holds as many notes as it can.");
  const now = docs.ctx.now();
  const since = now - 86_400_000;
  const recent =
    "person" in writer
      ? await docs.query("reviewNotes", 'SELECT * FROM "reviewNotes" WHERE "person" = ? AND "createdAt" > ? ORDER BY "createdAt", "_creationTime", "_id" LIMIT ?', [writer.person, since, REVIEW_LIMITS.guestPerDay], (doc) => doc.person === writer.person && (doc.createdAt as number) > since, byIndex(["person", "createdAt"]))
      : await docs.query("reviewNotes", 'SELECT * FROM "reviewNotes" WHERE "guest" = ? AND "createdAt" > ? ORDER BY "createdAt", "_creationTime", "_id" LIMIT ?', [writer.guest, since, REVIEW_LIMITS.guestPerDay], (doc) => doc.guest === writer.guest && (doc.createdAt as number) > since, byIndex(["guest", "createdAt"]));
  const limited = guestLimit(recent.slice(0, REVIEW_LIMITS.guestPerDay).map((row) => row.createdAt as number), now);
  if (limited) throw fail("limited", limited);
  const common = { reviewId: review._id, app: review.app as string, sourceId: review.sourceId, text: text ?? "", ...writer, fromApp: false, status: "open" };
  if (args.parentId) {
    const id = await normalizeId(docs.ctx, "reviewNotes", args.parentId);
    const parent = id ? await docs.get("reviewNotes", id) : null;
    if (!parent || parent.reviewId !== review._id || parent.deletedAt) throw fail("missing", "That note is not on this review.");
    const root = await rootOf(docs, parent);
    const replyId = await insertNote(docs, { ...common, version: review.currentVersion, parentId: root._id });
    if (args.reopen && root.status === "done") await reopen(docs, root, author, review.currentVersion as number);
    return { id: replyId, reviewId: review._id };
  }
  const n = args.version ?? (review.currentVersion as number);
  const version = await versionOf(docs, review._id, n);
  if (!version) throw fail("missing", "That version is not on this review.");
  const general = args.general === true;
  if (general && args.anchor !== undefined && args.anchor !== null) throw fail("invalid", "A general note has no anchor.");
  // A thumbnail's note has no anchor: what it draws says where (parseDetails).
  const unplaced = general || (version.kind === "image" && (args.anchor === undefined || args.anchor === null));
  const anchor = unplaced ? null : parseAnchor(args.anchor, version.kind as ReviewKind, version.meta);
  if (typeof anchor === "string") throw fail("invalid", anchor);
  const details = parseDetails(
    { intent: args.intent, scope: args.scope, box: args.box, marks: args.marks, layers: args.layers, suggestion: args.suggestion, replacement: args.replacement, context: args.context, group: args.group, action: args.action, general: args.general, pin: args.pin },
    version.kind as ReviewKind,
    anchor,
    version.meta,
  );
  if (typeof details === "string") throw fail("invalid", details);
  // Only about one of the version's languages (a reply's is ignored: it's its note's).
  const language = noteLanguage(args.language, version.kind, version.meta);
  if (typeof language === "string") throw fail("invalid", language);
  const id = await insertNote(docs, {
    ...common,
    text: common.text || suggestionText(anchor?.kind === "text" ? anchor.quote : "", details.replacement ?? ""),
    version: n,
    ...(anchor ? { anchor } : {}),
    ...details,
    ...language,
  });
  return { id, reviewId: review._id };
});

const list = reviewPort("query", {}, async (docs) => {
  const rows = await docs.query("reviews", 'SELECT * FROM "reviews" ORDER BY "updatedAt" DESC, "_creationTime" DESC, "_id" DESC LIMIT 500', [], () => true, byIndex(["updatedAt"], true));
  return rows.map((row) => ({
    reviewId: row._id,
    app: row.app as ReviewApp,
    sourceId: row.sourceId,
    title: row.title,
    token: row.token,
    url: reviewUrl(row.token as string),
    access: row.access as "open" | "closed",
    currentVersion: row.currentVersion,
    open: row.openCount,
    notes: row.noteCount,
    approved: approvalView(row),
    updatedAt: row.updatedAt,
  }));
});

const deleteNote = reviewPort("mutation", { link: v.string(), noteId: v.string(), guest: v.optional(v.string()) }, async (docs, args) => {
  const review = await reviewByToken(docs, args.link);
  const id = await normalizeId(docs.ctx, "reviewNotes", args.noteId);
  const note = id ? await docs.get("reviewNotes", id) : null;
  if (!review || !note || note.reviewId !== review._id || note.deletedAt) throw fail("missing", "That note is not on this review.");
  const me = signedIn(docs.ctx);
  const ownGuest = args.guest !== undefined && note.guest === args.guest;
  if (me) {
    if (note.person !== me.person && !ownGuest) throw fail("invalid", "Only its writer can delete a note.");
  } else if (args.guest !== undefined) {
    if (signInRequired()) throw fail("signin", "Sign in to change this review.");
    if (!ownGuest) throw fail("invalid", "Only its writer can delete a note.");
  }
  if ((me || args.guest !== undefined) && (review.access !== "open" || review.approved)) throw fail("closed", "This review is closed; its notes stay as they are.");
  await markDeleted(docs, note);
  return { deleted: true, reviewId: review._id };
});

const approve = reviewPort("mutation", { link: v.string(), version: v.number(), by: v.string() }, async (docs, args) => {
  const review = await reviewByToken(docs, args.link);
  if (!review) throw fail("missing", "This link opens nothing.");
  const by = args.by.trim().slice(0, 200) || "Repack";
  return { ...(await approveVersion(docs, review, args.version, by)), reviewId: review._id };
});

const check = reviewPort("mutation", {
  link: v.string(), noteId: v.string(), guest: v.optional(v.string()), author: v.optional(v.string()), verdict: v.literal("confirmed", "notFixed"), text: v.optional(v.string()),
}, async (docs, args) => {
  const writer = writerOf(docs.ctx, args);
  const review = await reviewByToken(docs, args.link);
  if (!review) throw fail("missing", "This link opens nothing.");
  if (review.access !== "open" || review.approved) throw fail("closed", "This review is closed; its notes stay as they are.");
  const id = await normalizeId(docs.ctx, "reviewNotes", args.noteId);
  const note = id ? await docs.get("reviewNotes", id) : null;
  if (!note || note.reviewId !== review._id || note.deletedAt || note.parentId) throw fail("missing", "That note is not on this review.");
  if (note.status !== "done") throw fail("invalid", "Only a fixed note can be checked.");
  const author = writer.author;
  const text = args.text === undefined ? null : cleanText(args.text, REVIEW_LIMITS.text);
  if (args.text !== undefined && !text) throw fail("invalid", `A reply is 1 to ${REVIEW_LIMITS.text} characters.`);
  if (text) {
    if ((review.noteCount as number) >= REVIEW_LIMITS.notesPerReview) throw fail("limited", "This review holds as many notes as it can.");
    await insertNote(docs, { reviewId: review._id, app: review.app as string, sourceId: review.sourceId, version: review.currentVersion, parentId: note._id, text, ...writer, fromApp: false, status: "open" });
  }
  if (args.verdict === "notFixed") await reopen(docs, note, author, review.currentVersion as number);
  else await patchNote(docs, note, { confirmed: { by: author, at: docs.ctx.now() }, notFixed: undefined });
  return { status: args.verdict === "notFixed" ? "open" : "done", reviewId: review._id };
});

const version = reviewPort("query", { link: v.string(), version: v.number() }, async (docs, args) => {
  if (!mayRead()) return null;
  const review = await reviewByToken(docs, args.link);
  if (review?.access !== "open") return null;
  const row = await versionOf(docs, review._id, args.version);
  if (!row) return null;
  return {
    n: row.n,
    kind: row.kind as ReviewKind,
    deleted: !!row.deletedAt,
    createdAt: row.createdAt,
    createdBy: row.createdBy,
    sourceRev: row.sourceRev ?? null,
    sizeBytes: row.sizeBytes ?? null,
    hasPoster: !!row.posterKey && !row.deletedAt,
    meta: row.deletedAt ? {} : publicMeta(row.meta),
    files: row.deletedAt ? [] : Object.keys(metaKeys(row.meta)),
  };
});

const recordSize = reviewPort("mutation", { link: v.string(), version: v.number(), sizeBytes: v.number() }, async (docs, args) => {
  if (!Number.isInteger(args.sizeBytes) || args.sizeBytes < 0) throw fail("invalid", "sizeBytes is a whole number of bytes.");
  const review = await reviewByToken(docs, args.link);
  if (!review) throw fail("missing", "This link opens nothing.");
  const row = await versionOf(docs, review._id, args.version);
  if (!row || row.deletedAt) throw fail("missing", "That version has no file.");
  await docs.patch("reviewVersions", row._id, { sizeBytes: args.sizeBytes });
  return { sizeBytes: args.sizeBytes };
});

export const reviewPagePorts: [string, Port][] = [
  ["reviewPage:page", page],
  ["reviewPage:media", media],
  ["reviewPage:note", note],
  ["reviewPage:list", list],
  ["reviewPage:deleteNote", deleteNote],
  ["reviewPage:approve", approve],
  ["reviewPage:check", check],
  ["reviewPage:version", version],
  ["reviewPage:recordSize", recordSize],
];
