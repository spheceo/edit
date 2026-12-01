// The boat cluster (farm/boat.ts) with the boat CLI mocked: the provider wakes the one signed-in head and ends the
// cluster when it's kicked; the head runs each chunk on a worker it forks from the sign-in-free snapshot, handing it
// only the job's short-lived URLs, and lets workers and itself go when nothing wants them.
import { afterEach, expect, test } from "bun:test";
import * as fs from "node:fs";

import type { App } from "../src/app.ts";
import type { ChunkJob, PlannedChunk } from "../src/export_farm.ts";
import { BOAT, Cluster, decide, hooks, readState, reset, tick, upOf, wanted, type Demand, type HeadView, type Limits, type Ran } from "../src/farm/boat.ts";
import type { TaskIo } from "../src/farm/worker.ts";
import type { MachineRow } from "../src/footage_map.ts";
import { BUILD } from "../src/version.ts";
import { scratch } from "./helpers/home.ts";

const MIN = 60_000;
const DAY = 24 * 60 * MIN;
const NOW = 1_000_000_000_000;
const saved = { ...hooks };
afterEach(() => {
  Object.assign(hooks, saved);
  reset();
});

const open: Limits = { canStart: true, why: null, maxActive: 100, active: 1, startsLeft: 12, typeOk: true };
const demand = (chunks: number, seconds: number, free = 0): Demand => ({ chunkTasksWaiting: chunks, chunkSecondsWaiting: seconds, ownMachinesFree: free });
const head = (fields: Partial<HeadView> = {}): HeadView => ({ id: "bx_h", up: "stopped", kicked: false, seenAt: null, failures: 0, lastRunAt: NOW - DAY, startedAt: null, restingSince: null, ...fields });

test("the head is woken for chunks the team's free machines won't take, within boat's limits, and stopped when it goes silent", () => {
  expect(wanted(demand(0, 0))).toBe(false);
  expect(wanted(demand(4, 600, 4))).toBe(false);
  expect(wanted(demand(10, 300))).toBe(true);
  expect(upOf("running")).toBe("up");
  expect(upOf("cloning")).toBe("starting");
  expect(decide(head(), demand(10, 300), open, NOW)).toEqual({ kind: "resume", why: "chunks wait" });
  expect(decide(head(), demand(0, 0), open, NOW)).toBeNull();
  // Not run in ten days: woken to keep its sign-in alive.
  expect(decide(head({ lastRunAt: NOW - 11 * DAY }), demand(0, 0), open, NOW)?.kind).toBe("resume");
  // No paid plan, or no starts left this minute: held, and why.
  expect(decide(head(), demand(10, 300), { ...open, canStart: false, why: "subscription_required" }, NOW)).toEqual({ kind: "held", why: "subscription_required" });
  expect(decide(head(), demand(10, 300), { ...open, startsLeft: 0 }, NOW)?.kind).toBe("held");
  // Started and never reported in five minutes; up and silent five minutes: stopped.
  expect(decide(head({ up: "starting", startedAt: NOW - 6 * MIN }), demand(10, 300), open, NOW)?.kind).toBe("stop");
  expect(decide(head({ up: "up", seenAt: NOW - 6 * MIN }), demand(10, 300), open, NOW)?.kind).toBe("stop");
  expect(decide(head({ up: "up", startedAt: NOW - 6 * MIN, seenAt: NOW - 1000 }), demand(10, 300), open, NOW)).toBeNull();
  // Three failed wakes: left an hour.
  expect(decide(head({ restingSince: NOW - 10 * MIN }), demand(10, 300), open, NOW)).toBeNull();
  // Kicked: the whole cluster ends.
  expect(decide(head({ up: "up", kicked: true }), demand(10, 300), open, NOW)).toEqual({ kind: "end", why: "it was kicked" });
});

