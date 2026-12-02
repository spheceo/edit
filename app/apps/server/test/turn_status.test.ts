import { afterEach, expect, test } from "bun:test";

import { takeSlot } from "../src/agent_slots.ts";
import type { App } from "../src/app.ts";
import { places, type QueueTask } from "../src/farm/queue.ts";
import { backendFor } from "../src/farm/routes.ts";
import { agentStep, lastLine, turnStatus, waitsNow, whileWaiting, workingLine } from "../src/turn_status.ts";
import * as waits from "../src/waits.ts";

const MIN = 60_000;
const savedBackend = backendFor.make;

afterEach(() => {
  backendFor.make = savedBackend;
  waits.resetForTests();
});

/** An app whose agent has `running` turns, each begun `since` and saying `said` so far. */
function appWith(running: string[], since: number, said: string[] = []) {
  const entries = [{ kind: "user", text: "Polish it", at: since }, ...said.flatMap((text) => [{ kind: "assistant", text, at: since }, { kind: "tool", tool: "render_frame", text: "", at: since }])];
  return { store: { home: "/nonexistent" }, agents: { runningProjects: () => running, turn: (project: string) => ({ running: running.includes(project), entries: running.includes(project) ? entries : [] }) } } as unknown as App;
}

test("a running turn says how long it has run, whether it waits on renders, and the agent's latest words: never a fraction or a time left (#44)", async () => {
  const now = Date.now();
  const app = appWith(["p1"], now - 34 * MIN, ["Hearing screen is built.", "Now the music:\nfirst the intro bed, then the outro."]);
  const turn = turnStatus(app, "p1");
  expect(turn).toEqual({ running: true, since: now - 34 * MIN, last: "Now the music:", waiting: false });
  expect(workingLine(turn, now)).toBe("working · 34 min so far · last: “Now the music:”");
  expect(workingLine({ since: now - 65 * MIN, last: null, waiting: false }, now)).toBe("working · 1 h 5 min so far");
  expect(workingLine({ since: now - 10_000, last: null, waiting: false }, now)).toBe("working · <1 min so far");
  // While a tool waits on renders, it says so (and the slot is lent: below).
  let inside = "";
  await whileWaiting("p1", async () => {
    inside = workingLine(turnStatus(app, "p1"), now);
  });
  expect(inside).toBe("working · 34 min so far · waiting on renders · last: “Now the music:”");
  expect(waitsNow("p1")).toBe(false);
  // No turn: nothing running.
  expect(turnStatus(app, "p2")).toEqual({ running: false, since: null, last: null, waiting: false });
  // Long words cut to a line, markdown left out.
  expect(lastLine(`**${"word ".repeat(40)}**`)).toHaveLength(90);
  // edit wait agent says the same line (no farm here: the test's own, with no tasks).
  backendFor.make = () => ({ query: () => Promise.reject(new Error("no farm")), mutation: () => Promise.reject(new Error("no farm")), watch: () => () => {} });
  waits.farmForTests([]);
  expect(await waits.check(app, { what: "agent", project: "p1", since: now })).toMatchObject({ state: "pending", line: "the agent is working · 34 min so far · last: “Now the music:”" });
});

test("an agent task reads its machine's line; one from a build before #44 (a fixed 10%, 'the agent is working') reads how long it's run", () => {
  const now = Date.now();
  expect(agentStep({ step: "working · 3 min so far · last: “Cut the intro.”", startedAt: now - 9 * MIN }, now)).toBe("working · 3 min so far · last: “Cut the intro.”");
  expect(agentStep({ step: "the agent is working", startedAt: now - 9 * MIN }, now)).toBe("working · 9 min so far");
  expect(agentStep({ step: "waiting for an agent slot: 1 agent turn running here, the most this machine runs at once", startedAt: now - 2 * MIN }, now)).toStartWith("waiting for an agent slot");
  // edit tasks guesses no end for a running turn, whatever fraction an older build sends.
  const turn: QueueTask = { shortId: "ukvo6", kind: "agent", state: "running", machine: "kenobi", progress: 0.1, createdAt: now - 20 * MIN, startedAt: now - 20 * MIN, endedAt: null, why: null };
  expect(places([turn], [], now).get("ukvo6")).toMatchObject({ startsIn: 0, doneIn: null });
});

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
