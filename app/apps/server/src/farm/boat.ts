// The farm's boat.dev machines (Sphe, Nov 30): Ubuntu VMs billed by the second, CPU only, that take export chunks
// (`sw-x264`) when the team's own machines can't finish the queue sooner. This is their provider: it runs on the one
// machine set up for it (`scripts/boat-farm.ts on`: the admin's, where the `boat` CLI is signed in), in a released
// build on the live relay only (dev never drives the farm), and every `TICK_MS` scales the pool to the queue
// (`farm/demand.ts` `queueDemand`).
//
// One machine, one sign-in. Accounts' refresh tokens rotate on every use, and reusing a replaced one revokes the
// whole chain (accounts docs/plan.md): forks of one signed-in snapshot would carry the same token, the first renewal
// would kill every other fork's, and a second would revoke them all. So the pool is a fixed set of `BOAT.most`
// sandboxes named `edit-farm-<n>`, each forked once from the template snapshot (`edit-farm-template`: Linux Edit
// installed, `edit host on`, signed out), signed in once by device code (Sphe approves each once:
// `scripts/boat-farm.ts add`), then stopped and resumed by demand. Each is its own device to accounts and its own
// machine row to the farm (`kind: "boat"`, `boatHere`), so a kicked one is revoked alone, and this provider deletes
// its sandbox too. Stopped, boat keeps a sandbox's disk 14 days and a sign-in lasts 30 days from its last use, so a
// machine not run for `BOAT.keepAliveMs` is woken for a few minutes (Edit renews its sign-in as it starts).
//
// What the provider does each tick, from `plan` (pure; tests drive it with the CLI mocked):
// - wanted = enough machines for the chunks the team's free machines can't take, at least `workPerMachineS` of
//   render each, at most `BOAT.most`; never past `boat limits` (active sandboxes, starts left this minute) nor
//   `BOAT.startsPerMinute`, and nothing at all while the account can't start machines (no paid plan yet: boat
//   answers `subscription_required`, said once in the log).
// - resume the stopped machines it needs (`--ttl`: boat stops one by itself an hour after its last extension, so a
//   provider gone, its Mac asleep, never leaves machines billing); extend those it keeps.
// - stop a machine with no chunk of its own once nothing has needed it for `idleStopMs`.
// - a machine that errs, won't resume, or doesn't report to the farm within `reportWithinMs` counts a failure (and
//   is stopped); after `failuresBeforeDelete` in a row it's deleted and said in the log (`add` makes a new one).
// - after each resume, the machine's Edit is asked to update itself (`/api/update` on its own loopback), since the
//   farm hands work only to machines on the build the task asks for.
//
// What boat machines never get: Claude (the template has no Claude Code; agent tasks are never placed on `kind:
// "boat"`), the boat account's stored secrets (`--no-env` at fork), connections in from the internet (`--inbound
// boat-only`), or any sign-in but their own revocable farm-worker one.
//
// To test once the $20 plan is paid: scripts/boat-farm.ts's top says exactly what Sphe runs, in order.

import { execFile } from "node:child_process";
import * as fs from "node:fs";

import type { App } from "../app.ts";
import * as diag from "../diag.ts";
import { writeAtomic } from "../files.ts";
import { machinesHook, type MachineRow } from "../footage_map.ts";
import { join, userHome } from "../paths.ts";
import * as relay from "../relay.ts";
import { RELEASE } from "../version.ts";
import { queueDemand } from "./demand.ts";

const MINUTE = 60_000;
const DAY = 24 * 60 * MINUTE;

/** The pool's numbers, in one place. */
export const BOAT = {
  /** The boat CLI (installed by boat.dev's own installer). */
  bin: join(userHome(), ".ascii", "bin", "boat"),
  /** Machines in the pool at most (~12 `large` is what the farm was sized on, Nov 30). */
  most: 12,
  /** 8 vCPU, 16 GB, twice `default`'s rate: one renders 60 s of 1080p `sw-x264` in about 21 s. */
  type: "large",
  /** Starts a minute at most, whatever `boat limits` allows ($20 plan: 12). */
  startsPerMinute: 12,
  /** A machine nothing has needed this long is stopped. */
  idleStopMs: 3 * MINUTE,
  /** Seconds of chunk render that make starting one more machine worth its start (about a minute to resume). */
  workPerMachineS: 120,
  /** Boat stops a machine by itself this long after its last start or extension. */
  ttlS: 3600,
  /** A kept machine's lifetime is extended again once this much of it has gone. */
  extendEveryMs: 20 * MINUTE,
  /** A machine not run this long is woken briefly (its disk and sign-in kept: see the top). */
  keepAliveMs: 10 * DAY,
  /** A resumed machine that hasn't reported to the farm this long after didn't start. */
  reportWithinMs: 5 * MINUTE,
  /** Failures in a row after which a machine is deleted. */
  failuresBeforeDelete: 3,
  /** The pool's sandboxes are named so; the template that every one was forked from. */
  prefix: "edit-farm-",
  template: "edit-farm-template",
};

