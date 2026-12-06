import { ADMIN, COURTROOM, EDITOR, NO_SHARE, PROJECTS, SCRIPTS, START, WRITER } from "./reviews-people";
import { scenario } from "./runner";

/**
 * The apps' feed of note changes (`reviews:changes`, ports/reviews.ts) past one page: 230 of Edit's notes over two
 * projects and 10 of Writer's, read 200 at a time by `cursor` (seq) and by `since` (updatedAt, in another order
 * than seq), `more` until the last page, each caller seeing only their sources' notes in the whole app's page (an
 * admin and the farm all of them), and a new note taking the next seq after the seeded counter.
 */

const BEFORE = START - 600_000;
const EDIT_NOTES = 230;
const note = (app: string, review: string, sourceId: string, i: number, updatedAt: number) => ({
  reviewId: review, app, sourceId, version: 1, text: `Note ${i}`, author: "Seeded", fromApp: false, status: i % 5 === 0 ? "done" : "open", seq: i + 1, createdAt: BEFORE, updatedAt,
});
const version = (review: string, key: string, kind: string) => ({ reviewId: review, n: 1, kind, key, meta: null, createdBy: "seed", createdAt: BEFORE });
const review = (app: string, sourceId: string, token: string) => ({ app, sourceId, title: sourceId, token, access: "open", currentVersion: 1, openCount: 0, noteCount: 0, createdBy: "seed", createdAt: BEFORE, updatedAt: BEFORE });

export default scenario({
  name: "reviews-changes",
  tables: ["reviewNotes", "reviewSeq"],
  start: START,
  seed: {
    editProjects: PROJECTS,
    writerScripts: SCRIPTS,
    reviews: [review("edit", "p-body", "bodybodybodybodybody"), review("edit", "p-court", "courtcourtcourtcourt"), review("writer", "s-int", "scriptscriptscriptsc")],
    reviewVersions: [version("$seed.reviews.0", "edit/reviews/p-body/v1/video.mp4", "video"), version("$seed.reviews.1", "edit/reviews/p-court/v1/video.mp4", "video"), version("$seed.reviews.2", "writer/reviews/s-int/v1/script.json", "script")],
    // updatedAt is a permutation of seq's order (37 and 230 share no factor), each its own millisecond.
    reviewNotes: [
      ...Array.from({ length: EDIT_NOTES }, (_, i) => (i % 3 === 0 ? note("edit", "$seed.reviews.1", "p-court", i, BEFORE + ((i * 37) % EDIT_NOTES) * 1000) : note("edit", "$seed.reviews.0", "p-body", i, BEFORE + ((i * 37) % EDIT_NOTES) * 1000))),
      ...Array.from({ length: 10 }, (_, i) => note("writer", "$seed.reviews.2", "s-int", i, BEFORE + i * 1000 + 500)),
    ],
    reviewSeq: [{ app: "edit", seq: EDIT_NOTES }, { app: "writer", seq: 10 }],
  },
  steps: [
    { as: EDITOR, call: "reviews:changes", kind: "query", args: { app: "edit", cursor: 0 }, note: "the first 200, only p-body's" },
    { as: EDITOR, call: "reviews:changes", kind: "query", args: { app: "edit", cursor: "$1.cursor" }, note: "the rest" },
    { as: COURTROOM, call: "reviews:changes", kind: "query", args: { app: "edit" }, note: "no cursor: from the start; only p-court's" },
    { as: ADMIN, call: "reviews:changes", kind: "query", args: { app: "edit", cursor: 150 } },
    { as: null, call: "reviews:changes", kind: "query", args: { app: "edit", cursor: 199 }, note: "the farm: every note" },
    { as: EDITOR, call: "reviews:changes", kind: "query", args: { app: "edit", since: 0 }, note: "by updatedAt" },
    { as: EDITOR, call: "reviews:changes", kind: "query", args: { app: "edit", since: "$6.since" } },
    { as: COURTROOM, call: "reviews:changes", kind: "query", args: { app: "edit", since: BEFORE + 100_500 } },
    { as: EDITOR, call: "reviews:changes", kind: "query", args: { app: "edit", cursor: 5, since: BEFORE }, note: "both: the cursor wins" },
    { as: EDITOR, call: "reviews:changes", kind: "query", args: { app: "edit", cursor: EDIT_NOTES }, note: "nothing new" },
    { as: WRITER, call: "reviews:changes", kind: "query", args: { app: "writer", cursor: 3 } },
    { as: NO_SHARE, call: "reviews:changes", kind: "query", args: { app: "writer", since: BEFORE + 4000 }, note: "reads without Share for review" },
    { as: EDITOR, call: "reviews:changes", kind: "query", args: { app: "writer", cursor: 0 }, note: "Writer's notes: none of the editor's" },
    { as: EDITOR, call: "reviews:changes", kind: "query", args: { app: "nope", cursor: 0 }, note: "no such app" },
    { as: EDITOR, call: "reviews:changes", kind: "query", args: { app: "edit", cursor: "5" }, note: "a cursor that isn't a number" },
    { as: EDITOR, call: "reviews:note", args: { app: "edit", sourceId: "p-body", version: 1, text: "After the seeds" } },
    { as: EDITOR, call: "reviews:changes", kind: "query", args: { app: "edit", cursor: EDIT_NOTES }, note: "the new note, seq 231" },
    { as: EDITOR, call: "reviews:changes", kind: "query", args: { app: "edit", since: BEFORE + (EDIT_NOTES - 1) * 1000 }, note: "and by updatedAt" },
  ],
});
