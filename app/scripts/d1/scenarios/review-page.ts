import { EDITOR, EDIT_TOKEN, MINUTE, PROJECTS, RIA, SAM, SCRIPTS, scriptMeta, START, videoMeta, WRITER } from "./reviews-people";
import { scenario } from "./runner";

/**
 * The review site's page and its reviewers (ports/review-page.ts): `page` as the live socket reads it (the agent's
 * claim and an unresolved result on each note), reviewers' notes and replies as who their token says (sign-in
 * required: anyone else is told to sign in), a reply reopening a fixed note, `check` both ways, `deleteNote` (theirs
 * only; the site's server any), the per-person rate and the review's cap (`limited`), and a closed or approved
 * link refusing new notes.
 */

const FULL = "fullfullfullfullfull";
const at = (ms: number) => ({ kind: "time", ms });

export default scenario({
  name: "review-page",
  tables: ["reviews", "reviewVersions", "reviewNotes", "reviewSeq", "cleanup"],
  start: START,
  seed: {
    editProjects: PROJECTS,
    writerScripts: SCRIPTS,
    reviews: [{ app: "edit", sourceId: "p-full", title: "Full", token: FULL, access: "open", currentVersion: 1, openCount: 0, noteCount: 1000, createdBy: "edit", createdAt: START - MINUTE, updatedAt: START - MINUTE }],
    reviewVersions: [{ reviewId: "$seed.reviews.0", n: 1, kind: "video", key: "edit/reviews/p-full/v1/video.mp4", meta: null, createdBy: "edit", createdAt: START - MINUTE }],
  },
  steps: [
    { as: EDITOR, call: "reviews:publish", args: { app: "edit", sourceId: "p-body", title: "Cut", kind: "video", key: "edit/reviews/p-body/v1/video.mp4", posterKey: "edit/reviews/p-body/v1/poster.jpg", meta: videoMeta(1) } },
    { as: EDITOR, call: "reviews:note", args: { app: "edit", sourceId: "p-body", version: 1, text: "The intro drags" } },
    { as: null, call: "reviewPage:page", kind: "query", args: { link: "$1.token" } },
    // 4–11: reviewers' notes.
    { as: null, call: "reviewPage:note", args: { link: "$1.token", text: "Who is this?", anchor: at(2000) }, note: "nobody signed in" },
    { as: null, identity: RIA, call: "reviewPage:note", args: { link: "$1.token", text: "Cut the swearing", anchor: at(2000), intent: "cut", box: { x: 0.1, y: 0.1, w: 0.2, h: 0.2 }, pin: { clipId: "c1", sourceMs: 2000, words: "swearing" } } },
    { as: null, identity: EDIT_TOKEN, call: "reviewPage:note", args: { link: "$1.token", text: "With Edit's token", anchor: at(1) }, note: "a token for another app" },
    { as: null, identity: SAM, call: "reviewPage:note", args: { link: "$1.token", text: "Love it", general: true, scope: "everywhere" } },
    { as: null, identity: SAM, call: "reviewPage:note", args: { link: "$1.token", text: "Both", general: true, anchor: at(5) }, note: "general with an anchor" },
    { as: null, identity: RIA, call: "reviewPage:note", args: { link: "$1.token", text: "Later", version: 5, anchor: at(5) }, note: "no such version" },
    { as: null, identity: RIA, call: "reviewPage:note", args: { link: "$1.token", text: "Agree", parentId: "$2.noteId" } },
    { as: null, identity: RIA, call: "reviewPage:note", args: { link: "$1.token", text: "To what?", parentId: "nope" }, note: "no such note" },
    // 12–19: fixed, reopened by a reply, checked both ways.
    { as: EDITOR, call: "reviews:resolve", args: { app: "edit", noteId: "$5.id", version: 2, fixSummary: "Muted it", changedRanges: [{ ms: 2000 }] } },
    { as: null, identity: RIA, call: "reviewPage:note", args: { link: "$1.token", text: "Not fixed", parentId: "$5.id", reopen: true } },
    { as: EDITOR, call: "reviews:resolve", args: { app: "edit", noteId: "$5.id", version: 2, fixSummary: "Cut it this time", changedRanges: null } },
    { as: null, identity: RIA, call: "reviewPage:check", args: { link: "$1.token", noteId: "$5.id", verdict: "confirmed" } },
    { as: null, identity: SAM, call: "reviewPage:check", args: { link: "$1.token", noteId: "$5.id", verdict: "notFixed", text: "Still hear it" } },
    { as: null, identity: RIA, call: "reviewPage:check", args: { link: "$1.token", noteId: "$2.noteId", verdict: "confirmed" }, note: "not fixed yet" },
    { as: null, identity: RIA, call: "reviewPage:check", args: { link: "$1.token", noteId: "$10.id", verdict: "confirmed" }, note: "a reply" },
    { as: null, call: "reviewPage:check", args: { link: "$1.token", noteId: "$5.id", verdict: "confirmed" }, note: "nobody signed in" },
    // 20–24: deleted, by whom.
    { as: null, identity: SAM, call: "reviewPage:deleteNote", args: { link: "$1.token", noteId: "$5.id" }, note: "Ria's note" },
    { as: null, identity: RIA, call: "reviewPage:deleteNote", args: { link: "$1.token", noteId: "$5.id" }, note: "with its replies" },
    { as: null, identity: RIA, call: "reviewPage:deleteNote", args: { link: "$1.token", noteId: "$5.id" }, note: "again" },
    { as: null, call: "reviewPage:deleteNote", args: { link: "$1.token", noteId: "$7.id", guest: "a".repeat(64) }, note: "a guest" },
    { as: null, call: "reviewPage:deleteNote", args: { link: "$1.token", noteId: "$7.id" }, note: "the site's server: any note" },
    // 25–28: the agent's state as the page shows it.
    { as: EDITOR, call: "reviews:claim", args: { app: "edit", noteIds: ["$2.noteId"], by: "Sphe's agent", manual: true } },
    { as: null, call: "reviewPage:page", kind: "query", args: { link: "$1.token" }, note: "working" },
    { as: EDITOR, call: "reviews:release", args: { app: "edit", noteIds: ["$2.noteId"], by: "Sphe's agent" } },
    { as: EDITOR, call: "reviews:status", args: { app: "edit", noteId: "$2.noteId", state: "left", reason: "Needs a decision" } },
    { as: null, call: "reviewPage:page", kind: "query", args: { link: "$1.token" }, note: "left" },
    // 30–40: one person's rate: ten a minute.
    ...Array.from({ length: 10 }, (_, i) => ({ as: null, identity: SAM, call: "reviewPage:note", args: { link: "$1.token", text: `Note ${i}`, anchor: at(100 * i) }, ...(i === 0 ? { wait: 2 * MINUTE } : {}) })),
    { as: null, identity: SAM, call: "reviewPage:note", args: { link: "$1.token", text: "One more", anchor: at(1) }, note: "an eleventh in a minute" },
    { as: null, identity: RIA, call: "reviewPage:note", args: { link: "$1.token", text: "Mine's fine", anchor: at(1) }, note: "someone else" },
    { as: null, identity: RIA, call: "reviewPage:note", args: { link: FULL, text: "Too many", anchor: at(1) }, note: "the review is full" },
    { as: EDITOR, call: "reviews:note", args: { app: "edit", sourceId: "p-full", version: 1, text: "Too many" }, note: "full for the app too" },
    // 44–50: a script's page, a suggestion from it, closed and approved links.
    { as: WRITER, call: "reviews:publish", args: { app: "writer", sourceId: "s-int", title: "Script", kind: "script", key: "writer/reviews/s-int/v1/script.json", meta: scriptMeta("The quick brown fox.") } },
    { as: null, identity: RIA, call: "reviewPage:note", args: { link: "$44.token", text: "", anchor: { kind: "text", blockId: "b1", start: 10, end: 15, quote: "brown" }, intent: "suggestion", replacement: "red" } },
    { as: null, identity: RIA, call: "reviewPage:note", args: { link: "$44.token", text: "", anchor: { kind: "text", blockId: "b2", start: 0, end: 7, quote: "Earlier", side: "before" }, action: "extend" }, note: "no words, not a suggestion" },
    { as: null, identity: RIA, call: "reviewPage:note", args: { link: "$44.token", text: "Start earlier", anchor: { kind: "text", blockId: "b2", start: 0, end: 7, quote: "Earlier", side: "before" }, action: "extend" } },
    { as: null, call: "reviewPage:page", kind: "query", args: { link: "$44.token" } },
    { as: null, call: "reviewPage:version", kind: "query", args: { link: "$44.token", version: 1 } },
    { as: WRITER, call: "reviews:setAccess", args: { app: "writer", sourceId: "s-int", access: "closed" } },
    { as: null, call: "reviewPage:page", kind: "query", args: { link: "$44.token" }, note: "closed" },
    { as: null, identity: RIA, call: "reviewPage:note", args: { link: "$44.token", text: "Closed?", general: true }, note: "closed" },
    { as: EDITOR, call: "reviews:approve", args: { app: "edit", sourceId: "p-body", version: 1, by: "Sphe" } },
    { as: null, identity: RIA, call: "reviewPage:note", args: { link: "$1.token", text: "After", general: true }, note: "approved" },
    { as: null, identity: RIA, call: "reviewPage:check", args: { link: "$1.token", noteId: "$2.noteId", verdict: "confirmed" }, note: "approved" },
    { as: null, identity: RIA, call: "reviewPage:deleteNote", args: { link: "$1.token", noteId: "$10.id" }, note: "approved: notes stay" },
    { as: null, call: "reviewPage:page", kind: "query", args: { link: "$1.token" } },
    { as: null, call: "reviewPage:page", kind: "query", args: { link: "no-such-link-at-all" } },
    { as: null, call: "reviewPage:page", kind: "query", args: { link: "short" }, note: "not a link" },
    { as: EDITOR, call: "reviews:changes", kind: "query", args: { app: "edit", cursor: 0 } },
  ],
});