/** How often the provider looks at the queue. */
export const TICK_MS = 20_000;

// ---------------------------------------------------------------------------
// The boat CLI.

export interface Ran {
  code: number;
  stdout: string;
  stderr: string;
}

/** Seams for tests: the boat CLI, the queue, the farm's machine rows and the clock. */
export const hooks = {
  run: (args: string[], timeoutMs = 120_000): Promise<Ran> =>
    new Promise((resolve) => {
      execFile(BOAT.bin, args, { timeout: timeoutMs, maxBuffer: 16 * 1024 * 1024, env: { ...process.env, BOAT_NO_UPDATE: "1" } }, (error, stdout, stderr) => {
        const code = error === null ? 0 : typeof (error as { code?: unknown }).code === "number" ? ((error as { code: number }).code) : 1;
        resolve({ code, stdout: String(stdout), stderr: String(stderr) || (error?.message ?? "") });
      });
    }),
  demand: () => queueDemand(),
  machines: (home: string): Promise<MachineRow[]> => machinesHook.list(home),
  now: () => Date.now(),
};

/** The CLI's JSON answer, or what it said when it refused (boat prints its errors as JSON too). */
function answer(ran: Ran): Record<string, unknown> {
  for (const text of [ran.stdout, ran.stderr]) {
    const line = text.trim().split("\n").reverse().find((one) => one.trim().startsWith("{"));
    if (line === undefined) continue;
    try {
      return JSON.parse(line) as Record<string, unknown>;
    } catch {
      // Not JSON.
    }
  }
  return {};
}

class BoatRefused extends Error {
  constructor(
    message: string,
    /** The account can't start machines (no plan, out of starts): not the machine's failure. */
    readonly account: boolean,
  ) {
    super(message);
  }
}

async function boat(args: string[], timeoutMs?: number): Promise<Record<string, unknown>> {
  const ran = await hooks.run([...args, "--json"], timeoutMs);
  const said = answer(ran);
  if (ran.code === 0 && said.event !== "error") return said;
  const code = typeof said.code === "string" ? said.code : "";
  const message = typeof said.error === "string" ? said.error.split("\n")[0]! : (ran.stderr.trim().split("\n")[0] ?? `boat ${args[0]} failed`);
  throw new BoatRefused(message, /billing|subscription|plan|limit|no_ready_machine/i.test(`${code} ${message}`));
}

/** A sandbox as `boat list --json` gives it (the parts read here). */
export interface Sandbox {
  id: string;
  name: string;
  state: string;
}

export type Up = "up" | "starting" | "stopped" | "stopping" | "error";

/** Boat's states, as the provider counts them. */
export function upOf(state: string): Up {
  if (state === "ready" || state === "idle" || state === "running") return "up";
  if (state === "stopped") return "stopped";
  if (state === "stopping") return "stopping";
  if (state === "error" || state === "failed") return "error";
  return "starting";
}

export async function listPool(): Promise<Sandbox[]> {
  const said = await boat(["list", "--all"]);
  const all = Array.isArray(said.sandboxes) ? (said.sandboxes as Sandbox[]) : [];
  return all.filter((one) => typeof one.id === "string" && typeof one.name === "string" && one.name.startsWith(BOAT.prefix) && one.name !== BOAT.template);
}

export interface Limits {
  canStart: boolean;
  why: string | null;
  /** Sandboxes that may run at once, and how many run now (all of the account's). */
  maxActive: number;
  active: number;
  /** Starts left this minute. */
  startsLeft: number;
  /** Whether `BOAT.type` machines may be started. */
  typeOk: boolean;
}

