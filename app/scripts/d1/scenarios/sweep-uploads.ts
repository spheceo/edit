import { scenario } from "./runner";
import { DAY, SPHE, START } from "./fixtures/work";

/**
 * Project uploads no commit kept (ports/sweep-uploads.ts): edit:sweepUploads,
 * the daily cron's. JSON a day old that no project's body is goes, bytes and
 * row; a project's body, a file that isn't JSON, one with no type and one
 * newer than the cutoff stay; run again after a lost answer, nothing more;
 * a person isn't an argument it takes. Every D1 row keeps its bytes on R2 and
 * no bytes are left without a row (the runner checks).
 *
 * Not here, on purpose (the port's header says why): a body a D1 commit
 * attached is kept after a newer revision; a cutoff later than a commit may
 * still attach an upload is held back; a page's continuation (Convex's cursor
 * is its own). relay-d1-notes-media.test.ts covers those on D1.
 */

const json = (text: string, contentType = "application/json") => ({ text, contentType });

export default scenario({
  name: "sweep-uploads",
  tables: ["_storage", "editProjects"],
  start: START,
  files: {
    lost: json('{"media":[1]}'),
    conflict: json('{"media":[2]}', "application/json; charset=utf-8"),
    body: json('{"media":[3]}'),
    picture: { text: "not really a png", contentType: "image/png" },
    untyped: { text: '{"media":[5]}' },
  },
  seed: {
    editProjects: [{ projectId: "p1", name: "One", rev: 1, body: "$file:body", bodySize: 13, updatedAt: START, updatedBy: "Sphe's Mac", summary: {} }],
  },
  steps: [
    /* 1 */ { as: null, call: "edit:sweepUploads", internal: true, args: { cutoff: START - DAY }, note: "nothing as old as the cutoff" },
    /* 2 */ { as: SPHE, call: "edit:sweepUploads", internal: true, args: {}, note: "a person isn't an argument it takes" },
    /* 3 */ { as: null, call: "edit:sweepUploads", internal: true, args: {}, wait: DAY - 60_000, note: "a minute short of a day" },
    /* 4 */ { as: null, call: "edit:sweepUploads", internal: true, args: {}, wait: 2 * 60_000, note: "a day on: the lost save and the lost conflict go" },
    /* 5 */ { as: null, call: "edit:sweepUploads", internal: true, args: {}, wait: 60_000, note: "again, its answer lost" },
  ],
});
