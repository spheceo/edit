import { ADMIN, BODYCAM, CREATOR, DAY, EDITOR, INTERROGATION, START, TED } from "./cast/people";
import { scenario } from "./runner";

/**
 * `thumbnails:list`, `thumbnails:get`, `thumbnails:commit`,
 * `thumbnails:remove` (db/ports/ideas.ts) against accounts'
 * convex/thumbnails.ts: a thumbnail without a workspace is Interrogation's
 * (and stays without one when a commit names none), a commit that names one
 * moves it there, a channel's by the channel alone; commits by base revision
 * (no lock) with a conflict and a lost response retried; invalid arguments;
 * a delete, deleting again and a commit onto a deleted thumbnail.
 */

export default scenario({
  name: "thumbnails",
  tables: ["thumbnails"],
  start: START,
  seed: {
    thumbnails: [
      { thumbId: "t100-seed", rev: 2, body: { layers: [{ kind: "photo", key: "edit/thumbnails/t100-seed/a.png", x: 0.5 }] }, summary: { title: "No workspace" }, updatedAt: START - 4 * DAY, updatedBy: "Ivy", createdBy: CREATOR },
      { thumbId: "t200-body", workspace: "bodycam", rev: 1, body: {}, summary: { title: "Bodycam's" }, updatedAt: START - 3 * DAY, updatedBy: "Bo" },
      { thumbId: "t300-gone", workspace: "interrogation", rev: 4, body: {}, summary: {}, updatedAt: START - 2 * DAY, updatedBy: "Ivy", deletedAt: START - 2 * DAY },
      { thumbId: "t400-chan", rev: 1, body: { text: "TED" }, summary: { channel: "ted" }, updatedAt: START - DAY, updatedBy: "Ted" },
    ],
  },
  steps: [
    { as: EDITOR, call: "thumbnails:list", kind: "query", note: "works on no ideas" },
    { as: null, call: "thumbnails:list", kind: "query", note: "the relay itself" },
    { as: INTERROGATION, call: "thumbnails:list", kind: "query", note: "one with no workspace is Interrogation's" },
    { as: BODYCAM, call: "thumbnails:list", kind: "query" },
    { as: TED, call: "thumbnails:list", kind: "query" },
    { as: INTERROGATION, call: "thumbnails:get", kind: "query", args: { thumbId: "t100-seed" } },
    { as: BODYCAM, call: "thumbnails:get", kind: "query", args: { thumbId: "t100-seed" }, note: "Interrogation's" },
    { as: TED, call: "thumbnails:get", kind: "query", args: { thumbId: "t400-chan" } },
    { as: INTERROGATION, call: "thumbnails:get", kind: "query", args: { thumbId: "t300-gone" }, note: "deleted" },
    { as: INTERROGATION, call: "thumbnails:get", kind: "query", args: { thumbId: "none-such" } },
    { as: INTERROGATION, call: "thumbnails:get", kind: "query", args: {}, note: "no id" },
    { as: INTERROGATION, call: "thumbnails:commit", args: { thumbId: "t500-new", baseRev: 0, body: { text: "NEW" }, summary: { title: "New" }, by: "Ivy", actor: CREATOR }, note: "new, no workspace: Interrogation's" },
    { as: INTERROGATION, call: "thumbnails:commit", args: { thumbId: "t500-new", baseRev: 0, body: { text: "NEW" }, summary: { title: "New" }, by: "Ivy", actor: CREATOR }, note: "the lost response's retry" },
    { as: INTERROGATION, call: "thumbnails:commit", args: { thumbId: "t500-new", baseRev: 1, body: { text: "NEWER" }, summary: { title: "Newer" }, by: "Ivy" } },
    { as: BODYCAM, call: "thumbnails:commit", args: { thumbId: "t200-body", baseRev: 1, body: { text: "kept" }, summary: { title: "Still bodycam's" }, by: "Bo" }, note: "no workspace named: it stays where it is" },
    { as: INTERROGATION, call: "thumbnails:commit", args: { thumbId: "t100-seed", workspace: "bodycam", baseRev: 2, body: {}, summary: {}, by: "Ivy" }, note: "moved to a workspace not theirs" },
    { as: BODYCAM, call: "thumbnails:commit", args: { thumbId: "t100-seed", workspace: "bodycam", baseRev: 2, body: {}, summary: {}, by: "Bo" }, note: "over Interrogation's" },
    { as: ADMIN, call: "thumbnails:commit", args: { thumbId: "t100-seed", workspace: "bodycam", baseRev: 2, body: { moved: 1 }, summary: { title: "Moved" }, by: "Admin" }, note: "an admin moves it" },
    { as: ADMIN, call: "thumbnails:commit", args: { thumbId: "t100-seed", baseRev: 2, body: {}, summary: {}, by: "Admin" }, note: "overtaken" },
    { as: TED, call: "thumbnails:commit", args: { thumbId: "t400-chan", baseRev: 1, body: { text: "TED 2" }, summary: { channel: "ted" }, by: "Ted" } },
    { as: TED, call: "thumbnails:commit", args: { thumbId: "t400-chan", baseRev: 2, body: {}, summary: {}, by: "Ted" }, note: "taken off the channel: needs the workspace" },
    { as: INTERROGATION, call: "thumbnails:commit", args: { thumbId: "t600-x", workspace: "shorts", baseRev: 0, body: {}, summary: {}, by: "Ivy" } },
    { as: INTERROGATION, call: "thumbnails:commit", args: { thumbId: "x", baseRev: 0, body: {}, summary: {}, by: "Ivy" }, note: "an id too short" },
    { as: INTERROGATION, call: "thumbnails:commit", args: { thumbId: "t600-x", baseRev: 0, body: {}, summary: {}, by: "x".repeat(201) } },
    { as: INTERROGATION, call: "thumbnails:commit", args: { thumbId: "t600-x", baseRev: 0, body: "y".repeat(530_000), summary: {}, by: "Ivy" } },
    { as: INTERROGATION, call: "thumbnails:commit", args: { thumbId: "t600-x", baseRev: 0, body: {}, summary: ["z".repeat(17_000)], by: "Ivy" } },
    { as: INTERROGATION, call: "thumbnails:commit", args: { thumbId: "t300-gone", baseRev: 4, body: {}, summary: {}, by: "Ivy" }, note: "deleted" },
    { as: INTERROGATION, call: "thumbnails:commit", args: { thumbId: "t600-x", baseRev: 0, body: {}, summary: {}, by: "Ivy", workspace: 3 }, note: "a workspace that isn't text" },
    { as: EDITOR, call: "thumbnails:commit", args: { thumbId: "t600-x", baseRev: 0, body: {}, summary: {}, by: "Ed" } },
    { as: null, call: "thumbnails:commit", args: { thumbId: "t700-relay", workspace: "bodycam", baseRev: 0, body: [1, 2, 3], summary: "plain", by: "Edit" } },
    { as: BODYCAM, call: "thumbnails:remove", args: { thumbId: "t500-new", by: "Bo" }, note: "Interrogation's" },
    { as: INTERROGATION, call: "thumbnails:remove", args: { thumbId: "t500-new", by: "Ivy" } },
    { as: INTERROGATION, call: "thumbnails:remove", args: { thumbId: "t500-new", by: "Ivy" }, note: "again" },
    { as: INTERROGATION, call: "thumbnails:commit", args: { thumbId: "t500-new", baseRev: 3, body: {}, summary: {}, by: "Ivy" }, note: "onto a deleted one" },
    { as: INTERROGATION, call: "thumbnails:remove", args: { thumbId: "none-such", by: "Ivy" } },
    { as: INTERROGATION, call: "thumbnails:remove", args: { thumbId: "t500-new" }, note: "no by" },
    { as: INTERROGATION, call: "thumbnails:list", kind: "query" },
    { as: BODYCAM, call: "thumbnails:list", kind: "query" },
    { as: ADMIN, call: "thumbnails:get", kind: "query", args: { thumbId: "t100-seed" } },
  ],
});
