// The machine-wide heavy-work scheduler (#115, #118, #123): one clean at a
// time, cleans preferring the project already in work, background renders
// held while memory-short agent turns wait, and waiting lines that name the
// work they are behind with the ETA that work measures.

import { afterEach, expect, test } from "bun:test";

import { Turns, type Asking, type Turn } from "../src/render_turns.ts";
import * as scheduler from "../src/scheduler.ts";
import * as projectPause from "../src/project_pause.ts";
import { whileWaiting } from "../src/turn_status.ts";
import { boundedCleanWorkers, encoderRoom } from "../src/gpu_budget.ts";

afterEach(() => {
  scheduler.resetScheduler();
});

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
const noAgents = () => [] as readonly string[];

function clean(id: string, project: string) {
  return scheduler.takeCleanTurn({ id, home: null, project, label: `cleaning ${project}`, agentsRunning: noAgents });
}

test("one footage clean holds the machine's clean turn; the next project starts as it ends", async () => {
  scheduler.resetScheduler({ budget: () => 3 });
  const first = clean("one", "p1");
  const firstLease = await first;
  let secondLease: scheduler.CleanLease | null = null;
  void clean("two", "p2").then((lease) => (secondLease = lease));
  await settle();
  expect(secondLease).toBeNull();
  expect(scheduler.cleanQueue().waiting.map((one) => one.project)).toEqual(["p2"]);
  firstLease.release();
  await settle();
  expect(secondLease).not.toBeNull();
  expect(scheduler.cleanQueue().running).toBe("p2");
  secondLease!.release();
});

test("queued cleans prefer the project already holding heavy work, then the oldest (finish one active project rather than thrash four)", async () => {
  scheduler.resetScheduler({ budget: () => 3 });
  const first = await clean("first", "p0");
  const idle = clean("idle", "p2").catch(() => null);
  const activeProject = clean("active", "p1").catch(() => null);
  await settle();
  expect(scheduler.cleanQueue().waiting.map((one) => one.project)).toEqual(["p2", "p1"]);
  // p1 is already the active project (its render holds the machine): its clean goes before p2's older idle ask.
  scheduler.noteHeavy({ id: "render:p1", kind: "render", project: "p1", label: "rendering p1", since_ms: 1 });
  first.release();
  await settle();
  expect(scheduler.cleanQueue().running).toBe("p1");
  scheduler.clearHeavy("render:p1");
  scheduler.cleanQueue();
  // Let p1 end: p2, the only one left, goes next.
  const held = scheduler.cleanQueue().running;
  expect(held).toBe("p1");
  // Reaching through the queue by hand isn't part of the API; the lease p1 received is the one resolved below.
  const lease = await activeProject;
  expect(lease).not.toBeNull();
  (lease as scheduler.CleanLease).release();
  await settle();
  expect(scheduler.cleanQueue().running).toBe("p2");
  const last = await idle;
  (last as scheduler.CleanLease).release();
});

test("memory-short agent turns hold background renders back, name the heavy work behind them and its ETA; urgent renders still go", () => {
  scheduler.resetScheduler({ budget: () => 3 });
  scheduler.noteHeavy({ id: "render:p1", kind: "render", project: "p1", label: "rendering Case's lower third", since_ms: 1, eta_s: 137 });
  scheduler.noteAgentMemoryWait("p2");
  const held = scheduler.holdRender(null, [], false);
  expect(held).toContain("memory is short here");
  expect(held).toContain("an agent turn waits");
  expect(held).toContain("rendering Case's lower third");
  expect(held).toContain("about 2 min left");
  expect(scheduler.holdRender(null, [], true)).toBeNull();
  scheduler.clearAgentMemoryWait("p2");
  expect(scheduler.holdRender(null, [], false)).toBeNull();
});

test("the machine-wide budget counts cleans, renders and agent turns together and says what fills it", () => {
  scheduler.resetScheduler({ budget: () => 2 });
  scheduler.noteHeavy({ id: "render:p1", kind: "render", project: "p1", label: "rendering p1", since_ms: 1 });
  const why = scheduler.holdRender(null, ["p2"], false);
  expect(why).toContain("heavy-work budget is full (2 of 2");
  expect(why).toContain("rendering p1");
  expect(why).toContain("agent turn on p2");
  expect(why).toContain("starts as one ends");
});

