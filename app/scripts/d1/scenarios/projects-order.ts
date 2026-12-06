import { INTERRO, JJ, projectJson, script, SPHE, START } from "./projects";
import { ref, scenario } from "./runner";

/**
 * edit:listProjects' order and limit (convex/edit.ts `listProjects`: the
 * `by_updated` index, newest first, `take(500)`, then the caller's kinds):
 * more than 500 projects, so the oldest fall off; an old project saved
 * again moving to the top; and a project of another kind
 * among the newest 500, left out after the take, so the caller sees fewer
 * than 500 rather than the 501st.
 */

const s = script();
const { at } = s;
const COUNT = 503;

for (let i = 0; i < COUNT; i++) {
  // (Not two in one millisecond: convex-test moves the second write's clock on by one, which Convex doesn't.)
  const body = s.uploaded(SPHE, projectJson(`p${i}`, 0));
  s.commit(SPHE, { projectId: `p${i}`, baseRev: 0, body, holder: "Mac A" });
}
// p2, long fallen off the list, saved again: first.
const lease = at({ as: SPHE, call: "edit:acquireLock", args: { projectId: "p2", holder: "Mac A" } });
const again = s.uploaded(SPHE, projectJson("p2", 1));
s.commit(SPHE, { projectId: "p2", baseRev: 1, body: again, holder: "Mac A", lockToken: ref(lease, "token") }, { note: "an old project saved again" });
// The newest of all is another kind's.
const theirs = s.uploaded(INTERRO, projectJson("i1", 1));
s.commit(INTERRO, { projectId: "i1", baseRev: 0, body: theirs, holder: "Mac I", summary: { style: "interrogation" } });

at({ as: SPHE, call: "edit:listProjects", note: "the newest 500, then only bodycam: 499" });
at({ as: JJ, call: "edit:listProjects", note: "another bodycam editor, the same" });
at({ as: INTERRO, call: "edit:listProjects", note: "only the interrogation" });
at({ as: null, call: "edit:listProjects", note: "the relay itself: the newest 500" });

export default scenario({ name: "projects-order", tables: ["editProjects"], start: START, steps: s.steps });
