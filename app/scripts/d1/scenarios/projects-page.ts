import { type Outcome, scenario } from "./runner";
import { DAY, SPHE, START } from "./fixtures/work";

/**
 * Repack's Projects page (ports/projects-page.ts): projectsPage:list,
 * projectsPage:inventory, projectsPage:archive, projectsPage:restore,
 * projectsPage:totals, projectsPage:saveSizes. Every project and live script
 * with its holder, review and size; what each keeps on R2 (a body's link,
 * review files of versions not deleted); an archive refused while someone
 * holds the lease, then taken once it's free (footage marked not ready, a
 * restore pending dropped); restore, and its refusals; the sizes replaced
 * (given ones kept, others gone, new ones made, the totals), retried after a
 * lost answer; and a bad app named.
 *
 * A body's link is masked: Convex makes its own, D1 a link to R2.
 */

const project = (projectId: string, updatedAgo: number, extra: Record<string, unknown> = {}) => ({ projectId, name: `Project ${projectId}`, rev: 2, body: `$file:${projectId}`, bodySize: 10, updatedAt: START - updatedAgo, updatedBy: "Sphe's Mac", summary: {}, ...extra });
const script = (scriptId: string, updatedAgo: number, extra: Record<string, unknown> = {}) => ({ scriptId, title: `Script ${scriptId}`, rev: 1, bodyKey: `writer/scripts/${scriptId}.json`, bodySize: 5, files: [{ name: "voice.mp3", key: `writer/scripts/${scriptId}/voice.mp3`, size: 9 }], summary: {}, updatedAt: START - updatedAgo, updatedBy: "jj", ...extra });
const review = (app: string, sourceId: string, extra: Record<string, unknown> = {}) => ({ app, sourceId, title: `Review ${sourceId}`, token: `tok-${sourceId}`, access: "open", currentVersion: 2, openCount: 1, noteCount: 3, createdBy: "Sphe", createdAt: START - 9 * DAY, updatedAt: START - 2 * DAY, ...extra });
const version = (reviewRow: string, n: number, key: string, extra: Record<string, unknown> = {}) => ({ reviewId: reviewRow, n, kind: "video", key, meta: { fps: 30 }, createdBy: "Sphe", createdAt: START - n * DAY, ...extra });

/** A body's link, whoever made it, as "a link". */
function links(outcome: Outcome): Outcome {
  const value = (outcome as { value?: { edit?: { bodyUrl: unknown }[] } }).value;
  if (value === null || typeof value !== "object" || !Array.isArray(value.edit)) return outcome;
  return { value: { ...value, edit: value.edit.map((one) => ({ ...one, bodyUrl: typeof one.bodyUrl === "string" ? "a link" : one.bodyUrl })) } };
}

