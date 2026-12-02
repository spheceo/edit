// trace.ts and trace_read.ts: spans nest (through awaits and timers), waiting is told from working and rolls up, a
// failure and a cancel are said as such, the file is written off the thread and set aside, and a job reads back as a
// waterfall and as per-stage timings.

import { afterEach, expect, test } from "bun:test";
import * as fs from "node:fs";

import * as diag from "../src/diag.ts";
import * as trace from "../src/trace.ts";
import * as traceRead from "../src/trace_read.ts";
import { join } from "../src/paths.ts";
import { scratch } from "./helpers/home.ts";
import { fixture } from "./helpers/trace_fixture.ts";

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

afterEach(() => trace.resetForTests());

async function written(home: string): Promise<trace.SpanRecord[]> {
  await trace.flush();
  return traceRead.read(join(home, "logs"));
}

test("stages nest under their job through awaits and timers, and waiting is told from working", async () => {
  const { dir, cleanup } = scratch("trace");
  try {
    trace.openFile(dir);
    const job = trace.job("export", "export", { id: "export-t1", key: "export:p1", subject: "p1", title: "Boyfriends" });
    await trace.within(job, async () => {
      await trace.wait("the export slot", () => sleep(30));
      await trace.step("plan", async () => {
        // A timer's callback is still under the stage.
        await new Promise<void>((resolve) => setTimeout(() => {
          trace.attrs({ chunks: 3 });
          resolve();
        }, 5));
      });
      const chunk = trace.current()!.tally("chunk");
      for (let n = 0; n < 3; n++) chunk.add(10, 2);
      // A stage marked waiting for part of its life.
      const upload = trace.current()!.child("upload");
      upload.waiting("the line");
      await sleep(20);
      upload.working();
      await sleep(5);
      upload.end();
    });
    job.end();
    const spans = await written(dir);
    const byName = (name: string) => spans.find((span) => span.name === name)!;
    const root = byName("export");
    expect(root.id).toBe("export-t1");
    expect(root.job).toBe("export-t1");
    expect(root.outcome).toBe("ok");
    expect(byName("plan").parent).toBe("export-t1");
    expect(byName("plan").attrs).toEqual({ chunks: 3 });
    const slot = byName("the export slot");
    expect(slot.wait).toBe(true);
    expect(slot.wait_ms).toBe(slot.ms);
    expect(byName("chunk")).toMatchObject({ n: 3, ms: 30, wait_ms: 6, max_ms: 10 });
    const upload = byName("upload");
    expect(upload.wait_ms).toBeGreaterThanOrEqual(15);
    expect(upload.wait_ms).toBeLessThan(upload.ms);
    // The job's wait is all of its stages' (by what), never more than its time.
    expect(root.waits?.["the export slot"]).toBeGreaterThanOrEqual(25);
    expect(root.waits?.["the line"]).toBeGreaterThanOrEqual(15);
    expect(root.waits?.chunk).toBe(6);
    expect(root.wait_ms).toBeLessThanOrEqual(root.ms);
    // Its line in the human log: id, outcome, what it waited on, where the time went.
    const line = diag.lines(20).find((one) => one.message.startsWith("export export-t1 (Boyfriends) done in"));
    expect(line?.message).toContain("most time:");
  } finally {
    cleanup();
  }
});

