import { afterEach, expect, test } from "bun:test";

import * as thread from "../src/thread.ts";
import * as wake from "../src/wake.ts";

afterEach(() => {
  wake.stopForTests();
  thread.resetForTests();
});

/** The thread kept for `ms` by work (a loop that never lets go). */
function keep(ms: number): void {
  const until = performance.now() + ms;
  let x = 0;
  while (performance.now() < until) x += Math.sqrt(x + 1);
}

test("a loop of awaits on what's already settled never lets anything else run, and a breather does", async () => {
  const beats = (work: () => Promise<void>) =>
    new Promise<number>((resolve) => {
      let most = 0;
      let last = performance.now();
      const beat = setInterval(() => {
        const now = performance.now();
        most = Math.max(most, now - last - 5);
        last = now;
      }, 5);
      void work().then(() => {
        clearInterval(beat);
        // The stretch still running as the work ended counts too (with no turn at all, the beat never fired).
        resolve(Math.max(most, performance.now() - last - 5));
      });
    });
  const step = async () => keep(2);
  // 150 steps of 2 ms, each awaited: one unbroken 300 ms for everything else in Edit.
  const without = await beats(async () => {
    for (let i = 0; i < 150; i++) await step();
  });
  expect(without).toBeGreaterThan(200);
  const with_ = await beats(async () => {
    const breathe = thread.breather();
    for (let i = 0; i < 150; i++) {
      await step();
      await breathe();
    }
  });
  // Far under the 300 ms the loop without one keeps; with room for a slow runner (CI's Mac).
  expect(with_).toBeLessThan(150);
});

test("a hold of the thread is said with what last started on it and kept for the report; a quiet gap isn't one", async () => {
  expect(thread.report()).toBeNull();
  thread.note("Script mode's cloud round");
  const hold = thread.held(4200, 4100);
  expect(hold.during).toBe("Script mode's cloud round");
  expect(thread.recentHolds().length).toBe(1);
  expect(thread.report()).toContain("answered nothing 1 time in the last hour");
  expect(thread.report()).toContain("last started: Script mode's cloud round");
});

test("the beat hands a busy gap to the thread's holds, and a sleep to the wake's listeners", async () => {
  wake.GAP_MS.value = 10_000;
  let woke = 0;
  wake.onWake(() => woke++);
  await Bun.sleep(1100);
  thread.note("a test's long loop");
  keep(3300);
  await Bun.sleep(1200);
  expect(woke).toBe(0);
  const holds = thread.recentHolds();
  expect(holds.length).toBe(1);
  expect(holds[0]!.ms).toBeGreaterThan(2000);
  expect(holds[0]!.during).toBe("a test's long loop");
}, 15_000);

/** A sample of the thread in `names` (innermost first), at `at` seconds, as JSC's sampler gives it. */
const trace = (at: number, ...names: string[]) => ({
  timestamp: at,
  frames: names.map((name, index) => ({ name, sourceURL: index === 0 ? undefined : `/x/apps/server/src/${name}.ts`, line: 10 + index })),
});

test("a hold's samples say what its JavaScript was in, most first, and how much of the hold it was", () => {
  const traces = [...Array.from({ length: 60 }, (_, i) => trace(i / 1000, "parse", "listedIn", "list")), ...Array.from({ length: 20 }, (_, i) => trace(0.06 + i / 1000, "", "pushOne"))];
  const ran = thread.sampled(traces, 1);
  expect(ran.jsMs).toBe(80);
  expect(ran.top).toEqual([
    { where: "parse ← listedIn (listedIn.ts:11) ← list (list.ts:12)", ms: 60 },
    { where: "pushOne (pushOne.ts:11)", ms: 20 },
  ]);
});

test("the beat hands the hold its own samples, and the hold names them (#26: holds named whatever page asked last)", async () => {
  const restore = { ...thread.sampler };
  let taken: ReturnType<typeof trace>[] = [];
  thread.sampler.start = () => {};
  thread.sampler.take = () => {
    const out = { interval: 0.001, traces: taken };
    taken = [];
    return out;
  };
  try {
    thread.sampleHolds();
    wake.GAP_MS.value = 10_000;
    wake.onWake(() => {});
    await Bun.sleep(1100);
    thread.note("GET /api/health");
    const began = performance.now() / 1000;
    keep(3300);
    // What JSC would have sampled meanwhile: 3 s in one function.
    taken = [...Array.from({ length: 3000 }, (_, i) => trace(began + i / 1000, "parse", "listedIn"))];
    await Bun.sleep(1200);
    const holds = thread.recentHolds();
    expect(holds.length).toBe(1);
    expect(holds[0]!.during).toBe("GET /api/health");
    expect(holds[0]!.ran?.top[0]?.where).toBe("parse ← listedIn (listedIn.ts:11)");
    expect(holds[0]!.ran?.jsMs).toBe(3000);
    expect(thread.report()).toContain("mostly in parse ← listedIn (listedIn.ts:11)");
  } finally {
    Object.assign(thread.sampler, restore);
  }
}, 15_000);
