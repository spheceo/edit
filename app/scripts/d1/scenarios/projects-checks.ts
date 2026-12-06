import { ADMIN, INTERRO, JJ, LEASE_MS, projectJson, script, SPHE, START } from "./projects";
import { ref, scenario } from "./runner";

/**
 * Which refusal comes first when a call is wrong in more than one way
 * (convex/edit.ts checks in its order: the labels, the project's kind, the
 * summary's kind, the summary's size, the body, the lease, the body's owner,
 * the base revision), and a lease whose `until` is exactly now, for
 * edit:commitProject and edit:deleteProject (D1_REWRITE.md, "Each write's
 * real contract": `until == now` counts as run out everywhere).
 */

const s = script();
const { at } = s;

// p1 at rev 1, Mac A holding it; p2 at rev 1, nobody holding it.
const b1 = s.uploaded(SPHE, projectJson("p1", 1));
const a = at({ as: SPHE, call: "edit:acquireLock", args: { projectId: "p1", holder: "Mac A" } });
s.commit(SPHE, { projectId: "p1", baseRev: 0, body: b1, holder: "Mac A", lockToken: ref(a, "token") });
const b2 = s.uploaded(SPHE, projectJson("p2", 1));
s.commit(SPHE, { projectId: "p2", baseRev: 0, body: b2, holder: "Mac A" });
const b3 = s.uploaded(SPHE, projectJson("p1", 2));
s.commit(SPHE, { projectId: "p1", baseRev: 1, body: b3, holder: "Mac A", lockToken: ref(a, "token") }, { note: "b1 is gone now" });
const fresh = s.uploaded(SPHE, projectJson("p1 again", 3));

s.commit(INTERRO, { projectId: "p1", baseRev: 9, body: b1, holder: "Mac I", summary: { style: "bodycam", notes: "x".repeat(70_000) } }, { note: "another kind's project, a big summary, a gone body, no lease, a stale base: forbidden" });
s.commit(SPHE, { projectId: "p1", baseRev: 9, body: b1, holder: "Mac A", summary: { style: "interrogation" } }, { note: "a summary of another kind, a gone body: forbidden" });
s.commit(SPHE, { projectId: "p1", baseRev: 9, body: b1, holder: "Mac A", summary: { style: "bodycam", notes: "x".repeat(70_000) } }, { note: "a big summary, a gone body: invalid" });
s.commit(JJ, { projectId: "p1", baseRev: 9, body: b1, holder: "Mac B" }, { note: "a gone body, someone else's lease, a stale base: missing_body" });
s.commit(JJ, { projectId: "p1", baseRev: 9, body: b2, holder: "Mac B" }, { note: "someone else's lease, p2's body, a stale base: locked" });
s.commit(SPHE, { projectId: "p1", baseRev: 9, body: b2, holder: "Mac A", lockToken: ref(a, "token") }, { note: "p2's body, a stale base: invalid" });
s.commit(SPHE, { projectId: "p1", baseRev: 9, body: fresh, holder: "Mac A", lockToken: ref(a, "token") }, { note: "a stale base: conflict" });
s.commit(SPHE, { projectId: " ", baseRev: 9, body: b1, holder: "" }, { note: "a blank projectId and holder, a gone body: invalid projectId" });
s.commit(INTERRO, { projectId: "p1", baseRev: 2, body: fresh, holder: " " }, { note: "a blank holder, another kind's project: invalid holder" });

// Mac A renews at t; at t + LEASE_MS its lease has run out, to the millisecond.
const renewed = at({ as: SPHE, call: "edit:renewLock", args: { projectId: "p1", lockToken: ref(a, "token") } });
s.commit(SPHE, { projectId: "p1", baseRev: 2, body: fresh, holder: "Mac A", lockToken: ref(a, "token") }, { wait: LEASE_MS, note: "until == now: run out, take the lock first" });
at({ as: ADMIN, call: "edit:deleteProject", args: { projectId: "p1" }, wait: 0, note: "until == now: not held, deleted" });
at({ as: SPHE, call: "edit:renewLock", args: { projectId: "p1", lockToken: ref(renewed, "until") }, wait: 0, note: "a token that isn't one" });

// A new project whose lease runs out exactly now: created without one.
const n = at({ as: JJ, call: "edit:acquireLock", args: { projectId: "p3", holder: "Mac B" } });
const b4 = s.uploaded(SPHE, projectJson("p3", 1), "");
s.commit(SPHE, { projectId: "p3", baseRev: 0, body: b4, holder: "Mac A" }, { wait: LEASE_MS - 2000, note: "until == now: nobody holds it" });
at({ as: JJ, call: "edit:renewLock", args: { projectId: "p3", lockToken: ref(n, "token") }, note: "the run-out lease, renewed by its holder: nobody took it" });
at({ as: JJ, call: "edit:releaseLock", args: { projectId: "p3", lockToken: ref(n, "token") } });
at({ as: SPHE, call: "edit:listProjects" });

export default scenario({ name: "projects-checks", tables: ["editProjects", "editLocks", "_storage"], start: START, steps: s.steps });
