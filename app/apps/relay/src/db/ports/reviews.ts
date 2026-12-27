import { needSource, theirSources } from "../access";
import { byIndex, snapshot, transact, type Doc, type Docs } from "../docs";
import { callerOf, type Port, type PortCaller, type PortCtx } from "../port-kit";
import { callerArg, v, validate } from "../validate";
import { claimable, cleanText, isSuggestionOutcome, jsonBytes, parseAnchor, parseDetails, REVIEW_APP_NAMES, REVIEW_FILE_CLEANUP, REVIEW_KIND, REVIEW_LIMITS, reviewKeyAllowed, reviewKeys, suggestionText, type ReviewApp, type ReviewKind } from "./review-rules";
import {
  appOf,
  approvalView,
  approveVersion,
  deleteNote as markDeleted,
  fail,
  insertNote,
  keyValues,
  metaKeys,
  newLinkToken,
  normalizeId,
  notesOf,
  noteView,
  noticeReviews,
  patchNote,
  queueCleanup,
  reopenNote,
  retireOthers,
  reviewBySource,
  reviewUrl,
  reviewWhole,
  rootOf,
  versionOf,
  versionsOf,
} from "./review-store";

/**
 * accounts' convex/reviews.ts on D1 (D1_REWRITE.md, step 3, reviews): the reviews Edit reads and writes
 * through its relay routes (cloud.ts `/v1/cloud/convex` as "edit", script_cloud.ts as `SCRIPT_APP`, ideas.ts as `THUMBNAIL_APP`), each function
 * with its real contract: the same arguments (validate.ts), the same checks in the same order, the same answers and
 * the same typed refusals (`invalid`, `missing`, `closed`, `forbidden`), keyed by what the apps hold (a review by
 * its source or id, a note by its id: Convex `_id`s kept as row keys, new ones made by ids.ts so they can't collide).
 *
 * - Create and update are apart: `publish` makes the review and its link token on a source's first share and adds
 *   version n+1 after; the same newest key again (a retry whose answer was lost) answers that version and adds none.
 * - Every write is one Convex transaction's worth (docs.ts `transact`): read, decide, then one guarded batch, run
 *   again if another write got there first. The counter and the parent counts move in it (review-store.ts).
 * - `checkIn` writes accounts' data (`accountMachines`, the Computers page the accounts Worker reads), in the same
 *   D1 database: its owner is accounts, its writer this port, one row per computer and app.
 * - Each write names the reviews it changed (`ctx.notices`) for the review site's live pages (feedback.ts).
 */

const { label: LABEL, title: TITLE } = REVIEW_LIMITS;

const CALLER = { caller: callerArg };

function label(value: string, what: string) {
  const text = value.trim();
  if (!text || text.length > LABEL) throw fail("invalid", `${what} must be 1 to ${LABEL} characters.`);
  return text;
}

/** A write: Convex's mutation, its reviews named for the live pages once it's committed. */
const write = <T>(ctx: PortCtx, work: (docs: Docs) => Promise<T>) => transact(ctx, work, noticeReviews);

/** A read: the documents as they are at one moment (nothing is written). */
const read = <T>(ctx: PortCtx, work: (docs: Docs) => Promise<T>) => snapshot(ctx, work);

/** The review a call names by `sourceId` or `reviewId` (one of them), if it is this app's. */
async function reviewNamed(docs: Docs, app: ReviewApp, named: { sourceId?: string; reviewId?: string }) {
  if ((named.sourceId === undefined) === (named.reviewId === undefined)) throw fail("invalid", "Name the review by sourceId or reviewId.");
  const id = named.reviewId === undefined ? null : await normalizeId(docs, "reviews", named.reviewId);
  const review = named.sourceId !== undefined ? await reviewBySource(docs, app, named.sourceId) : id ? await docs.get("reviews", id) : null;
  if (!review || review.app !== app) throw fail("missing", "That review is not one of this app's.");
  return review;
}

/** The note, if it is this app's. */
async function noteOf(docs: Docs, app: ReviewApp, noteId: string) {
  const id = await normalizeId(docs, "reviewNotes", noteId);
  const note = id ? await docs.get("reviewNotes", id) : null;
  if (!note || note.app !== app) throw fail("missing", "That note is not one of this app's.");
  return note;
}

/** For a list: only the rows (reviews or notes) whose source is the caller's (none: all of them). */
async function onlyTheirs(docs: Docs, caller: PortCaller | undefined, app: ReviewApp, rows: Doc[]) {
  if (!caller || caller.admin) return rows;
  const theirs = await theirSources(docs.ctx.db, caller, app, rows.map((row) => row.sourceId as string));
  return rows.filter((row) => theirs.has(row.sourceId as string));
}

const versionView = (row: Doc) => ({
  n: row.n,
  kind: row.kind,
  key: row.key,
  posterKey: row.posterKey ?? null,
  sourceRev: row.sourceRev ?? null,
  sizeBytes: row.sizeBytes ?? null,
  meta: row.meta,
  createdBy: row.createdBy,
  createdAt: row.createdAt,
  deleted: !!row.deletedAt,
});

const reviewView = (row: Doc) => ({
  reviewId: row._id,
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
});

type Args = Record<string, unknown>;