export async function limits(): Promise<Limits> {
  const said = await boat(["limits"]);
  const starts = (said.starts as { minute?: { remaining?: unknown } } | undefined)?.minute?.remaining;
  const types = Array.isArray(said.machineTypes) ? (said.machineTypes as { type?: unknown; available?: unknown; reason?: unknown }[]) : [];
  const type = types.find((one) => one.type === BOAT.type);
  const blocked = typeof said.startBlockedReason === "string" ? said.startBlockedReason : typeof said.blockedReason === "string" ? said.blockedReason : null;
  return {
    canStart: said.canStart === true,
    why: said.canStart === true ? (type?.available === false ? (typeof type.reason === "string" ? type.reason : `${BOAT.type} machines aren't available`) : null) : (blocked ?? "boat says no machine may start"),
    maxActive: Number(said.maxActiveSandboxes ?? 0),
    active: Number(said.activeSandboxes ?? 0),
    startsLeft: typeof starts === "number" ? starts : 0,
    typeOk: type === undefined || type.available === true,
  };
}

// ---------------------------------------------------------------------------
// The plan (pure).

/** What the provider keeps of each machine, across ticks and restarts (`<home>/farm/boat.json`). */
export interface Kept {
  failures: number;
  /** When it last ran (resumed, or seen up). */
  lastRunAt: number;
  /** When it was last resumed by this provider (null: not since it last stopped). */
  startedAt: number | null;
  /** When the queue last needed it. */
  neededAt: number;
  /** When its lifetime was last extended. */
  extendedAt: number;
}

export interface Machine extends Kept {
  id: string;
  name: string;
  up: Up;
  /** Its farm row: kicked by an admin, running a chunk, when it last reported (null: no row yet). */
  kicked: boolean;
  busy: boolean;
  seenAt: number | null;
}

export interface Demand {
  chunkTasksWaiting: number;
  chunkSecondsWaiting: number;
  ownMachinesFree: number;
}

export interface Plan {
  /** Running machines kept for the queue (needed now). */
  keep: string[];
  resume: string[];
  stop: string[];
  remove: string[];
  extend: string[];
  /** Machines that failed this tick (stopped, a failure counted). */
  failed: string[];
  /** Why nothing could start, when something was wanted. */
  held: string | null;
}

/** Machines the queue wants: enough for the chunks the team's free machines won't take, `workPerMachineS` each at least. */
export function wanted(demand: Demand): number {
  const over = Math.max(0, demand.chunkTasksWaiting - demand.ownMachinesFree);
  if (over === 0) return 0;
  const byWork = Math.max(1, Math.ceil(Math.max(0, demand.chunkSecondsWaiting) / BOAT.workPerMachineS));
  return Math.min(BOAT.most, over, byWork);
}

/** What to do now with `pool` for `demand` within `limit`, `startsLastMinute` starts already made (see the top). */
export function plan(pool: Machine[], demand: Demand, limit: Limits | null, startsLastMinute: number, now: number): Plan {
  const out: Plan = { keep: [], resume: [], stop: [], remove: [], extend: [], failed: [], held: null };
  const live = pool.filter((one) => {
    if (one.kicked || one.failures >= BOAT.failuresBeforeDelete) {
      out.remove.push(one.id);
      return false;
    }
    return true;
  });
  // Started and never reported, or in error: a failure, and stopped.
  for (const one of live) {
    const late = (one.up === "up" || one.up === "starting") && one.startedAt !== null && now - one.startedAt > BOAT.reportWithinMs && (one.seenAt === null || one.seenAt < one.startedAt);
    if (late || one.up === "error") out.failed.push(one.id);
  }
  const ok = live.filter((one) => !out.failed.includes(one.id));
  const running = ok.filter((one) => one.up === "up" || one.up === "starting");
  const want = wanted(demand);
  // The ones kept: busy first, then the longest running (warm, with footage), up to what's wanted.
  const kept = new Set([...running].sort((a, b) => Number(b.busy) - Number(a.busy) || (a.startedAt ?? a.lastRunAt) - (b.startedAt ?? b.lastRunAt)).slice(0, want).map((one) => one.id));
  for (const one of running) {
    if (one.busy) kept.add(one.id);
    if (kept.has(one.id)) {
      out.keep.push(one.id);
      if (now - one.extendedAt >= BOAT.extendEveryMs) out.extend.push(one.id);
    } else if (now - Math.max(one.neededAt, one.startedAt ?? 0) >= BOAT.idleStopMs) out.stop.push(one.id);
  }
  // More wanted than running: resume stopped machines, the most recently run first (nearest the build), within limits.
  const stopped = ok.filter((one) => one.up === "stopped").sort((a, b) => b.lastRunAt - a.lastRunAt);
  const keepAlive = stopped.filter((one) => now - one.lastRunAt >= BOAT.keepAliveMs);
  const more = Math.max(0, want - running.length);
  const asked = [...stopped.slice(0, more), ...keepAlive.filter((one) => !stopped.slice(0, more).includes(one))];
  if (asked.length === 0) return out;
  if (limit === null || !limit.canStart || !limit.typeOk) {
    out.held = limit === null ? "boat didn't answer" : (limit.why ?? "boat says no machine may start");
    return out;
  }
  const room = Math.min(limit.startsLeft, BOAT.startsPerMinute - startsLastMinute, limit.maxActive - limit.active);
  out.resume = asked.slice(0, Math.max(0, room)).map((one) => one.id);
  if (out.resume.length < asked.length) out.held = "boat's limits: more machines wait for the next minute";
  return out;
}

