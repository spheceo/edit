import { afterEach, expect, test } from "bun:test";

import { Agents } from "../src/agent.ts";
import { agentCap, budgetOf, slotWhy, takeSlot } from "../src/agent_slots.ts";
import type { App } from "../src/app.ts";
import type * as claude from "../src/claude.ts";
import { room } from "../src/exports.ts";
import { diskWhy, resetDisk, roomForTask } from "../src/farm/disk.ts";
import { about, ordinal, placeLine, places, type QueueMachine, type QueueTask } from "../src/farm/queue.ts";
import { withPlaces } from "../src/farm/routes.ts";
import { turnArgs } from "../src/farm/run.ts";
import type { Backend } from "../src/farm/backend.ts";
import { writeAtomic } from "../src/files.ts";
import { fixtureHome } from "./helpers/home.ts";
import { clip, media } from "./helpers/model.ts";

const NOW = 1_800_000_000_000;
const MIN = 60_000;

function task(fields: Partial<QueueTask> & Pick<QueueTask, "shortId">): QueueTask {
  return { kind: "export", state: "placed", machine: "kenobi", progress: 0, createdAt: NOW, startedAt: null, endedAt: null, why: null, ...fields };
}

test("each task's place in its machine's line: running first, then the placed oldest first, with when it should start and end", () => {
  const tasks = [
    // Done lately: an export takes ~20 minutes here.
    task({ shortId: "done1", state: "done", startedAt: NOW - 60 * MIN, endedAt: NOW - 40 * MIN }),
    task({ shortId: "l6ihm", state: "running", progress: 0.5, startedAt: NOW - 10 * MIN, createdAt: NOW - 11 * MIN }),
    task({ shortId: "b2222", createdAt: NOW - 2 * MIN }),
    task({ shortId: "a1111", createdAt: NOW - 5 * MIN }),
    // An agent turn runs beside the renders.
    task({ shortId: "agent", kind: "agent", createdAt: NOW - 1 * MIN }),
    // Another machine's.
    task({ shortId: "other", machine: "m4", state: "running", progress: 0.01, startedAt: NOW - MIN }),
  ];
  const machines: QueueMachine[] = [{ name: "kenobi", status: "up", headroom: { heavy: false, small: true, why: "in use (idle 3 of 15 minutes)" } }];
  const placed = places(tasks, machines, NOW);
  expect(placed.get("l6ihm")).toEqual({ position: 1, machine: "kenobi", after: null, startsIn: 0, doneIn: 600, waits: null });
  expect(placed.get("a1111")).toEqual({ position: 2, machine: "kenobi", after: "l6ihm", startsIn: 600, doneIn: 1800, waits: "in use (idle 3 of 15 minutes)" });
  expect(placed.get("b2222")).toEqual({ position: 3, machine: "kenobi", after: "a1111", startsIn: 1800, doneIn: 3000, waits: "in use (idle 3 of 15 minutes)" });
  expect(placed.get("agent")).toMatchObject({ position: 1, after: null, waits: null });
  // Too early to tell how long it has left.
  expect(placed.get("other")).toEqual({ position: 1, machine: "m4", after: null, startsIn: 0, doneIn: null, waits: null });
  expect(placed.has("done1")).toBe(false);
  expect(placeLine({ state: "placed" }, placed.get("a1111")!)).toBe("2nd on kenobi, after l6ihm · starts ~10 min · done ~30 min · waits: in use (idle 3 of 15 minutes)");
  expect(placeLine({ state: "running" }, placed.get("l6ihm")!)).toBe("on kenobi · done ~10 min");
  expect([1, 2, 3, 4, 11, 12, 13, 21, 22, 101].map(ordinal)).toEqual(["1st", "2nd", "3rd", "4th", "11th", "12th", "13th", "21st", "22nd", "101st"]);
  expect([30, 90, 3600, 3900].map(about)).toEqual(["<1 min", "~2 min", "~1 h", "~1 h 5 min"]);
});

test("the farm's queue comes with each task's place, and without the machines it's the queue as it was", async () => {
  const tasks = [task({ shortId: "x1", createdAt: Date.now() })];
  const backend = (machines: () => Promise<unknown>) =>
    ({ query: async (name: string) => (name === "tasks" ? tasks : machines()) }) as unknown as Backend;
  const answered = (await withPlaces(backend(async () => [{ name: "kenobi", status: "down", headroom: null }]), {})) as { place?: string }[];
  expect(answered[0]!.place).toBe("1st on kenobi · waits: kenobi is down");
  expect(await withPlaces(backend(async () => Promise.reject(new Error("offline"))), {})).toEqual([{ ...tasks[0]!, place: "1st on kenobi", placed: { position: 1, machine: "kenobi", after: null, startsIn: 0, doneIn: null, waits: null } }]);
});

