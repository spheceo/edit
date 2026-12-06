import { INTERRO, projectJson, script, SPHE, START } from "./projects";
import { patch, scenario } from "./runner";

/**
 * edit:clearRestore (D1_REWRITE.md, "Each write's real contract"): an
 * archived project asked back, its footage fetched again: `restore`,
 * `archived` and `footageCleared` cleared, and the footage sweep's deletions
 * still waiting for its targets dropped (footage.ts `keepFootage`), no
 * other's; harmless again; a project not there; one of another kind; no
 * caller; bad arguments.
 */

const s = script();
const { at } = s;
const queued = (kind: string, target: string) => ({ kind, target, attempts: 0, lastError: null, nextAt: START + 3_600_000, createdAt: START - 1000 });
const cleared = (targets: string[]) => ({ at: START, media: [{ id: "m1", name: "cam.mp4", key: targets[0], size: 9, source: { kind: "drive", id: "f1", url: "https://drive/f1" } }], targets, freedBytes: 9 });

for (const [as, projectId, style] of [[SPHE, "p1", "bodycam"], [INTERRO, "p2", "interrogation"]] as const) {
  const body = s.uploaded(as, projectJson(projectId, 1));
  s.commit(as, { projectId, baseRev: 0, body, holder: "Mac", summary: { style } });
}
at(patch("editProjects", { projectId: "p1" }, { footageCleared: cleared(["edit/media/a", "edit/media/b"]), archived: { at: START, by: "Repack", freedBytes: 5 }, restore: { at: START, by: "Repack" } }, { note: "the sweep cleared it; Repack asks it back" }));
at(patch("editProjects", { projectId: "p2" }, { footageCleared: cleared(["edit/media/c"]) }));
at({ as: SPHE, call: "edit:clearRestore", args: { projectId: "p1" }, note: "its footage is back" });
at({ as: SPHE, call: "edit:clearRestore", args: { projectId: "p1" }, note: "again: nothing left to clear" });
at({ as: SPHE, call: "edit:clearRestore", args: { projectId: "p2" }, note: "another kind" });
at({ as: SPHE, call: "edit:clearRestore", args: { projectId: "nowhere" } });
at({ as: null, call: "edit:clearRestore", args: { projectId: "p2" }, note: "no caller" });
at({ as: SPHE, call: "edit:clearRestore", args: { projectId: 1 }, note: "projectId isn't a string" });
at({ as: SPHE, call: "edit:getProject", args: { projectId: "p1" } });

export default scenario({
  name: "projects-restore",
  tables: ["editProjects", "cleanup"],
  start: START,
  seed: { cleanup: [queued("edit-footage", "edit/media/a"), queued("edit-footage", "edit/media/b"), queued("edit-footage", "edit/media/c"), queued("edit-footage", "edit/media/d"), queued("edit-review", "edit/media/a")] },
  steps: s.steps,
});
