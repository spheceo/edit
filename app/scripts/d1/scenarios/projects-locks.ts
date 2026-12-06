import { ADMIN, INTERRO, JJ, LEASE_MS, projectJson, script, SPHE, START } from "./projects";
import { ref, scenario } from "./runner";

/**
 * edit:acquireLock, edit:renewLock and edit:releaseLock (D1_REWRITE.md, "Each
 * write's real contract"): two Macs on one project; the same holder taking it
 * again (after a restart) with a fresh token; `force`; a lease whose `until`
 * is now has run out; renewing a run-out lease with its token until a
 * successor takes it; a late renewal and a late release after a successor; a
 * release retried after its answer was lost; `openedAt` stamped even when
 * refused; the access checks (a project of another kind, one not in the
 * cloud, no caller); labels and bad arguments.
 */

const s = script();
const { at } = s;
const lock = (as: typeof SPHE, projectId: string, holder: string, more: Record<string, unknown> = {}, step: { wait?: number; note?: string } = {}) => at({ as, call: "edit:acquireLock", args: { projectId, holder, ...more }, ...step });
const renew = (as: typeof SPHE, projectId: string, lockToken: unknown, step: { wait?: number; note?: string } = {}) => at({ as, call: "edit:renewLock", args: { projectId, lockToken }, ...step });
const release = (as: typeof SPHE, projectId: string, lockToken: unknown, note?: string) => at({ as, call: "edit:releaseLock", args: { projectId, lockToken }, note });

const a1 = lock(SPHE, "p1", "Mac A", {}, { note: "a project not in the cloud yet" });
lock(JJ, "p1", "Mac B", {}, { note: "held by Mac A" });
const a2 = lock(SPHE, "p1", "Mac A", {}, { note: "Mac A again, after a restart: a fresh token" });
renew(SPHE, "p1", ref(a1, "token"), { note: "the token before the restart" });
renew(SPHE, "p1", ref(a2, "token"));
const b1 = lock(JJ, "p1", "Mac B", { force: true }, { note: "taken over" });
renew(SPHE, "p1", ref(a2, "token"), { note: "late, after a successor" });
release(SPHE, "p1", ref(a2, "token"), "late, after a successor");
release(JJ, "p1", ref(b1, "token"));
release(JJ, "p1", ref(b1, "token"), "again: the first answer was lost");
const b2 = lock(JJ, "p1", "Mac B");
lock(SPHE, "p1", "Mac A", {}, { wait: LEASE_MS - 1, note: "a millisecond before it runs out" });
const a3 = lock(SPHE, "p1", "Mac A", {}, { wait: 1, note: "until == now: run out" });
renew(JJ, "p1", ref(b2, "token"), { note: "the run-out lease's holder, after a successor" });
renew(SPHE, "p1", ref(a3, "token"), { wait: 2 * LEASE_MS, note: "run out, nobody took it: renewed" });
lock(SPHE, "", "Mac A", {}, { note: "no projectId" });
lock(SPHE, "p1", "   ", {}, { note: "a holder of spaces" });
lock(SPHE, "p".repeat(201), "Mac A", {}, { note: "201 characters" });
lock(SPHE, "p1", "Mac A", { force: "yes" }, { note: "force isn't a boolean" });
at({ as: SPHE, call: "edit:renewLock", args: { projectId: "p1" }, note: "no lockToken" });
lock(SPHE, "p1", "Mac A", { extra: 1 }, { note: "an argument it doesn't take" });

// A project in the cloud: its kind is checked, and opening it is stamped.
const body = s.uploaded(SPHE, projectJson("p2", 1));
s.commit(SPHE, { projectId: "p2", baseRev: 0, body, holder: "Mac A" }, { note: "first save, no lease needed" });
lock(INTERRO, "p2", "Mac I", {}, { note: "a bodycam project, to an interrogation editor" });
renew(INTERRO, "p2", "anything");
release(INTERRO, "p2", "anything");
const a4 = lock(SPHE, "p2", "Mac A");
lock(JJ, "p2", "Mac B", {}, { wait: 5_000, note: "refused, and openedAt still stamped" });
lock(INTERRO, "p3", "Mac I", {}, { note: "not in the cloud: anyone's to start" });
lock(null, "p2", "Repack", {}, { note: "no caller: no access check" });
lock(ADMIN, "p2", "Admin's Mac", { force: true }, { note: "an admin takes it over" });
renew(SPHE, "p2", ref(a4, "token"));

export default scenario({ name: "projects-locks", tables: ["editLocks", "editProjects", "_storage"], start: START, steps: s.steps });
