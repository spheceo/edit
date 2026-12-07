// The farm on Edit's side (farm/): whether an export splits, the worker's
// claim → run → renew → finish, a cancel or a move stopping it at once, the
// person coming back giving it back to the queue, a kicked machine stopping,
// what a task is sent with (every one runs here unless --on or --anywhere asks
// for the farm, and a dev Edit's projects and one only here never go: farm/here.ts), `edit on`'s request, and the CLI's words. Convex's side is
// tested in the accounts repo (test/farm.test.ts): placement, one claim per
// task, leases, retries elsewhere.

import { afterEach, expect, spyOn, test } from "bun:test";

import * as agentSlots from "../src/agent_slots.ts";
import { where } from "../src/cli_farm.ts";
import type { Backend } from "../src/farm/backend.ts";
import { demandWanted, noteDemand, queueDemand } from "../src/farm/demand.ts";
import { beatArgs, devEdit, farmRuns, kindHere } from "../src/farm/index.ts";
import { type PoolMachine, shouldSplit, splitSeconds } from "../src/farm/plan.ts";
import * as here from "../src/farm/here.ts";
import { createTask, tasksWithHere } from "../src/farm/routes.ts";
import * as run from "../src/farm/run.ts";
import { type Claimed, Final, type TaskIo, Worker, Yield } from "../src/farm/worker.ts";
import { editCommand, run as runCommand } from "../src/remote_control.ts";
import * as seams from "../src/seams.ts";
import * as waits from "../src/waits.ts";
import { shortId } from "../src/short_id.ts";
import { fixtureHome } from "./helpers/home.ts";
import * as fs from "node:fs";
import { join } from "node:path";

const boat = (i: number, over: Partial<PoolMachine> = {}): PoolMachine => ({ machineId: `boat${i}`, label: `boat ${i}`, freeIn: 0, spv: 1.2, fetchSeconds: 60, ...over });

test("an export splits only when that finishes sooner: twelve free boat machines yes, one fast Mac no, a near tie no", () => {
  // 5 min of 1080p: a boat machine alone takes ~355 s; twelve take a chunk each.
  const twelve = Array.from({ length: 12 }, (_, i) => boat(i));
  const decision = shouldSplit(twelve, 300, 355);
  expect(decision.split).toBe(true);
  expect(decision.machines).toBeGreaterThanOrEqual(10);
  expect(decision.splitSeconds).toBeLessThan(120);
  // An M4 exporting it whole in 42 s: twelve boat machines don't beat it.
  expect(shouldSplit(twelve, 300, 42).split).toBe(false);
  // One machine is no split at all; nor is a saving under the margin.
  expect(shouldSplit([boat(0)], 300, 355).split).toBe(false);
  const two = [boat(0, { spv: 0.5, fetchSeconds: 0 }), boat(1, { spv: 0.5, fetchSeconds: 0 })];
  expect(splitSeconds(two, 300).machines).toBe(2);
  expect(shouldSplit(two, 300, splitSeconds(two, 300).seconds * 1.05).split).toBe(false);
  // A busy machine is used only once it would finish a chunk first.
  expect(splitSeconds([boat(0, { fetchSeconds: 0 }), boat(1, { freeIn: 10_000 })], 300).machines).toBe(1);
});

test("the farm runs only on a prod Edit: not dev's relay, not a trial server", () => {
  expect(farmRuns({})).toBe(true);
  expect(farmRuns({ EDIT_RELAY_URL: "https://edit-relay-dev.sphe-g-personal.workers.dev" })).toBe(false);
  expect(farmRuns({ EDIT_TRIALS: "1" })).toBe(false);
  expect(devEdit({ EDIT_RELAY_URL: "https://edit-relay-dev.sphe-g-personal.workers.dev" })).toBe(true);
  expect(devEdit({})).toBe(false);
});

test("queueDemand: zeros until asked, then what the heartbeats read, for five minutes after the last ask", () => {
  expect(demandWanted(Date.now())).toBe(false);
  expect(queueDemand()).toEqual({ chunkTasksWaiting: 0, chunkSecondsWaiting: 0, ownMachinesFree: 0 });
  expect(demandWanted()).toBe(true);
  noteDemand({ chunkTasksWaiting: 10, chunkSecondsWaiting: 300, ownMachinesFree: 1 });
  expect(queueDemand().chunkTasksWaiting).toBe(10);
  expect(demandWanted(Date.now() + 6 * 60_000)).toBe(false);
});

