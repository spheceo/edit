import { scenario } from "./runner";

/**
 * cleanup:enqueue, which is accounts' records.ts `queueCleanup` (db/ports/cleanup.ts):
 * a stored-files cleanup queued once per kind and target, the same row's id
 * when it's queued again; another kind or target its own; bad arguments.
 */

const START = 1_800_000_000_000;

export default scenario({
  name: "cleanup-enqueue",
  tables: ["cleanup"],
  start: START,
  seed: { cleanup: [{ kind: "edit-footage", target: "edit/media/old", attempts: 2, lastError: "R2 said 500", nextAt: START + 60_000, createdAt: START - 60_000 }] },
  steps: [
    { as: null, call: "cleanup:enqueue", args: { kind: "edit-review", target: "edit/reviews/p1/a.mp4" } },
    { as: null, call: "cleanup:enqueue", args: { kind: "edit-review", target: "edit/reviews/p1/a.mp4" }, note: "again: the same row" },
    { as: null, call: "cleanup:enqueue", args: { kind: "edit-review", target: "edit/reviews/p1/b.mp4" } },
    { as: null, call: "cleanup:enqueue", args: { kind: "edit-footage", target: "edit/reviews/p1/a.mp4" }, note: "another kind, the same target" },
    { as: null, call: "cleanup:enqueue", args: { kind: "edit-footage", target: "edit/media/old" }, note: "one queued before, retried since" },
    { as: null, call: "cleanup:enqueue", args: { kind: "edit-review" }, note: "no target" },
    { as: null, call: "cleanup:enqueue", args: { kind: "edit-review", target: "x", caller: { sub: "s", admin: false, perms: [] } }, note: "it takes no caller" },
  ],
});