const publish: Port = {
  kind: "mutation",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; sourceId: string; title: string; kind: string; key: string; meta: unknown; posterKey?: string; sourceRev?: number; by?: string }>(raw, {
      app: v.string(), sourceId: v.string(), title: v.string(), kind: v.string(), key: v.string(), meta: v.any(), posterKey: v.optional(v.string()), sourceRev: v.optional(v.number()), by: v.optional(v.string()), ...CALLER,
    });
    const caller = callerOf(raw);
    return write(ctx, async (docs) => {
      const app = appOf(args.app);
      const sourceId = label(args.sourceId, "sourceId");
      await needSource(ctx.db, caller, app, sourceId, "write");
      const title = cleanText(args.title.trim().slice(0, TITLE), TITLE);
      if (!title) throw fail("invalid", "A review needs a title.");
      if (args.kind !== REVIEW_KIND[app]) throw fail("invalid", `${app} shares a ${REVIEW_KIND[app]}.`);
      for (const key of [args.key, args.posterKey]) if (key !== undefined && !reviewKeyAllowed(app, key)) throw fail("invalid", `Every key must sit under ${reviewKeys(app)}.`);
      if (jsonBytes(args.meta) > REVIEW_LIMITS.metaBytes) throw fail("invalid", "meta is larger than 512 KB.");
      const by = label(args.by ?? app, "by");
      const now = ctx.now();
      let review = await reviewBySource(docs, app, sourceId);
      if (review) {
        const latest = (await versionsOf(docs, review._id)).at(-1);
        if (latest && latest.key === args.key) {
          await docs.patch("reviews", review._id, { title, access: "open", updatedAt: now });
          return { reviewId: review._id, token: review.token, url: reviewUrl(review.token as string), version: latest.n };
        }
      }
      if (!review) {
        const id = await docs.insert("reviews", { app, sourceId, title, token: newLinkToken(ctx), access: "open", currentVersion: 0, openCount: 0, noteCount: 0, createdBy: by, createdAt: now, updatedAt: now });
        review = await docs.get("reviews", id);
        if (!review) throw new Error("The review vanished as it was made.");
      }
      const n = (review.currentVersion as number) + 1;
      await docs.insert("reviewVersions", {
        reviewId: review._id,
        n,
        kind: args.kind,
        key: args.key,
        ...(args.posterKey ? { posterKey: args.posterKey } : {}),
        ...(args.sourceRev !== undefined ? { sourceRev: args.sourceRev } : {}),
        meta: args.meta ?? null,
        createdBy: by,
        createdAt: now,
      });
      // Edit keeps only the newest version's files: the ones before it retire (retireOthers).
      if (app === "edit") await retireOthers(docs, review, await versionsOf(docs, review._id), n, now);
      // A new version after an approval opens the review again.
      await docs.patch("reviews", review._id, { title, access: "open", currentVersion: n, approved: undefined, updatedAt: now });
      return { reviewId: review._id, token: review.token, url: reviewUrl(review.token as string), version: n };
    });
  },
};

const setAccess: Port = {
  kind: "mutation",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; sourceId: string; access: "open" | "closed" }>(raw, { app: v.string(), sourceId: v.string(), access: v.literal("open", "closed"), ...CALLER });
    const caller = callerOf(raw);
    return write(ctx, async (docs) => {
      await needSource(ctx.db, caller, appOf(args.app), args.sourceId, "write");
      const review = await reviewBySource(docs, appOf(args.app), args.sourceId);
      if (!review) throw fail("missing", "That source has never been shared.");
      await docs.patch("reviews", review._id, { access: args.access, updatedAt: ctx.now() });
      return { access: args.access };
    });
  },
};

const open: Port = {
  kind: "query",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; withCoverage?: boolean }>(raw, {
      app: v.string(), withCoverage: v.optional(v.boolean()), ...CALLER,
    });
    return read(ctx, async (docs) => {
      const app = appOf(args.app);
      const all = await docs.query("reviews", 'SELECT * FROM "reviews" WHERE "app" = ? ORDER BY "updatedAt" DESC, "_creationTime" DESC, "_id" DESC LIMIT 1000', [app], (doc) => doc.app === app, byIndex(["app", "updatedAt"], true));
      const rows = await onlyTheirs(docs, callerOf(raw), app, all);
      const visible = rows.map((row) => ({
        sourceId: row.sourceId,
        reviewId: row._id,
        title: row.title,
        url: reviewUrl(row.token as string),
        access: row.access as "open" | "closed",
        open: row.openCount,
        latestVersion: row.currentVersion,
        approved: approvalView(row),
        updatedAt: row.updatedAt,
      }));
      // Access checks can turn 1,000 matches into a short list. Only the
      // unfiltered query can tell a client when absence means deletion.
      return args.withCoverage ? { rows: visible, complete: all.length < 1000 } : visible;
    });
  },
};

const changes: Port = {
  kind: "query",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; cursor?: number; since?: number }>(raw, { app: v.string(), cursor: v.optional(v.number()), since: v.optional(v.number()), ...CALLER });
    return read(ctx, async (docs) => {
      const app = appOf(args.app);
      const limit = REVIEW_LIMITS.changesPage;
      const shown = async (notes: Doc[]) => (await onlyTheirs(docs, callerOf(raw), app, notes)).map(noteView);
      if (args.cursor === undefined && args.since !== undefined) {
        const since = args.since;
        const page = await docs.query("reviewNotes", 'SELECT * FROM "reviewNotes" WHERE "app" = ? AND "updatedAt" > ? ORDER BY "updatedAt", "_creationTime", "_id" LIMIT ?', [app, since, limit + 1], (doc) => doc.app === app && (doc.updatedAt as number) > since, byIndex(["app", "updatedAt"]));
        const notes = page.slice(0, limit);
        return { notes: await shown(notes), since: notes.at(-1)?.updatedAt ?? since, more: page.length > notes.length };
      }
      const cursor = args.cursor ?? 0;
      const page = await docs.query("reviewNotes", 'SELECT * FROM "reviewNotes" WHERE "app" = ? AND "seq" > ? ORDER BY "seq", "_creationTime", "_id" LIMIT ?', [app, cursor, limit + 1], (doc) => doc.app === app && (doc.seq as number) > cursor, byIndex(["app", "seq"]));
      const notes = page.slice(0, limit);
      return { notes: await shown(notes), cursor: notes.at(-1)?.seq ?? cursor, more: page.length > notes.length };
    });
  },
};

