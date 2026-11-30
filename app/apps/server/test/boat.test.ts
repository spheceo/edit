import { afterEach, expect, test } from "bun:test";
import * as fs from "node:fs";

import { BOAT, hooks, plan, readState, reset, tick, upOf, wanted, type Demand, type Limits, type Machine, type Ran } from "../src/farm/boat.ts";
import type { MachineRow } from "../src/footage_map.ts";
import { scratch } from "./helpers/home.ts";

const MIN = 60_000;
const NOW = 1_000_000_000_000;
const saved = { ...hooks };
afterEach(() => {
  Object.assign(hooks, saved);
  reset();
});

const machine = (id: string, fields: Partial<Machine> = {}): Machine => ({
  id, name: `edit-farm-${id}`, up: "stopped", kicked: false, busy: false, seenAt: null,
  failures: 0, lastRunAt: NOW - DAY, startedAt: null, neededAt: 0, extendedAt: 0, ...fields,
});
const DAY = 24 * 60 * MIN;
const open: Limits = { canStart: true, why: null, maxActive: 100, active: 0, startsLeft: 12, typeOk: true };
const demand = (chunks: number, seconds: number, free = 0): Demand => ({ chunkTasksWaiting: chunks, chunkSecondsWaiting: seconds, ownMachinesFree: free });

test("machines wanted: the chunks free machines won't take, two minutes of render each at least, twelve at most", () => {
  expect(wanted(demand(0, 0))).toBe(0);
  // The team's own free machines take them all.
  expect(wanted(demand(4, 600, 4))).toBe(0);
  // One urgent export of 40 chunks, ~21 s each on a large machine: 7 machines' worth.
  expect(wanted(demand(40, 840))).toBe(7);
  expect(wanted(demand(200, 100_000))).toBe(BOAT.most);
  // A little work still gets one.
  expect(wanted(demand(1, 20))).toBe(1);
  expect(upOf("running")).toBe("up");
  expect(upOf("cloning")).toBe("starting");
  expect(upOf("stopped")).toBe("stopped");
});

test("the pool follows the queue: resumes what's wanted within boat's limits, keeps busy ones, stops the idle after three minutes", () => {
  const pool = ["1", "2", "3", "4"].map((id, at) => machine(id, { lastRunAt: NOW - (at + 1) * MIN }));
  // 3 wanted: the three most recently run.
  let todo = plan(pool, demand(30, 360), open, 0, NOW);
  expect(todo.resume).toEqual(["1", "2", "3"]);
  // Starts left this minute: 2 of boat's, or 11 of ours made already.
  expect(plan(pool, demand(30, 360), { ...open, startsLeft: 2 }, 0, NOW).resume).toEqual(["1", "2"]);
  expect(plan(pool, demand(30, 360), open, 11, NOW).resume).toEqual(["1"]);
  expect(plan(pool, demand(30, 360), { ...open, maxActive: 2, active: 1 }, 0, NOW).resume).toEqual(["1"]);
  // No paid plan: nothing starts, and why is said.
  todo = plan(pool, demand(30, 360), { ...open, canStart: false, why: "subscription_required" }, 0, NOW);
  expect(todo.resume).toEqual([]);
  expect(todo.held).toBe("subscription_required");
  // Running: two up, one busy; the queue empties. The busy one stays; the other stops once unneeded three minutes.
  const up = [
    machine("1", { up: "up", busy: true, startedAt: NOW - 10 * MIN, neededAt: NOW - 5 * MIN, seenAt: NOW }),
    machine("2", { up: "up", startedAt: NOW - 10 * MIN, neededAt: NOW - 2 * MIN, seenAt: NOW }),
    machine("3", { up: "up", startedAt: NOW - 10 * MIN, neededAt: NOW - 4 * MIN, seenAt: NOW }),
  ];
  todo = plan(up, demand(0, 0), open, 0, NOW);
  expect(todo.keep).toEqual(["1"]);
  expect(todo.stop).toEqual(["3"]);
  // Kept ones have their lifetime extended every 20 minutes (boat stops them by itself an hour after).
  expect(todo.extend).toEqual(["1"]);
  expect(plan(up.map((one) => ({ ...one, extendedAt: NOW - MIN })), demand(0, 0), open, 0, NOW).extend).toEqual([]);
});

test("failures: kicked machines and three failures in a row are deleted; a machine that never reported is stopped; stopped ones are woken every ten days", () => {
  const pool = [
    machine("kicked", { kicked: true }),
    machine("broken", { failures: 3 }),
    machine("late", { up: "up", startedAt: NOW - 6 * MIN, seenAt: null }),
    machine("error", { up: "error" }),
    machine("asleep", { lastRunAt: NOW - 11 * DAY }),
    machine("fine", { lastRunAt: NOW - 2 * DAY }),
  ];
  const todo = plan(pool, demand(0, 0), open, 0, NOW);
  expect(todo.remove).toEqual(["kicked", "broken"]);
  expect(todo.failed).toEqual(["late", "error"]);
  expect(todo.resume).toEqual(["asleep"]);
});

