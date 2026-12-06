import { ADMIN, COURTROOM, EDITOR, MINUTE, START } from "./reviews-people";
import { scenario } from "./runner";

/**
 * The apps' review lists over many sources (ports/reviews.ts `onlyTheirs`, access.ts `theirSources`): 150 reviews,
 * their projects bodycam, courtroom or not in the cloud, read a chunk of sources per D1 query, each caller keeping
 * only theirs, `reviews:open` and `reviews:changes` alike.
 */

const N = 150;
const styleOf = (i: number) => (i % 3 === 0 ? "bodycam" : i % 3 === 1 ? "courtroom" : null);
const projects = Array.from({ length: N }, (_, i) => i)
  .filter((i) => styleOf(i) !== null)
  .map((i) => ({ projectId: `p-${i}`, name: `Project ${i}`, rev: 1, body: "$storage", bodySize: 2, updatedAt: START - MINUTE, updatedBy: "person-e", summary: { style: styleOf(i) } }));
const reviews = Array.from({ length: N }, (_, i) => ({ app: "edit", sourceId: `p-${i}`, title: `Review ${i}`, token: `token-${String(i).padStart(12, "0")}`, access: "open", currentVersion: 1, openCount: 1, noteCount: 1, createdBy: "edit", createdAt: START - MINUTE, updatedAt: START - MINUTE + i }));
const notes = Array.from({ length: N }, (_, i) => ({ reviewId: `$seed.reviews.${i}`, app: "edit", sourceId: `p-${i}`, version: 1, text: `Note ${i}`, author: "Edit", fromApp: true, status: "open", seq: i + 1, createdAt: START - MINUTE, updatedAt: START - MINUTE + i }));

export default scenario({
  name: "reviews-lists",
  tables: ["reviews", "reviewNotes"],
  start: START,
  seed: { editProjects: projects, reviews, reviewNotes: notes, reviewSeq: [{ app: "edit", seq: N }] },
  steps: [
    { as: EDITOR, call: "reviews:open", kind: "query", args: { app: "edit" }, note: "bodycam and not in the cloud" },
    { as: COURTROOM, call: "reviews:open", kind: "query", args: { app: "edit" }, note: "courtroom and not in the cloud" },
    { as: ADMIN, call: "reviews:open", kind: "query", args: { app: "edit" } },
    { as: EDITOR, call: "reviews:changes", kind: "query", args: { app: "edit", cursor: 0 } },
    { as: COURTROOM, call: "reviews:changes", kind: "query", args: { app: "edit", since: START - MINUTE + 20 } },
    { as: null, call: "reviews:open", kind: "query", args: { app: "edit" }, note: "no person named: all" },
  ],
});