export default scenario({
  name: "projects-page",
  tables: ["editProjects", "writerScripts", "editMedia", "projectSizes"],
  start: START,
  mask: links,
  files: { "p-a": { text: "{}", contentType: "application/json" }, "p-b": { text: "{}", contentType: "application/json" }, "p-c": { text: "{}", contentType: "application/json" } },
  seed: {
    editProjects: [project("p-a", 3 * DAY), project("p-b", DAY, { archived: { at: START - DAY, by: "Repack", freedBytes: 4 } }), project("p-c", 3 * DAY, { archived: { at: START - DAY, by: "Repack", freedBytes: 4 }, restore: { at: START - 1000, by: "Repack" } })],
    writerScripts: [script("s-a", 2 * DAY), script("s-gone", DAY, { deletedAt: START - DAY })],
    editLocks: [{ projectId: "p-a", holder: "Jay's Mac", token: "k".repeat(48), until: START + 90_000 }],
    reviews: [review("edit", "p-a"), review("writer", "s-a", { approved: { version: 1, by: "Sphe", at: START - DAY } })],
    reviewVersions: [version("$row:reviews#1", 1, "edit/reviews/p-a/v1.mp4", { deletedAt: START - DAY }), version("$row:reviews#1", 2, "edit/reviews/p-a/v2.mp4", { posterKey: "edit/reviews/p-a/v2.jpg" }), version("$row:reviews#2", 1, "writer/reviews/s-a/v1/script.json")],
    editMedia: [{ source: "drive:aaaaaaaa", name: "a.mp4", originalKey: "edit/originals/drive/aaaaaaaa.mp4", originalReady: true, proxyKey: "edit/proxies/drive/aaaaaaaa.mp4", proxyReady: true, size: 100, createdAt: START - 9 * DAY, updatedAt: START - 9 * DAY }],
    projectSizes: [
      { app: "edit", projectId: "p-a", bytes: 10, frees: 0, computedAt: START - DAY },
      { app: "edit", projectId: "p-gone", bytes: 7, frees: 7, computedAt: START - DAY },
      { app: "total", projectId: "all", bytes: 17, frees: 7, computedAt: START - DAY },
    ],
  },
  steps: [
    /* 1 */ { as: null, call: "projectsPage:list", kind: "query" },
    /* 2 */ { as: null, call: "projectsPage:inventory", kind: "query" },
    /* 3 */ { as: null, call: "projectsPage:totals", kind: "query" },
    /* 4 */ { as: SPHE, call: "projectsPage:list", kind: "query", note: "a person isn't an argument it takes: Repack's server only" },
    /* 5 */ { as: null, call: "projectsPage:archive", args: { app: "edit", id: "p-a", by: " Sphe ", freedBytes: 50, sources: ["drive:aaaaaaaa"] }, note: "someone holds it" },
    /* 6 */ { as: null, call: "projectsPage:archive", args: { app: "repack", id: "p-a", by: "Sphe", freedBytes: 50, sources: [] }, note: "not an app" },
    /* 7 */ { as: null, call: "projectsPage:archive", args: { app: "edit", id: "p-none", by: "Sphe", freedBytes: 50, sources: [] }, note: "not in the cloud" },
    /* 8 */ { as: null, call: "projectsPage:archive", args: { app: "writer", id: "s-gone", by: "Sphe", freedBytes: 50, sources: [] }, note: "a deleted script" },
    /* 9 */ { as: null, call: "projectsPage:archive", args: { app: "edit", id: "p-c", by: "   ", freedBytes: -3, sources: ["drive:aaaaaaaa", "drive:aaaaaaaa", "drive:nothere0"] }, note: "a restore pending dropped; its footage not ready" },
    /* 10 */ { as: null, call: "projectsPage:archive", args: { app: "edit", id: "p-a", by: "Sphe", freedBytes: 50, sources: [] }, wait: 2 * 60_000, note: "the lease ran out" },
    /* 11 */ { as: null, call: "projectsPage:archive", args: { app: "writer", id: "s-a", by: "Jay", freedBytes: 9, sources: [] } },
    /* 12 */ { as: null, call: "projectsPage:restore", args: { app: "edit", id: "p-none", by: "Sphe" }, note: "not in the cloud" },
    /* 13 */ { as: null, call: "projectsPage:restore", args: { app: "writer", id: "s-gone", by: "Sphe" }, note: "a deleted script, never archived" },
    /* 14 */ { as: null, call: "projectsPage:restore", args: { app: "edit", id: "p-b", by: "" } },
    /* 15 */ { as: null, call: "projectsPage:restore", args: { app: "writer", id: "s-a", by: "Jay" } },
    /* 16 */ { as: null, call: "projectsPage:restore", args: { app: "edit", id: "p-b", by: "Jay" }, note: "again, its answer lost: a newer restore" },
    /* 17 */ { as: null, call: "projectsPage:saveSizes", args: { totals: { bytes: 100, suggestedFrees: 20 }, sizes: [{ app: "edit", projectId: "p-a", bytes: 60, frees: 10 }, { app: "film", projectId: "x", bytes: 1, frees: 1 }] }, note: "a bad app: nothing saved" },
    /* 18 */ {
      as: null,
      call: "projectsPage:saveSizes",
      args: { totals: { bytes: 100, suggestedFrees: 20 }, sizes: [{ app: "edit", projectId: "p-a", bytes: 60, frees: 10 }, { app: "writer", projectId: "s-a", bytes: 30, frees: 10 }, { app: "edit", projectId: "p-b", bytes: 5, frees: 0 }, { app: "edit", projectId: "p-b", bytes: 6, frees: 1 }] },
      note: "kept, new, gone; one given twice: the last",
    },
    /* 19 */ { as: null, call: "projectsPage:saveSizes", args: { totals: { bytes: 100, suggestedFrees: 20 }, sizes: [{ app: "edit", projectId: "p-a", bytes: 60, frees: 10 }, { app: "writer", projectId: "s-a", bytes: 30, frees: 10 }, { app: "edit", projectId: "p-b", bytes: 6, frees: 1 }] }, note: "again, its answer lost" },
    /* 20 */ { as: null, call: "projectsPage:totals", kind: "query" },
    /* 21 */ { as: null, call: "projectsPage:list", kind: "query" },
  ],
});
