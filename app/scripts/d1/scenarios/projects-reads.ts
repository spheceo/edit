import { ADMIN, CHANNEL, INTERRO, JJ, NOBODY, projectJson, script, SPHE, START, SUBS } from "./projects";
import { patch, scenario } from "./runner";

/**
 * edit:listProjects and edit:getProject (D1_REWRITE.md, "Each write's real
 * contract"): the card every client lists (newest first, with its lease, who
 * started it without their email, and the archive, restore and footage marks
 * other areas set), each caller seeing only their kinds (bodycam, subtitles
 * and footage only, a channel by its label, an admin everything, the relay
 * itself everything); a project that isn't there; one of another kind refused.
 */

const s = script();
const { at } = s;
const actor = (sub: string) => ({ sub, name: sub.toUpperCase(), email: `${sub}@example.com`, picture: `https://example.com/${sub}.png` });
const make = (as: typeof SPHE, projectId: string, summary: unknown) => {
  const body = s.uploaded(as, projectJson(projectId, 1));
  return s.commit(as, { projectId, baseRev: 0, body, holder: `${projectId}'s Mac`, summary, actor: actor(as!.sub) });
};

make(SPHE, "bodycam", { style: "bodycam" });
make(INTERRO, "interrogation", { style: "interrogation", name: "An interrogation" });
make(SUBS, "subtitled", { style: "horror", subtitles: true });
make(SUBS, "footage", { style: "interrogation", footageOnly: true });
make(CHANNEL, "channel", { style: "interrogation", channel: "raw" });
make(SPHE, "unknown-style", { style: "vlog" });
make(SPHE, "no-summary", null);
at({ as: JJ, call: "edit:acquireLock", args: { projectId: "bodycam", holder: "Mac B" } });
at(patch("editProjects", { projectId: "bodycam" }, { archived: { at: START, by: "Repack", freedBytes: 123 }, restore: { at: START + 1, by: "Repack" } }, { note: "archived by Repack, asked back" }));
at(
  patch(
    "editProjects",
    { projectId: "interrogation" },
    { footageCleared: { at: START, media: [{ id: "m1", name: "cam.mp4", key: "edit/media/a", size: 9, source: { kind: "drive", id: "f1" } }], targets: ["edit/media/a"], freedBytes: 9 }, openedAt: START - 1000 },
    { note: "its footage cleared by the sweep" },
  ),
);

for (const as of [SPHE, INTERRO, SUBS, CHANNEL, NOBODY, ADMIN, null]) at({ as, call: "edit:listProjects", note: as === null ? "the relay itself" : as.sub });
at({ as: SPHE, call: "edit:getProject", args: { projectId: "bodycam" } });
at({ as: SPHE, call: "edit:getProject", args: { projectId: "interrogation" }, note: "another kind" });
at({ as: INTERRO, call: "edit:getProject", args: { projectId: "interrogation" } });
at({ as: CHANNEL, call: "edit:getProject", args: { projectId: "channel" } });
at({ as: SUBS, call: "edit:getProject", args: { projectId: "footage" } });
at({ as: SPHE, call: "edit:getProject", args: { projectId: "nowhere" }, note: "not in the cloud" });
at({ as: NOBODY, call: "edit:getProject", args: { projectId: "nowhere" } });
at({ as: null, call: "edit:getProject", args: { projectId: "channel" } });
at({ as: SPHE, call: "edit:getProject", args: {}, note: "no projectId" });
at({ as: SPHE, call: "edit:listProjects", args: { limit: 5 }, note: "an argument it doesn't take" });

export default scenario({ name: "projects-reads", tables: ["editProjects", "editLocks"], start: START, steps: s.steps });