// ---------------------------------------------------------------- the worker

type Call = { name: string; args: Record<string, unknown> };

/** A stand-in for Convex's farm: tasks placed on one machine, claimed once, renewed while running here. */
function fakeFarm(machineId = "m1") {
  const calls: Call[] = [];
  const tasks = new Map<string, Claimed & { state: string; machine?: string }>();
  let listener: ((value: unknown) => void) | null = null;
  let kicked = false;
  const mine = () => [...tasks.values()].filter((t) => t.machine === machineId && (t.state === "placed" || t.state === "running"));
  const backend: Backend = {
    query: async <T>(name: string, args: Record<string, unknown>) => {
      calls.push({ name, args });
      return (name === "pool" ? [] : null) as T;
    },
    mutation: async <T>(name: string, args: Record<string, unknown>) => {
      calls.push({ name, args });
      if (kicked && name === "heartbeat") throw new Error("An admin removed this machine from the farm.");
      if (name === "claim") {
        const next = [...tasks.values()].find((t) => t.state === "placed" && t.machine === args.machineId);
        if (next === undefined) return null as T;
        next.state = "running";
        listener?.(mine());
        return { ...next } as T;
      }
      if (name === "renew") {
        const t = tasks.get(String(args.taskId));
        return { ok: t?.state === "running" && t.machine === args.machineId } as T;
      }
      if (name === "finish" || name === "release") {
        const t = tasks.get(String(args.taskId));
        if (t) t.state = name === "release" ? "queued" : args.ok === true ? "done" : "failed";
        listener?.(mine());
        return { ok: true } as T;
      }
      return { ok: true } as T;
    },
    watch: <T>(_name: string, _args: Record<string, unknown>, onValue: (value: T) => void) => {
      listener = onValue as (value: unknown) => void;
      onValue(mine() as T);
      return () => (listener = null);
    },
  };
  const place = (taskId: string, over: Partial<Claimed> = {}) => {
    tasks.set(taskId, { taskId, shortId: shortId(taskId), owner: "sphe", kind: "export", projectId: "p1", what: "Export", args: "{}", needs: "heavy", estimates: { seconds: 60, memoryBytes: 0, footageBytes: 0 }, state: "placed", machine: machineId, ...over });
    listener?.(mine());
  };
  return {
    backend,
    calls,
    tasks,
    place,
    /** Convex says it's no longer this machine's (cancelled or moved). */
    take: (taskId: string, state = "cancelled") => {
      tasks.get(taskId)!.state = state;
      listener?.(mine());
    },
    kick: () => (kicked = true),
    named: (name: string) => calls.filter((one) => one.name === name),
  };
}

const workers: Worker[] = [];
afterEach(() => {
  for (const one of workers.splice(0)) one.stop();
});

function worker(farm: ReturnType<typeof fakeFarm>, execute: (task: Claimed, io: TaskIo) => Promise<unknown>, room: { small: boolean; heavy: boolean } = { small: true, heavy: true }) {
  let changed: () => void = () => {};
  const made = new Worker({
    backend: farm.backend,
    machineId: "m1",
    beat: async () => ({ machineId: "m1" }),
    mayRun: (size) => (room[size] ? { ok: true } : { ok: false, why: "someone is using this machine" }),
    onHeadroomChange: (fn) => {
      changed = fn;
      return () => {};
    },
    execute,
    every: { beatMs: 60_000, renewMs: 20, logMs: 20 },
  });
  workers.push(made);
  return { worker: made, room, headroomChanged: () => changed() };
}

const until = async (what: () => boolean, ms = 15_000) => {
  const began = Date.now();
  // Ends when `what` holds, or fails the test after `ms`.
  while (!what()) {
    if (Date.now() - began > ms) throw new Error("waited too long");
    await Bun.sleep(5);
  }
};