/** The boat CLI, mocked: the answers its `--json` gives (shapes from boat 2026-11), every call kept. */
function mockBoat(sandboxes: { id: string; name: string; state: string }[], options: { canStart?: boolean; maxActive?: number; version?: string } = {}): string[][] {
  const calls: string[][] = [];
  let made = 0;
  hooks.run = async (args: string[]): Promise<Ran> => {
    calls.push(args);
    const ok = (value: unknown): Ran => ({ code: 0, stdout: JSON.stringify(value), stderr: "" });
    if (args[0] === "list") return ok({ pageInfo: { hasMore: false }, sandboxes: [...sandboxes, { id: "bx_rv382w22", name: "edit-bench", state: "stopped" }] });
    if (args[0] === "limits") {
      return ok({ canStart: options.canStart ?? true, blockedReason: options.canStart === false ? "subscription_required" : null, maxActiveSandboxes: options.maxActive ?? 100, activeSandboxes: 1, starts: { minute: { limit: 12, remaining: 12, used: 0 } }, machineTypes: [{ type: "large", available: true, reason: null }] });
    }
    if (args[0] === "new") return ok({ event: "ready", id: `bx_w${++made}`, state: "ready" });
    if (args[0] === "exec" && args.includes("--version")) return { code: 0, stdout: `edit ${options.version ?? BUILD}\n`, stderr: "" };
    if (args[0] === "exec" && args.includes("render-chunk")) return { code: 0, stdout: '{"ok":true}\n', stderr: "" };
    return ok({ ok: true });
  };
  return calls;
}

function homeWith(dir: string, on: boolean): string {
  const home = `${dir}/home`;
  fs.mkdirSync(`${home}/farm`, { recursive: true });
  if (on) fs.writeFileSync(`${home}/farm/boat.json`, JSON.stringify({ on: true }));
  return home;
}

test("the provider wakes the stopped head when chunks wait, never touching other sandboxes, and deletes the whole cluster once kicked", async () => {
  const { dir, cleanup } = scratch("boat-provider");
  try {
    const home = `${dir}/home`;
    // Off until `scripts/boat-farm.ts on`.
    expect(await tick(home)).toBeNull();
    homeWith(dir, true);
    let now = NOW;
    hooks.now = () => now;
    let rows: MachineRow[] = [];
    hooks.machines = async () => rows;
    hooks.demand = () => demand(10, 300);
    let calls = mockBoat([{ id: "bx_h", name: BOAT.head, state: "stopped" }]);
    expect(await tick(home)).toEqual({ kind: "resume", why: "chunks wait" });
    expect(calls.filter((one) => one[0] === "resume")).toEqual([["resume", "bx_h", "--no-wait", "--ttl", "3600", "--json"]]);
    expect(calls.filter((one) => one[0] === "exec").map((one) => one.slice(0, 4))).toEqual([["exec", "bx_h", "--detach", "--"]]);
    expect(calls.flat().includes("bx_rv382w22")).toBe(false);
    expect(readState(home).head).toMatchObject({ startedAt: now, failures: 0 });
    // Up and reporting: left to itself (the head scales its own workers).
    now += MIN;
    rows = [{ machineId: "m1", label: "edit-farm", kind: "boat", lastSeen: now }];
    calls = mockBoat([{ id: "bx_h", name: BOAT.head, state: "running" }, { id: "bx_w1", name: `${BOAT.workerPrefix}a`, state: "running" }]);
    expect(await tick(home)).toBeNull();
    expect(calls.some((one) => ["stop", "delete", "resume"].includes(one[0]!))).toBe(false);
    // Kicked by an admin: every VM of the cluster deleted.
    rows = [{ machineId: "m1", label: "edit-farm", kind: "boat", status: "kicked", lastSeen: now }];
    calls = mockBoat([{ id: "bx_h", name: BOAT.head, state: "running" }, { id: "bx_w1", name: `${BOAT.workerPrefix}a`, state: "running" }]);
    expect((await tick(home))?.kind).toBe("end");
    expect(calls.filter((one) => one[0] === "delete")).toEqual([["delete", "bx_w1", "--yes", "--json"], ["delete", "bx_h", "--yes", "--json"]]);
  } finally {
    cleanup();
  }
});

const io = (signal = new AbortController().signal): TaskIo & { lines: string[] } => {
  const lines: string[] = [];
  return { signal, lines, progress: () => {}, log: (line) => lines.push(line), waiting: () => {} };
};
const job = (key: string): ChunkJob => ({
  build: BUILD,
  snapshot: { url: "https://acct.r2.cloudflarestorage.com/b/edit/farm-snapshots/p/x.json?X-Amz-Signature=s", sha256: "a".repeat(64) },
  chunk: { key, from: 0, to: 900 },
  encoder: "sw-x264",
  media: { m1: "https://acct.r2.cloudflarestorage.com/b/edit/originals/a.mp4?X-Amz-Signature=s" },
  put: `https://acct.r2.cloudflarestorage.com/b/edit/render-chunks/${key}.mp4?X-Amz-Signature=s`,
  object: `edit/render-chunks/${key}.mp4`,
});
const chunk = (key: string): PlannedChunk => ({ key, from: 0, to: 900, estSeconds: 10, cached: false });
const app = {} as App;

