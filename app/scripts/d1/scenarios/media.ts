import { scenario } from "./runner";
import { ADMIN, DAY, IDEAS, JJ, NOBODY, SPHE, START, WORK } from "./fixtures/work";

/**
 * Edit's footage registry and a project's footage brought back
 * (ports/media.ts): edit:getMedia, edit:listMedia, edit:putMedia,
 * edit:deleteMedia, edit:clearRestore. Footage by its source: who may read
 * and register it, a new source's required fields, an update taking only what's
 * given, a registration retried after its answer was lost (an update the
 * second time), a file ready again dropping the sweep's deletions still
 * waiting for its keys (only its own, only the sweep's kind), a deletion
 * twice, and a cleared project's restore dropping its deletions.
 */

const WRITER = { sub: "person-w", admin: false, perms: ["use", "scripts.foia"] };

const ORIGINAL = "edit/originals/drive/abcdef12.mp4";
const PROXY = "edit/proxies/drive/abcdef12.mp4";
const queued = (kind: string, target: string) => ({ kind, target, attempts: 0, lastError: null, nextAt: START - DAY, createdAt: START - DAY });

const CLEARED = { at: START - 2 * DAY, media: [{ id: "m1", name: "Clip", key: "edit/originals/youtube/yt000001.mp4", size: 5, source: { kind: "youtube", id: "youtube:yt000001", url: "https://www.youtube.com/watch?v=yt000001" } }], targets: ["edit/originals/youtube/yt000001.mp4", "edit/pieces/v3/youtube/yt000001/"], freedBytes: 5 };

export default scenario({
  name: "media",
  tables: ["editMedia", "cleanup", "editProjects"],
  start: START,
  files: { ...WORK.files, "p-cleared": { text: '{"media":[]}', contentType: "application/json" } },
  seed: {
    ...WORK.seed,
    editProjects: [
      ...WORK.seed!.editProjects!,
      { projectId: "p-cleared", name: "Cleared", rev: 2, body: "$file:p-cleared", bodySize: 12, updatedAt: START - 40 * DAY, updatedBy: "Sphe's Mac", summary: { style: "bodycam" }, archived: { at: START - DAY, by: "Repack", freedBytes: 9 }, restore: { at: START - 1000, by: "Repack" }, footageCleared: CLEARED },
    ],
    editMedia: [{ source: "sha256:0123456789", name: "Disk file.mov", originalKey: "edit/originals/sha256/0123456789.mov", originalReady: true, proxyReady: false, size: 1000, createdAt: START - DAY, updatedAt: START - DAY }],
    cleanup: [
      queued("edit-footage", ORIGINAL),
      queued("edit-footage", PROXY),
      queued("edit-footage", "edit/pieces/v3/drive/abcdef12/"),
      queued("edit-footage", "edit/originals/drive/zzzzzz99.mp4"),
      queued("r2", ORIGINAL),
      queued("edit-footage", "edit/originals/youtube/yt000001.mp4"),
      queued("edit-footage", "edit/pieces/v3/youtube/yt000001/"),
    ],
  },
  steps: [
    /* 1 */ { as: NOBODY, call: "edit:getMedia", kind: "query", args: { source: "drive:abcdef12" }, note: "neither edits nor writes" },
    /* 2 */ { as: IDEAS, call: "edit:listMedia", kind: "query", args: { sources: ["drive:abcdef12"] }, note: "ideas only" },
    /* 3 */ { as: SPHE, call: "edit:getMedia", kind: "query", args: { source: "drive:abcdef12" }, note: "not registered" },
    /* 4 */ { as: SPHE, call: "edit:putMedia", args: { source: "drive:abcdef12", name: "Bodycam 1.mp4", originalKey: ORIGINAL }, note: "new, without its size" },
    /* 5 */ { as: SPHE, call: "edit:putMedia", args: { source: "   ", name: "x", originalKey: "x", size: 1 }, note: "a blank source" },
    /* 6 */ { as: SPHE, call: "edit:putMedia", args: { source: "drive:abcdef12", name: "x", originalKey: "x", size: "1" }, note: "a size that isn't a number" },
    /* 7 */ { as: SPHE, call: "edit:putMedia", args: { source: "drive:abcdef12", name: "x", originalKey: "x", size: 1, colour: 1 }, note: "a field it doesn't take" },
    /* 8 */ { as: NOBODY, call: "edit:putMedia", args: { source: "drive:abcdef12", name: "x", originalKey: "x", size: 1 }, note: "neither edits nor writes" },
    /* 9 */ { as: SPHE, call: "edit:putMedia", args: { source: "drive:abcdef12", name: "Bodycam 1.mp4", originalKey: ORIGINAL, size: 2_000_000, duration: 61.5 } },
    /* 10 */ { as: SPHE, call: "edit:putMedia", args: { source: "drive:abcdef12", name: "Bodycam 1.mp4", originalKey: ORIGINAL, size: 2_000_000, duration: 61.5 }, wait: 5, note: "again, its answer lost: an update now" },
    /* 11 */ { as: null, call: "edit:putMedia", args: { source: "drive:abcdef12", originalReady: true }, note: "the Drive copy landed (the relay's own)" },
    /* 12 */ { as: JJ, call: "edit:putMedia", args: { source: "drive:abcdef12", proxyKey: PROXY, proxyReady: true }, note: "its proxy: the sweep's deletions for its keys dropped" },
    /* 13 */ { as: WRITER, call: "edit:putMedia", args: { source: "drive:abcdef12", originalReady: false }, note: "not ready: nothing dropped" },
    /* 14 */ { as: WRITER, call: "edit:putMedia", args: { source: "youtube:yt000002", name: "Clip 2", originalKey: "edit/originals/youtube/yt000002.mp4", size: 77, originalReady: true, proxyReady: true }, note: "new and ready at once" },
    /* 15 */ { as: SPHE, call: "edit:getMedia", kind: "query", args: { source: "drive:abcdef12" } },
    /* 16 */ { as: SPHE, call: "edit:listMedia", kind: "query", args: { sources: Array.from({ length: 501 }, (_, i) => `drive:${i}`) }, note: "too many at once" },
    /* 17 */ { as: SPHE, call: "edit:listMedia", kind: "query", args: { sources: ["youtube:yt000002", "drive:unknown", "drive:abcdef12", "youtube:yt000002", "sha256:0123456789"] }, note: "unknown left out, repeats once, in the order asked" },
    /* 18 */ { as: null, call: "edit:deleteMedia", args: { source: "youtube:yt000002" } },
    /* 19 */ { as: null, call: "edit:deleteMedia", args: { source: "youtube:yt000002" }, note: "again, its answer lost" },
    /* 20 */ { as: SPHE, call: "edit:deleteMedia", args: { source: "sha256:0123456789" }, note: "the relay's own: a person isn't an argument it takes" },
    /* 21 */ { as: SPHE, call: "edit:clearRestore", args: { projectId: "p-int" }, note: "another kind's edit" },
    /* 22 */ { as: SPHE, call: "edit:clearRestore", args: { projectId: "p-elsewhere" }, note: "not in the cloud" },
    /* 23 */ { as: ADMIN, call: "edit:clearRestore", args: { projectId: "p-cleared" }, note: "back: its deletions still waiting dropped" },
    /* 24 */ { as: SPHE, call: "edit:clearRestore", args: { projectId: "p-cleared" }, note: "again, its answer lost" },
    /* 25 */ { as: SPHE, call: "edit:listMedia", kind: "query", args: { sources: [] } },
  ],
});
