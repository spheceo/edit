import { expect, test } from "bun:test";

import { takeSlot } from "../src/agent_slots.ts";
import type { App } from "../src/app.ts";
import { whileWaiting } from "../src/turn_status.ts";

test("a turn waiting on renders lends its slot: one more turn may start, at most one lent per slot, never while memory is short (#48)", async () => {
  const running = ["p1"];
  const app = { agents: { runningProjects: () => running } } as unknown as App;
  // An 8 GB Air (one slot), p1's turn thinking: p2 waits.
  expect(takeSlot(app, "p2", 1, "ok")).toEqual({ why: "1 agent turn running here, the most this machine runs at once" });
  let release = () => {};
  const waiting = whileWaiting("p1", () => new Promise<void>((resolve) => (release = resolve)));
  // p1 waits on its renders: p2 may start, unless memory is short.
  expect(takeSlot(app, "p2", 1, "low")).toEqual({ why: "memory is short here" });
  const lent = takeSlot(app, "p2", 1, "ok");
  expect("release" in lent).toBe(true);
  // Taken, then running: a third waits, two being the most an 8 GB Mac runs, however many wait on renders.
  expect(takeSlot(app, "p3", 1, "ok")).toEqual({ why: "1 agent turn running here, the most this machine runs at once" });
  running.push("p2");
  (lent as { release(): void }).release();
  expect(takeSlot(app, "p3", 1, "ok")).toEqual({ why: "1 agent turn running here, the most this machine runs at once" });
  // Both waiting on renders: still two at most.
  await whileWaiting("p2", async () => {
    expect(takeSlot(app, "p3", 1, "ok")).toEqual({ why: "2 agent turns running here, 2 of them waiting on renders: the most this machine runs at once" });
  });
  // p1's renders done: it goes on beside p2; nothing new starts until one ends.
  release();
  await waiting;
  expect("why" in takeSlot(app, "p3", 1, "ok")).toBe(true);
  running.splice(0, 1);
  const next = takeSlot(app, "p3", 1, "ok");
  expect("why" in next).toBe(true);
  running.splice(0, 1);
  const free = takeSlot(app, "p3", 1, "ok");
  expect("release" in free).toBe(true);
  (free as { release(): void }).release();
});