test("the head runs each chunk on a sign-in-free worker it forks, as many at once as it has slots, handing over only the job's URLs", async () => {
  const { dir, cleanup } = scratch("boat-cluster");
  try {
    const home = homeWith(dir, false);
    fs.writeFileSync(`${home}/farm/boat-machine.json`, JSON.stringify({ sandbox: "bx_h", name: "edit-farm" }));
    let now = NOW;
    hooks.now = () => now;
    hooks.demand = () => demand(0, 0);
    hooks.job = async (_app, _key, given) => job(given.key);
    hooks.landed = async () => true;
    // boat lets 4 sandboxes run: the head and 3 workers.
    const calls = mockBoat([], { maxActive: 4 });
    const cluster = new Cluster(home);
    await cluster.limits(true);
    expect(cluster.beat()).toEqual({ slots: 3, cores: 24, memoryBytes: 48e9 });
    await Promise.all(["k1", "k2", "k3"].map((key) => cluster.render(app, "edit/farm-snapshots/p/x.json", chunk(key), io())));
    const forks = calls.filter((one) => one[0] === "new");
    expect(forks).toHaveLength(3);
    // From the worker snapshot, with nothing of the account's, unrecorded, no way in, out to R2 alone.
    for (const flag of ["--from", BOAT.workerSnapshot, "--no-env", "--no-monitoring", "--inbound", "boat-only", "--network", "allow", "--allow", "*.r2.cloudflarestorage.com", "--environment", BOAT.env]) expect(forks[0]).toContain(flag);
    const runs = calls.filter((one) => one.includes("render-chunk"));
    expect(runs).toHaveLength(3);
    const sent = JSON.parse(Buffer.from(runs[0]!.at(-1)!, "base64").toString("utf8")) as ChunkJob;
    expect(Object.keys(sent).sort()).toEqual(["build", "chunk", "encoder", "media", "object", "put", "snapshot"]);
    // A fourth chunk reuses a free worker: no new fork.
    await cluster.render(app, "edit/farm-snapshots/p/x.json", chunk("k4"), io());
    expect(calls.filter((one) => one[0] === "new")).toHaveLength(3);
    // Idle three minutes: every worker deleted; five with nothing placed: the head stops itself.
    now += 3 * MIN + 1;
    await cluster.tick();
    expect(calls.filter((one) => one[0] === "delete").map((one) => one[1]).sort()).toEqual(["bx_w1", "bx_w2", "bx_w3"]);
    expect(cluster.boxes.size).toBe(0);
    expect(calls.some((one) => one[0] === "stop")).toBe(false);
    now += 2 * MIN;
    await cluster.tick();
    expect(calls.filter((one) => one[0] === "stop")).toEqual([["stop", "bx_h", "--json"]]);
    // Woken as it was, it takes chunks again; kicked, never.
    await cluster.render(app, "edit/farm-snapshots/p/x.json", chunk("k5"), io());
    await cluster.shutDown("it was kicked", true);
    expect(cluster.boxes.size).toBe(0);
    await expect(cluster.render(app, "edit/farm-snapshots/p/x.json", chunk("k6"), io())).rejects.toThrow("stopped");
  } finally {
    cleanup();
  }
});

test("a worker on another build is brought to the head's, and with no plan the head renders the chunk itself", async () => {
  const { dir, cleanup } = scratch("boat-build");
  try {
    const home = homeWith(dir, false);
    hooks.now = () => NOW;
    hooks.job = async (_app, _key, given) => job(given.key);
    hooks.landed = async () => true;
    let calls = mockBoat([], { version: "nightly-old" });
    let cluster = new Cluster(home);
    await cluster.render(app, "edit/farm-snapshots/p/x.json", chunk("k1"), io());
    expect(calls.filter((one) => one[0] === "push")).toHaveLength(1);
    expect(cluster.boxes.get("bx_w1")?.pushed).toBe(true);
    // No paid plan: no fork tried; the chunk is rendered on the head.
    calls = mockBoat([], { canStart: false });
    cluster = new Cluster(home);
    await cluster.limits(true);
    expect(cluster.slots()).toBe(1);
    const here: string[] = [];
    hooks.renderHere = async (_app, _key, given) => {
      here.push(given.key);
    };
    const said = io();
    await cluster.render(app, "edit/farm-snapshots/p/x.json", chunk("k2"), said);
    expect(here).toEqual(["k2"]);
    expect(calls.some((one) => one[0] === "new")).toBe(false);
    expect(said.lines[0]).toContain("rendered on the head");
  } finally {
    cleanup();
  }
});