const get: Port = {
  kind: "query",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; sourceId: string }>(raw, { app: v.string(), sourceId: v.string(), ...CALLER });
    return read(ctx, async (docs) => {
      await needSource(ctx.db, callerOf(raw), appOf(args.app), args.sourceId, "read");
      const { review, versions, notes } = await reviewWhole(docs, { app: appOf(args.app), sourceId: args.sourceId });
      if (!review) return null;
      return { ...reviewView(review), versions: versions.map(versionView), notes: notes.filter((note) => !note.deletedAt).map(noteView) };
    });
  },
};

const claim: Port = {
  kind: "mutation",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; noteIds: string[]; by: string; machine?: string; manual?: boolean }>(raw, { app: v.string(), noteIds: v.array(v.string()), by: v.string(), machine: v.optional(v.string()), manual: v.optional(v.boolean()), ...CALLER });
    const caller = callerOf(raw);
    return write(ctx, async (docs) => {
      const app = appOf(args.app);
      const by = label(args.by, "by");
      if (args.noteIds.length > REVIEW_LIMITS.claimBatch) throw fail("invalid", `Claim at most ${REVIEW_LIMITS.claimBatch} notes at a time.`);
      // Only by hand: a claim without `manual` is an older build's, and gets none.
      const now = ctx.now();
      const claimed: string[] = [];
      let refused = false;
      for (const noteId of new Set(args.noteIds)) {
        const note = await noteOf(docs, app, noteId);
        await needSource(ctx.db, caller, app, note.sourceId as string, "write");
        if (!args.manual) {
          refused = true;
          continue;
        }
        if (!claimable(note as unknown as Parameters<typeof claimable>[0], now)) continue;
        await patchNote(docs, note, { attempt: { by, at: now } });
        claimed.push(note._id);
      }
      return refused && !claimed.length ? { claimed, reason: "not_fixer" as const } : { claimed };
    });
  },
};

const release: Port = {
  kind: "mutation",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; noteIds: string[]; by: string }>(raw, { app: v.string(), noteIds: v.array(v.string()), by: v.string(), ...CALLER });
    const caller = callerOf(raw);
    return write(ctx, async (docs) => {
      const app = appOf(args.app);
      if (args.noteIds.length > REVIEW_LIMITS.claimBatch) throw fail("invalid", `Release at most ${REVIEW_LIMITS.claimBatch} notes at a time.`);
      const released: string[] = [];
      for (const noteId of new Set(args.noteIds)) {
        const note = await noteOf(docs, app, noteId);
        await needSource(ctx.db, caller, app, note.sourceId as string, "write");
        if ((note.attempt as { by?: string } | undefined)?.by !== args.by || note.status !== "open") continue;
        await patchNote(docs, note, { attempt: undefined });
        released.push(note._id);
      }
      return { released };
    });
  },
};

const resolve: Port = {
  kind: "mutation",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; noteId: string; version: number; changedRanges: unknown; fixSummary?: string; outcome?: string }>(raw, {
      app: v.string(), noteId: v.string(), version: v.number(), changedRanges: v.any(), fixSummary: v.optional(v.string()), outcome: v.optional(v.string()), ...CALLER,
    });
    const caller = callerOf(raw);
    return write(ctx, async (docs) => {
      const app = appOf(args.app);
      const note = await noteOf(docs, app, args.noteId);
      await needSource(ctx.db, caller, app, note.sourceId as string, "write");
      if (note.deletedAt) throw fail("missing", "Its writer deleted that note.");
      if (note.parentId) throw fail("invalid", "A reply is not resolved; its note is.");
      const review = await docs.get("reviews", note.reviewId as string);
      if (!review) throw fail("missing", "That note's review is gone.");
      const current = review.currentVersion as number;
      if (!Number.isInteger(args.version) || args.version < 1 || args.version > current + 1) throw fail("invalid", `version must be 1 to ${current + 1}, the next one to be shared.`);
      if (args.outcome !== undefined) {
        if (!isSuggestionOutcome(args.outcome)) throw fail("invalid", 'outcome is "accepted" or "rejected".');
        if (note.intent !== "suggestion") throw fail("invalid", "Only a suggestion is accepted or rejected.");
      }
      const fixSummary = cleanText(args.fixSummary, REVIEW_LIMITS.fixSummary);
      if (!fixSummary && (args.outcome === undefined || args.fixSummary?.trim())) throw fail("invalid", `fixSummary must be 1 to ${REVIEW_LIMITS.fixSummary} characters.`);
      if (jsonBytes(args.changedRanges) > REVIEW_LIMITS.rangesBytes) throw fail("invalid", "changedRanges is larger than 64 KB.");
      // A new fix needs checking again; a "not fixed" stays, so it reads as a retry.
      await patchNote(docs, note, { status: "done", confirmed: undefined, doneInVersion: args.version, changedRanges: args.changedRanges ?? null, fixSummary: fixSummary ?? undefined, outcome: args.outcome });
      return { noteId: note._id, status: "done" as const, outcome: (args.outcome as "accepted" | "rejected" | undefined) ?? null };
    });
  },
};

