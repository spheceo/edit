import { DAY, projectJson, script, SPHE, START } from "./projects";
import { scenario, upload } from "./runner";

/**
 * edit:sweepUploads (internal: Convex's daily cron, the relay's on D1): of
 * the stored files made before the cutoff (a day ago when not given), the
 * project JSON no project keeps is removed; a kept body, a fresh upload and
 * a file that isn't JSON stay. Page by page: a full page sets off the next,
 * as Convex schedules it; bad arguments.
 */

const s = script();
const { at } = s;

const kept = s.uploaded(SPHE, projectJson("kept", 1));
s.commit(SPHE, { projectId: "p1", baseRev: 0, body: kept, holder: "Mac" });
s.uploaded(SPHE, projectJson("never committed", 1), "a save that never committed");
s.uploaded(SPHE, projectJson("never committed either", 2));
const text = at({ as: SPHE, call: "edit:uploadUrl" });
at({ ...upload(text, "not a project"), upload: { from: text, body: "not a project", contentType: "text/plain" }, note: "a file that isn't JSON" });
s.uploaded(SPHE, projectJson("fresh", 1), "an upload from an hour before the sweep");

at({ as: null, call: "edit:sweepUploads", internal: true, args: { cutoff: START + 4_500, paginationOpts: { numItems: 2, cursor: null } }, wait: DAY, note: "a page of two, and two before the cutoff: done" });
at({ as: null, call: "edit:sweepUploads", internal: true, args: { cutoff: START + 8_500, paginationOpts: { numItems: 2, cursor: null } }, note: "a page of two, and three before the cutoff: the next set off" });
at({ as: null, call: "edit:sweepUploads", internal: true, args: { cutoff: "yesterday" }, note: "the cutoff isn't a number" });
at({ as: null, call: "edit:sweepUploads", internal: true, args: { paginationOpts: { numItems: 2, cursor: null, pageSize: 3 } }, note: "a page option Convex doesn't take" });
at({ as: null, call: "edit:sweepUploads", internal: true, args: { paginationOpts: { numItems: 2 } }, note: "no cursor" });
at({ as: null, call: "edit:sweepUploads", internal: true, args: { cutoff: START + DAY - 3_600_000 }, note: "made before an hour before now" });
at({ as: null, call: "edit:sweepUploads", internal: true, note: "a day ago: nothing more" });
at({ as: SPHE, call: "edit:getProject", args: { projectId: "p1" } });

export default scenario({ name: "projects-sweep", tables: ["editProjects", "_storage"], start: START, steps: s.steps });
