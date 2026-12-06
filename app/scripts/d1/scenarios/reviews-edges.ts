import { ADMIN, COURTROOM, EDITOR, NO_SHARE, NOBODY, PROJECTS, RIA, SAM, SCRIPTS, START, videoMeta, WRITER } from "./reviews-people";
import { scenario, type Step } from "./runner";

/**
 * The reviews' edges the other scenarios pass by (ports/reviews.ts, ports/review-page.ts): an unresolved result
 * changed 42 times (its history kept to the last 40) and each way `status` refuses; replies, checks and deletes
 * refused for a deleted note, a reply, another app's note or a reviewer's; a closed link still taking the app's
 * notes, reopened by sharing its newest file again; a retry of an approved script's share leaving the approval;
 * `unapprove` with nothing approved; `retime` and `release` refused past their bounds; callers with no person, an
 * admin, nobody, and arguments Convex's validators refuse; the site's reply to a reply joining its note and a
 * reply deleted alone.
 */

const EDIT = { app: "edit", sourceId: "p-body" };
const WRITE = { app: "writer", sourceId: "s-int" };
const at = (ms: number) => ({ kind: "time", ms });
const ids = (n: number) => Array.from({ length: n }, (_, i) => `n${i}`);

const steps: Step[] = [];
/** Adds a step; its number, for `"$<n>.…"` in later ones. */
const add = (step: Step) => steps.push(step);

const share = add({ as: EDITOR, call: "reviews:publish", args: { ...EDIT, title: "Cut", kind: "video", key: "edit/reviews/p-body/v1/video.mp4", meta: videoMeta(1) } });
const general = add({ as: EDITOR, call: "reviews:note", args: { ...EDIT, version: 1, text: "The whole thing" } });
const timed = add({ as: EDITOR, call: "reviews:note", args: { ...EDIT, version: 1, at: 5000, text: "At five" } });
const other = add({ as: EDITOR, call: "reviews:note", args: { ...EDIT, version: 1, at: 9000, text: "At nine" } });

// An unresolved result changed 42 times: the history keeps the last 40.
for (let i = 0; i < 42; i++) add({ as: EDITOR, call: "reviews:status", args: { app: "edit", noteId: `$${timed}.noteId`, state: "left", reason: `Try ${i}`, ...(i % 2 ? { details: `Details ${i}` } : {}), attemptAt: START + i } });
add({ as: EDITOR, call: "reviews:get", args: EDIT });
// Each way status refuses.
add({ as: EDITOR, call: "reviews:status", args: { app: "edit", noteId: `$${timed}.noteId`, state: "left", reason: "Half", attemptAt: 1.5 }, note: "attemptAt not whole" });
add({ as: EDITOR, call: "reviews:status", args: { app: "edit", noteId: `$${timed}.noteId`, state: "left", reason: "Before", attemptAt: -1 }, note: "attemptAt before 0" });
add({ as: EDITOR, call: "reviews:status", args: { app: "edit", noteId: `$${timed}.noteId`, state: "left", reason: "   " }, note: "no reason" });
add({ as: EDITOR, call: "reviews:status", args: { app: "edit", noteId: `$${timed}.noteId`, state: "left", reason: "x".repeat(181) }, note: "a reason too long" });
add({ as: EDITOR, call: "reviews:status", args: { app: "edit", noteId: `$${timed}.noteId`, state: "left", reason: "Fine", details: "  " }, note: "no details" });
add({ as: EDITOR, call: "reviews:status", args: { app: "edit", noteId: `$${timed}.noteId`, state: "done", reason: "Fine" }, note: "not a state it takes" });
add({ as: EDITOR, call: "reviews:resolve", args: { app: "edit", noteId: `$${other}.noteId`, version: 1, fixSummary: "Done", changedRanges: null } });
add({ as: EDITOR, call: "reviews:status", args: { app: "edit", noteId: `$${other}.noteId`, state: "left", reason: "Late" }, note: "a done note" });
add({ as: EDITOR, call: "reviews:claim", args: { app: "edit", noteIds: [`$${other}.noteId`], by: "run-1", manual: true }, note: "a done note isn't taken" });
add({ as: EDITOR, call: "reviews:resolve", args: { app: "edit", noteId: `$${timed}.noteId`, version: 1, fixSummary: "Big", changedRanges: { blob: "x".repeat(70_000) } }, note: "ranges past 64 KB" });