/** Edit's automatic status line. A person's reply, even through the app, is not one. */
function automaticStatus(author: string, text: string) {
  return author.endsWith("'s agent") && /^\s*(?:Not changed|Left|Done|Fixed):/i.test(text);
}

/** The latest reply under a note, when it is the same automatic status again. */
async function repeatedStatusReply(docs: Docs, root: Doc, author: string, text: string) {
  const replies = (await notesOf(docs, root.reviewId as string)).filter((row) => row.parentId === root._id && !row.deletedAt);
  const last = replies.reduce<Doc | null>((best, row) => (!best || (row.createdAt as number) >= (best.createdAt as number) ? row : best), null);
  return last?.fromApp && last.author === author && last.text === text ? last : null;
}

const reply: Port = {
  kind: "mutation",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; noteId: string; text: string; author: string }>(raw, { app: v.string(), noteId: v.string(), text: v.string(), author: v.string(), ...CALLER });
    const caller = callerOf(raw);
    return write(ctx, async (docs) => {
      const app = appOf(args.app);
      const root = await rootOf(docs, await noteOf(docs, app, args.noteId));
      await needSource(ctx.db, caller, app, root.sourceId as string, "write");
      if (root.deletedAt) throw fail("missing", "Its writer deleted that note.");
      const review = await docs.get("reviews", root.reviewId as string);
      if (!review) throw fail("missing", "That note's review is gone.");
      const author = label(args.author, "author");
      const text = cleanText(args.text, REVIEW_LIMITS.text);
      if (!text) throw fail("invalid", `A reply is 1 to ${REVIEW_LIMITS.text} characters.`);
      // The same automatic status in a row is one result, not another reviewer-facing reply.
      if (automaticStatus(author, text)) {
        const existing = await repeatedStatusReply(docs, root, author, text);
        if (existing) return { noteId: existing._id, deduped: true as const };
      }
      if ((review.noteCount as number) >= REVIEW_LIMITS.notesPerReview) throw fail("invalid", "This review holds as many notes as it can.");
      const noteId = await insertNote(docs, { reviewId: root.reviewId as string, app, sourceId: root.sourceId, version: review.currentVersion, parentId: root._id, text, author, fromApp: true, status: "open" });
      return { noteId };
    });
  },
};

const status: Port = {
  kind: "mutation",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; noteId: string; state: "left"; reason: string; details?: string; attemptAt?: number }>(raw, {
      app: v.string(), noteId: v.string(), state: v.literal("left"), reason: v.string(), details: v.optional(v.string()), attemptAt: v.optional(v.number()), ...CALLER,
    });
    const caller = callerOf(raw);
    return write(ctx, async (docs) => {
      const app = appOf(args.app);
      const root = await rootOf(docs, await noteOf(docs, app, args.noteId));
      await needSource(ctx.db, caller, app, root.sourceId as string, "write");
      if (root.deletedAt || root.parentId) throw fail("missing", "That note is not on this review.");
      if (root.status !== "open") throw fail("invalid", "Only an open note can record an unresolved result.");
      const review = await docs.get("reviews", root.reviewId as string);
      if (!review) throw fail("missing", "That note's review is gone.");
      const reason = cleanText(args.reason, 180);
      if (!reason) throw fail("invalid", "A status reason is 1 to 180 characters.");
      const details = cleanText(args.details ?? args.reason, REVIEW_LIMITS.text);
      if (!details) throw fail("invalid", `Status details are 1 to ${REVIEW_LIMITS.text} characters.`);
      if (args.attemptAt !== undefined && (!Number.isInteger(args.attemptAt) || args.attemptAt < 0)) throw fail("invalid", "attemptAt must be a whole number of milliseconds.");
      const now = ctx.now();
      type Report = { state: string; reason: string; details: string; version: number; at: number; attemptAt?: number };
      const current = root.statusReport as Report | undefined;
      if (current && current.state === "left" && current.reason === reason && current.details === details) return { noteId: root._id, at: current.at, deduped: true as const };
      const earlier = (root.statusHistory as Report[] | undefined) ?? [];
      const prior = current ? [...earlier, current] : [...earlier];
      const history = prior.length > 40 ? prior.slice(prior.length - 40) : prior;
      await patchNote(docs, root, {
        statusReport: { state: "left", reason, details, version: review.currentVersion, at: now, ...(args.attemptAt !== undefined ? { attemptAt: args.attemptAt } : {}) },
        ...(history.length > 0 ? { statusHistory: history } : {}),
      });
      return { noteId: root._id, at: now, deduped: false as const };
    });
  },
};

