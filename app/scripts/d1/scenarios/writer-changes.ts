import { DAY, EDITOR, START, TED, WRITER } from "./cast/people";
import { scenario } from "./runner";

/**
 * `writer:scriptChanges` (db/ports/writer.ts) against accounts'
 * convex/writer.ts: the scripts changed since a cursor, deletes as
 * tombstones, a little before the cursor again (the overlap), a row
 * untouched since Dec 6 (no `changedAt`) only in a whole list, the whole list
 * without a cursor, what each caller may see, and every write moving its
 * row's `changedAt` (a commit, a delete, the handoff, a restore cleared).
 * Past 500 changes it answers the whole list: writer-changes-full.ts.
 */

const DIR = (id: string) => `writer/scripts/${id}`;
const row = (scriptId: string, kind: string, ago: number, extra: Record<string, unknown> = {}) => ({ scriptId, title: scriptId, rev: 1, bodyKey: `${DIR(scriptId)}/s.json`, bodySize: 1, files: [], summary: { kind }, updatedAt: START - ago, updatedBy: "mac", ...extra });

export default scenario({
  name: "writer-changes",
  tables: ["writerScripts"],
  start: START,
  seed: {
    writerScripts: [
      row("s-old", "interrogation", 30 * DAY, { changedAt: START - 30 * DAY }),
      row("s-untouched", "interrogation", 40 * DAY),
      row("s-recent", "interrogation", 50_000, { changedAt: START - 50_000 }),
      row("s-foia", "foia", 30_000, { changedAt: START - 30_000 }),
      row("s-arch", "interrogation", 10 * DAY, { changedAt: START - 10 * DAY, restore: { at: START - DAY, by: "Sphe" }, archived: { at: START - 10 * DAY, by: "repack", freedBytes: 5 } }),
    ],
  },
  steps: [
    { as: WRITER, call: "writer:scriptChanges", kind: "query", note: "no cursor: the whole list" },
    { as: WRITER, call: "writer:scriptChanges", kind: "query", args: { since: START }, note: "the overlap brings what changed in the last minute" },
    { as: EDITOR, call: "writer:scriptChanges", kind: "query", args: { since: START }, note: "edits bodycam: FOIA's only" },
    { as: TED, call: "writer:scriptChanges", kind: "query", args: { since: START - 365 * DAY }, note: "nothing of theirs" },
    { as: null, call: "writer:scriptChanges", kind: "query", args: { since: START - 365 * DAY }, note: "a year back: every row with a changedAt, oldest change first" },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-old", baseRev: 1, title: "s-old", bodyKey: `${DIR("s-old")}/s.2.json`, bodySize: 2, files: [], summary: { kind: "interrogation" }, holder: "mac" }, wait: 120_000 },
    { as: WRITER, call: "writer:deleteScript", args: { scriptId: "s-recent", holder: "mac" } },
    { as: null, call: "writer:setHandoff", args: { scriptId: "s-untouched", ready: true, by: "Ivy" }, note: "a row with no changedAt gets one" },
    { as: WRITER, call: "writer:clearRestore", args: { scriptId: "s-arch" } },
    { as: WRITER, call: "writer:scriptChanges", kind: "query", args: { since: START + 100_000 }, note: "the four just changed, the deleted one a tombstone" },
    { as: WRITER, call: "writer:scriptChanges", kind: "query", args: { since: START + 200_000 }, wait: 120_000, note: "nothing since" },
    { as: WRITER, call: "writer:scriptChanges", kind: "query", args: { since: "yesterday" } },
    { as: WRITER, call: "writer:scriptChanges", kind: "query", args: { since: START, cursor: START } },
  ],
});
