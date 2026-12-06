import { CHANNEL, INTERRO, NOBODY, script, SPHE, START, SUBS } from "./projects";
import { scenario } from "./runner";

/**
 * edit:uploadUrl (D1_REWRITE.md, "Project bodies"): an upload URL for whoever
 * edits video of any kind (a kind, subtitles, a channel given), and the relay
 * without a caller; refused to an account that edits none; bad arguments.
 * Each URL takes one upload: the scenarios' `upload` steps.
 */

const s = script();
const { at } = s;
for (const as of [SPHE, INTERRO, SUBS, CHANNEL, null]) at({ as, call: "edit:uploadUrl", note: as === null ? "no caller" : as.sub });
at({ as: NOBODY, call: "edit:uploadUrl", note: "edits no video" });
at({ as: SPHE, call: "edit:uploadUrl", args: { projectId: "p1" }, note: "an argument it doesn't take" });
s.uploaded(SPHE, '{"version":3}', "a URL, then its upload");

export default scenario({ name: "projects-upload", tables: ["_storage"], start: START, steps: s.steps });
