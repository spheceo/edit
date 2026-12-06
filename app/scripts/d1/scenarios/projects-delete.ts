import { ADMIN, INTERRO, JJ, LEASE_MS, projectJson, script, SPHE, START } from "./projects";
import { ref, scenario } from "./runner";

/**
 * edit:deleteProject (D1_REWRITE.md, "Each write's real contract"): only who
 * started it or an admin, and only of the caller's kinds; refused over
 * someone else's live lease (an admin's too), taken with the holder's own
 * token; its lease goes either way, a project or not; its body goes with it
 * (a later commit of that body finds none); deleted again after a lost
 * answer; made again after it's gone; no caller; bad arguments.
 */

const s = script();
const { at } = s;
const del = (as: typeof SPHE, projectId: unknown, more: Record<string, unknown> = {}, step: { wait?: number; note?: string } = {}) => at({ as, call: "edit:deleteProject", args: { projectId, ...more }, ...step });
const make = (as: typeof SPHE, projectId: string, actor: boolean) => {
  const body = s.uploaded(as, projectJson(projectId, 1));
  s.commit(as, { projectId, baseRev: 0, body, holder: `${projectId}'s Mac`, ...(actor && as !== null ? { actor: { sub: as.sub, name: as.sub } } : {}) });
  return body;
};

const p1 = make(SPHE, "p1", true);
make(JJ, "p2", true);
make(null, "p3", false);
del(JJ, "p1", {}, { note: "not who started it" });
del(INTERRO, "p1", {}, { note: "another kind" });
const b = at({ as: JJ, call: "edit:acquireLock", args: { projectId: "p1", holder: "Mac B" } });
del(SPHE, "p1", {}, { note: "Mac B holds it" });
del(SPHE, "p1", { lockToken: "not-it" }, { note: "a wrong token" });
del(ADMIN, "p1", {}, { note: "an admin, over a live lease" });
del(SPHE, "p1", { lockToken: ref(b, "token") }, { note: "Mac B's own token, by who started it" });
del(SPHE, "p1", {}, { note: "again: the first answer was lost" });
at({ as: SPHE, call: "edit:getProject", args: { projectId: "p1" } });
s.commit(SPHE, { projectId: "p1", baseRev: 0, body: p1, holder: "Mac A" }, { note: "its body went with it" });
const again = s.uploaded(SPHE, projectJson("p1 again", 2));
s.commit(SPHE, { projectId: "p1", baseRev: 0, body: again, holder: "Mac A" }, { note: "made again" });

const own = at({ as: SPHE, call: "edit:acquireLock", args: { projectId: "p9", holder: "Mac A" }, note: "a lease on a project not in the cloud" });
del(SPHE, "p9", { lockToken: ref(own, "token") }, { note: "nothing to delete, the lease goes" });
at({ as: JJ, call: "edit:acquireLock", args: { projectId: "p10", holder: "Mac B" } });
del(SPHE, "p10", {}, { note: "not in the cloud, but Mac B holds it" });
del(SPHE, "p10", {}, { wait: LEASE_MS, note: "Mac B's lease has run out" });

del(SPHE, "p3", {}, { note: "an older project, nobody started it" });
del(ADMIN, "p3", {}, { note: "an admin" });
del(null, "p2", {}, { note: "no caller" });
del(SPHE, 7, {}, { note: "projectId isn't a string" });
del(SPHE, "p1", { force: true }, { note: "an argument it doesn't take" });
at({ as: SPHE, call: "edit:listProjects" });

export default scenario({ name: "projects-delete", tables: ["editProjects", "editLocks", "_storage"], start: START, steps: s.steps });