const check: Port = {
  kind: "mutation",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; noteId: string; author: string; verdict: "confirmed" | "notFixed"; text?: string }>(raw, {
      app: v.string(), noteId: v.string(), author: v.string(), verdict: v.literal("confirmed", "notFixed"), text: v.optional(v.string()), ...CALLER,
    });
    const caller = callerOf(raw);
    return write(ctx, async (docs) => {
      const app = appOf(args.app);
      const note = await noteOf(docs, app, args.noteId);
      await needSource(ctx.db, caller, app, note.sourceId as string, "write");
      if (note.deletedAt || note.parentId) throw fail("missing", "That note is not on this review.");
      const review = await docs.get("reviews", note.reviewId as string);
      if (!review) throw fail("missing", "That note's review is gone.");
      if (review.access !== "open" || review.approved) throw fail("closed", "This review is closed; its notes stay as they are.");
      if (note.status !== "done") throw fail("invalid", "Only a fixed note can be checked.");
      const author = label(args.author, "author");
      const text = args.text === undefined ? null : cleanText(args.text, REVIEW_LIMITS.text);
      if (args.text !== undefined && !text) throw fail("invalid", `A reply is 1 to ${REVIEW_LIMITS.text} characters.`);
      if (text) {
        if ((review.noteCount as number) >= REVIEW_LIMITS.notesPerReview) throw fail("invalid", "This review holds as many notes as it can.");
        // A person's word, not the app's: the page doesn't read it as the agent leaving the note.
        await insertNote(docs, { reviewId: review._id, app, sourceId: review.sourceId, version: review.currentVersion, parentId: note._id, text, author, fromApp: false, status: "open" });
      }
      if (args.verdict === "notFixed") await reopenNote(docs, note, author, review.currentVersion as number);
      else await patchNote(docs, note, { confirmed: { by: author, at: ctx.now() }, notFixed: undefined });
      return { noteId: note._id, status: args.verdict === "notFixed" ? ("open" as const) : ("done" as const) };
    });
  },
};

const note: Port = {
  kind: "mutation",
  async run(ctx, raw) {
    const args = validate<
      Args & {
        app: string; sourceId?: string; reviewId?: string; version: number; at?: number; range?: { startMs: number; endMs: number }; anchor?: unknown; text: string; author?: string; kind?: string; intent?: string; replacement?: string; context?: { before: string; after: string }; group?: string;
      }
    >(raw, {
      app: v.string(), sourceId: v.optional(v.string()), reviewId: v.optional(v.string()), version: v.number(), at: v.optional(v.number()), range: v.optional(v.object({ startMs: v.number(), endMs: v.number() })), anchor: v.optional(v.any()), text: v.string(), author: v.optional(v.string()),
      kind: v.optional(v.string()), intent: v.optional(v.string()), replacement: v.optional(v.string()), context: v.optional(v.object({ before: v.string(), after: v.string() })), group: v.optional(v.string()), ...CALLER,
    });
    const caller = callerOf(raw);
    return write(ctx, async (docs) => {
      const app = appOf(args.app);
      const review = await reviewNamed(docs, app, args);
      await needSource(ctx.db, caller, app, review.sourceId as string, "write");
      const approved = approvalView(review);
      if (approved) throw fail("closed", `v${approved.version} is approved; this review takes no new notes.`);
      if ((review.noteCount as number) >= REVIEW_LIMITS.notesPerReview) throw fail("invalid", "This review holds as many notes as it can.");
      const version = await versionOf(docs, review._id, args.version);
      if (!version) throw fail("missing", "That version is not on this review.");
      if (args.kind !== undefined && args.intent !== undefined && args.kind !== args.intent) throw fail("invalid", "kind and intent name the same thing; give one.");
      const intent = args.intent ?? args.kind;
      const text = cleanText(args.text, REVIEW_LIMITS.text);
      if (!text && !(intent === "suggestion" && !args.text.trim())) throw fail("invalid", `A note is 1 to ${REVIEW_LIMITS.text} characters.`);
      const places = [args.at, args.range, args.anchor].filter((place) => place !== undefined && place !== null);
      if (places.length > 1) throw fail("invalid", "Give at most one of at, range and anchor.");
      const kind = version.kind as ReviewKind;
      const given = args.at !== undefined ? { kind: "time", ms: args.at } : args.range ? { kind: "time", ms: args.range.startMs, endMs: args.range.endMs } : args.anchor;
      const general = given === undefined || given === null;
      const anchor = general ? null : parseAnchor(given, kind, version.meta);
      if (typeof anchor === "string") throw fail("invalid", anchor);
      const details = parseDetails(
        {
          ...(intent !== undefined ? { intent } : {}),
          ...(args.replacement !== undefined ? { replacement: args.replacement } : {}),
          ...(args.context !== undefined ? { context: args.context } : {}),
          ...(args.group !== undefined ? { group: args.group } : {}),
          ...(general ? { general: true } : {}),
        },
        kind,
        anchor,
        version.meta,
      );
      if (typeof details === "string") throw fail("invalid", details);
      const noteId = await insertNote(docs, {
        reviewId: review._id,
        app,
        sourceId: review.sourceId,
        version: version.n,
        ...(anchor ? { anchor } : {}),
        text: text ?? suggestionText(anchor?.kind === "text" ? anchor.quote : "", details.replacement ?? ""),
        author: args.author === undefined ? REVIEW_APP_NAMES[app] : label(args.author, "author"),
        fromApp: true,
        status: "open",
        ...details,
      });
      return { noteId, reviewId: review._id };
    });
  },
};

const deleteNote: Port = {
  kind: "mutation",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; noteId: string }>(raw, { app: v.string(), noteId: v.string(), ...CALLER });
    const caller = callerOf(raw);
    return write(ctx, async (docs) => {
      const app = appOf(args.app);
      const note = await noteOf(docs, app, args.noteId);
      await needSource(ctx.db, caller, app, note.sourceId as string, "write");
      if (!note.fromApp || note.guest) throw fail("invalid", "Only the app's own notes are deleted here.");
      if (!note.deletedAt) await markDeleted(docs, note);
      return { noteId: note._id, deleted: true as const };
    });
  },
};