// Replies, checks and deletes refused.
const reply = add({ as: EDITOR, call: "reviews:reply", args: { app: "edit", noteId: `$${general}.noteId`, text: "On it", author: "Sphe" } });
add({ as: EDITOR, call: "reviews:reply", args: { app: "edit", noteId: `$${general}.noteId`, text: "   ", author: "Sphe" }, note: "no words" });
add({ as: EDITOR, call: "reviews:reply", args: { app: "edit", noteId: `$${general}.noteId`, text: "Who?", author: " " }, note: "no author" });
add({ as: WRITER, call: "reviews:reply", args: { app: "writer", noteId: `$${general}.noteId`, text: "Mine?", author: "Writer" }, note: "another app's note" });
add({ as: EDITOR, call: "reviews:check", args: { app: "edit", noteId: `$${reply}.noteId`, author: "Sphe", verdict: "confirmed" }, note: "a reply" });
add({ as: EDITOR, call: "reviews:check", args: { app: "edit", noteId: `$${other}.noteId`, author: "Sphe", verdict: "notFixed", text: "  " }, note: "a reply of no words" });
add({ as: EDITOR, call: "reviews:check", args: { app: "edit", noteId: `$${other}.noteId`, author: "Sphe", verdict: "notFixed" }, note: "not fixed, no reply" });
const theirs = add({ as: null, identity: RIA, call: "reviewPage:note", args: { link: `$${share}.token`, text: "Too dark", anchor: at(3000) } });
add({ as: EDITOR, call: "reviews:deleteNote", args: { app: "edit", noteId: `$${theirs}.id` }, note: "a reviewer's note" });
add({ as: EDITOR, call: "reviews:deleteNote", args: { app: "edit", noteId: `$${general}.noteId` }, note: "with its reply" });
add({ as: EDITOR, call: "reviews:reply", args: { app: "edit", noteId: `$${general}.noteId`, text: "Late", author: "Sphe" }, note: "a deleted note" });
add({ as: EDITOR, call: "reviews:status", args: { app: "edit", noteId: `$${general}.noteId`, state: "left", reason: "Gone" }, note: "a deleted note" });
add({ as: EDITOR, call: "reviews:check", args: { app: "edit", noteId: `$${general}.noteId`, author: "Sphe", verdict: "confirmed" }, note: "a deleted note" });

// The site: a reply to a reply joins its note, a reopen of an open note changes nothing, a reply deleted alone.
const siteReply = add({ as: null, identity: SAM, call: "reviewPage:note", args: { link: `$${share}.token`, text: "Agreed", parentId: `$${theirs}.id`, reopen: true } });
const deeper = add({ as: null, identity: RIA, call: "reviewPage:note", args: { link: `$${share}.token`, text: "Thanks", parentId: `$${siteReply}.id` } });
add({ as: null, identity: SAM, call: "reviewPage:deleteNote", args: { link: `$${share}.token`, noteId: `$${siteReply}.id` }, note: "a reply, alone" });
add({ as: null, identity: RIA, call: "reviewPage:deleteNote", args: { link: `$${share}.token`, noteId: `$${deeper}.id` } });
add({ as: null, identity: RIA, call: "reviewPage:check", args: { link: `$${share}.token`, noteId: `$${other}.noteId`, verdict: "notFixed" }, note: "open again already" });
add({ as: null, call: "reviewPage:page", kind: "query", args: { link: `$${share}.token` } });

