import { DAY, JJ, projectJson, script, SPHE, START } from "./projects";
import { ref, scenario } from "./runner";

/**
 * Two saves racing (D1_REWRITE.md, "Project bodies", the acceptance): two
 * uploads from one revision, each its own body; the first commit wins, the
 * other is a conflict, and the project's download link (what every installed
 * Edit reads, `getProject`'s `bodyUrl`) gives the winner's bytes. Then the
 * same race for a new project (the loser finds it made, without a lease), a
 * lease taken over while a save was on its way, and the day-old sweep
 * removing the losers' uploads while every kept body stays.
 */

const s = script();
const { at } = s;
const get = (note?: string) => at({ as: JJ, call: "edit:getProject", args: { projectId: "p1" }, note });

// p1 at rev 1, Mac A holding it.
const first = s.uploaded(SPHE, projectJson("p1", 1));
const a = at({ as: SPHE, call: "edit:acquireLock", args: { projectId: "p1", holder: "Mac A" } });
s.commit(SPHE, { projectId: "p1", baseRev: 0, body: first, holder: "Mac A", lockToken: ref(a, "token") });

// Two saves from rev 1 (a quit's push and the sync's): each upload is its own object.
const quit = s.uploaded(SPHE, projectJson("p1 quit", 2), "the quit's save");
const sync = s.uploaded(SPHE, projectJson("p1 sync", 3), "the sync's save, from the same rev");
s.commit(SPHE, { projectId: "p1", baseRev: 1, body: sync, holder: "Mac A", lockToken: ref(a, "token") }, { note: "the sync's lands first" });
s.commit(SPHE, { projectId: "p1", baseRev: 1, body: quit, holder: "Mac A", lockToken: ref(a, "token") }, { note: "the quit's: a conflict" });
get("an old build downloads the winner");

// Mac B takes the lease over while Mac A's save is on its way.
const late = s.uploaded(SPHE, projectJson("p1 late", 4), "Mac A's save, on its way");
const b = at({ as: JJ, call: "edit:acquireLock", args: { projectId: "p1", holder: "Mac B", force: true }, note: "Mac B takes it over" });
const mine = s.uploaded(JJ, projectJson("p1 Mac B", 5));
s.commit(SPHE, { projectId: "p1", baseRev: 2, body: late, holder: "Mac A", lockToken: ref(a, "token") }, { note: "Mac A's arrives: locked" });
s.commit(JJ, { projectId: "p1", baseRev: 2, body: mine, holder: "Mac B", lockToken: ref(b, "token") });
get("Mac B's");

// Two Macs make the same new project.
const one = s.uploaded(SPHE, projectJson("p2 A", 1));
const two = s.uploaded(JJ, projectJson("p2 B", 1));
s.commit(JJ, { projectId: "p2", baseRev: 0, body: two, holder: "Mac B" }, { note: "Mac B makes it first" });
s.commit(SPHE, { projectId: "p2", baseRev: 0, body: one, holder: "Mac A" }, { note: "Mac A's: it exists now, and Mac A has no lease" });
at({ as: SPHE, call: "edit:getProject", args: { projectId: "p2" } });

// A day on: the losers' uploads go, every kept body stays.
const fresh = s.uploaded(SPHE, projectJson("fresh", 1), "an upload from just now");
at({ as: null, call: "edit:sweepUploads", internal: true, wait: DAY, note: "the daily sweep" });
at({ as: null, call: "edit:sweepUploads", internal: true, args: { cutoff: START + 2 * DAY }, note: "a sweep with every upload past its cutoff" });
s.commit(SPHE, { projectId: "p3", baseRev: 0, body: quit, holder: "Mac A" }, { note: "a swept upload" });
s.commit(SPHE, { projectId: "p3", baseRev: 0, body: fresh, holder: "Mac A" }, { note: "and the one swept with the cutoff" });
get("p1 still downloads");

export default scenario({ name: "projects-race", tables: ["editProjects", "editLocks", "_storage"], start: START, steps: s.steps });