test("a failed stage and a cancelled job are said as such; a job inside another has it as its parent", async () => {
  const { dir, cleanup } = scratch("trace");
  try {
    trace.openFile(dir);
    const task = trace.job("task", "export task", { id: "task-abcde", attrs: { task: "uuid-1" } });
    let inner: trace.Span | null = null;
    await trace.within(task, async () => {
      await expect(trace.step("join", async () => {
        throw new Error("joined 33826 frames, not 33786");
      })).rejects.toThrow("33786");
      inner = trace.job("export", "export", { subject: "p2" });
      trace.within(inner, () => trace.step("sound", () => 1));
      inner.fail(new Error("cancelled"));
    });
    task.end("failed", "the export was cancelled");
    const spans = await written(dir);
    const join_ = spans.find((span) => span.name === "join")!;
    expect(join_.outcome).toBe("failed");
    expect(join_.reason).toBe("joined 33826 frames, not 33786");
    const exported = spans.find((span) => span.id === inner!.id)!;
    expect(exported.outcome).toBe("cancelled");
    expect(exported.parent).toBe("task-abcde");
    expect(exported.job).toBe(exported.id);
    expect(diag.lines(30).some((one) => one.level === "warn" && one.message.includes("task-abcde · join failed after"))).toBe(true);
    // The task's timeline holds the export it started, nested; the export's holds only itself.
    const line = traceRead.timeline(spans, "abcde")!;
    expect(line.job.id).toBe("task-abcde");
    expect(line.spans[0]!.name).toBe("export task");
    expect(line.spans.map((span) => span.name).sort()).toEqual(["export", "export task", "join", "sound"]);
    expect(traceRead.timeline(spans, "uuid-1")!.job.id).toBe("task-abcde");
    expect(traceRead.timeline(spans, inner!.id)!.spans.map((span) => span.name)).toEqual(["export", "sound"]);
    expect(traceRead.timeline(spans, "p2")!.job.id).toBe(inner!.id);
  } finally {
    cleanup();
  }
});

test("with no span open, step and wait just run; the engine's timings go only where one span claims them", async () => {
  const { dir, cleanup } = scratch("trace");
  const grace = trace.ENGINE_GRACE_MS.value;
  try {
    trace.ENGINE_GRACE_MS.value = 0;
    trace.openFile(dir);
    expect(trace.step("alone", () => 7)).toBe(7);
    expect(await trace.wait("nothing", async () => 8)).toBe(8);
    expect(trace.fromEngine("export", "export: join", 120, undefined, "nobody's")).toBe(false);
    const job = trace.job("export", "export", { subject: "p3" });
    // An export open on the project (a queued one) claims nothing: smooth playback's or a beneath render's chunks aren't its.
    expect(trace.fromEngine("export", "export: chunk", 30, undefined, "p3")).toBe(false);
    const render = job.child("render");
    const release = trace.engineInto("p3", render);
    expect(trace.fromEngine("export", "export: join", 120, undefined, "p3", { frames: 300 })).toBe(true);
    expect(trace.fromEngine("export", "export: video", 50, "p3: cancelled", "p3")).toBe(true);
    // A beneath render of the same project at once: the engine's timings can't be told apart, so they go to neither.
    const beneath = trace.job("render", "beneath", { subject: "p3", parent: null });
    const other = trace.engineInto("p3", beneath);
    expect(trace.fromEngine("export", "export: chunk", 40, undefined, "p3")).toBe(false);
    other();
    beneath.end();
    expect(trace.fromEngine("export", "export: chunk", 40, undefined, "p3")).toBe(true);
    release();
    render.end();
    expect(trace.find("export", "p3")).toBe(job);
    job.end();
    expect(trace.find("export", "p3")).toBeNull();
    const spans = await written(dir);
    expect(spans.map((span) => span.name).sort()).toEqual(["beneath", "chunk", "export", "join", "render", "video"]);
    expect(spans.find((span) => span.name === "join")).toMatchObject({ ms: 120, parent: render.id, attrs: { frames: 300 } });
    expect(spans.find((span) => span.name === "video")!.outcome).toBe("cancelled");
    expect(spans.find((span) => span.name === "chunk")!.parent).toBe(render.id);
  } finally {
    trace.ENGINE_GRACE_MS.value = grace;
    cleanup();
  }
});

test("the file is set aside past its size, and a cut-short line is skipped on reading", async () => {
  const { dir, cleanup } = scratch("trace");
  const was = { ...trace.rotation };
  try {
    trace.rotation.bytes = 600;
    trace.rotation.kept = 2;
    trace.openFile(dir);
    for (let n = 0; n < 12; n++) {
      trace.job("render", "render", { id: `render-${n}` }).end();
      await trace.flush();
    }
    const logs = join(dir, "logs");
    expect(fs.existsSync(join(logs, "timings.jsonl.1"))).toBe(true);
    expect(fs.existsSync(join(logs, "timings.jsonl.2"))).toBe(true);
    expect(fs.existsSync(join(logs, "timings.jsonl.3"))).toBe(false);
    fs.appendFileSync(join(logs, "timings.jsonl"), '{"id":"cut');
    const spans = await traceRead.read(logs);
    expect(spans.length).toBeGreaterThan(0);
    expect(spans.every((span) => span.id.startsWith("render-"))).toBe(true);
    expect(spans.some((span) => span.id === "render-11")).toBe(true);
  } finally {
    Object.assign(trace.rotation, was);
    cleanup();
  }
});