// A closed link: the site refuses, the app's notes still land, sharing the newest file again opens it.
add({ as: EDITOR, call: "reviews:setAccess", args: { ...EDIT, access: "closed" } });
add({ as: EDITOR, call: "reviews:note", args: { ...EDIT, version: 1, text: "Still taken" }, note: "closed: the app's note lands" });
add({ as: EDITOR, call: "reviews:check", args: { app: "edit", noteId: `$${other}.noteId`, author: "Sphe", verdict: "confirmed" }, note: "closed" });
add({ as: null, identity: RIA, call: "reviewPage:deleteNote", args: { link: `$${share}.token`, noteId: `$${theirs}.id` }, note: "closed: notes stay" });
add({ as: EDITOR, call: "reviews:setAccess", args: { ...EDIT, access: "shut" }, note: "not an access" });
add({ as: EDITOR, call: "reviews:setAccess", args: { app: "edit", sourceId: "p-local", access: "open" }, note: "never shared" });
add({ as: EDITOR, call: "reviews:publish", args: { ...EDIT, title: "Cut again", kind: "video", key: "edit/reviews/p-body/v1/video.mp4", meta: videoMeta(1) }, note: "the newest file again: opened" });
add({ as: EDITOR, call: "reviews:unapprove", args: EDIT, note: "nothing approved" });
add({ as: EDITOR, call: "reviews:open", kind: "query", args: { app: "edit" } });

// Bounds.
add({ as: EDITOR, call: "reviews:release", args: { app: "edit", noteIds: ids(101), by: "run-1" }, note: "too many" });
add({ as: EDITOR, call: "reviews:retime", args: { ...EDIT, version: 1, moves: Array.from({ length: 501 }, () => ({ noteId: `$${timed}.noteId`, ms: 1 })) }, note: "too many" });
add({ as: EDITOR, call: "reviews:retime", args: { ...EDIT, version: 1, moves: [{ noteId: `$${timed}.noteId`, ms: -1 }] }, note: "before the start" });
add({ as: EDITOR, call: "reviews:retime", args: { ...EDIT, version: 1, moves: [{ noteId: `$${timed}.noteId`, ms: 10, endMs: 5 }] }, note: "ends before it starts" });
add({ as: EDITOR, call: "reviews:retime", args: { app: "edit", sourceId: "p-court", version: 1, moves: [{ noteId: `$${timed}.noteId`, ms: 1 }] }, note: "another source's note (and not theirs)" });
add({ as: EDITOR, call: "reviews:retime", args: { ...EDIT, version: 1, moves: [] }, note: "nothing to move" });
add({ as: EDITOR, call: "reviews:retime", args: { ...EDIT, version: 1, moves: [{ noteId: `$${timed}.noteId`, ms: 7000.4 }] }, note: "its end dropped" });

// Who calls: nobody named (the relay's own calls), an admin, a token with no person.
add({ as: null, call: "reviews:note", args: { app: "edit", sourceId: "p-court", version: 1, text: "Nobody named" }, note: "never shared" });
add({ as: null, call: "reviews:publish", args: { app: "edit", sourceId: "p-court", title: "Court", kind: "video", key: "edit/reviews/p-court/v1/video.mp4", meta: null } });
add({ as: COURTROOM, call: "reviews:get", args: { app: "edit", sourceId: "p-court" } });
add({ as: ADMIN, call: "reviews:note", args: { app: "edit", sourceId: "p-court", version: 1, text: "An admin's" } });
add({ as: NOBODY, call: "reviews:get", args: { app: "edit", sourceId: "p-court" }, note: "nobody: refused" });
add({ as: NOBODY, call: "reviews:get", args: { app: "edit", sourceId: "p-local" }, note: "not in the cloud: anyone's" });
add({ as: NOBODY, call: "reviews:open", kind: "query", args: { app: "edit" }, note: "nobody sees a project in the cloud" });
add({ as: ADMIN, call: "reviews:changes", kind: "query", args: { app: "edit", cursor: 3, since: START }, note: "the cursor wins over since" });
add({ as: ADMIN, call: "reviews:changes", kind: "query", args: { app: "repack", cursor: 0 }, note: "not an app" });

