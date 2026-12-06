import { START, WRITER } from "./cast/people";
import { scenario } from "./runner";

/**
 * `writer:scriptChanges` past its limit (db/ports/writer.ts): when more than
 * 500 scripts changed since the cursor, the whole list comes instead
 * (`full: true`, newest first), as accounts' convex/writer.ts gives it; at
 * exactly 500 the changes come.
 */

const rows = (count: number, from: number) =>
  Array.from({ length: count }, (_, i) => {
    const scriptId = `s-${String(from + i).padStart(4, "0")}`;
    return { scriptId, title: scriptId, rev: 1, bodyKey: `writer/scripts/${scriptId}/s.json`, bodySize: 1, files: [], summary: { kind: "interrogation" }, updatedAt: START - 1_000_000 + from + i, updatedBy: "mac", changedAt: START - 10_000 + i };
  });

export default scenario({
  name: "writer-changes-full",
  tables: ["writerScripts"],
  start: START,
  seed: { writerScripts: [...rows(500, 0), ...rows(1, 500).map((one) => ({ ...one, changedAt: START - 3_600_000 }))] },
  steps: [
    { as: WRITER, call: "writer:scriptChanges", kind: "query", args: { since: START }, note: "exactly 500 changed: the changes" },
    { as: WRITER, call: "writer:commitScript", args: { scriptId: "s-0500", baseRev: 1, title: "s-0500", bodyKey: "writer/scripts/s-0500/s.2.json", bodySize: 2, files: [], summary: { kind: "interrogation" }, holder: "mac" } },
    { as: WRITER, call: "writer:scriptChanges", kind: "query", args: { since: START }, note: "501 changed: the whole list" },
  ],
});