test("a job reads as a waterfall that fits the terminal, and stages as timings", () => {
  const spans = fixture();
  const line = traceRead.timeline(spans, "k2m9qa")!;
  const text = traceRead.timelineText(line, 80);
  for (const row of text.split("\n")) expect(row.length).toBeLessThanOrEqual(80);
  expect(text).toContain("export export-k2m9qa · Boyfriends (p1794436996566-38)");
  expect(text).toContain("done in 4 min 12 s · waited 1 min 01 s (24%)");
  expect(text).toMatch(/\+0\.0s\s+58\.0s\s+58\.0s\s+waiting for the export slot/u);
  expect(text).toMatch(/\+58\.0s\s+1\.2s\s+1\.2s\s+plan/u);
  // Six chunks: three shown, the rest one row.
  expect(text).toContain("chunk (3 more) ×3, worst 17.0s");
  expect(text).toContain("join  FAILED: joined 33826 frames, not 33786");
  // Each moment once, for the deepest stage then; the moments nothing under it ran are the export's own.
  expect(text).toContain("Where the time went: chunk 1 min 45 s (42%), export 1 min 04 s (25%),\n  waiting for the export slot 58.0 s (23%), render 15.0 s (6%), join 9.1 s (4%)");
  const { jobs, stages } = traceRead.stats(spans, { category: "export" });
  expect(jobs).toEqual([expect.objectContaining({ kind: "export", name: "export", count: 1, max_ms: 252_000, waits_on: "the export slot" })]);
  const chunk = stages.find((one) => one.name === "chunk")!;
  expect(chunk).toMatchObject({ count: 6, median_ms: 18_000, p90_ms: 20_000, max_ms: 20_000, total_ms: 105_000, wait_ms: 3000 });
  expect(stages.find((one) => one.name === "waiting for the export slot")!.wait_share).toBe(1);
  expect(traceRead.stats(spans, { name: "^jo" }).stages.map((one) => one.name)).toEqual(["join"]);
  expect(traceRead.stats(spans, { category: "turn" }).stages).toEqual([]);
  const said = traceRead.statsText(traceRead.stats(spans), 100);
  expect(said).toContain("export: 1 · typical 4 min 12 s · worst 4 min 12 s · 24% waiting (mostly on the export slot)");
  expect(said).toMatch(/6\s+18\.0s\s+20\.0s\s+20\.0s\s+1m45s\s+3%\s+export: chunk/u);
  for (const row of said.split("\n")) expect(row.length).toBeLessThanOrEqual(100);
});

