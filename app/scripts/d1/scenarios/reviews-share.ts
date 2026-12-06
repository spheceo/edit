import { ADMIN, COURTROOM, EDITOR, MINUTE, NOBODY, NO_SHARE, PROJECTS, SCRIPTS, scriptMeta, SHARER, START, videoMeta, WRITER } from "./reviews-people";
import { scenario } from "./runner";

/**
 * Sharing a review and its link (ports/reviews.ts): `reviews:publish` making the review, its link and v1, a retry
 * whose answer was lost, v2 retiring v1's files for Edit (and not for Writer), `setAccess`, `approve` and
 * `unapprove`, `get` and `open` as each person may see them, and every refusal on the way (arguments, access,
 * a source never shared). The review site's dashboard list (`reviewPage:list`) at the end.
 */

const EDIT = (sourceId: string, n: number, extra: Record<string, unknown> = {}) => ({
  app: "edit",
  sourceId,
  title: `  Cut ${n}  `,
  kind: "video",
  key: `edit/reviews/${sourceId}/v${n}/video.mp4`,
  posterKey: `edit/reviews/${sourceId}/v${n}/poster.jpg`,
  meta: videoMeta(n),
  sourceRev: n * 10,
  by: "Sphe",
  ...extra,
});

const SCRIPT = (sourceId: string, n: number) => ({ app: "writer", sourceId, title: `Script ${n}`, kind: "script", key: `writer/reviews/${sourceId}/v${n}/script.json`, meta: scriptMeta(`Words of version ${n}.`), by: "Writer" });