// ---------------------------------------------------------------------------
// The provider.

interface State {
  /** Set by `scripts/boat-farm.ts on|off`: whether this machine drives the pool. */
  on: boolean;
  machines: Record<string, Kept>;
}

const stateFile = (home: string): string => join(home, "farm", "boat.json");

export function readState(home: string): State {
  try {
    const value = JSON.parse(fs.readFileSync(stateFile(home), "utf8")) as Partial<State>;
    return { on: value.on === true, machines: typeof value.machines === "object" && value.machines !== null ? value.machines : {} };
  } catch {
    return { on: false, machines: {} };
  }
}

function writeState(home: string, state: State): void {
  fs.mkdirSync(join(home, "farm"), { recursive: true });
  writeAtomic(stateFile(home), JSON.stringify(state, null, 1));
}

/** Starts made in the last minute (boat's per-minute limit, and `BOAT.startsPerMinute`). */
const starts: number[] = [];
/** What was last said of why nothing could start (said once, not every tick). */
let saidHeld: string | null = null;

/** After a resume: the machine's own Edit asked to update itself once it answers (it serves on its own loopback). */
export const AFTER_RESUME =
  "for i in $(seq 1 60); do curl -fsS http://127.0.0.1:7700/api/health >/dev/null 2>&1 && break; sleep 2; done; curl -fsS -X POST http://127.0.0.1:7700/api/update >/dev/null 2>&1 || true";

