import { ADMIN, CREATOR, DAY, EDITOR, FOIA, NOBODY, START, TED, WRITER } from "./cast/people";
import { scenario } from "./runner";

/**
 * `writer:listScripts`, `writer:getScript`, `writer:commitScript`,
 * `writer:deleteScript`, `writer:setHandoff`, `writer:clearRestore`
 * (db/ports/writer.ts) against accounts' convex/writer.ts: who sees a script
 * (who writes its kind, who edits its style, a channel's by the channel
 * alone) and who changes it; a commit by base revision only, with **no lock
 * token** (a `writer-<id>` lock is advisory), its stale keys, a conflict and
 * a lost response retried; every invalid key, file list and label; a
 * delete with its keys, deleting again, and a commit bringing a deleted
 * script back; the handoff mark (Writer's relay, no caller), which neither
 * moves the rev nor survives a delete; clearing a restore.
 */

const DIR = (id: string) => `writer/scripts/${id}`;
const files = (id: string, ...names: string[]) => names.map((name, i) => ({ name, key: `${DIR(id)}/${name}`, size: 1000 * (i + 1) + 0.5 }));

export default scenario({
  name: "writer",
  tables: ["writerScripts"],
  start: START,
  seed: {
    writerScripts: [
      { scriptId: "s-int", title: "The Interview", rev: 2, bodyKey: `${DIR("s-int")}/script.2.json`, bodySize: 2048, files: files("s-int", "proxy.mp4", "words.json"), summary: { kind: "interrogation", title: "The Interview" }, updatedAt: START - 5 * DAY, updatedBy: "mac-ivy", createdBy: CREATOR, changedAt: START - 5 * DAY },
      { scriptId: "s-foia", title: "Records", rev: 1, bodyKey: `${DIR("s-foia")}/script.json`, bodySize: 100, files: [], summary: { kind: "foia" }, updatedAt: START - 4 * DAY, updatedBy: "mac-fay" },
      { scriptId: "s-ted", title: "Ted's", rev: 1, bodyKey: `${DIR("s-ted")}/script.json`, bodySize: 100, files: [], summary: { kind: "interrogation", channel: "ted" }, updatedAt: START - 3 * DAY, updatedBy: "mac-ted", changedAt: START - 3 * DAY },
      { scriptId: "s-gone", title: "Gone", rev: 3, bodyKey: `${DIR("s-gone")}/script.json`, bodySize: 1, files: [], summary: { kind: "interrogation" }, updatedAt: START - 2 * DAY, updatedBy: "mac-ivy", deletedAt: START - 2 * DAY, changedAt: START - 2 * DAY },
      { scriptId: "s-arch", title: "Archived", rev: 5, bodyKey: `${DIR("s-arch")}/script.json`, bodySize: 1, files: [], summary: { kind: "courtroom" }, updatedAt: START - DAY, updatedBy: "repack", archived: { at: START - DAY, by: "repack", freedBytes: 123456789 }, restore: { at: START - 1000, by: "Sphe" }, handoff: { at: START - DAY, by: "Ivy", rev: 5 } },
      { scriptId: "s-null", title: "No summary", rev: 1, bodyKey: `${DIR("s-null")}/script.json`, bodySize: 1, files: [], summary: null, updatedAt: START - 6 * DAY, updatedBy: "old" },
    ],
  },
  steps: [
    { as: null, call: "writer:listScripts", kind: "query", note: "the relay itself: every one, deleted included" },
    { as: WRITER, call: "writer:listScripts", kind: "query" },
    { as: EDITOR, call: "writer:listScripts", kind: "query", note: "edits bodycam: FOIA's scripts become bodycam edits" },
    { as: TED, call: "writer:listScripts", kind: "query" },
    { as: NOBODY, call: "writer:listScripts", kind: "query" },
    { as: WRITER, call: "writer:getScript", kind: "query", args: { scriptId: "s-int" } },
    { as: WRITER, call: "writer:getScript", kind: "query", args: { scriptId: "s-foia" }, note: "another kind" },
    { as: EDITOR, call: "writer:getScript", kind: "query", args: { scriptId: "s-foia" } },
    { as: WRITER, call: "writer:getScript", kind: "query", args: { scriptId: "s-gone" }, note: "deleted: its card, marked" },
    { as: NOBODY, call: "writer:getScript", kind: "query", args: { scriptId: "never" }, note: "never in the cloud" },
    { as: WRITER, call: "writer:getScript", kind: "query", args: { scriptId: 7 } },
    // A new script, its response lost and the same save sent again; then the next save, its old keys stale.
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-new", baseRev: 0, title: "New", bodyKey: `${DIR("s-new")}/script.1.json`, bodySize: 10, files: files("s-new", "a.mp4", "b.json"), summary: { kind: "interrogation", title: "New" }, holder: "mac-ivy", actor: CREATOR } },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-new", baseRev: 0, title: "New", bodyKey: `${DIR("s-new")}/script.1.json`, bodySize: 10, files: files("s-new", "a.mp4", "b.json"), summary: { kind: "interrogation", title: "New" }, holder: "mac-ivy", actor: CREATOR }, note: "the lost response's retry" },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-new", baseRev: 1, title: "x".repeat(600), bodyKey: `${DIR("s-new")}/script.2.json`, bodySize: 12, files: files("s-new", "a.mp4", "c.json"), summary: { kind: "interrogation", title: "Newer" }, holder: "mac-jay" }, note: "a long title cut; b.json and script.1 stale" },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-int", baseRev: 1, title: "Stale", bodyKey: `${DIR("s-int")}/x.json`, bodySize: 1, files: [], summary: { kind: "interrogation" }, holder: "mac-jay" }, note: "overtaken: Writer keeps its copy" },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-int", baseRev: 2, title: "The Interview", bodyKey: `${DIR("s-int")}/script.3.json`, bodySize: 3000, files: files("s-int", "proxy.mp4"), summary: { kind: "interrogation", title: "The Interview" }, holder: "mac-ivy", actor: { sub: "person-x", name: "Not the creator" } } },
    { as: FOIA, call: "writer:commitScript", args: { scriptId: "s-int", baseRev: 3, title: "Mine now", bodyKey: `${DIR("s-int")}/y.json`, bodySize: 1, files: [], summary: { kind: "foia" }, holder: "mac-fay" }, note: "retitled as their kind, over another kind's" },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-foia", baseRev: 1, title: "Records", bodyKey: `${DIR("s-foia")}/y.json`, bodySize: 1, files: [], summary: { kind: "interrogation" }, holder: "mac-ivy" }, note: "over another kind's" },
    { as: NOBODY, call: "writer:commitScript", args: { scriptId: "s-nb", baseRev: 0, title: "t", bodyKey: `${DIR("s-nb")}/s.json`, bodySize: 1, files: [], summary: {}, holder: "mac" } },
    { as: TED, call: "writer:commitScript", args: { scriptId: "s-ted", baseRev: 1, title: "Ted's 2", bodyKey: `${DIR("s-ted")}/script.2.json`, bodySize: 2, files: [], summary: { kind: "foia", channel: "ted" }, holder: "mac-ted" }, note: "a channel's, whatever its kind" },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-k", baseRev: 0, title: "t", bodyKey: "writer/scripts/other/s.json", bodySize: 1, files: [], summary: {}, holder: "mac" }, note: "a body under another script's folder" },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-k", baseRev: 0, title: "t", bodyKey: `${DIR("s-k")}/s.json`, bodySize: 1, files: "none", summary: {}, holder: "mac" }, note: "files not a list" },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-k", baseRev: 0, title: "t", bodyKey: `${DIR("s-k")}/s.json`, bodySize: 1, files: [[1, 2]], summary: {}, holder: "mac" }, note: "a file that's a list" },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-k", baseRev: 0, title: "t", bodyKey: `${DIR("s-k")}/s.json`, bodySize: 1, files: [null], summary: {}, holder: "mac" }, note: "a file that's nothing" },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-k", baseRev: 0, title: "t", bodyKey: `${DIR("s-k")}/s.json`, bodySize: 1, files: [{ name: "a", key: `${DIR("s-k")}/a`, size: -1 }], summary: {}, holder: "mac" }, note: "a negative size" },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-k", baseRev: 0, title: "t", bodyKey: `${DIR("s-k")}/s.json`, bodySize: 1, files: [{ name: "a", key: "edit/originals/a", size: 1 }], summary: {}, holder: "mac" }, note: "a file outside the folder" },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-k", baseRev: 0, title: "t", bodyKey: `${DIR("s-k")}/s.json`, bodySize: 1, files: [], summary: { notes: "n".repeat(70_000) }, holder: "mac" }, note: "summary too large" },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: " ", baseRev: 0, title: "t", bodyKey: "writer/scripts/ /s.json", bodySize: 1, files: [], summary: {}, holder: "mac" } },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-k", baseRev: 0, title: "t", bodyKey: `${DIR("s-k")}/s.json`, bodySize: 1, files: [], summary: {}, holder: "" } },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-k", baseRev: 0, title: "t", bodyKey: `${DIR("s-k")}/s.json`, bodySize: 1, files: [], summary: {}, holder: "mac", lockToken: "abc" }, note: "a lock token: not something it takes" },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-gone", baseRev: 3, title: "Back", bodyKey: `${DIR("s-gone")}/script.4.json`, bodySize: 4, files: [], summary: { kind: "interrogation" }, holder: "mac-ivy" }, note: "a deleted script saved again: back" },
    { as: null, call: "writer:commitScript", args: { scriptId: "s-relay", baseRev: 0, title: "Relay", bodyKey: `${DIR("s-relay")}/s.json`, bodySize: 1, files: [], summary: null, holder: "relay" }, note: "no caller" },
    // The handoff: Writer's relay sends no caller; the mark keeps the rev and survives commits.
    { as: null, call: "writer:setHandoff", args: { scriptId: "s-int", ready: true, by: "Ivy" } },
    { as: WRITER, call: "writer:setHandoff", args: { scriptId: "s-int", ready: true, by: "Ivy" }, note: "a caller: not something it takes" },
    { as: null, call: "writer:setHandoff", args: { scriptId: "never", ready: true, by: "Ivy" } },
    { as: null, call: "writer:setHandoff", args: { scriptId: "s-int", ready: true, by: "" } },
    { as: null, call: "writer:setHandoff", args: { scriptId: "s-new", ready: true, by: "Jay" } },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-int", baseRev: 3, title: "The Interview", bodyKey: `${DIR("s-int")}/script.4.json`, bodySize: 3001, files: files("s-int", "proxy.mp4"), summary: { kind: "interrogation", title: "The Interview" }, holder: "mac-ivy" }, note: "the mark stays through a save" },
    { as: null, call: "writer:setHandoff", args: { scriptId: "s-int", ready: false, by: "Ivy" }, note: "taken back" },
    // Deletes: their keys, then nothing.
    { as: FOIA, call: "writer:deleteScript", args: { scriptId: "s-new", holder: "mac-fay" }, note: "another kind's" },
    { as: WRITER, call: "writer:deleteScript", args: { scriptId: "s-new", holder: "mac-ivy" }, note: "the handoff goes with it" },
    { as: WRITER, call: "writer:deleteScript", args: { scriptId: "s-new", holder: "mac-ivy" }, note: "again" },
    { as: null, call: "writer:setHandoff", args: { scriptId: "s-new", ready: true, by: "Jay" }, note: "a deleted script" },
    { as: NOBODY, call: "writer:deleteScript", args: { scriptId: "never", holder: "mac" }, note: "nothing to judge: needs a kind of script" },
    { as: WRITER, call: "writer:deleteScript", args: { scriptId: "never", holder: "mac" } },
    { as: TED, call: "writer:deleteScript", args: { scriptId: "s-null", holder: "mac-ted" }, note: "no summary: needs a kind of script" },
    { as: WRITER, call: "writer:deleteScript", args: { scriptId: "s-null", holder: " " } },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-new", baseRev: 2, title: "New", bodyKey: `${DIR("s-new")}/script.3.json`, bodySize: 10, files: [], summary: { kind: "interrogation" }, holder: "mac-jay" }, note: "a delete overtook it" },
    // Restores (Repack asks for an archived script back; the app clears the ask).
    { as: NOBODY, call: "writer:clearRestore", args: { scriptId: "s-arch" } },
    { as: WRITER, call: "writer:clearRestore", args: { scriptId: "s-arch" } },
    { as: WRITER, call: "writer:clearRestore", args: { scriptId: "s-arch" }, note: "again: nothing to clear, still cleared" },
    { as: TED, call: "writer:clearRestore", args: { scriptId: "s-ted" }, note: "a channel's script, by its channel" },
    { as: TED, call: "writer:clearRestore", args: { scriptId: "s-arch" }, note: "not their channel's" },
    { as: WRITER, call: "writer:clearRestore", args: { scriptId: "never" } },
    { as: ADMIN, call: "writer:listScripts", kind: "query" },
    { as: EDITOR, call: "writer:getScript", kind: "query", args: { scriptId: "s-ted" }, note: "a channel's not given" },
  ],
});