export default scenario({
  name: "reviews-share",
  tables: ["reviews", "reviewVersions", "reviewNotes", "reviewSeq", "cleanup"],
  start: START,
  seed: { editProjects: PROJECTS, writerScripts: SCRIPTS },
  steps: [
    // 1–8: refusals before anything is made.
    { as: EDITOR, call: "reviews:publish", args: EDIT("p-body", 1, { app: "repack" }), note: "not an app" },
    { as: EDITOR, call: "reviews:publish", args: EDIT("p-body", 1, { sourceId: "   " }), note: "no source" },
    { as: EDITOR, call: "reviews:publish", args: EDIT("p-body", 1, { title: "   " }), note: "no title" },
    { as: EDITOR, call: "reviews:publish", args: EDIT("p-body", 1, { kind: "script" }), note: "Edit shares a video" },
    { as: EDITOR, call: "reviews:publish", args: EDIT("p-body", 1, { key: "writer/reviews/x.mp4" }), note: "a key outside edit/reviews/" },
    { as: EDITOR, call: "reviews:publish", args: EDIT("p-body", 1, { posterKey: "edit/reviews/../x.jpg" }), note: "a poster key climbing out" },
    { as: EDITOR, call: "reviews:publish", args: EDIT("p-body", 1, { meta: { blob: "x".repeat(530_000) } }), note: "meta past 512 KB" },
    { as: COURTROOM, call: "reviews:publish", args: EDIT("p-body", 1), note: "a bodycam project, for a courtroom editor" },
    // 9: the first share makes the review, its link and v1.
    { as: EDITOR, call: "reviews:publish", args: EDIT("p-body", 1) },
    // 10: its answer was lost; Edit shares the same file again: the same version, nothing added.
    { as: EDITOR, call: "reviews:publish", args: EDIT("p-body", 1, { title: "Cut 1, renamed" }), note: "a retry after a lost answer" },
    { as: EDITOR, call: "reviews:get", args: { app: "edit", sourceId: "p-body" } },
    // 12: v2 retires v1's files (Edit keeps only the newest), but a file v2 names too stays.
    { as: EDITOR, call: "reviews:publish", args: EDIT("p-body", 2, { posterKey: "edit/reviews/p-body/v1/poster.jpg" }), wait: 5 * MINUTE },
    { as: EDITOR, call: "reviews:get", args: { app: "edit", sourceId: "p-body" } },
    { as: COURTROOM, call: "reviews:get", args: { app: "edit", sourceId: "p-body" }, note: "not theirs to read" },
    { as: EDITOR, call: "reviews:get", args: { app: "edit", sourceId: "p-local" }, note: "never shared" },
    // 16–19: the link closed and opened.
    { as: EDITOR, call: "reviews:setAccess", args: { app: "edit", sourceId: "p-body", access: "closed" } },
    { as: EDITOR, call: "reviews:setAccess", args: { app: "edit", sourceId: "p-local", access: "closed" }, note: "never shared" },
    { as: EDITOR, call: "reviews:setAccess", args: { app: "edit", sourceId: "p-body", access: "ajar" }, note: "not an access" },
    { as: EDITOR, call: "reviews:open", kind: "query", args: { app: "edit" } },
    // 20–25: approved, approved again, refused approvals, and taken back.
    { as: EDITOR, call: "reviews:approve", args: { app: "edit", sourceId: "p-body", version: 2, by: " Sphe " } },
    { as: EDITOR, call: "reviews:approve", args: { app: "edit", sourceId: "p-body", version: 2, by: "Sphe" }, note: "again: harmless" },
    { as: EDITOR, call: "reviews:approve", args: { app: "edit", sourceId: "p-body", version: 1, by: "Sphe" }, note: "v1's files are gone" },
    { as: EDITOR, call: "reviews:approve", args: { app: "edit", sourceId: "p-body", version: 7, by: "Sphe" }, note: "no such version" },
    { as: EDITOR, call: "reviews:approve", args: { app: "edit", sourceId: "p-body", version: 2, by: "  " }, note: "no name" },
    { as: EDITOR, call: "reviews:unapprove", args: { app: "edit", sourceId: "p-body" } },
    { as: EDITOR, call: "reviews:unapprove", args: { app: "edit", sourceId: "p-body" }, note: "again: harmless" },
    { as: EDITOR, call: "reviews:unapprove", args: { app: "edit", sourceId: "p-local" }, note: "never shared" },
    // 28: approved, then shared again: the next version opens it, unapproved.
    { as: EDITOR, call: "reviews:approve", args: { app: "edit", sourceId: "p-body", version: 2, by: "Sphe" } },
    { as: EDITOR, call: "reviews:publish", args: EDIT("p-body", 3), wait: 2 * MINUTE },
    // 30–35: Writer's reviews: kept per version, and only for who writes the script and may share.
    { as: WRITER, call: "reviews:publish", args: SCRIPT("s-int", 1) },
    { as: WRITER, call: "reviews:publish", args: SCRIPT("s-int", 2) },
    { as: NO_SHARE, call: "reviews:publish", args: SCRIPT("s-int", 3), note: "can't share" },
    { as: WRITER, call: "reviews:publish", args: SCRIPT("s-foia", 1), note: "a FOIA script, for an interrogation writer" },
    { as: WRITER, call: "reviews:publish", args: { ...SCRIPT("s-new", 1), kind: "video" }, note: "Writer shares a script" },
    { as: WRITER, call: "reviews:approve", args: { app: "writer", sourceId: "s-int", version: 1, by: "Writer" }, note: "approving v1 retires v2's files" },
    { as: NO_SHARE, call: "reviews:get", args: { app: "writer", sourceId: "s-int" }, note: "reading needs no sharing" },
    { as: NO_SHARE, call: "reviews:setAccess", args: { app: "writer", sourceId: "s-int", access: "closed" }, note: "can't share" },
    // 38–42: the lists, as each person sees them.
    { as: EDITOR, call: "reviews:open", kind: "query", args: { app: "edit" } },
    { as: COURTROOM, call: "reviews:open", kind: "query", args: { app: "edit" }, note: "none of theirs" },
    { as: WRITER, call: "reviews:open", kind: "query", args: { app: "writer" } },
    { as: ADMIN, call: "reviews:open", kind: "query", args: { app: "writer" } },
    { as: null, call: "reviews:open", kind: "query", args: { app: "edit" }, note: "no caller: every one" },
    // 43–46: arguments Convex's validators refuse.
    { as: EDITOR, call: "reviews:open", kind: "query", args: { app: "edit", extra: 1 }, note: "an argument it doesn't take" },
    { as: EDITOR, call: "reviews:publish", args: { ...EDIT("p-body", 4), sourceRev: "10" }, note: "sourceRev isn't a number" },
    { as: EDITOR, call: "reviews:get", args: { app: "edit" }, note: "no source" },
    { as: { ...EDITOR, perms: "edit.bodycam" } as never, call: "reviews:get", args: { app: "edit", sourceId: "p-body" }, note: "a caller that isn't one" },
    // 47: someone with no person: sees nothing that's a project's.
    { as: NOBODY, call: "reviews:get", args: { app: "edit", sourceId: "p-body" } },
    { as: SHARER, call: "reviews:publish", args: EDIT("p-local", 1, { title: "Local" }), note: "a project not in the cloud is anyone's" },
    { as: null, call: "reviewPage:list", kind: "query" },
  ],
});