/** The boat CLI, mocked: the answers its `--json` gives (shapes from boat 2026-11), every call kept. */
function mockBoat(sandboxes: { id: string; name: string; state: string }[], options: { canStart?: boolean; refuse?: string } = {}): string[][] {
  const calls: string[][] = [];
  hooks.run = async (args: string[]): Promise<Ran> => {
    calls.push(args);
    const ok = (value: unknown): Ran => ({ code: 0, stdout: JSON.stringify(value), stderr: "" });
    if (args[0] === "list") return ok({ pageInfo: { hasMore: false }, sandboxes: [...sandboxes, { id: "bx_rv382w22", name: "edit-bench", state: "stopped" }, { id: "bx_t", name: BOAT.template, state: "stopped" }] });
    if (args[0] === "limits") {
      return ok({ canStart: options.canStart ?? true, blockedReason: options.canStart === false ? "subscription_required" : null, maxActiveSandboxes: 100, activeSandboxes: 0, starts: { minute: { limit: 12, remaining: 12, used: 0 } }, machineTypes: [{ type: "large", available: true, reason: null }] });
    }
    if (args[0] === "resume" && options.refuse !== undefined) {
      return { code: 1, stdout: JSON.stringify({ code: options.refuse, error: "Start the $20/month Boat plan to create sandboxes.\nBilling: …", event: "error", status: 402 }), stderr: "" };
    }
    return ok({ ok: true });
  };
  return calls;
}

test("a tick runs the plan through the boat CLI, only on the farm's own sandboxes, and keeps what it knows", async () => {
  const { dir, cleanup } = scratch("boat-tick");
  try {
    const home = `${dir}/home`;
    // Off until `scripts/boat-farm.ts on`.
    expect(await tick(home)).toBeNull();
    fs.mkdirSync(`${home}/farm`, { recursive: true });
    fs.writeFileSync(`${home}/farm/boat.json`, JSON.stringify({ on: true, machines: {} }));
    let now = NOW;
    hooks.now = () => now;
    let rows: MachineRow[] = [];
    hooks.machines = async () => rows;
    let queue = demand(10, 240);
    hooks.demand = () => queue;
    const calls = mockBoat([{ id: "bx_1", name: "edit-farm-1", state: "stopped" }, { id: "bx_2", name: "edit-farm-2", state: "stopped" }]);
    let todo = await tick(home);
    // 240 s of chunks: two machines, resumed with boat's own stop an hour out, then asked to update.
    expect(todo!.resume).toEqual(["bx_1", "bx_2"]);
    expect(calls.filter((one) => one[0] === "resume")).toEqual([
      ["resume", "bx_1", "--no-wait", "--ttl", "3600", "--json"],
      ["resume", "bx_2", "--no-wait", "--ttl", "3600", "--json"],
    ]);
    expect(calls.filter((one) => one[0] === "exec").map((one) => one.slice(0, 4))).toEqual([["exec", "bx_1", "--detach", "--"], ["exec", "bx_2", "--detach", "--"]]);
    // Never the bench sandbox nor the template.
    expect(calls.flat().some((arg) => arg === "bx_rv382w22" || arg === "bx_t")).toBe(false);
    expect(readState(home).machines.bx_1).toMatchObject({ startedAt: now, failures: 0 });
    // Up and reporting; the queue empties; three minutes on, both stop.
    now += MIN;
    rows = [{ machineId: "m1", label: "edit-farm-1", kind: "boat", lastSeen: now, tasks: [] }, { machineId: "m2", label: "edit-farm-2", kind: "boat", lastSeen: now, tasks: [] }];
    calls.length = 0;
    const up = mockBoat([{ id: "bx_1", name: "edit-farm-1", state: "running" }, { id: "bx_2", name: "edit-farm-2", state: "running" }]);
    queue = demand(0, 0);
    todo = await tick(home);
    expect(todo!.stop).toEqual([]);
    now += 3 * MIN;
    todo = await tick(home);
    expect(todo!.stop).toEqual(["bx_1", "bx_2"]);
    expect(up.filter((one) => one[0] === "stop")).toEqual([["stop", "bx_1", "--json"], ["stop", "bx_2", "--json"]]);
  } finally {
    cleanup();
  }
});

test("the account unable to start machines (no paid plan) is never counted as the machine's failure; a kicked one is deleted", async () => {
  const { dir, cleanup } = scratch("boat-refused");
  try {
    const home = `${dir}/home`;
    fs.mkdirSync(`${home}/farm`, { recursive: true });
    fs.writeFileSync(`${home}/farm/boat.json`, JSON.stringify({ on: true, machines: {} }));
    hooks.now = () => NOW;
    hooks.demand = () => demand(10, 240);
    hooks.machines = async () => [];
    // boat limits says no: nothing is tried.
    let calls = mockBoat([{ id: "bx_1", name: "edit-farm-1", state: "stopped" }], { canStart: false });
    let todo = await tick(home);
    expect(todo!.held).toBe("subscription_required");
    expect(calls.some((one) => one[0] === "resume")).toBe(false);
    // boat limits says yes, the resume itself is refused for billing: not the machine's failure.
    calls = mockBoat([{ id: "bx_1", name: "edit-farm-1", state: "stopped" }], { refuse: "billing_required" });
    todo = await tick(home);
    expect(calls.some((one) => one[0] === "resume")).toBe(true);
    expect(readState(home).machines.bx_1!.failures).toBe(0);
    // Kicked by an admin (agent 2's machine rows): its sandbox is deleted.
    hooks.machines = async () => [{ machineId: "m1", label: "edit-farm-1", kind: "boat", status: "kicked", lastSeen: 0 }];
    calls = mockBoat([{ id: "bx_1", name: "edit-farm-1", state: "stopped" }]);
    todo = await tick(home);
    expect(calls.filter((one) => one[0] === "delete")).toEqual([["delete", "bx_1", "--yes", "--json"]]);
    expect(readState(home).machines.bx_1).toBeUndefined();
  } finally {
    cleanup();
  }
});