const retime: Port = {
  kind: "mutation",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; sourceId: string; version: number; moves: { noteId: string; ms: number; endMs?: number }[] }>(raw, {
      app: v.string(), sourceId: v.string(), version: v.number(), moves: v.array(v.object({ noteId: v.string(), ms: v.number(), endMs: v.optional(v.number()) })), ...CALLER,
    });
    const caller = callerOf(raw);
    return write(ctx, async (docs) => {
      const app = appOf(args.app);
      await needSource(ctx.db, caller, app, args.sourceId, "write");
      if (args.moves.length > 500) throw fail("invalid", "At most 500 notes at once.");
      let moved = 0;
      for (const move of args.moves) {
        const note = await noteOf(docs, app, move.noteId);
        const anchor = note.anchor as { kind?: unknown; ms?: unknown; endMs?: unknown } | undefined;
        if (note.sourceId !== args.sourceId || note.version !== args.version) throw fail("invalid", `Note ${move.noteId} isn't on version ${args.version} of this review.`);
        if (anchor?.kind !== "time") throw fail("invalid", `Note ${move.noteId} has no time to move.`);
        if (!Number.isFinite(move.ms) || move.ms < 0 || (move.endMs !== undefined && (!Number.isFinite(move.endMs) || move.endMs < move.ms))) throw fail("invalid", "A note's time is a moment (ms), and its end after it.");
        const { endMs: _old, ...rest } = anchor;
        await patchNote(docs, note, { anchor: { ...rest, ms: Math.round(move.ms), ...(move.endMs !== undefined ? { endMs: Math.round(move.endMs) } : {}) } });
        moved += 1;
      }
      return { moved };
    });
  },
};

const approve: Port = {
  kind: "mutation",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; sourceId: string; version: number; by: string }>(raw, { app: v.string(), sourceId: v.string(), version: v.number(), by: v.string(), ...CALLER });
    const caller = callerOf(raw);
    return write(ctx, async (docs) => {
      await needSource(ctx.db, caller, appOf(args.app), args.sourceId, "write");
      const review = await reviewBySource(docs, appOf(args.app), args.sourceId);
      if (!review) throw fail("missing", "That source has never been shared.");
      const by = label(args.by, "by");
      const { approved, deletedVersions } = await approveVersion(docs, review, args.version, by);
      return { approved, deletedVersions };
    });
  },
};

const unapprove: Port = {
  kind: "mutation",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; sourceId: string }>(raw, { app: v.string(), sourceId: v.string(), ...CALLER });
    const caller = callerOf(raw);
    return write(ctx, async (docs) => {
      await needSource(ctx.db, caller, appOf(args.app), args.sourceId, "write");
      const review = await reviewBySource(docs, appOf(args.app), args.sourceId);
      if (!review) throw fail("missing", "That source has never been shared.");
      if (review.approved) await docs.patch("reviews", review._id, { approved: undefined, updatedAt: ctx.now() });
      return { approved: null };
    });
  },
};

function folderOf(key: string): string {
  return key.slice(0, key.lastIndexOf("/"));
}

function languageFile(entry: unknown): entry is { code: string; key: string; fullKey?: unknown } {
  return !!entry && typeof entry === "object"
    && "code" in entry && typeof entry.code === "string"
    && "key" in entry && typeof entry.key === "string";
}

// A version may have been replaced while a Mac was uploading its download.
// Match against the current row inside the transaction, including on retries.
function editDownloadPatch(before: Args, patch: Args): Args {
  if ("share" in patch) return patch;
  const progress = patch.fullUpload as { folder?: string } | undefined;
  if (progress && typeof before.fullKey === "string") return {};
  if (typeof before.downloadFolder === "string") {
    if (progress && progress.folder !== before.downloadFolder) return {};
    if (typeof patch.fullKey === "string" && folderOf(patch.fullKey) !== before.downloadFolder) return {};
  }
  // Each machine sends the language list it read. Keep only matching
  // download completions so one machine cannot erase another's changes.
  if (Object.keys(patch).length !== 1 || !Array.isArray(patch.languages)) return patch;
  const incoming = (patch.languages as unknown[]).filter(languageFile);
  if (!incoming.some((entry) => "fullKey" in entry)) return patch;
  if (!Array.isArray(before.languages)) return {};
  return {
    languages: before.languages.map((current: unknown) => {
      if (!languageFile(current)) return current;
      const file = incoming.find((entry) => entry.code === current.code && entry.key === current.key);
      if (typeof file?.fullKey !== "string" || folderOf(file.fullKey) !== folderOf(current.key)) return current;
      return { ...current, fullKey: file.fullKey };
    }),
  };
}