/** One look at the queue and the pool, and what it calls for done (see the top). */
export async function tick(home: string): Promise<Plan | null> {
  const state = readState(home);
  if (!state.on) return null;
  const now = hooks.now();
  const sandboxes = await listPool();
  let rows: MachineRow[] = [];
  try {
    rows = await hooks.machines(home);
  } catch (error) {
    diag.warn("farm", `boat: the farm's machines didn't answer (${diag.messageOf(error)}); none counted busy`);
  }
  const pool: Machine[] = sandboxes.map((box) => {
    const kept = state.machines[box.id] ?? { failures: 0, lastRunAt: now, startedAt: null, neededAt: 0, extendedAt: 0 };
    const row = rows.find((one) => one.kind === "boat" && one.label === box.name);
    const up = upOf(box.state);
    const seenAt = row?.lastSeen ?? null;
    // Reported since it was started: it works, whatever came before.
    const failures = kept.startedAt !== null && seenAt !== null && seenAt >= kept.startedAt ? 0 : kept.failures;
    return { ...kept, failures, lastRunAt: up === "up" ? now : kept.lastRunAt, id: box.id, name: box.name, up, kicked: row?.status === "kicked", busy: (row?.tasks?.length ?? 0) > 0, seenAt };
  });
  while (starts.length > 0 && now - starts[0]! >= MINUTE) starts.shift();
  const demand = hooks.demand();
  const wantsStart = pool.some((one) => one.up === "stopped") && (wanted(demand) > 0 || pool.some((one) => now - one.lastRunAt >= BOAT.keepAliveMs));
  let limit: Limits | null = null;
  if (wantsStart) {
    try {
      limit = await limits();
    } catch (error) {
      diag.warn("farm", `boat limits: ${diag.messageOf(error)}`);
    }
  }
  const todo = plan(pool, demand, limit, starts.length, now);
  const machines: Record<string, Kept> = {};
  const byId = new Map(pool.map((one) => [one.id, one]));
  for (const one of pool) machines[one.id] = { failures: one.failures, lastRunAt: one.lastRunAt, startedAt: one.up === "stopped" ? null : one.startedAt, neededAt: one.neededAt, extendedAt: one.extendedAt };
  const step = async (what: string, id: string, args: string[]) => {
    try {
      await boat(args);
      return true;
    } catch (error) {
      diag.warn("farm", `boat ${what} ${byId.get(id)?.name ?? id}: ${diag.messageOf(error)}`);
      if (!(error instanceof BoatRefused && error.account)) machines[id]!.failures += 1;
      return false;
    }
  };
  for (const id of todo.remove) {
    const one = byId.get(id)!;
    diag.warn("farm", `boat: ${one.name} ${one.kicked ? "was kicked" : `failed ${one.failures} times in a row`}: deleted (scripts/boat-farm.ts add makes another)`);
    if (await step("delete", id, ["delete", id, "--yes"])) delete machines[id];
  }
  for (const id of todo.failed) {
    machines[id]!.failures += 1;
    diag.warn("farm", `boat: ${byId.get(id)!.name} ${byId.get(id)!.up === "error" ? "is in error" : "never reported to the farm"}: stopped (${machines[id]!.failures} failures)`);
    await step("stop", id, ["stop", id]);
    machines[id]!.startedAt = null;
  }
  for (const id of todo.stop) {
    if (await step("stop", id, ["stop", id])) machines[id]!.startedAt = null;
  }
  for (const id of todo.extend) {
    if (await step("extend", id, ["extend", id, "--ttl", String(BOAT.ttlS)])) machines[id]!.extendedAt = now;
  }
  for (const id of todo.resume) {
    starts.push(now);
    if (!(await step("resume", id, ["resume", id, "--no-wait", "--ttl", String(BOAT.ttlS)]))) continue;
    Object.assign(machines[id]!, { startedAt: now, lastRunAt: now, neededAt: now, extendedAt: now });
    // Not waited on: the machine's Edit updates itself once it answers.
    void hooks.run(["exec", id, "--detach", "--", "sh", "-c", AFTER_RESUME]).catch(() => {});
  }
  for (const id of todo.keep) machines[id]!.neededAt = now;
  if (todo.held !== saidHeld) {
    if (todo.held !== null) diag.info("farm", `boat: ${todo.held}`);
    saidHeld = todo.held;
  }
  writeState(home, { on: true, machines });
  return todo;
}

/** Whether this server may drive the pool: a released build on the live relay, with the boat CLI here. */
export function mayProvide(): boolean {
  return RELEASE && relay.url() === relay.DEFAULT_RELAY && fs.existsSync(BOAT.bin);
}

/** Runs the provider every `TICK_MS` on this server, when it's the one set up for it (see the top). */
export function startBoat(app: App): () => void {
  if (!mayProvide()) return () => {};
  let running = false;
  const timer = setInterval(() => {
    if (running || !readState(app.store.home).on) return;
    running = true;
    tick(app.store.home)
      .catch((error: unknown) => diag.warn("farm", `boat: ${diag.messageOf(error)}`))
      .finally(() => (running = false));
  }, TICK_MS);
  timer.unref?.();
  return () => clearInterval(timer);
}

/** On a boat machine: its sandbox, as the setup wrote it (`<home>/farm/boat-machine.json`); null on any other. The farm's heartbeat names the machine by it, with `kind: "boat"`. */
export function boatHere(home: string): { sandbox: string; name: string } | null {
  try {
    const value = JSON.parse(fs.readFileSync(join(home, "farm", "boat-machine.json"), "utf8")) as { sandbox?: unknown; name?: unknown };
    return typeof value.sandbox === "string" && typeof value.name === "string" ? { sandbox: value.sandbox, name: value.name } : null;
  } catch {
    return null;
  }
}

/** For tests. */
export function reset(): void {
  starts.length = 0;
  saidHeld = null;
}
