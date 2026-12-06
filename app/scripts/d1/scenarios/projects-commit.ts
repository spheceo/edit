import { CHANNEL, INTERRO, JJ, LEASE_MS, projectJson, script, SPHE, START, SUBS } from "./projects";
import { ref, scenario } from "./runner";

/**
 * edit:commitProject and edit:uploadUrl (D1_REWRITE.md, "Each write's real
 * contract", "Project bodies"): a first project at base 0 without a lease
 * while nobody holds a live one (created, with who started it), and refused
 * over someone else's live lease; an existing project only with a live
 * matching token (updated; its creator never changes; the replaced body is
 * deleted); a lost commit answer retried (a conflict, then the body read
 * back as Edit's `ownSave` does); a body that's gone, one that's another
 * project's; a run-out lease; the kinds (the project's, the summary's, by
 * subtitles, by a channel's label), a summary too large, a name cut to 500,
 * the stored size kept over the one sent; labels and bad arguments; no caller.
 */

const s = script();
const { at } = s;
const actor = { sub: "person-s", name: "Sphe", email: "s@example.com", picture: "https://example.com/s.png" };

const b1 = s.uploaded(SPHE, projectJson("p1", 1), "the first save of p1");
s.commit(SPHE, { projectId: "p1", baseRev: 0, body: b1, holder: "Mac A", actor, bodySize: 1 }, { note: "a new project, no lease: created, with who started it" });
const b2 = s.uploaded(SPHE, projectJson("p1", 2));
s.commit(SPHE, { projectId: "p1", baseRev: 1, body: b2, holder: "Mac A" }, { note: "an existing project, no lease" });
const a = at({ as: SPHE, call: "edit:acquireLock", args: { projectId: "p1", holder: "Mac A" } });
s.commit(SPHE, { projectId: "p1", baseRev: 1, body: b2, holder: "Mac A", lockToken: ref(a, "token"), actor: { sub: "person-j", name: "JJ" }, summary: { style: "bodycam", n: 2 } }, { note: "updated; its creator stays; the first body goes" });
s.commit(SPHE, { projectId: "p1", baseRev: 1, body: b2, holder: "Mac A", lockToken: ref(a, "token"), summary: { style: "bodycam", n: 2 } }, { note: "the same commit again: its answer was lost" });
at({ as: SPHE, call: "edit:getProject", args: { projectId: "p1" }, note: "what Edit reads back to see it was its own save" });
const b3 = s.uploaded(JJ, projectJson("p1", 3), "Mac B saves too");
s.commit(JJ, { projectId: "p1", baseRev: 2, body: b3, holder: "Mac B" }, { note: "no lease, Mac A's is live" });
s.commit(JJ, { projectId: "p1", baseRev: 2, body: b3, holder: "Mac B", lockToken: "not-the-token" }, { note: "a wrong token" });
s.commit(SPHE, { projectId: "p1", baseRev: 2, body: b1, holder: "Mac A", lockToken: ref(a, "token") }, { note: "a body that's gone" });
s.commit(SPHE, { projectId: "p9", baseRev: 0, body: b2, holder: "Mac A" }, { note: "another project's body" });
s.commit(SPHE, { projectId: "p1", baseRev: 2, body: b3, holder: "Mac A", lockToken: ref(a, "token"), summary: { style: "bodycam", notes: "x".repeat(70_000) } }, { note: "a summary over 64 KB" });
s.commit(INTERRO, { projectId: "p1", baseRev: 2, body: b3, holder: "Mac I" }, { note: "a bodycam project, to an interrogation editor" });
s.commit(SPHE, { projectId: "p4", baseRev: 0, body: b3, holder: "Mac A", summary: { style: "interrogation" } }, { note: "as a kind not the caller's" });

const b4 = s.uploaded(SUBS, projectJson("p5", 1));
s.commit(SUBS, { projectId: "p5", baseRev: 0, body: b4, holder: "Mac U", summary: { style: "commentary", subtitles: true } }, { note: "subtitles" });
const b5 = s.uploaded(CHANNEL, projectJson("p6", 1));
s.commit(CHANNEL, { projectId: "p7", baseRev: 0, body: b5, holder: "Mac C", summary: { style: "bodycam" } }, { note: "no channel: not theirs" });
s.commit(CHANNEL, { projectId: "p6", baseRev: 0, body: b5, holder: "Mac C", summary: { style: "interrogation", channel: "raw" } }, { note: "the channel they hold by its label" });

const b6 = s.uploaded(SPHE, projectJson("p8", 1));
s.commit(SPHE, { projectId: "p8", baseRev: "0", body: b6 }, { note: "baseRev isn't a number" });
at({ as: SPHE, call: "edit:commitProject", args: { projectId: "p8", baseRev: 0, storageId: ref(b6, "storageId"), name: "n", holder: "Mac A" }, note: "no summary" });
at({ as: SPHE, call: "edit:commitProject", args: { projectId: "p8", baseRev: 0, storageId: "not-an-id", name: "n", holder: "Mac A", summary: null }, note: "not a storage id" });
s.commit(SPHE, { projectId: "p8", baseRev: 0, body: b6, extra: true }, { note: "an argument it doesn't take" });
s.commit(SPHE, { projectId: "p8", baseRev: 0, body: b6, actor: { sub: "person-s" } }, { note: "an actor with no name" });
s.commit(SPHE, { projectId: "p8", baseRev: 0, body: b6, actor: { sub: "person-s", name: "S", role: "x" } }, { note: "an actor with a field too many" });
s.commit(SPHE, { projectId: "p8", baseRev: 0, body: b6, holder: "" }, { note: "no holder" });
s.commit(SPHE, { projectId: " ", baseRev: 0, body: b6 }, { note: "a projectId of a space" });
s.commit(SPHE, { projectId: "p8", baseRev: 1, body: b6 }, { note: "a new project, from base 1" });
s.commit(SPHE, { projectId: "p8", baseRev: 0, body: b6, name: "N".repeat(600), summary: null, actor: { sub: "person-s", name: "S", email: "" } }, { note: "a name of 600, no summary, an empty email" });

at({ as: JJ, call: "edit:acquireLock", args: { projectId: "p11", holder: "Mac B" } });
const b7 = s.uploaded(SPHE, projectJson("p11", 1));
s.commit(SPHE, { projectId: "p11", baseRev: 0, body: b7 }, { note: "a new project someone else holds a live lease on" });
const own = at({ as: SPHE, call: "edit:acquireLock", args: { projectId: "p12", holder: "Mac A" } });
s.commit(SPHE, { projectId: "p12", baseRev: 0, body: b7, lockToken: ref(own, "token") }, { note: "a new project, with its own lease" });

const b8 = s.uploaded(null, projectJson("p13", 1), "no caller");
s.commit(null, { projectId: "p13", baseRev: 0, body: b8, holder: "Repack" });

const b9 = s.uploaded(SPHE, projectJson("p1", 4));
s.commit(SPHE, { projectId: "p1", baseRev: 2, body: b9, lockToken: ref(a, "token") }, { wait: LEASE_MS + 1, note: "its lease has run out" });
at({ as: SPHE, call: "edit:getProject", args: { projectId: "p1" } });
at({ as: SPHE, call: "edit:listProjects" });

export default scenario({ name: "projects-commit", tables: ["editProjects", "editLocks", "_storage"], start: START, steps: s.steps });