const setMeta: Port = {
  kind: "mutation",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; sourceId?: string; reviewId?: string; version: number; meta: unknown }>(raw, {
      app: v.string(), sourceId: v.optional(v.string()), reviewId: v.optional(v.string()), version: v.number(), meta: v.any(), ...CALLER,
    });
    const caller = callerOf(raw);
    return write(ctx, async (docs) => {
      const app = appOf(args.app);
      const review = await reviewNamed(docs, app, args);
      await needSource(ctx.db, caller, app, review.sourceId as string, "write");
      const row = await versionOf(docs, review._id, args.version);
      if (!row) throw fail("missing", "That version is not on this review.");
      if (row.deletedAt) throw fail("missing", `v${row.n}'s files were deleted when another version was approved.`);
      if (!args.meta || typeof args.meta !== "object" || Array.isArray(args.meta)) throw fail("invalid", "meta is an object of the fields to set.");
      if (keyValues(args.meta).some((key) => !reviewKeyAllowed(app, key))) throw fail("invalid", `Every key must sit under ${reviewKeys(app)}.`);
      const before = row.meta && typeof row.meta === "object" && !Array.isArray(row.meta) ? (row.meta as Record<string, unknown>) : {};
      const patch = args.meta as Args;
      const meta = { ...before, ...(app === "edit" ? editDownloadPatch(before, patch) : patch) };
      if (jsonBytes(meta) > REVIEW_LIMITS.metaBytes) throw fail("invalid", "meta would be larger than 512 KB.");
      await docs.patch("reviewVersions", row._id, { meta });
      // A key the merge replaced names a file nothing else may need.
      const kept = new Set(Object.values(metaKeys(meta)));
      const dropped = Object.values(metaKeys(before)).filter((key) => !kept.has(key) && reviewKeyAllowed(app, key));
      if (dropped.length) {
        const named = new Set<string>();
        for (const other of await versionsOf(docs, review._id))
          if (other._id !== row._id && !other.deletedAt) for (const key of [other.key as string, other.posterKey as string | undefined, ...Object.values(metaKeys(other.meta))]) if (key) named.add(key);
        for (const key of dropped) if (!named.has(key) && key !== row.key && key !== row.posterKey) await queueCleanup(docs, REVIEW_FILE_CLEANUP, key);
      }
      await docs.patch("reviews", review._id, { updatedAt: ctx.now() });
      return { reviewId: review._id, version: row.n, files: Object.keys(metaKeys(meta)) };
    });
  },
};

const compress: Port = {
  kind: "mutation",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; sourceId: string; key: string; meta: unknown; sourceRev?: number; by?: string }>(raw, {
      app: v.string(), sourceId: v.string(), key: v.string(), meta: v.any(), sourceRev: v.optional(v.number()), by: v.optional(v.string()), ...CALLER,
    });
    const caller = callerOf(raw);
    return write(ctx, async (docs) => {
      const app = appOf(args.app);
      await needSource(ctx.db, caller, app, label(args.sourceId, "sourceId"), "write");
      const review = await reviewBySource(docs, app, label(args.sourceId, "sourceId"));
      if (!review) throw fail("missing", "That source has never been shared.");
      if (!reviewKeyAllowed(app, args.key)) throw fail("invalid", `Every key must sit under ${reviewKeys(app)}.`);
      if (keyValues(args.meta).some((key) => !reviewKeyAllowed(app, key))) throw fail("invalid", `Every key must sit under ${reviewKeys(app)}.`);
      if (jsonBytes(args.meta) > REVIEW_LIMITS.metaBytes) throw fail("invalid", "meta is larger than 512 KB.");
      const by = label(args.by ?? app, "by");
      const now = ctx.now();
      const versions = await versionsOf(docs, review._id);
      // Files the new v1 names stay; every other version's go.
      const kept = new Set<string>([args.key, ...Object.values(metaKeys(args.meta))]);
      const removed: number[] = [];
      for (const row of versions) {
        for (const key of [row.key as string, row.posterKey as string | undefined, ...Object.values(metaKeys(row.meta))])
          if (key && !kept.has(key) && reviewKeyAllowed(app, key)) {
            kept.add(key);
            await queueCleanup(docs, REVIEW_FILE_CLEANUP, key);
          }
        if (row.n !== 1) {
          await docs.delete("reviewVersions", row._id);
          removed.push(row.n as number);
        }
      }
      const first = versions.find((row) => row.n === 1);
      const fields = { kind: REVIEW_KIND[app], key: args.key, meta: args.meta ?? null, createdBy: by, createdAt: now, ...(args.sourceRev !== undefined ? { sourceRev: args.sourceRev } : {}) };
      if (first) await docs.patch("reviewVersions", first._id, { ...fields, posterKey: undefined, sizeBytes: undefined, deletedAt: undefined });
      else await docs.insert("reviewVersions", { reviewId: review._id, n: 1, ...fields });
      for (const note of await notesOf(docs, review._id)) {
        const moved: Record<string, unknown> = {};
        if ((note.version as number) > 1) moved.version = 1;
        if (note.doneInVersion !== undefined && (note.doneInVersion as number) > 1) moved.doneInVersion = 1;
        const notFixed = note.notFixed as { version: number } | undefined;
        if (notFixed && notFixed.version > 1) moved.notFixed = { ...notFixed, version: 1 };
        if (Object.keys(moved).length) await patchNote(docs, note, moved);
      }
      await docs.patch("reviews", review._id, { currentVersion: 1, approved: undefined, access: "open", updatedAt: now });
      return { reviewId: review._id, token: review.token, url: reviewUrl(review.token as string), version: 1, removed };
    });
  },
};