const free = room.free;
afterEach(() => {
  room.free = free;
  resetDisk();
});

test("an export short of disk here goes back to the queue with why, and this machine takes no new heavy work until that much is free", async () => {
  const { app, cleanup } = fixtureHome("farm-disk");
  const id = app.store.createAs("Long case", "bodycam", { width: 1920, height: 1080, fps: 30 }).project.id;
  // 47 minutes of 1080p.
  await app.store.update(id, "test", (project) => {
    project.media.push(media({ id: "m1", name: "cam.mp4", path: "/tmp/cam.mp4", kind: "video", duration: 47 * 60 }));
    project.clips.push(clip({ id: "c1", type: "video", track: project.tracks[0]!.id, start: 0, duration: 47 * 60 * 30, media: "m1", source_in: 0 }));
  });
  try {
    room.free = () => 2e9;
    const why = await roomForTask(app, app.store.get(id)!.project, false);
    expect(why).toMatch(/^the disk: this export needs about \d+ GB free, 2 GB is$/u);
    expect(diskWhy()).toBe(why);
    // Freed: heavy work goes again.
    room.free = () => 500e9;
    expect(diskWhy()).toBeNull();
    expect(await roomForTask(app, app.store.get(id)!.project, true)).toBeNull();
  } finally {
    cleanup();
  }
});

test("each task is decided by its own need: a small export that fits goes after a big one was refused, and only the smallest refused need holds new heavy work", async () => {
  const { app, cleanup } = fixtureHome("farm-disk-each");
  const made = async (name: string, minutes: number) => {
    const id = app.store.createAs(name, "bodycam", { width: 1920, height: 1080, fps: 30 }).project.id;
    await app.store.update(id, "test", (project) => {
      project.media.push(media({ id: "m1", name: "cam.mp4", path: "/tmp/cam.mp4", kind: "video", duration: minutes * 60 }));
      project.clips.push(clip({ id: "c1", type: "video", track: project.tracks[0]!.id, start: 0, duration: minutes * 60 * 30, media: "m1", source_in: 0 }));
    });
    return app.store.get(id)!.project;
  };
  try {
    const long = await made("Long case", 47);
    const middle = await made("Middle case", 20);
    const short = await made("Short case", 2);
    room.free = () => 2e9;
    const big = await roomForTask(app, long, false);
    expect(big).not.toBeNull();
    // The 2-minute export fits in 2 GB: it goes, whatever the long one needed.
    expect(await roomForTask(app, short, false)).toBeNull();
    // A smaller refusal is the one held to; a bigger one after it doesn't raise the bar.
    const mid = await roomForTask(app, middle, false);
    expect(mid).not.toBeNull();
    expect(diskWhy()).toBe(mid);
    expect(await roomForTask(app, long, false)).toBe(big);
    expect(diskWhy()).toBe(mid);
  } finally {
    cleanup();
  }
});

test("a review link's room is counted with its share's own settings, not the export defaults", async () => {
  const { app, home, cleanup } = fixtureHome("farm-disk-review");
  const id = app.store.createAs("Long case", "bodycam", { width: 1920, height: 1080, fps: 30 }).project.id;
  await app.store.update(id, "test", (project) => {
    project.media.push(media({ id: "m1", name: "cam.mp4", path: "/tmp/cam.mp4", kind: "video", duration: 47 * 60 }));
    project.clips.push(clip({ id: "c1", type: "video", track: project.tracks[0]!.id, start: 0, duration: 47 * 60 * 30, media: "m1", source_in: 0 }));
  });
  try {
    room.free = () => 3e9;
    // At the defaults, 47 minutes of 1080p at high quality with its review copy doesn't fit in 3 GB.
    expect(await roomForTask(app, app.store.get(id)!.project, false)).not.toBeNull();
    resetDisk();
    // Its last Share asked for a 50 MB file: the review link fits.
    writeAtomic(`${home}/reviews.json`, JSON.stringify({ shared: {}, notes: {}, shareOptions: { [id]: { target_mb: 50 } } }));
    expect(await roomForTask(app, app.store.get(id)!.project, true)).toBeNull();
  } finally {
    cleanup();
  }
});