// What Convex's validators refuse.
add({ as: EDITOR, call: "reviews:note", args: { ...EDIT, version: 1 }, note: "no text" });
add({ as: EDITOR, call: "reviews:note", args: { ...EDIT, version: 1, text: "Hi", colour: "red" }, note: "a field it doesn't take" });
add({ as: EDITOR, call: "reviews:note", args: { ...EDIT, version: "1", text: "Hi" }, note: "version as text" });
add({ as: EDITOR, call: "reviews:note", args: { ...EDIT, version: 1, text: "Hi", range: { startMs: 1, endMs: 2, extra: 1 } }, note: "a field inside it doesn't take" });
add({ as: EDITOR, call: "reviews:claim", args: { app: "edit", noteIds: "n1", by: "run-1" }, note: "not a list" });
add({ as: EDITOR, call: "reviews:checkIn", args: { app: "edit", machine: "machine-0001", name: "Mac", working: { title: "T" } }, note: "working without its stage" });
add({ as: null, identity: RIA, call: "reviewPage:check", args: { link: `$${share}.token`, noteId: `$${other}.noteId`, verdict: "maybe" }, note: "not a verdict" });

// A Writer review approved, its share retried (the approval stays), then a new version (the approval goes; Writer keeps every version's files).
const script = (n: number) => ({ ...WRITE, title: "Script", kind: "script", key: `writer/reviews/s-int/v${n}/script.json`, meta: { blocks: [{ id: "b1", text: `Version ${n}.` }] } });
add({ as: WRITER, call: "reviews:publish", args: script(1) });
add({ as: WRITER, call: "reviews:approve", args: { ...WRITE, version: 1, by: "Writer" } });
add({ as: WRITER, call: "reviews:publish", args: script(1), note: "a retry: still approved" });
add({ as: WRITER, call: "reviews:get", args: WRITE });
add({ as: WRITER, call: "reviews:publish", args: script(2), note: "a new version: unapproved" });
add({ as: WRITER, call: "reviews:get", args: WRITE });
add({ as: WRITER, call: "reviews:changes", kind: "query", args: { app: "writer" }, note: "neither cursor nor since" });
add({ as: EDITOR, call: "reviews:changes", kind: "query", args: { app: "edit", cursor: 0 } });

// The lists keep each caller's sources: a project in the cloud by its kind, one not in the cloud for anyone, a script by its kind.
add({ as: null, call: "reviews:publish", args: { app: "edit", sourceId: "p-local", title: "Local", kind: "video", key: "edit/reviews/p-local/v1/video.mp4", meta: null } });
add({ as: null, call: "reviews:note", args: { app: "edit", sourceId: "p-local", version: 1, text: "On a local edit" } });
add({ as: EDITOR, call: "reviews:open", kind: "query", args: { app: "edit" }, note: "bodycam and not in the cloud" });
add({ as: COURTROOM, call: "reviews:open", kind: "query", args: { app: "edit" }, note: "courtroom and not in the cloud" });
add({ as: COURTROOM, call: "reviews:changes", kind: "query", args: { app: "edit", cursor: 0 } });
add({ as: null, call: "reviews:publish", args: { app: "writer", sourceId: "s-foia", title: "FOIA", kind: "script", key: "writer/reviews/s-foia/v1/script.json", meta: null } });
add({ as: null, call: "reviews:publish", args: { app: "writer", sourceId: "s-gone", title: "Gone", kind: "script", key: "writer/reviews/s-gone/v1/script.json", meta: null } });
add({ as: NO_SHARE, call: "reviews:open", kind: "query", args: { app: "writer" }, note: "interrogation scripts: not FOIA, nor a deleted FOIA one (its last summary)" });
add({ as: { sub: "person-f", admin: false, perms: ["use", "scripts.foia"] }, call: "reviews:open", kind: "query", args: { app: "writer" }, note: "FOIA scripts" });

export default scenario({
  name: "reviews-edges",
  tables: ["reviews", "reviewVersions", "reviewNotes", "reviewSeq", "cleanup"],
  start: START,
  seed: { editProjects: PROJECTS, writerScripts: SCRIPTS },
  steps,
});