const remove: Port = {
  kind: "mutation",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; sourceId: string }>(raw, { app: v.string(), sourceId: v.string(), ...CALLER });
    const caller = callerOf(raw);
    return write(ctx, async (docs) => {
      const app = appOf(args.app);
      await needSource(ctx.db, caller, app, label(args.sourceId, "sourceId"), "remove");
      const review = await reviewBySource(docs, app, label(args.sourceId, "sourceId"));
      if (!review) return { removed: false as const, versions: 0, notes: 0, keys: [] as string[] };
      const keys = new Set<string>();
      const versions = await versionsOf(docs, review._id);
      for (const row of versions) {
        for (const key of [row.key as string, row.posterKey as string | undefined, ...Object.values(metaKeys(row.meta))]) if (key && reviewKeyAllowed(app, key)) keys.add(key);
        await docs.delete("reviewVersions", row._id);
      }
      const notes = await notesOf(docs, review._id);
      for (const one of notes) await docs.delete("reviewNotes", one._id);
      await docs.delete("reviews", review._id);
      for (const key of keys) await queueCleanup(docs, REVIEW_FILE_CLEANUP, key);
      return { removed: true as const, versions: versions.length, notes: notes.length, keys: [...keys] };
    });
  },
};

// ---- Check-ins: the computers the apps are open on ----------

const MACHINE = /^[A-Za-z0-9_-]{8,64}$/;

function machineOf(value: string) {
  if (!MACHINE.test(value)) throw fail("invalid", "machine is 8 to 64 letters, digits, - or _.");
  return value;
}

/**
 * Writes are spared when nothing changed and the last check-in is this recent. What reads `lastSeenAt` bounds it:
 * accounts' Computers page shows an app open while it checked in within MACHINE_ON_MS (2 min, ports/accounts.ts),
 * and "last seen" to the minute. Edit checks in every 2 min (server reviews.ts POLL_MS), so each of its check-ins
 * still writes; script mode's every 45 s, so every other one does (every 90 s, under the 2 min). Faster than 10 s it
 * wrote all of script mode's (Dec 6: 84 an hour a Mac); a cadence that this and its own interval would push past
 * MACHINE_ON_MS would show an open app as closed.
 */
const CHECK_IN_WRITE_MS = 60_000;

type Working = { title: string; stage: string } | null;

/** The app's row for this computer (accounts' Computers page), kept current. */
async function seen(docs: Docs, app: ReviewApp, machine: string, fields: { name?: string; email?: string | null; working?: Working; busy?: boolean }, now: number) {
  const [row] = await docs.query("accountMachines", 'SELECT * FROM "accountMachines" WHERE "machine" = ? AND "app" = ? ORDER BY "_creationTime", "_id" LIMIT 1', [machine, app], (doc) => doc.machine === machine && doc.app === app, byIndex(["machine", "app"]));
  if (!row) {
    await docs.insert("accountMachines", { machine, app, name: fields.name ?? machine, email: fields.email ?? null, working: fields.working ?? null, ...(fields.busy !== undefined ? { busy: fields.busy } : {}), firstSeenAt: now, lastSeenAt: now });
    return;
  }
  const changed =
    (fields.name !== undefined && fields.name !== row.name) ||
    (fields.email !== undefined && fields.email !== row.email) ||
    (fields.working !== undefined && JSON.stringify(fields.working) !== JSON.stringify(row.working)) ||
    (fields.busy !== undefined && fields.busy !== (row.busy ?? false));
  if (!changed && (row.lastSeenAt as number) > now - CHECK_IN_WRITE_MS) return;
  await docs.patch("accountMachines", row._id, {
    ...(fields.name !== undefined ? { name: fields.name } : {}),
    ...(fields.email !== undefined ? { email: fields.email } : {}),
    ...(fields.working !== undefined ? { working: fields.working } : {}),
    ...(fields.busy !== undefined ? { busy: fields.busy } : {}),
    lastSeenAt: now,
  });
}

const checkIn: Port = {
  kind: "mutation",
  async run(ctx, raw) {
    const args = validate<Args & { app: string; machine: string; name: string; email?: string | null; working?: Working; busy?: boolean }>(raw, {
      app: v.string(), machine: v.string(), name: v.string(), email: v.optional(v.union(v.string(), v.null())), working: v.optional(v.union(v.object({ title: v.string(), stage: v.string() }), v.null())), busy: v.optional(v.boolean()), ...CALLER,
    });
    return transact(ctx, async (docs) => {
      const app = appOf(args.app);
      const machine = machineOf(args.machine);
      const name = label(args.name, "name").slice(0, 80);
      await seen(
        docs,
        app,
        machine,
        {
          name,
          email: args.email?.trim().slice(0, 254) || null,
          working: args.working ? { title: args.working.title.slice(0, TITLE), stage: args.working.stage.slice(0, 120) } : null,
          ...(args.busy !== undefined ? { busy: args.busy } : {}),
        },
        ctx.now(),
      );
      return { chosen: false, requests: [] as never[] };
    });
  },
};

export const reviewsPorts: [string, Port][] = [
  ["reviews:publish", publish],
  ["reviews:setAccess", setAccess],
  ["reviews:open", open],
  ["reviews:changes", changes],
  ["reviews:get", get],
  ["reviews:claim", claim],
  ["reviews:release", release],
  ["reviews:resolve", resolve],
  ["reviews:reply", reply],
  ["reviews:status", status],
  ["reviews:check", check],
  ["reviews:note", note],
  ["reviews:deleteNote", deleteNote],
  ["reviews:retime", retime],
  ["reviews:approve", approve],
  ["reviews:unapprove", unapprove],
  ["reviews:setMeta", setMeta],
  ["reviews:compress", compress],
  ["reviews:remove", remove],
  ["reviews:checkIn", checkIn],
];