test("a placed task is claimed, run, its lease renewed with how far it is, its log sent, and reported done", async () => {
  const farm = fakeFarm();
  const { worker: w } = worker(farm, async (_task, io) => {
    io.progress(0.5, "frames");
    io.log("halfway");
    await Bun.sleep(80);
    return { path: "/x.mp4" };
  });
  w.start();
  await until(() => farm.named("heartbeat").length > 0);
  farm.place("t1");
  await until(() => farm.named("finish").length > 0);
  expect(farm.named("finish")[0]!.args).toMatchObject({ taskId: "t1", ok: true, result: JSON.stringify({ path: "/x.mp4" }) });
  expect(farm.named("renew").some((one) => one.args.progress === 0.5 && one.args.step === "frames")).toBe(true);
  expect(farm.named("log").flatMap((one) => (one.args.lines as { line: string }[]).map((l) => l.line))).toContain("halfway");
  expect(w.running.size).toBe(0);
});

test("cancelled (or moved) in Convex: stopped here at once, nothing reported over it", async () => {
  const farm = fakeFarm();
  let stopped = false;
  const { worker: w } = worker(farm, (_task, io) => new Promise((_, reject) => io.signal.addEventListener("abort", () => ((stopped = true), reject(io.signal.reason)))));
  w.start();
  await until(() => farm.named("heartbeat").length > 0);
  farm.place("t1");
  await until(() => w.running.size === 1);
  farm.take("t1");
  await until(() => stopped && w.running.size === 0);
  expect(farm.named("finish")).toEqual([]);
  expect(farm.named("release")).toEqual([]);
});

test("a renewal refused (its lease went elsewhere) stops it too", async () => {
  const farm = fakeFarm();
  let stopped = false;
  const { worker: w } = worker(farm, (_task, io) => new Promise((_, reject) => io.signal.addEventListener("abort", () => ((stopped = true), reject(io.signal.reason)))));
  w.start();
  await until(() => farm.named("heartbeat").length > 0);
  farm.place("t1");
  await until(() => w.running.size === 1);
  // Moved without `mine` saying so yet: only the renewal hears it.
  farm.tasks.get("t1")!.machine = "m2";
  await until(() => stopped);
  expect(farm.named("finish")).toEqual([]);
});

test("the person comes back: heavy work is given back to the queue (no attempt counted); waiting work isn't", async () => {
  const farm = fakeFarm();
  const hang = (_task: Claimed, io: TaskIo) => new Promise((_, reject) => io.signal.addEventListener("abort", () => reject(io.signal.reason)));
  const { worker: w, room, headroomChanged } = worker(farm, async (task, io) => {
    if (task.taskId === "waits") io.waiting(true);
    return hang(task, io);
  });
  w.start();
  await until(() => farm.named("heartbeat").length > 0);
  farm.place("waits");
  await until(() => w.running.size === 1);
  farm.place("t1", { needs: "small", kind: "export-chunk" });
  await until(() => w.running.size === 2);
  room.heavy = false;
  room.small = false;
  headroomChanged();
  await until(() => farm.named("release").length === 1);
  expect(farm.named("release")[0]!.args).toMatchObject({ taskId: "t1", why: "someone is using this machine", small: false, heavy: false });
  expect(w.running.has("waits")).toBe(true);
  expect(farm.named("finish")).toEqual([]);
});

test("nothing is claimed while the machine says no; a Yield gives it back, a Final failure isn't tried elsewhere", async () => {
  const farm = fakeFarm();
  const outcomes: Record<string, () => Promise<unknown>> = {
    held: async () => {
      throw new Yield("Lauana kept editing it for 30 minutes.");
    },
    gone: async () => {
      throw new Final("The project p1 is gone.");
    },
    broke: async () => {
      throw new Error("the encoder stopped");
    },
  };
  const { worker: w, room, headroomChanged } = worker(farm, (task) => outcomes[task.taskId]!(), { small: false, heavy: false });
  w.start();
  await until(() => farm.named("heartbeat").length > 0);
  farm.place("held");
  await Bun.sleep(30);
  expect(farm.named("claim")).toEqual([]);
  room.small = true;
  room.heavy = true;
  headroomChanged();
  await until(() => farm.named("release").length === 1);
  expect(farm.named("release")[0]!.args.why).toBe("Lauana kept editing it for 30 minutes.");
  farm.place("gone");
  farm.place("broke");
  await until(() => farm.named("finish").length === 2);
  expect(farm.named("finish").map((one) => [one.args.taskId, one.args.retry])).toEqual([
    ["gone", false],
    ["broke", true],
  ]);
});