test("agent turns: one for every 8 GB of memory (at most 4), none new while memory is short", () => {
  expect(agentCap(8 * 1024 ** 3)).toBe(1);
  expect(agentCap(16e9)).toBe(2);
  expect(agentCap(32 * 1024 ** 3)).toBe(4);
  expect(agentCap(128e9)).toBe(4);
  expect(agentCap(4e9)).toBe(1);
  expect(slotWhy([], 1, "ok")).toBeNull();
  expect(slotWhy(["p1"], 1, "ok")).toBe("1 agent turn running here, the most this machine runs at once");
  expect(slotWhy(["p1"], 2, "low")).toBe("memory is short here");
  expect(turnArgs({ instruction: "x", model: "opus", budget: 20 })).toEqual({ model: "opus", budget: 20 });
  expect(turnArgs({ model: "rm -rf /", budget: -1 })).toEqual({});
});

test("a slot is taken as it's found free: two starters in one tick never both get the last one, and a slot let go is free again", () => {
  const running: string[] = ["p1"];
  const app = { agents: { runningProjects: () => running } } as unknown as App;
  // A cap of 2, one turn running: the farm's task takes the last slot; a first message in the same tick waits.
  const farm = takeSlot(app, "p2", 2, "ok");
  expect("release" in farm).toBe(true);
  expect(takeSlot(app, "p3", 2, "ok")).toEqual({ why: "2 agent turns running here, the most this machine runs at once" });
  // The farm's turn started: it shows as running, and its slot is let go without freeing one.
  running.push("p2");
  (farm as { release(): void }).release();
  expect("why" in takeSlot(app, "p3", 2, "ok")).toBe(true);
  // Its start failed instead: the slot is free again.
  running.pop();
  const again = takeSlot(app, "p3", 2, "ok");
  expect("why" in again).toBe(false);
  (again as { release(): void }).release();
  // A project's own turn running: its message waits for that, not for a slot.
  running.push("p2");
  expect("release" in takeSlot(app, "p1", 1, "ok")).toBe(true);
});

test("edit do --budget stops that turn at its dollars, and the turn after it has the usual limits", async () => {
  const home = fixtureHome("agent-budget");
  try {
    const project = home.store.create("Budget", { width: 1920, height: 1080, fps: 30 }).project.id;
    const agents = new Agents(home.store, home.home, 7700);
    const asked: claude.Options[] = [];
    const prompts: string[] = [];
    agents.findClaude = async () => "/test/claude";
    agents.listClaudeModels = async () => [];
    // A turn that ends as soon as it starts; the capped one at $5 hard-stops on its budget.
    agents.claudeQuery = async (params) => {
      asked.push(params.options);
      prompts.push(String(params.prompt));
      const capped = params.options.maxBudgetUsd === 5;
      async function* messages() {
        yield { type: "system", subtype: "init", session_id: "s1" };
        yield capped ? { type: "result", subtype: "error_max_budget_usd", is_error: true, errors: ["Reached maximum budget"], usage: {} } : { type: "result", subtype: "success", is_error: false, usage: {} };
      }
      return Object.assign(messages(), { interrupt: async () => undefined, close: () => {} }) as unknown as claude.Query;
    };
    const app = { agents } as unknown as App;
    await agents.message(project, "Tighten the intro", null, null, "", [], null, null, 7.5);
    for (let i = 0; i < 50 && agents.turn(project).running; i++) await Bun.sleep(10);
    await agents.send(project, "Now the outro", null, null);
    expect(asked[0]!.maxBudgetUsd).toBe(7.5);
    expect(prompts[0]).toContain("This turn may spend at most $7.5");
    expect(prompts[0]).toContain('"Left undone"');
    expect(asked[1]!.maxBudgetUsd).toBeUndefined();
    expect(budgetOf(app, project)).toBeUndefined();
    await agents.message(project, "Apply the review notes", null, null, "", [], null, null, 5);
    for (let i = 0; i < 50 && agents.turn(project).running; i++) await Bun.sleep(10);
    const last = agents.withChat(project).entries.at(-1);
    expect(last?.kind).toBe("error");
    expect(last?.text).toContain("Reached maximum budget before the turn finished");
    expect(last?.text).toContain("Left undone:");
  } finally {
    home.cleanup();
  }
});
