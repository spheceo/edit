import { COURTROOM, EDITOR, MINUTE, NO_SHARE, PROJECTS, SCRIPTS, scriptMeta, START, videoMeta, WRITER } from "./reviews-people";
import { scenario } from "./runner";

/**
 * The apps' notes (ports/reviews.ts): `reviews:note` (each place a note points, the review named either way, every
 * refusal), `reply` (an automatic status said again is one reply), `status` (deduped, with its history),
 * `claim` and `release` (by hand only, a live claim held, a lapsed one taken), `resolve` (its version's bounds and a
 * suggestion's outcome), `check` (confirmed, and not fixed with a reply), `deleteNote` (twice), `retime`, and the
 * counter and parent counts through all of it, read back by `get` and `changes`.
 */

const EDIT = { app: "edit", sourceId: "p-body" };
const WRITE = { app: "writer", sourceId: "s-int" };
const many = Array.from({ length: 101 }, (_, i) => `n${i}`);

export default scenario({
  name: "reviews-notes",
  tables: ["reviews", "reviewVersions", "reviewNotes", "reviewSeq", "cleanup"],
  start: START,
  seed: { editProjects: PROJECTS, writerScripts: SCRIPTS },
  steps: [
    { as: EDITOR, call: "reviews:publish", args: { ...EDIT, title: "Cut", kind: "video", key: "edit/reviews/p-body/v1/video.mp4", meta: videoMeta(1) } },
    // 2–4: a note on the whole version, at a moment, over a stretch.
    { as: EDITOR, call: "reviews:note", args: { ...EDIT, version: 1, text: "  Fix the intro  " } },
    { as: EDITOR, call: "reviews:note", args: { ...EDIT, version: 1, at: 5000, kind: "cut", text: "Cut this" } },
    { as: EDITOR, call: "reviews:note", args: { ...EDIT, version: 1, range: { startMs: 1000, endMs: 3000 }, intent: "blur", text: "Blur the plate", author: "Sphe" } },
    // 5–14: refused.
    { as: EDITOR, call: "reviews:note", args: { ...EDIT, version: 1, at: 62_001, text: "Past the end" }, note: "after the video" },
    { as: EDITOR, call: "reviews:note", args: { ...EDIT, version: 1, at: 5, range: { startMs: 1, endMs: 2 }, text: "Both" }, note: "two places" },
    { as: EDITOR, call: "reviews:note", args: { ...EDIT, version: 1, kind: "cut", intent: "blur", text: "Which" }, note: "kind and intent differ" },
    { as: EDITOR, call: "reviews:note", args: { ...EDIT, version: 9, text: "Later" }, note: "no such version" },
    { as: EDITOR, call: "reviews:note", args: { ...EDIT, reviewId: "$1.reviewId", version: 1, text: "Both names" }, note: "named twice" },
    { as: EDITOR, call: "reviews:note", args: { app: "edit", reviewId: "$1.reviewId", version: 1, at: 100, text: "By its id" } },
    { as: EDITOR, call: "reviews:note", args: { app: "edit", reviewId: "nope", version: 1, text: "No such review" }, note: "not an id" },
    { as: EDITOR, call: "reviews:note", args: { ...EDIT, version: 1, intent: "wording", text: "A script's intent" }, note: "not a video's intent" },
    { as: EDITOR, call: "reviews:note", args: { ...EDIT, version: 1, text: "   " }, note: "no words" },
    { as: COURTROOM, call: "reviews:note", args: { ...EDIT, version: 1, text: "Not mine" }, note: "not their project" },
    // 15–18: replies; Edit's automatic status said again is the same reply.
    { as: EDITOR, call: "reviews:reply", args: { app: "edit", noteId: "$2.noteId", text: "Not changed: the clip is gone", author: "Sphe's agent" } },
    { as: EDITOR, call: "reviews:reply", args: { app: "edit", noteId: "$2.noteId", text: "Not changed: the clip is gone", author: "Sphe's agent" }, note: "the same status again" },
    { as: EDITOR, call: "reviews:reply", args: { app: "edit", noteId: "$2.noteId", text: "Not changed: the clip is gone", author: "Sphe" }, note: "a person saying it" },
    { as: EDITOR, call: "reviews:reply", args: { app: "edit", noteId: "$15.noteId", text: "A reply to the reply", author: "Sphe" }, note: "joins its note" },
    // 19–22: an unresolved result, said again, changed, and on a reply.
    { as: EDITOR, call: "reviews:status", args: { app: "edit", noteId: "$3.noteId", state: "left", reason: "Can't find the clip", attemptAt: START } },
    { as: EDITOR, call: "reviews:status", args: { app: "edit", noteId: "$3.noteId", state: "left", reason: "Can't find the clip" }, note: "the same result" },
    { as: EDITOR, call: "reviews:status", args: { app: "edit", noteId: "$3.noteId", state: "left", reason: "Still can't", details: "Looked in every clip" } },
    { as: EDITOR, call: "reviews:status", args: { app: "edit", noteId: "$15.noteId", state: "left", reason: "A reply" }, note: "named by a reply: its note takes it" },
    // 23–30: claims.
    { as: EDITOR, call: "reviews:claim", args: { app: "edit", noteIds: ["$3.noteId", "$4.noteId"], by: "run-1" }, note: "an older build's, not by hand" },
    { as: EDITOR, call: "reviews:claim", args: { app: "edit", noteIds: ["$3.noteId", "$4.noteId", "$3.noteId"], by: "run-1", manual: true, machine: "mac-00001" } },
    { as: EDITOR, call: "reviews:claim", args: { app: "edit", noteIds: ["$3.noteId"], by: "run-2", manual: true }, note: "held by run-1" },
    { as: EDITOR, call: "reviews:release", args: { app: "edit", noteIds: ["$3.noteId"], by: "run-2" }, note: "not run-2's" },
    { as: EDITOR, call: "reviews:release", args: { app: "edit", noteIds: ["$4.noteId"], by: "run-1" } },
    { as: EDITOR, call: "reviews:claim", args: { app: "edit", noteIds: ["$3.noteId", "$15.noteId"], by: "run-2", manual: true }, wait: 31 * MINUTE, note: "run-1's claim lapsed; a reply is never taken" },
    { as: EDITOR, call: "reviews:claim", args: { app: "edit", noteIds: ["nope"], by: "run-2", manual: true }, note: "no such note" },
    { as: EDITOR, call: "reviews:claim", args: { app: "edit", noteIds: many, by: "run-2", manual: true }, note: "too many" },
    // 31–35: resolved, and refused.
    { as: EDITOR, call: "reviews:resolve", args: { app: "edit", noteId: "$3.noteId", version: 2, fixSummary: "Cut it\r\nat 5s", changedRanges: [{ from: 1, to: 2 }] } },
    { as: EDITOR, call: "reviews:resolve", args: { app: "edit", noteId: "$3.noteId", version: 3, fixSummary: "Too far", changedRanges: null }, note: "past the next version" },
    { as: EDITOR, call: "reviews:resolve", args: { app: "edit", noteId: "$15.noteId", version: 1, fixSummary: "A reply", changedRanges: null }, note: "a reply" },
    { as: EDITOR, call: "reviews:resolve", args: { app: "edit", noteId: "$2.noteId", version: 1, outcome: "accepted", changedRanges: null }, note: "not a suggestion" },
    { as: EDITOR, call: "reviews:resolve", args: { app: "edit", noteId: "$2.noteId", version: 1, fixSummary: "   ", changedRanges: null }, note: "no summary" },
    // 36–38: checked.
    { as: EDITOR, call: "reviews:check", args: { app: "edit", noteId: "$3.noteId", author: "Sphe", verdict: "confirmed" } },
    { as: EDITOR, call: "reviews:check", args: { app: "edit", noteId: "$3.noteId", author: "Sphe", verdict: "notFixed", text: "Still there" } },
    { as: EDITOR, call: "reviews:check", args: { app: "edit", noteId: "$4.noteId", author: "Sphe", verdict: "confirmed" }, note: "not fixed yet" },
    // 39–41: deleted, twice, then refused.
    { as: EDITOR, call: "reviews:deleteNote", args: { app: "edit", noteId: "$4.noteId" } },
    { as: EDITOR, call: "reviews:deleteNote", args: { app: "edit", noteId: "$4.noteId" }, note: "again: harmless" },
    { as: EDITOR, call: "reviews:resolve", args: { app: "edit", noteId: "$4.noteId", version: 1, fixSummary: "Gone", changedRanges: null }, note: "deleted" },
    // 42–44: what changed, by cursor and by time.
    { as: EDITOR, call: "reviews:changes", kind: "query", args: { app: "edit", cursor: 0 } },
    { as: EDITOR, call: "reviews:changes", kind: "query", args: { app: "edit", since: START + 5000 } },
    { as: EDITOR, call: "reviews:changes", kind: "query", args: { app: "edit", cursor: "$42.cursor" } },
    // 45–47: notes moved to the moments they meant.
    { as: EDITOR, call: "reviews:retime", args: { ...EDIT, version: 1, moves: [{ noteId: "$3.noteId", ms: 4200.6, endMs: 4800.2 }, { noteId: "$10.noteId", ms: 90 }] } },
    { as: EDITOR, call: "reviews:retime", args: { ...EDIT, version: 1, moves: [{ noteId: "$3.noteId", ms: 1 }, { noteId: "$2.noteId", ms: 1 }] }, note: "a general note has no time: nothing moves" },
    { as: EDITOR, call: "reviews:retime", args: { ...EDIT, version: 2, moves: [{ noteId: "$3.noteId", ms: 1 }] }, note: "not on that version" },
    { as: EDITOR, call: "reviews:get", args: EDIT },
    // 49–58: Writer's notes on words, suggestions among them.
    { as: WRITER, call: "reviews:publish", args: { ...WRITE, title: "Script", kind: "script", key: "writer/reviews/s-int/v1/script.json", meta: scriptMeta("The quick brown fox.") } },
    { as: WRITER, call: "reviews:note", args: { ...WRITE, version: 1, anchor: { kind: "text", blockId: "b1", start: 4, end: 9, quote: "quick" }, intent: "suggestion", replacement: "slow", text: "" } },
    { as: WRITER, call: "reviews:note", args: { ...WRITE, version: 1, anchor: { kind: "text", blockId: "b1", start: 4, end: 9, quote: "quick" }, intent: "suggestion", replacement: "quick", text: "" }, note: "the words already there" },
    { as: WRITER, call: "reviews:note", args: { ...WRITE, version: 1, anchor: { kind: "text", blockId: "b1", start: 4, end: 4, quote: "" }, intent: "suggestion", replacement: "very ", text: "" }, note: "an insertion without its context" },
    { as: WRITER, call: "reviews:note", args: { ...WRITE, version: 1, anchor: { kind: "text", blockId: "b1", start: 4, end: 4, quote: "" }, intent: "suggestion", replacement: "very ", context: { before: "The ", after: "quick" }, group: "g1", text: "" } },
    { as: WRITER, call: "reviews:note", args: { ...WRITE, version: 1, anchor: { kind: "text", blockId: "b2", start: 0, end: 7, quote: "Earlier", side: "before" }, text: "Start earlier" }, note: "footage words need an action" },
    { as: WRITER, call: "reviews:note", args: { ...WRITE, version: 1, anchor: { kind: "text", blockId: "b9", start: 0, end: 1, quote: "x" }, text: "Where" }, note: "no such block" },
    { as: WRITER, call: "reviews:resolve", args: { app: "writer", noteId: "$50.noteId", version: 1, outcome: "accepted", changedRanges: { b1: [4, 8] } } },
    { as: WRITER, call: "reviews:resolve", args: { app: "writer", noteId: "$53.noteId", version: 2, outcome: "maybe", changedRanges: null }, note: "not an outcome" },
    { as: WRITER, call: "reviews:resolve", args: { app: "writer", noteId: "$53.noteId", version: 1, outcome: "rejected", fixSummary: "Reads worse", changedRanges: null } },
    { as: NO_SHARE, call: "reviews:changes", kind: "query", args: { app: "writer", cursor: 0 } },
    { as: NO_SHARE, call: "reviews:reply", args: { app: "writer", noteId: "$50.noteId", text: "Thanks", author: "Nia" }, note: "can't share or fix" },
    { as: WRITER, call: "reviews:approve", args: { ...WRITE, version: 1, by: "Writer" } },
    { as: WRITER, call: "reviews:note", args: { ...WRITE, version: 1, anchor: { kind: "text", blockId: "b1", start: 0, end: 3, quote: "The" }, text: "Too late" }, note: "approved: no new notes" },
    { as: WRITER, call: "reviews:check", args: { app: "writer", noteId: "$50.noteId", author: "Writer", verdict: "confirmed" }, note: "approved: closed" },
    { as: WRITER, call: "reviews:get", args: WRITE },
    { as: EDITOR, call: "reviews:deleteNote", args: { app: "writer", noteId: "$50.noteId" }, note: "another app's note" },
  ],
});
