import { expect, test } from "bun:test";

import { Turns, type Asking, type Turn } from "../src/render_turns.ts";

class Dropped extends Error {}

function setup(slice = 30_000, age = 300_000) {
  let now = 0;
  const hooks = { sliceMs: slice, ageMs: age, now: () => now };
  const turns = new Turns(hooks, () => new Dropped());
  return { turns, tick: (ms: number) => (now += ms) };
}

function asking(project: string, over: Partial<{ urgent: boolean; stale: boolean; active: boolean }> = {}): Asking & { set: (what: { urgent?: boolean; stale?: boolean; active?: boolean }) => void } {
  const state = { urgent: false, stale: false, active: false, ...over };
  return { project, urgent: () => state.urgent, stale: () => state.stale, active: () => state.active, set: (what) => Object.assign(state, what) };
}

/** The turn a take answers, once it does (null while it waits). */
function track(promise: Promise<Turn>) {
  const seen = { turn: null as Turn | null, error: null as unknown };
  promise.then(
    (turn) => (seen.turn = turn),
    (error: unknown) => (seen.error = error),
  );
  return seen;
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

test("one render holds the slot; another project's render nobody waits on gets it once the holder has had its slice, at the holder's next chunk", async () => {
  const { turns, tick } = setup();
  const a = track(turns.take(asking("A")));
  await settle();
  expect(a.turn).not.toBeNull();
  expect(a.turn!.shouldYield()).toBe(false);
  const b = track(turns.take(asking("B")));
  await settle();
  expect(b.turn).toBeNull();
  tick(10_000);
  expect(a.turn!.shouldYield()).toBe(false);
  tick(20_000);
  expect(a.turn!.shouldYield()).toBe(true);
  // A gives way and asks again: B goes, then A once B is done (round robin), and B waited 30 s.
  a.turn!.release();
  const again = track(turns.take(asking("A")));
  await settle();
  expect(b.turn).not.toBeNull();
  expect(b.turn!.waited).toBe(30_000);
  expect(again.turn).toBeNull();
  b.turn!.release();
  await settle();
  expect(again.turn).not.toBeNull();
});

test("a render someone waits on gets the slot at the next chunk of one nobody waits on, its own project's too (a short export behind the same video's long graphic, Nov 23)", async () => {
  const { turns } = setup();
  const a = track(turns.take(asking("A")));
  await settle();
  const same = asking("A");
  const next = track(turns.take(same));
  expect(a.turn!.shouldYield()).toBe(false);
  same.set({ urgent: true });
  expect(a.turn!.shouldYield()).toBe(true);
  a.turn!.release();
  await settle();
  expect(next.turn).not.toBeNull();
});

test("a render someone waits on gets the slot at the next chunk of another project's that nobody waits on; the same project's never takes it from one that's waited on too", async () => {
  const { turns, tick } = setup();
  const a = track(turns.take(asking("A", { urgent: true })));
  await settle();
  const same = track(turns.take(asking("A", { urgent: true })));
  tick(1_000);
  expect(a.turn!.shouldYield()).toBe(false);
  const b = asking("B");
  track(turns.take(b));
  expect(a.turn!.shouldYield()).toBe(false);
  b.set({ urgent: true });
  // Of the same standing: at the end of its slice.
  expect(a.turn!.shouldYield()).toBe(false);
  tick(30_000);
  expect(a.turn!.shouldYield()).toBe(true);
  expect(same.turn).toBeNull();
});

test("a render waited on holds the slot against renders nobody waits on, until one of them has waited long enough to count as waited on", async () => {
  const { turns, tick } = setup(30_000, 300_000);
  const a = track(turns.take(asking("A", { urgent: true })));
  await settle();
  track(turns.take(asking("B")));
  tick(60_000);
  expect(a.turn!.shouldYield()).toBe(false);
  tick(240_000);
  // B has waited 5 minutes: older, but an export waits on A (Nov 27: old isn't waited on).
  expect(a.turn!.shouldYield()).toBe(false);
  tick(1_500_000);
  // 30 minutes: as good as waited on, and A has had its slice.
  expect(a.turn!.shouldYield()).toBe(true);
});

test("a render waited on goes before renders that are only old", async () => {
  const { turns, tick } = setup(30_000, 300_000);
  const held = track(turns.take(asking("H")));
  await settle();
  const old = track(turns.take(asking("OLD")));
  tick(400_000);
  const wanted = track(turns.take(asking("WANTED", { urgent: true })));
  held.turn!.release();
  await settle();
  expect(wanted.turn).not.toBeNull();
  expect(old.turn).toBeNull();
});

test("among projects of the same standing, the one served longest ago goes next (round robin), then the one asking first", async () => {
  const { turns, tick } = setup();
  const a1 = track(turns.take(asking("A")));
  await settle();
  const a2 = track(turns.take(asking("A")));
  tick(1);
  const b1 = track(turns.take(asking("B")));
  tick(1);
  const c1 = track(turns.take(asking("C")));
  a1.turn!.release();
  await settle();
  // A was just served: B (asked before C) goes.
  expect(b1.turn).not.toBeNull();
  b1.turn!.release();
  await settle();
  expect(c1.turn).not.toBeNull();
  expect(a2.turn).toBeNull();
  c1.turn!.release();
  await settle();
  expect(a2.turn).not.toBeNull();
});

test("a render whose code changed while it waited is dropped before it's given the slot, and doesn't make the holder give way", async () => {
  const { turns, tick } = setup(0);
  const a = track(turns.take(asking("A")));
  await settle();
  const b = asking("B");
  const seen = track(turns.take(b));
  b.set({ stale: true });
  tick(1);
  expect(a.turn!.shouldYield()).toBe(false);
  await settle();
  expect(seen.error).toBeInstanceOf(Dropped);
  const c = asking("C");
  const later = track(turns.take(c));
  c.set({ stale: true });
  a.turn!.release();
  await settle();
  expect(later.error).toBeInstanceOf(Dropped);
  expect(turns.waiting()).toBe(0);
});

test("a render of the project someone is working on goes ahead of idle projects' renders, an idle one drawing giving way at its next chunk; one waited on still goes first (Dec 1, #31: case-papers waited 25 minutes behind another project's render)", async () => {
  const { turns, tick } = setup(30_000, 300_000);
  const idle = track(turns.take(asking("IDLE")));
  await settle();
  const worked = asking("WORKED");
  const mine = track(turns.take(worked));
  tick(1_000);
  expect(idle.turn!.shouldYield()).toBe(false);
  // Its edit open, or the agent on it: the idle one gives way at once, without waiting out its slice.
  worked.set({ active: true });
  expect(idle.turn!.shouldYield()).toBe(true);
  // And it goes before one that's only old.
  const older = track(turns.take(asking("OLDER")));
  tick(400_000);
  idle.turn!.release();
  await settle();
  expect(mine.turn).not.toBeNull();
  expect(older.turn).toBeNull();
  expect(mine.turn!.shouldYield()).toBe(false);
  // An export waiting on an idle project's graphic still goes first.
  const wanted = asking("EXPORT");
  track(turns.take(wanted));
  expect(mine.turn!.shouldYield()).toBe(false);
  wanted.set({ urgent: true });
  expect(mine.turn!.shouldYield()).toBe(true);
});

test("renders that have all waited long enough to count as waited on take turns by the slice, not at every chunk (Dec 1, kenobi: three edits' renders swapped every 60 frames, each turn spending 15 to 25 s loading its pages)", async () => {
  const { turns, tick } = setup(30_000, 300_000);
  const holder = track(turns.take(asking("H")));
  await settle();
  const a = track(turns.take(asking("A")));
  const b = track(turns.take(asking("B")));
  // Both wait past six ages: each counts as waited on.
  tick(300_000 * 6);
  holder.turn!.release();
  await settle();
  expect(a.turn).not.toBeNull();
  expect(b.turn).toBeNull();
  // B waited as long: A keeps the slot for its slice, then gives way.
  tick(10_000);
  expect(a.turn!.shouldYield()).toBe(false);
  tick(20_000);
  expect(a.turn!.shouldYield()).toBe(true);
});

test("a software-drawn render takes the second slot beside a GPU render; a GPU render still waits for the one GPU slot", async () => {
  let now = 0;
  const turns = new Turns({ sliceMs: 30_000, ageMs: 300_000, softwareSlots: 1, now: () => now }, () => new Dropped());
  const gpu = track(turns.take({ ...asking("GPU"), software: false }));
  await settle();
  expect(gpu.turn).not.toBeNull();
  const cpu = track(turns.take({ ...asking("CPU"), software: true }));
  await settle();
  expect(cpu.turn).not.toBeNull();
  const anotherGpu = track(turns.take({ ...asking("GPU2"), software: false }));
  const anotherCpu = track(turns.take({ ...asking("CPU2"), software: true }));
  await settle();
  expect(anotherGpu.turn).toBeNull();
  expect(anotherCpu.turn).toBeNull();
  cpu.turn!.release();
  await settle();
  expect(anotherCpu.turn).not.toBeNull();
  expect(anotherGpu.turn).toBeNull();
  gpu.turn!.release();
  await settle();
  expect(anotherGpu.turn).not.toBeNull();
});