test("Edit quitting gives what runs here back to the queue at once (its lease running out would count an attempt)", async () => {
  const farm = fakeFarm();
  const { worker: w } = worker(farm, (_task, io) => new Promise((_, reject) => io.signal.addEventListener("abort", () => reject(io.signal.reason))));
  w.start();
  await until(() => farm.named("heartbeat").length > 0);
  farm.place("t1");
  await until(() => w.running.size === 1);
  const claims = farm.named("claim").length;
  await w.releaseAll("Edit quit or restarted on that machine");
  expect(farm.named("release").map((one) => one.args)).toEqual([{ machineId: "m1", taskId: "t1", why: "Edit quit or restarted on that machine", small: false, heavy: false }]);
  await Bun.sleep(30);
  expect(farm.named("finish")).toEqual([]);
  // Nothing more is taken after it.
  expect(farm.named("claim")).toHaveLength(claims);
});

test("a kicked machine stops taking work for good", async () => {
  const farm = fakeFarm();
  const { worker: w } = worker(farm, async () => null);
  farm.kick();
  w.start();
  await until(() => farm.named("heartbeat").length === 1);
  await Bun.sleep(20);
  await w.beat();
  expect(farm.named("heartbeat")).toHaveLength(1);
  expect(farm.named("claim")).toEqual([]);
});

test("signed out (or kicked, which ends the sign-in): what runs stops, and nothing is said or taken until someone signs in again", async () => {
  const farm = fakeFarm();
  let signedIn = true;
  let stopped = false;
  const made = new Worker({
    backend: farm.backend,
    machineId: "m1",
    beat: async () => ({ machineId: "m1" }),
    mayRun: () => ({ ok: true }),
    onHeadroomChange: () => () => {},
    execute: (_task, io) => new Promise((resolve) => io.signal.addEventListener("abort", () => resolve((stopped = true)))),
    signedIn: () => signedIn,
    every: { beatMs: 60_000, renewMs: 60_000, logMs: 60_000 },
  });
  workers.push(made);
  made.start();
  farm.place("t1");
  await until(() => made.running.size === 1);
  signedIn = false;
  made.signedOut();
  await until(() => stopped && made.running.size === 0);
  const calls = farm.calls.length;
  await made.beat();
  await made.claim();
  expect(farm.calls.length).toBe(calls);
  signedIn = true;
  await made.beat();
  expect(farm.named("heartbeat").length).toBe(2);
});

// ---------------------------------------------------------------- what tasks are sent with

function recording(answer: Record<string, unknown> = { taskId: "x", shortId: "abcde", state: "placed", machine: "studio", why: null }, collideFirst = 0) {
  const sent: Record<string, unknown>[] = [];
  let collisions = collideFirst;
  const backend = {
    query: async () => [],
    mutation: async (_name: string, args: Record<string, unknown>) => {
      sent.push(args);
      if (collisions-- > 0) throw new Error("Short id taken.");
      return answer;
    },
    watch: () => () => {},
  } as unknown as Backend;
  return { backend, sent };
}