test("where the time went adds up to the job's time: a long job nested in a short one counts only where they overlap", () => {
  const at = Date.UTC(2026, 11, 2, 10, 0, 0);
  const base = { kind: "task", wait_ms: 0, outcome: "ok" as const, subject: "p1" };
  const spans: trace.SpanRecord[] = [
    // A 10 s task that started a 100 s render job at 2 s (the task ended long before it), and a wait beside it.
    { ...base, id: "task-a", job: "task-a", parent: null, name: "export task", start: at, ms: 10_000 },
    { ...base, id: "w1", job: "task-a", parent: "task-a", name: "the edit lock", wait: true, start: at, ms: 3000, wait_ms: 3000 },
    { ...base, kind: "render", id: "render-b", job: "render-b", parent: "task-a", name: "effect render", start: at + 2000, ms: 100_000 },
    { ...base, kind: "render", id: "d1", job: "render-b", parent: "render-b", name: "draw", start: at + 4000, ms: 90_000 },
    // Two stages of the render at once: each moment is the latest begun's.
    { ...base, kind: "render", id: "e1", job: "render-b", parent: "d1", name: "encode", start: at + 5000, ms: 2000 },
    { ...base, kind: "render", id: "f1", job: "render-b", parent: "d1", name: "frames", start: at + 6000, ms: 1000 },
  ];
  const line = traceRead.timeline(spans, "task-a")!;
  expect(line.spans.map((span) => span.id).sort()).toEqual(["d1", "e1", "f1", "render-b", "task-a", "w1"]);
  const went = traceRead.where(line);
  // 0–2 s the lock; 2–4 s the render (as deep as the lock and begun later; from 3 s alone); 4–5 s draw; 5–6 s encode;
  // 6–7 s frames; 7–10 s draw. The render's 90 s past the task's end aren't the task's.
  expect(Object.fromEntries(went.map((one) => [one.name, one.ms]))).toEqual({ "waiting for the edit lock": 2000, "effect render": 2000, draw: 4000, encode: 1000, frames: 1000 });
  expect(went.reduce((sum, one) => sum + one.share, 0)).toBeCloseTo(1, 5);
  for (const one of went) expect(one.share).toBeLessThanOrEqual(1);
  // The render's own timeline is all of its 100 s.
  const render = traceRead.where(traceRead.timeline(spans, "render-b")!);
  expect(render.reduce((sum, one) => sum + one.ms, 0)).toBe(100_000);
  // Draw's 90 s less encode's and frames' second each (frames, begun later, has 6–7 s).
  expect(render[0]).toEqual({ name: "draw", ms: 88_000, share: 0.88 });
});

test("an engine timing placed under a job is kept for the table, not said again in the log; a failure still is", () => {
  const job = trace.job("export", "export", { subject: "p6" });
  const release = trace.engineInto("p6", job);
  try {
    diag.nativeLog({ timing: true, area: "export", name: "export: video placed", ms: 3000, subject: "p6" });
    diag.nativeLog({ timing: true, area: "export", name: "export: join placed", ms: 10, subject: "p6", failure: "p6: joined 3 frames, not 4" });
    diag.nativeLog({ timing: true, area: "export", name: "export: video alone", ms: 3000, subject: "p7" });
    const said = diag.lines(20).map((one) => one.message);
    expect(said.some((one) => one.startsWith("export: video placed took"))).toBe(false);
    expect(diag.timings().find((one) => one.name === "export: video placed")?.count).toBe(1);
    expect(said.some((one) => one.startsWith("export: join placed failed after"))).toBe(true);
    expect(said.some((one) => one.startsWith("export: video alone took 3.0 s"))).toBe(true);
  } finally {
    release();
    job.end();
  }
});

test("the server's readers give their thread a turn as they go and say the same as the CLI's", async () => {
  const spans = fixture();
  // Many more spans than a step, so each reader breathes.
  for (let n = 0; n < 9000; n++) spans.push({ id: `x${n}`, job: `render-${n}`, parent: null, kind: "render", name: "render", start: Date.UTC(2026, 11, 1) + n, ms: 5 + (n % 50), wait_ms: 0, outcome: "ok" });
  let breaths = 0;
  const breathe = async () => void breaths++;
  expect(await traceRead.statsAsync(spans, {}, breathe)).toEqual(traceRead.stats(spans));
  const line = (await traceRead.timelineAsync(spans, "k2m9qa", breathe))!;
  expect(line).toEqual(traceRead.timeline(spans, "k2m9qa")!);
  expect(await traceRead.whereAsync(line, breathe)).toEqual(traceRead.where(line));
  expect(breaths).toBeGreaterThanOrEqual(4);
  // A tally weighs its steps without an array of each: its median among single spans.
  const tallied = traceRead.stats([
    { id: "t", job: "j", parent: "j", kind: "export", name: "frame", start: 0, ms: 1000, wait_ms: 0, outcome: "ok", n: 100, max_ms: 30 },
    { id: "u", job: "j", parent: "j", kind: "export", name: "frame", start: 0, ms: 500, wait_ms: 0, outcome: "ok" },
  ]).stages[0]!;
  expect(tallied).toMatchObject({ count: 101, median_ms: 10, p90_ms: 10, max_ms: 500 });
});