test("a render held back by the scheduler gives way at a chunk end and cannot retake the slot until the hold ends", async () => {
  let now = 0;
  let held: string | null = null;
  const turns = new Turns({ sliceMs: 30_000, ageMs: 300_000, now: () => now }, () => new Error("dropped"));
  const asking: Asking = { project: "A", urgent: () => false, stale: () => false, heldBack: () => held };
  const seen = { turn: null as Turn | null };
  void turns.take(asking).then((turn) => (seen.turn = turn));
  await settle();
  expect(seen.turn).not.toBeNull();
  expect(seen.turn!.shouldYield()).toBe(false);
  held = "memory is short here and an agent turn waits for it";
  expect(seen.turn!.shouldYield()).toBe(true);
  seen.turn!.release();
  const again = { turn: null as Turn | null };
  void turns.take(asking).then((turn) => (again.turn = turn));
  await settle();
  expect(again.turn).toBeNull();
  held = null;
  turns.poke();
  await settle();
  expect(again.turn).not.toBeNull();
  again.turn!.release();
});

test("a turn waiting on its own project's render holds no heavy-work slot, so the one-slot deadlock completes (#142)", async () => {
  scheduler.resetScheduler({ budget: () => 1 });
  expect(scheduler.holdRender(null, ["p1"], false, undefined, "p1")).toContain("heavy-work budget is full (1 of 1");
  let inside = false;
  await whileWaiting("p1", async () => {
    inside = true;
    expect(scheduler.heavySnapshot(null, ["p1"]).used).toBe(0);
    expect(scheduler.holdRender(null, ["p1"], false, undefined, "p1")).toBeNull();
  }, "render");
  expect(inside).toBe(true);
  expect(scheduler.heavySnapshot(null, ["p1"]).used).toBe(1);
  expect(scheduler.holdRender(null, ["p1"], false, undefined, "p1")).toContain("heavy-work budget is full (1 of 1");
});

test("the heavy-work budget is small on a laptop and capped on a workstation, memory deciding first", () => {
  expect(scheduler.heavyBudget(8, 8 * 2 ** 30)).toBe(1);
  expect(scheduler.heavyBudget(16, 16 * 2 ** 30)).toBe(2);
  expect(scheduler.heavyBudget(32, 32 * 2 ** 30)).toBe(3);
  expect(scheduler.heavyBudget(64, 64 * 2 ** 30)).toBe(4);
  expect(scheduler.heavyBudget(32, 8 * 2 ** 30)).toBe(1);
});


test("the shared encoder budget bounds a clean's workers by slots effects and exports hold", () => {
  const linuxNvenc = { platform: "linux", nvidia: true, nvenc: true, cap: 6 };
  expect(encoderRoom({ ...linuxNvenc, held: 0 })).toBe(6);
  expect(encoderRoom({ ...linuxNvenc, held: 5 })).toBe(1);
  expect(encoderRoom({ ...linuxNvenc, held: 8 })).toBe(0);
  expect(encoderRoom({ platform: "darwin", nvidia: false, nvenc: null, held: 0, cap: 6 })).toBe(Number.POSITIVE_INFINITY);
  expect(boundedCleanWorkers(0, 4)).toBe(4);
  expect(boundedCleanWorkers(8, 2)).toBe(2);
  // None free never means another unbounded worker: one tries, and the engine takes libx264 if it cannot claim it.
  expect(boundedCleanWorkers(8, 0)).toBe(1);
});

test("a paused project's render and clean wait for resume rather than starting", () => {
  scheduler.resetScheduler({ budget: () => 3 });
  projectPause.hold("p1");
  try {
    expect(scheduler.holdRender(null, [], false, undefined, "p1")).toContain("paused");
  } finally {
    projectPause.reset();
    scheduler.resetScheduler();
  }
});

test("a paused project's queued clean never holds another project's behind it, and goes once resumed", async () => {
  scheduler.resetScheduler({ budget: () => 3 });
  try {
    const first = await clean("one", "p0");
    projectPause.hold("p1");
    let paused: scheduler.CleanLease | null = null;
    let other: scheduler.CleanLease | null = null;
    void clean("paused", "p1").then((lease) => (paused = lease));
    void clean("other", "p2").then((lease) => (other = lease));
    first.release();
    await settle();
    expect(paused).toBeNull();
    expect(other).not.toBeNull();
    other!.release();
    projectPause.release("p1");
    await settle();
    expect(paused).not.toBeNull();
    paused!.release();
  } finally {
    projectPause.reset();
    scheduler.resetScheduler();
  }
});
