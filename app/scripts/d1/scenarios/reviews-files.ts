import { EDITOR, PROJECTS, SCRIPTS, scriptMeta, SHARER, START, videoMeta, WRITER } from "./reviews-people";
import { scenario } from "./runner";

/**
 * A review's files and versions (ports/reviews.ts, ports/review-page.ts): `setMeta` merging fields and queueing a
 * replaced key's file for cleanup (unless another version names it), `compress` making the newest file v1,
 * `remove` deleting the link with every file queued (and again, harmlessly), approval retiring the other versions'
 * files for Writer, and the review site's server reads and writes of them (`media`, `version`, `recordSize`,
 * `approve`), each refusal on the way.
 */

const EDIT = { app: "edit", sourceId: "p-body" };
const WRITE = { app: "writer", sourceId: "s-int" };
const script = (n: number, extra: Record<string, unknown> = {}) => ({ ...WRITE, title: "Script", kind: "script", key: `writer/reviews/s-int/v${n}/script.json`, meta: { ...scriptMeta(`Version ${n}.`), audioKey: `writer/reviews/s-int/v${n}/audio.mp3`, sharedKey: "writer/reviews/s-int/shared.json", ...extra } });

export default scenario({
  name: "reviews-files",
  tables: ["reviews", "reviewVersions", "reviewNotes", "reviewSeq", "cleanup"],
  start: START,
  seed: { editProjects: PROJECTS, writerScripts: SCRIPTS },
  steps: [
    { as: EDITOR, call: "reviews:publish", args: { ...EDIT, title: "Cut", kind: "video", key: "edit/reviews/p-body/v1/video.mp4", posterKey: "edit/reviews/p-body/v1/poster.jpg", meta: videoMeta(1) } },
    // 2–9: meta merged; a replaced key's file queued; refusals.
    { as: EDITOR, call: "reviews:setMeta", args: { ...EDIT, version: 1, meta: { fullKey: "edit/reviews/p-body/v1/full.mp4", zoom: 2 } } },
    { as: EDITOR, call: "reviews:setMeta", args: { ...EDIT, version: 1, meta: { transcriptKey: "edit/reviews/p-body/v1/transcript2.json" } }, note: "the old transcript goes" },
    { as: EDITOR, call: "reviews:setMeta", args: { ...EDIT, version: 1, meta: { preview: { key: "edit/reviews/p-body/v1/poster.jpg" } } }, note: "the old preview goes; the poster stays" },
    { as: EDITOR, call: "reviews:setMeta", args: { ...EDIT, version: 1, meta: [1, 2] }, note: "not an object" },
    { as: EDITOR, call: "reviews:setMeta", args: { ...EDIT, version: 1, meta: { list: [{ thumbKey: "edit/elsewhere/x.jpg" }] } }, note: "a key outside, deep in a list" },
    { as: EDITOR, call: "reviews:setMeta", args: { ...EDIT, version: 9, meta: { a: 1 } }, note: "no such version" },
    { as: EDITOR, call: "reviews:setMeta", args: { app: "edit", reviewId: "$1.reviewId", version: 1, meta: { b: true } }, note: "by its id" },
    { as: EDITOR, call: "reviews:setMeta", args: { ...EDIT, version: 1, meta: { blob: "x".repeat(530_000) } }, note: "past 512 KB" },
    // 10–19: v2 retires v1; the site's reads and writes of the files.
    { as: EDITOR, call: "reviews:publish", args: { ...EDIT, title: "Cut", kind: "video", key: "edit/reviews/p-body/v2/video.mp4", meta: videoMeta(2) } },
    { as: EDITOR, call: "reviews:setMeta", args: { ...EDIT, version: 1, meta: { a: 1 } }, note: "v1's files are gone" },
    { as: null, call: "reviewPage:recordSize", args: { link: "$1.token", version: 2, sizeBytes: 1234 } },
    { as: null, call: "reviewPage:recordSize", args: { link: "$1.token", version: 1, sizeBytes: 1 }, note: "v1 has no file" },
    { as: null, call: "reviewPage:recordSize", args: { link: "$1.token", version: 2, sizeBytes: 1.5 }, note: "not whole bytes" },
    { as: null, call: "reviewPage:recordSize", args: { link: "not-a-link", version: 2, sizeBytes: 1 }, note: "no such link" },
    { as: null, call: "reviewPage:media", kind: "query", args: { link: "$1.token", version: 2 } },
    { as: null, call: "reviewPage:media", kind: "query", args: { link: "$1.token", version: 1 }, note: "deleted" },
    { as: null, call: "reviewPage:version", kind: "query", args: { link: "$1.token", version: 2 } },
    { as: null, call: "reviewPage:version", kind: "query", args: { link: "$1.token", version: 1 }, note: "deleted: no meta" },
    // 20–23: compressed to v1.
    { as: EDITOR, call: "reviews:compress", args: { ...EDIT, key: "edit/reviews/p-body/v3/video.mp4", meta: videoMeta(3), sourceRev: 30, by: "Sphe" } },
    { as: EDITOR, call: "reviews:get", args: EDIT },
    { as: EDITOR, call: "reviews:compress", args: { ...EDIT, key: "edit/x.mp4", meta: null }, note: "a key outside" },
    { as: EDITOR, call: "reviews:compress", args: { app: "edit", sourceId: "p-local", key: "edit/reviews/p-local/v1.mp4", meta: null }, note: "never shared" },
    // 24–28: the link deleted for good, and again.
    { as: EDITOR, call: "reviews:remove", args: EDIT, note: "needs Share for review" },
    { as: SHARER, call: "reviews:remove", args: EDIT },
    { as: SHARER, call: "reviews:remove", args: EDIT, note: "again: nothing there" },
    { as: EDITOR, call: "reviews:get", args: EDIT },
    { as: null, call: "reviewPage:media", kind: "query", args: { link: "$1.token", version: 1 }, note: "the link opens nothing" },
    // 29–37: Writer keeps every version until one is approved.
    { as: WRITER, call: "reviews:publish", args: script(1) },
    { as: WRITER, call: "reviews:publish", args: script(2) },
    { as: WRITER, call: "reviews:publish", args: script(3, { audioKey: "writer/reviews/s-int/v1/audio.mp3" }), note: "names v1's audio too" },
    { as: WRITER, call: "reviews:approve", args: { ...WRITE, version: 2, by: "Writer" } },
    { as: null, call: "reviewPage:approve", args: { link: "$29.token", version: 2, by: "  " }, note: "approved again: harmless" },
    { as: null, call: "reviewPage:approve", args: { link: "$29.token", version: 1, by: "Repack" }, note: "v1's files are gone" },
    { as: null, call: "reviewPage:approve", args: { link: "nope-nope-nope-nope", version: 1, by: "Repack" }, note: "no such link" },
    { as: WRITER, call: "reviews:setMeta", args: { ...WRITE, version: 2, meta: { fullKey: "writer/reviews/s-int/v2/full.pdf" } }, note: "an approved version still takes meta" },
    { as: WRITER, call: "reviews:compress", args: { ...WRITE, key: "writer/reviews/s-int/v4/script.json", meta: scriptMeta("Final."), by: "Writer" } },
    { as: null, call: "reviewPage:approve", args: { link: "$29.token", version: 1, by: "Repack" } },
    { as: null, call: "reviewPage:media", kind: "query", args: { link: "$29.token", version: 1 } },
    { as: WRITER, call: "reviews:setAccess", args: { ...WRITE, access: "closed" } },
    { as: null, call: "reviewPage:media", kind: "query", args: { link: "$29.token", version: 1 }, note: "closed" },
    { as: null, call: "reviewPage:version", kind: "query", args: { link: "$29.token", version: 1 }, note: "closed" },
  ],
});