test("edit export and edit do run here by default; only --on another machine or --anywhere sends a cloud project's task to the farm, with its length, footage and short id", async () => {
  const { app, cleanup } = fixtureHome("farm-create");
  const before = process.env.EDIT_RELAY_URL;
  delete process.env.EDIT_RELAY_URL;
  const ran: Record<string, unknown>[] = [];
  const spies: { mockRestore(): void }[] = [spyOn(here, "runHere").mockImplementation((_app, given) => (ran.push(given), { taskId: "h1", shortId: "hhhhh", state: "running", machine: app.machine } as here.HereTask))];
  try {
    const id = app.store.create("Cops", { width: 1920, height: 1080, fps: 30 }).project.id;
    const { backend, sent } = recording(undefined, 1);
    // By default: here, the farm not asked, saying nothing more.
    expect(await createTask(app, backend, { kind: "export", project: id })).toMatchObject({ shortId: "hhhhh", here: "" });
    expect(ran.at(-1)).toMatchObject({ kind: "export", projectId: id, projectName: "Cops", what: "Export", why: "" });
    // Only on this machine: it can't go anywhere else.
    await expect(createTask(app, backend, { kind: "export", project: id, on: "elsewhere" })).rejects.toThrow(/only on/);
    await expect(createTask(app, backend, { kind: "export", project: id, anywhere: true })).rejects.toThrow(/only on/);
    // A cloud project: still here by default, on this machine named too.
    spies.push(spyOn(seams.cloudProjects, "synced").mockReturnValue({ rev: 1, dirty: false }));
    await createTask(app, backend, { kind: "agent", project: id, instruction: "trim it", model: "haiku", effort: "low", budget: 0.5 });
    expect(ran.at(-1)).toMatchObject({ kind: "agent", args: { instruction: "trim it", model: "haiku", effort: "low", budget: 0.5 } });
    // An effort that isn't one is refused before anything is made (#47).
    await expect(createTask(app, backend, { kind: "agent", project: id, instruction: "trim it", effort: "huge" })).rejects.toThrow(/effort is low, medium, high, xhigh, max/);
    await createTask(app, backend, { kind: "export", project: id, on: app.machine });
    expect(sent).toHaveLength(0);
    // --anywhere: to the farm; the first short id was taken, so sent again with a new id.
    await createTask(app, backend, { kind: "export", project: id, anywhere: true });
    expect(sent).toHaveLength(2);
    const args = sent[1]!;
    expect(args.shortId).toBe(shortId(String(args.taskId)));
    expect(args).toMatchObject({ kind: "export", projectId: id, projectName: "Cops", what: "Export", args: JSON.stringify({ anywhere: true }) });
    expect(args.pinned).toBeUndefined();
    // --on another machine: pinned there, run whole (no split).
    await createTask(app, backend, { kind: "agent", project: id, instruction: "  tighten   the intro ", on: "studio" });
    expect(sent.at(-1)).toMatchObject({ kind: "agent", what: "tighten the intro", pinned: "studio", args: JSON.stringify({ instruction: "tighten   the intro" }) });
    await expect(createTask(app, backend, { kind: "export", project: id, on: "studio", anywhere: true })).rejects.toThrow(/give one of them/);
    await expect(createTask(app, backend, { kind: "agent", project: id })).rejects.toThrow(/Say what/);
    await expect(createTask(app, backend, { kind: "delete", project: id })).rejects.toThrow(/kind/);
    // A dev Edit's own projects run here, never on the farm; a prod project named by id goes only when asked.
    process.env.EDIT_RELAY_URL = "https://edit-relay-dev.sphe-g-personal.workers.dev";
    const sentBefore = sent.length;
    expect(await createTask(app, backend, { kind: "review", project: id })).toMatchObject({ here: "" });
    await expect(createTask(app, backend, { kind: "export", project: id, anywhere: true })).rejects.toThrow(/dev Edit/);
    await expect(createTask(app, backend, { kind: "export", project: "p1794436996566-38" })).rejects.toThrow(/isn't in this dev Edit/);
    expect(sent).toHaveLength(sentBefore);
    await createTask(app, backend, { kind: "export", project: "p1794436996566-38", anywhere: true });
    expect(sent.at(-1)!.build).toBeUndefined();
  } finally {
    for (const spy of spies) spy.mockRestore();
    if (before === undefined) delete process.env.EDIT_RELAY_URL;
    else process.env.EDIT_RELAY_URL = before;
    cleanup();
  }
});

test("sent to the farm and the farm not there (its functions not in Convex, nobody signed in): refused in words, nothing run here", async () => {
  const { app, cleanup } = fixtureHome("farm-absent");
  const before = process.env.EDIT_RELAY_URL;
  delete process.env.EDIT_RELAY_URL;
  let ran = 0;
  const spies = [spyOn(seams.cloudProjects, "synced").mockReturnValue({ rev: 1, dirty: false }), spyOn(here, "runHere").mockImplementation(() => (ran++, { taskId: "h1", shortId: "hhhhh", state: "running", machine: app.machine }) as here.HereTask)];
  let said = "Could not find public function for 'editFarm:create'. Did you forget to run `npx convex dev` or `npx convex deploy`?";
  const backend = { query: async () => [], mutation: async () => Promise.reject(new Error(said)), watch: () => () => {} } as unknown as Backend;
  try {
    const id = app.store.create("Cops", { width: 1920, height: 1080, fps: 30 }).project.id;
    await expect(createTask(app, backend, { kind: "review", project: id, anywhere: true })).rejects.toThrow("the farm isn't set up yet, so it wasn't sent to another machine: leave out --anywhere to run it on this one.");
    await expect(createTask(app, backend, { kind: "review", project: id, on: "studio" })).rejects.toThrow("the farm isn't set up yet, so it wasn't sent to studio: leave out --on to run it on this one.");
    said = "Sign in to Edit first.";
    await expect(createTask(app, backend, { kind: "agent", project: id, instruction: "trim it", anywhere: true })).rejects.toThrow(/nobody is signed in to the farm/);
    // Any other failure is said as it was.
    said = "Convex didn't answer in time.";
    await expect(createTask(app, backend, { kind: "export", project: id, anywhere: true })).rejects.toThrow("Convex didn't answer in time.");
    expect(ran).toBe(0);
    // Not asked for elsewhere: here, whatever the farm.
    await createTask(app, backend, { kind: "export", project: id });
    expect(ran).toBe(1);
  } finally {
    for (const spy of spies) spy.mockRestore();
    if (before === undefined) delete process.env.EDIT_RELAY_URL;
    else process.env.EDIT_RELAY_URL = before;
    cleanup();
  }
});

test("a task run here is the farm's task to edit task, edit wait and cancel: its progress, its end, and a cancel stopping it", async () => {
  const { app, cleanup } = fixtureHome("farm-here");
  let finish: (value: unknown) => void = () => {};
  let seen: TaskIo | null = null;
  const spy = spyOn(run, "executeHere").mockImplementation((_app, _task, io) => {
    seen = io;
    return new Promise((resolve, reject) => {
      finish = resolve;
      io.signal.addEventListener("abort", () => reject(io.signal.reason), { once: true });
    });
  });
  try {
    const id = app.store.create("Cops", { width: 1920, height: 1080, fps: 30 }).project.id;
    const made = here.runHere(app, { kind: "export", projectId: id, projectName: "Cops", what: "Export", args: {}, why: "the farm isn't set up yet" });
    seen!.progress(0.4, "rendering");
    expect(here.taskHere(made.shortId)).toMatchObject({ state: "running", progress: 0.4, step: "rendering", machine: app.machine });
    const going = await waits.check(app, { what: "export", project: id, since: Date.now() });
    expect(going.state).toBe("pending");
    expect(going.line).toStartWith(`export ${made.shortId} on ${app.machine}: 40% rendering`);
    finish({ path: "/exports/cops.mp4" });
    await Bun.sleep(0);
    expect(await waits.check(app, { what: "task", task: made.shortId, since: Date.now() })).toMatchObject({ state: "done", line: "/exports/cops.mp4" });
    expect(here.linesHere(made.taskId, 0)!.map((one) => one.line)).toEqual([`running on ${app.machine}: the farm isn't set up yet`, "done: /exports/cops.mp4"]);
    // Cancelled: its work stopped, said as cancelled.
    const other = here.runHere(app, { kind: "agent", projectId: id, projectName: "Cops", what: "trim it", args: { instruction: "trim it" }, why: "the farm isn't set up yet" });
    expect(here.cancelHere(other.shortId)).toEqual({ shortId: other.shortId, state: "cancelled" });
    await Bun.sleep(0);
    expect(here.taskHere(other.taskId)?.state).toBe("cancelled");
    expect(await waits.check(app, { what: "agent", project: id, since: Date.now() })).toMatchObject({ state: "failed", line: `agent ${other.shortId} was cancelled` });
    // edit tasks: the ones here still running before the farm's (every one of the hour with --all), cut to the limit.
    const third = here.runHere(app, { kind: "export", projectId: id, projectName: "Cops", what: "Export", args: {}, why: "the farm isn't set up yet" });
    // A start of its short id finds it to read, but never stops it: it may be the farm's task (the Dec 2 review).
    const start = third.shortId.slice(0, -1);
    expect(here.taskHere(start)?.taskId).toBe(third.taskId);
    expect(here.cancelHere(start)).toBeNull();
    expect(here.taskHere(third.taskId)?.state).toBe("running");
    const farmed = [{ shortId: "f1" }, { shortId: "f2" }, { shortId: "f3" }];
    const backend = { query: async (name: string) => (name === "tasks" ? farmed : []), mutation: async () => null, watch: () => () => {} } as unknown as Backend;
    const shorts = (tasks: unknown[]) => tasks.map((task) => (task as { shortId: string }).shortId);
    expect(shorts(await tasksWithHere(backend, false))).toEqual([third.shortId, "f1", "f2", "f3"]);
    expect(shorts(await tasksWithHere(backend, false, 2))).toEqual([third.shortId, "f1"]);
    expect(shorts(await tasksWithHere(backend, true))).toEqual([third.shortId, other.shortId, made.shortId, "f1", "f2", "f3"]);
    const absent = { ...backend, query: async () => Promise.reject(new Error("Could not find public function for 'editFarm:tasks'")) } as unknown as Backend;
    expect(shorts(await tasksWithHere(absent, true, 2))).toEqual([third.shortId, other.shortId]);
  } finally {
    spy.mockRestore();
    here.resetForTests();
    cleanup();
  }
});

test("the heartbeat says this machine's build, encoders, headroom, speeds and kind (boat from farm.json)", async () => {
  const { app, cleanup } = fixtureHome("farm-beat");
  try {
    fs.writeFileSync(join(app.store.home, "remote-support.json"), JSON.stringify({ device: "dev-1", enabled: true }));
    const beat = await beatArgs(app);
    expect(beat).toMatchObject({ env: "prod", kind: "own", supportDevice: "dev-1", footage: { totalBytes: 0, projects: [] } });
    expect((beat.encoders as string[]).includes("sw-x264")).toBe(true);
    // What headroom.ts says of this machine now (a test machine in use: often no).
    const room = beat.headroom as { small: unknown; heavy: unknown; memory: unknown };
    expect([typeof room.small, typeof room.heavy, typeof room.memory]).toEqual(["boolean", "boolean", "string"]);
    fs.writeFileSync(join(app.store.home, "farm.json"), JSON.stringify({ kind: "boat" }));
    expect(kindHere(app.store.home)).toBe("boat");
    expect((await beatArgs(app)).claude).toBe(false);
  } finally {
    cleanup();
  }
});

// ---------------------------------------------------------------- edit on

test("edit on: the command there is this machine's own edit, quoted whole; it never hops on from there", async () => {
  const line = editCommand({ store: { home: "/Users/jj/.edit" } } as never, ["do", "abc", "it's done"], "/Applications/Edit.app/Contents/Resources/edit", null);
  expect(line).toBe(`EDIT_HOME='/Users/jj/.edit' '/Applications/Edit.app/Contents/Resources/edit' 'do' 'abc' 'it'\\''s done'`);
  expect(editCommand({ store: { home: "/h" } } as never, ["tasks"], "/usr/bin/bun", "/src/main.ts")).toBe(`EDIT_HOME='/h' '/usr/bin/bun' '/src/main.ts' 'tasks'`);
  const { app, cleanup } = fixtureHome("farm-on");
  try {
    await expect(runCommand(app, JSON.stringify({ do: "edit", args: ["on", "studio", "sh", "ls"] }), "Sphe")).rejects.toThrow(/isn't run from afar/);
    await expect(runCommand(app, JSON.stringify({ do: "edit", args: [] }), "Sphe")).rejects.toThrow(/needs the command/);
  } finally {
    cleanup();
  }
});

test("edit tasks says where each is: its machine, its chunks' machines, or why it waits", () => {
  const base = { taskId: "t", shortId: "abcde", kind: "export", projectId: "p", projectName: "Cops", what: "Export", pinned: null, progress: 0, step: null, error: null, attempts: 0, owner: "Sphe", createdAt: 0, startedAt: null, endedAt: null, chunks: null };
  expect(where({ ...base, state: "queued", machine: null, why: "Waiting: studio is on battery." })).toBe("Waiting: studio is on battery.");
  expect(where({ ...base, state: "placed", machine: "studio", why: null })).toBe("next on studio");
  expect(where({ ...base, state: "running", machine: "studio", why: null, chunks: { total: 12, done: 3, running: 9, machines: 9 } })).toBe("3/12 chunks on 9 machines");
});

// #37, kenobi Dec 1: a farm review task said 85% while its share waited for room before a frame was made, then "started
// again at 0%" as its export began; nothing had been lost but the number was wrong.
test("a farm review task's percent is its export's while it renders, 85% once it's made, and stays where it was while the share waits", async () => {
  const { shareProgress } = await import("../src/farm/run.ts");
  // Waiting for room before its export: nothing made yet, so 0, not 85%.
  expect(shareProgress(null, { state: "running", step: "This export needs about 7.4 GB free and this Mac has 6.6 GB. Edit goes on by itself once there's room." }, 0)).toBe(0);
  // Its export rendering, then waiting again (the disk ran out under it): where it was.
  const at = shareProgress({ state: "running", progress: 0.5 }, { state: "running", step: "exporting" }, 0);
  expect(at).toBe(0.4);
  expect(shareProgress({ state: "queued", progress: 0 }, { state: "running", step: "Your disk is full: free about 1 GB. Edit goes on by itself once there's room." }, at)).toBe(0.4);
  // Made, going up, up.
  expect(shareProgress(null, { state: "running", step: "uploading" }, at)).toBe(0.85);
  expect(shareProgress(null, { state: "done", step: "published" }, 0.85)).toBe(1);
});


test("an agent task's progress poll timing out isn't the turn failing: it looks again and ends when the turn did", async () => {
  const { app, cleanup } = fixtureHome("farm-agent-poll-timeout");
  const id = app.store.create("Cops", { width: 1920, height: 1080, fps: 30 }).project.id;
  const slot = spyOn(agentSlots, "takeSlot").mockReturnValue({ release: () => {} });
  let gets = 0;
  const answering = (async (input: string | Request | URL, init?: RequestInit) => {
    const url = String(input);
    const method = init?.method ?? "GET";
    const answer = (value: unknown) => new Response(JSON.stringify(value), { status: 200, headers: { "content-type": "application/json" } });
    if (url.includes(`/api/projects/${id}/cloud/open`)) return answer({ cloud: false, writable: true });
    if (url.includes(`/api/projects/${id}/cloud/close`)) return answer({});
    if (url.includes(`/api/projects/${id}/agent/stop`)) return answer({});
    if (url.includes(`/api/projects/${id}/agent`) && method === "POST") return answer({});
    if (url.includes(`/api/projects/${id}/agent`) && method === "GET") {
      gets += 1;
      if (gets === 1) throw new Error("The operation timed out.");
      return answer({ running: false, queue: [], entries: [{ kind: "user", send_id: "t1-0", at: Date.now() }, { kind: "assistant", text: "Trimmed the intro." }] });
    }
    throw new Error(`unexpected fetch ${method} ${url}`);
  }) as typeof fetch;
  const fetcher = spyOn(globalThis, "fetch").mockImplementation(answering);
  try {
    const stop = new AbortController();
    const logs: string[] = [];
    const done = await run.executeHere(
      app,
      { taskId: "t1", shortId: "t1", owner: "o", kind: "agent", projectId: id, projectName: "Cops", what: "trim it", args: JSON.stringify({ instruction: "trim it" }), needs: "small", estimates: { seconds: 1, memoryBytes: 0, footageBytes: 0 }, attempts: 0 },
      { signal: stop.signal, progress: () => {}, log: (line) => logs.push(line), waiting: () => {} },
    );
    expect(done).toMatchObject({ said: "Trimmed the intro." });
    expect(gets).toBeGreaterThanOrEqual(2);
    expect(logs.join("\n")).toContain("the agent's progress check didn't answer (The operation timed out.); looking again");
  } finally {
    fetcher.mockRestore();
    slot.mockRestore();
    cleanup();
  }
}, 15_000);
