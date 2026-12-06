import { ADMIN, BODYCAM, CREATOR, DAY, EDITOR, INTERROGATION, START, TED } from "./cast/people";
import { scenario } from "./runner";

/**
 * `ideas:list`, `ideas:get`, `ideas:commit`, `ideas:remove` (db/ports/ideas.ts)
 * against accounts' convex/ideas.ts: who may see and change which idea (a
 * workspace's, a channel's by the channel alone, an admin's everything, the
 * relay's own call with no caller), a new idea and its creator, a commit by
 * base revision (no lock) with its conflict and a lost response retried, every
 * invalid argument in Convex's order, a delete, deleting again, and a commit
 * onto a deleted idea.
 */

const BODY = { titles: ["The Confession", "He Lied"], score: 2.5, count: 3, nested: { at: [1, 2.25, -0], ok: true, none: null } };

export default scenario({
  name: "ideas",
  tables: ["ideas"],
  start: START,
  seed: {
    ideas: [
      { ideaId: "i100-seed", workspace: "interrogation", rev: 3, body: BODY, summary: { title: "Seed" }, updatedAt: START - 4 * DAY, updatedBy: "Ivy", createdBy: CREATOR },
      { ideaId: "i200-gone", workspace: "interrogation", rev: 2, body: null, summary: null, updatedAt: START - 3 * DAY, updatedBy: "Ivy", deletedAt: START - 3 * DAY },
      { ideaId: "i300-body", workspace: "bodycam", rev: 1, body: { case: "Masseur" }, summary: { title: "Masseur" }, updatedAt: START - 2 * DAY, updatedBy: "Bo" },
      { ideaId: "i400-chan", workspace: "interrogation", rev: 1, body: {}, summary: { title: "Ted's", channel: "ted" }, updatedAt: START - DAY, updatedBy: "Ted" },
    ],
  },
  steps: [
    { as: EDITOR, call: "ideas:list", kind: "query", note: "works on no ideas" },
    { as: null, call: "ideas:list", kind: "query", note: "the relay itself: every one not deleted" },
    { as: INTERROGATION, call: "ideas:list", kind: "query" },
    { as: BODYCAM, call: "ideas:list", kind: "query" },
    { as: TED, call: "ideas:list", kind: "query", note: "a channel given: its ideas only" },
    { as: ADMIN, call: "ideas:list", kind: "query" },
    { as: INTERROGATION, call: "ideas:get", kind: "query", args: { ideaId: "i100-seed" } },
    { as: INTERROGATION, call: "ideas:get", kind: "query", args: { ideaId: "i300-body" }, note: "another workspace's" },
    { as: TED, call: "ideas:get", kind: "query", args: { ideaId: "i400-chan" } },
    { as: INTERROGATION, call: "ideas:get", kind: "query", args: { ideaId: "i400-chan" }, note: "a channel's not given" },
    { as: INTERROGATION, call: "ideas:get", kind: "query", args: { ideaId: "i200-gone" }, note: "deleted" },
    { as: INTERROGATION, call: "ideas:get", kind: "query", args: { ideaId: "nothing-here" } },
    { as: INTERROGATION, call: "ideas:get", kind: "query", args: { ideaId: "i100-seed", workspace: "interrogation" }, note: "an argument it doesn't take" },
    { as: EDITOR, call: "ideas:get", kind: "query", args: { ideaId: "i100-seed" }, note: "works on no ideas" },
    // A new idea, its response lost, the same commit sent again: the second is a conflict at the rev the first made.
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i500-new", workspace: "interrogation", baseRev: 0, body: { titles: ["New"] }, summary: { title: "New" }, by: "Ivy", actor: CREATOR } },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i500-new", workspace: "interrogation", baseRev: 0, body: { titles: ["New"] }, summary: { title: "New" }, by: "Ivy", actor: CREATOR }, note: "the lost response's retry" },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i500-new", workspace: "interrogation", baseRev: 1, body: { titles: ["New", "Newer"] }, summary: { title: "Newer" }, by: "Ivy" } },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i100-seed", workspace: "interrogation", baseRev: 2, body: BODY, summary: { title: "Stale" }, by: "Ivy" }, note: "overtaken" },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i100-seed", workspace: "interrogation", baseRev: 3, body: { ...BODY, score: 7 }, summary: { title: "Seed 2" }, by: "Ivy", actor: { sub: "person-x", name: "Not the creator" } }, note: "a later commit never changes the creator" },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i300-body", workspace: "interrogation", baseRev: 1, body: {}, summary: {}, by: "Ivy" }, note: "over another workspace's" },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i600-bc", workspace: "bodycam", baseRev: 0, body: {}, summary: {}, by: "Ivy" }, note: "into a workspace not theirs" },
    { as: TED, call: "ideas:commit", args: { ideaId: "i700-ted", workspace: "interrogation", baseRev: 0, body: { t: 1 }, summary: { channel: "ted" }, by: "Ted" }, note: "a channel's, by the channel alone" },
    { as: TED, call: "ideas:commit", args: { ideaId: "i800-ted", workspace: "interrogation", baseRev: 0, body: {}, summary: {}, by: "Ted" }, note: "not a channel's: needs the workspace" },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "a/b", workspace: "interrogation", baseRev: 0, body: {}, summary: {}, by: "Ivy" } },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i900-x", workspace: "interrogation", baseRev: 0, body: {}, summary: {}, by: "   " } },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i900-x", workspace: "horror", baseRev: 0, body: {}, summary: {}, by: "Ivy" } },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i900-x", workspace: "interrogation", baseRev: 0, body: { text: "x".repeat(530_000) }, summary: {}, by: "Ivy" }, note: "too large" },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i900-x", workspace: "interrogation", baseRev: 0, body: {}, summary: { text: "x".repeat(17_000) }, by: "Ivy" }, note: "summary too large" },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i200-gone", workspace: "interrogation", baseRev: 2, body: {}, summary: {}, by: "Ivy" }, note: "deleted" },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i900-x", workspace: "interrogation", baseRev: 0, summary: {}, by: "Ivy" }, note: "no body" },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i900-x", workspace: "interrogation", baseRev: "0", body: {}, summary: {}, by: "Ivy" }, note: "a rev as text" },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i900-x", workspace: "interrogation", baseRev: 0, body: {}, summary: {}, by: "Ivy", actor: { sub: "s", name: "n", role: "admin" } }, note: "an actor with more than a creator's fields" },
    { as: EDITOR, call: "ideas:commit", args: { ideaId: "i900-x", workspace: "interrogation", baseRev: 0, body: {}, summary: {}, by: "Ed" }, note: "works on no ideas" },
    { as: null, call: "ideas:commit", args: { ideaId: "i950-relay", workspace: "bodycam", baseRev: 0, body: null, summary: null, by: "Edit" }, note: "no caller, no actor" },
    { as: BODYCAM, call: "ideas:remove", args: { ideaId: "i100-seed", by: "Bo" }, note: "another workspace's" },
    { as: INTERROGATION, call: "ideas:remove", args: { ideaId: "i100-seed", by: "Ivy" } },
    { as: INTERROGATION, call: "ideas:remove", args: { ideaId: "i100-seed", by: "Ivy" }, note: "again (a lost response's retry)" },
    { as: INTERROGATION, call: "ideas:commit", args: { ideaId: "i100-seed", workspace: "interrogation", baseRev: 5, body: {}, summary: {}, by: "Ivy" }, note: "onto a deleted idea" },
    { as: INTERROGATION, call: "ideas:remove", args: { ideaId: "nothing-here", by: "Ivy" } },
    { as: INTERROGATION, call: "ideas:remove", args: { ideaId: "i500-new", by: "" }, note: "no one" },
    { as: EDITOR, call: "ideas:remove", args: { ideaId: "i500-new", by: "Ed" }, note: "works on no ideas" },
    { as: ADMIN, call: "ideas:commit", args: { ideaId: "i300-body", workspace: "interrogation", baseRev: 1, body: { moved: true }, summary: { title: "Moved" }, by: "Admin" }, note: "an admin moves it" },
    { as: INTERROGATION, call: "ideas:list", kind: "query" },
    { as: ADMIN, call: "ideas:list", kind: "query" },
  ],
});
