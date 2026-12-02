// A finished export's spans as trace.ts writes them, for the readers' and the CLI's tests.

import type { SpanRecord } from "../../src/trace.ts";

/** A finished export's spans, as written: a wait for the export slot, a plan, six chunks under its render, a failed join. */
export function fixture(): SpanRecord[] {
  const at = Date.UTC(2026, 11, 2, 10, 0, 0);
  const job = "export-k2m9qa";
  const base = { job, kind: "export", subject: "p1794436996566-38", wait_ms: 0, outcome: "ok" as const };
  const chunks = Array.from({ length: 6 }, (_, n) => ({ ...base, id: `c${n}`, parent: "s2", name: "chunk", start: at + 62_000 + n * 20_000, ms: 20_000 - n * 1000, wait_ms: 500, attrs: { frames: 300 } }));
  return [
    { ...base, id: "s1", parent: job, name: "the export slot", wait: true, start: at, ms: 58_000, wait_ms: 58_000 },
    { ...base, id: "s0", parent: job, name: "plan", start: at + 58_000, ms: 1200 },
    ...chunks,
    { ...base, id: "s2", parent: job, name: "render", start: at + 62_000, ms: 120_000, wait_ms: 3000 },
    { ...base, id: "s3", parent: job, name: "join", start: at + 182_000, ms: 9100, outcome: "failed", reason: "joined 33826 frames, not 33786" },
    { ...base, id: job, parent: null, name: "export", key: "export:p1794436996566-38", title: "Boyfriends", start: at, ms: 252_000, wait_ms: 61_000, waits: { "the export slot": 58_000, chunk: 3000 } },
  ];
}
