import { type Outcome, scenario } from "./runner";
import { DAY, SPHE, START } from "./fixtures/work";

/**
 * The cleanup queue (ports/cleanup.ts): cleanup:enqueue, cleanup:due,
 * cleanup:settle, cleanup:status, as the relay's cleanup consumer and its
 * crons use them. A target queued once (twice gives the same row), what's due
 * by its time (a prefix, a limit kept within 1 to 50), a failed try waiting
 * 15 minutes and doubling, a success removing the row, settling twice after a
 * lost answer, ids that aren't the queue's, and a person (not the relay)
 * refused as an argument.
 */

const row = (kind: string, target: string, nextAt: number, attempts = 0) => ({ kind, target, attempts, lastError: attempts > 0 ? "R2: 500" : null, nextAt, createdAt: START - 2 * DAY });

/** The id a step answered (`enqueue`'s value). */
const idAt = (earlier: Outcome[], step: number) => String((earlier[step - 1] as { value?: unknown }).value);
/** The id of the `n`th row a `due` step answered. */
const dueId = (earlier: Outcome[], step: number, n: number) => ((earlier[step - 1] as { value?: { id: string }[] }).value?.[n]?.id ?? "missing");

export default scenario({
  name: "cleanup",
  tables: ["cleanup"],
  start: START,
  seed: {
    cleanup: [
      row("r2", "edit/reviews/p1/v1.mp4", START - DAY),
      row("r2", "repack/old/a.mp4", START - DAY),
      row("edit-footage", "edit/pieces/v3/drive/abc/", START - 3_600_000, 2),
      row("r2", "edit/exports/p1/later.mp4", START + DAY),
    ],
  },
  steps: [
    /* 1 */ { as: null, call: "cleanup:enqueue", args: { kind: "r2", target: "edit/reviews/p2/v1.mp4" } },
    /* 2 */ { as: null, call: "cleanup:enqueue", args: { kind: "r2", target: "edit/reviews/p2/v1.mp4" }, note: "again, its answer lost: the same row" },
    /* 3 */ { as: null, call: "cleanup:enqueue", args: { kind: "edit-footage", target: "edit/reviews/p2/v1.mp4" }, note: "the same target, another kind" },
    /* 4 */ { as: SPHE, call: "cleanup:enqueue", args: { kind: "r2", target: "x" }, note: "a person isn't an argument it takes" },
    /* 5 */ { as: null, call: "cleanup:enqueue", args: { kind: "r2" }, note: "no target" },
    /* 6 */ { as: null, call: "cleanup:due", kind: "query", args: { limit: 10 } },
    /* 7 */ { as: null, call: "cleanup:due", kind: "query", args: { limit: 50, prefix: "edit/" }, note: "Edit's own" },
    /* 8 */ { as: null, call: "cleanup:due", kind: "query", args: { limit: 0, prefix: "edit/" }, note: "a limit under one: one" },
    /* 9 */ { as: null, call: "cleanup:due", kind: "query", args: { limit: 500 }, note: "a limit over fifty: fifty" },
    /* 10 */ { as: null, call: "cleanup:status", kind: "query" },
    /* 11 */ { as: null, call: "cleanup:settle", args: (_, e) => ({ id: dueId(e, 7, 0), error: "R2: 503 Service Unavailable ".repeat(40) }), note: "failed: 15 minutes, its error cut to 500" },
    /* 12 */ { as: null, call: "cleanup:settle", args: (_, e) => ({ id: dueId(e, 7, 0), error: "R2: 503" }), note: "failed again: 30 minutes" },
    /* 13 */ { as: null, call: "cleanup:settle", args: (_, e) => ({ id: dueId(e, 7, 1), error: "R2: 500" }), note: "a third failure: an hour" },
    /* 14 */ { as: null, call: "cleanup:due", kind: "query", args: { limit: 50, prefix: "edit/" }, note: "the failed wait their turn" },
    /* 15 */ { as: null, call: "cleanup:settle", args: (_, e) => ({ id: idAt(e, 1), error: null }), note: "done: the row goes" },
    /* 16 */ { as: null, call: "cleanup:settle", args: (_, e) => ({ id: idAt(e, 1), error: null }), note: "again, its answer lost: nothing to do" },
    /* 17 */ { as: null, call: "cleanup:settle", args: { id: "nope", error: null }, note: "not an id" },
    /* 18 */ { as: null, call: "cleanup:settle", args: { id: "x", error: 7 }, note: "an error that isn't words" },
    /* 19 */ { as: null, call: "cleanup:settle", args: (_, e) => ({ id: dueId(e, 7, 1), error: null }), wait: 3 * 3_600_000, note: "hours later, done" },
    /* 20 */ { as: null, call: "cleanup:due", kind: "query", args: { limit: 50, prefix: "edit/" }, wait: 2 * DAY, note: "two days on: the rest due" },
    /* 21 */ { as: null, call: "cleanup:status", kind: "query" },
  ],
});
