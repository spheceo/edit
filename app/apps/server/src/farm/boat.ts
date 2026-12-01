// The farm's boat.dev cluster (Sphe, Nov 30: "a sign in for each machine is ridiculous, we treat the boat cluster as
// one big machine that needs one sign in"). boat.dev machines are Ubuntu VMs billed by the second, CPU only; the
// cluster takes export chunks (`sw-x264`) when the team's own machines can't finish the queue sooner.
//
// One machine, one sign-in. Accounts' refresh tokens rotate on every use, and reusing a replaced one revokes the
// whole chain (accounts docs/plan.md), so a signed-in machine is never forked. The cluster is:
// - the head (`BOAT.head`): the only signed-in VM. Its Edit is the farm machine `kind: "boat"` with `slots` (the
//   workers it may run: `Cluster.slots`), so the queue places up to that many chunks on it at once
//   (editFarmPlace.ts in the accounts repo) and its worker (worker.ts) claims them all. Each chunk it runs on a worker:
//   it asks the relay, as its signed-in self, for short-lived URLs of just what that chunk reads and where it goes
//   (export_farm.ts `chunkJob`), and runs `edit render-chunk <job>` there (`renderJob`).
// - workers: forks of the snapshot `BOAT.workerSnapshot` (Linux Edit, Mesa; never signed in, no Edit secrets, no
//   boat credentials, `--no-env`), made as the head's chunks need them up to `slots`, within `boat limits` and
//   `BOAT.startsPerMinute`, deleted `BOAT.idleStopMs` after their last chunk. They open connections to R2 alone
//   (`BOAT.r2`) and none come in (`--inbound boat-only`); boat keeps no record of what they run (`--no-monitoring`),
//   and a job's URLs last an hour (footage six). A worker on another build than the head is brought to the head's
//   (its binaries pushed), and the snapshot saved again from it once it's idle.
// - The head stops itself once nothing has been placed on it for `BOAT.headIdleMs` and the queue has no chunks
//   waiting, its workers deleted first.
//
// Credentials, the smallest exposure chosen: the head holds a boat API key limited to the cluster's environment
// (`BOAT.env`, `boat api-key create --env`), since forking needs one; workers hold none. Waking the head is the
// provider's, below: the only thing on a Mac that needs boat's own sign-in.
//
// The provider (`startBoat`), on the one machine set up for it (`scripts/boat-farm.ts on`: the admin's, where the
// `boat` CLI is signed in), in a released build on the live relay only. Every `TICK_MS`:
// - the head stopped and chunks waiting that the team's free machines won't take (`farm/demand.ts`), or the head not
//   run for `BOAT.keepAliveMs` (its sign-in lasts 30 days from its last use; boat keeps a stopped disk 14): resumed,
//   within `boat limits` (nothing while the account can't start machines: said once), and asked to update itself.
// - the head started and never reporting to the farm within `reportWithinMs`, or up and silent that long: stopped
//   with its workers (a failure counted; after `failuresBeforeRest` in a row it's left an hour).
// - the cluster's machine kicked: every VM of it deleted (`setup` makes it again), and the head stops claiming at once
//   (worker.ts `onRemoved` → `Cluster.shutDown`).
//
// What boat machines never get: Claude (agent tasks are never placed on `kind: "boat"`), the boat account's stored
// secrets (`--no-env`), connections in from the internet. Tests drive all of it with the boat CLI mocked.
//
// To test once boat's plan is paid: scripts/boat-farm.ts's top says exactly what Sphe runs, in order.

import { execFile } from "node:child_process";
import * as fs from "node:fs";
import * as path from "node:path";

import type { App } from "../app.ts";
import * as cloud from "../cloud.ts";
import * as diag from "../diag.ts";
import * as exportFarm from "../export_farm.ts";
import { writeAtomic } from "../files.ts";
import { machinesHook, type MachineRow } from "../footage_map.ts";
import { join, userHome } from "../paths.ts";
import * as relay from "../relay.ts";
import { BUILD, RELEASE } from "../version.ts";
import { queueDemand } from "./demand.ts";
import type { TaskIo } from "./worker.ts";

const MINUTE = 60_000;
const DAY = 24 * 60 * MINUTE;

/** The cluster's numbers, in one place. */
export const BOAT = {
  /** The boat CLI: boat.dev's installer's place on a Mac; on the head, the one boat's VMs carry on PATH. */
  bin: fs.existsSync(join(userHome(), ".ascii", "bin", "boat")) ? join(userHome(), ".ascii", "bin", "boat") : "boat",
  /** Workers at most (~12 `large` is what the farm was sized on, Nov 30). */
  most: 12,
  /** A worker: 8 vCPU, 16 GB, twice `default`'s rate; one renders 60 s of 1080p `sw-x264` in about 21 s. */
  workerType: "large",
  workerCores: 8,
  workerMemory: 16e9,
  /** Starts a minute at most, whatever `boat limits` allows ($20 plan: 12). */
  startsPerMinute: 12,
  /** A worker without a chunk this long is deleted. */
  idleStopMs: 3 * MINUTE,
  /** The head stops itself once nothing was placed on it this long and no chunk waits. */
  headIdleMs: 5 * MINUTE,
  /** Seconds of chunk render that make waking the head worth it with nothing else free (about a minute to resume). */
  workPerWake: 60,
  /** Boat stops a VM by itself this long after its last start or extension: a head or worker left behind stops. */
  ttlS: 3600,
  /** A VM kept is extended again once this much of its lifetime has gone. */
  extendEveryMs: 20 * MINUTE,
  /** A head not run this long is woken briefly (its disk and sign-in kept: see the top). */
  keepAliveMs: 10 * DAY,
  /** A resumed head that hasn't reported to the farm this long after didn't start; an up one silent this long is stuck. */
  reportWithinMs: 5 * MINUTE,
  /** Failed wakes in a row after which the provider leaves the head an hour. */
  failuresBeforeRest: 3,
  restMs: 60 * MINUTE,
  /** A chunk's render on a worker gives up after this long (s). */
  chunkS: 1800,
  /** The cluster's VMs and snapshot, and the boat environment they're in (an empty one: nothing of the account's). */
  head: "edit-farm-head",
  workerPrefix: "edit-farm-worker-",
  workerSnapshot: "edit-farm-worker",
  env: "edit-farm",
  /** Where a worker may connect: R2, for its job's URLs. */
  r2: ["*.r2.cloudflarestorage.com"],
  /** Edit on a worker (scripts/boat-farm.ts installs it there). */
  workerEdit: "/home/user/.local/bin/edit",
};

/** How often the provider looks at the queue, and the head at its workers. */
export const TICK_MS = 20_000;
/** How often a chunk with no worker to wait for looks again for one to make. */
const LOOK_MS = 5_000;

/** Waits `ms`, or until `signal` stops it (then throws its reason). */
function pause(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    const quit = () => {
      clearTimeout(timer);
      reject(signal.reason instanceof Error ? signal.reason : new Error("cancelled"));
    };
    const timer = setTimeout(() => {
      signal.removeEventListener("abort", quit);
      resolve();
    }, ms);
    signal.addEventListener("abort", quit, { once: true });
  });
}

// ---------------------------------------------------------------------------
// The boat CLI.

export interface Ran {
  code: number;
  stdout: string;
  stderr: string;
}

/** Seams for tests: the boat CLI, the queue, the farm's machine rows, a chunk's job and the clock. */
export const hooks = {
  run: (args: string[], timeoutMs = 120_000, signal?: AbortSignal): Promise<Ran> =>
    new Promise((resolve) => {
      execFile(BOAT.bin, args, { timeout: timeoutMs, maxBuffer: 16 * 1024 * 1024, env: { ...process.env, BOAT_NO_UPDATE: "1" }, ...(signal === undefined ? {} : { signal }) }, (error, stdout, stderr) => {
        const code = error === null ? 0 : typeof (error as { code?: unknown }).code === "number" ? ((error as { code: number }).code) : 1;
        resolve({ code, stdout: String(stdout), stderr: String(stderr) || (error?.message ?? "") });
      });
    }),
  demand: () => queueDemand(),
  machines: (home: string): Promise<MachineRow[]> => machinesHook.list(home),
  job: (app: App, snapshotKey: string, chunk: exportFarm.PlannedChunk, signal: AbortSignal) => exportFarm.chunkJob(app, snapshotKey, chunk, signal),
  landed: async (job: exportFarm.ChunkJob): Promise<boolean> => (await cloud.head(job.object)) !== null,
  renderHere: (app: App, snapshotKey: string, chunk: exportFarm.PlannedChunk, signal: AbortSignal) => exportFarm.renderChunk(app, snapshotKey, chunk, "sw-x264", signal),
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

export class BoatRefused extends Error {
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

/** Boat's states, as the cluster counts them. */
export function upOf(state: string): Up {
  if (state === "ready" || state === "idle" || state === "running") return "up";
  if (state === "stopped") return "stopped";
  if (state === "stopping") return "stopping";
  if (state === "error" || state === "failed") return "error";
  return "starting";
}

/** The cluster's sandboxes (the head and its workers). */
export async function listCluster(): Promise<Sandbox[]> {
  const said = await boat(["list", "--all"]);
  const all = Array.isArray(said.sandboxes) ? (said.sandboxes as Sandbox[]) : [];
  return all.filter((one) => typeof one.id === "string" && typeof one.name === "string" && (one.name === BOAT.head || one.name.startsWith(BOAT.workerPrefix)));
}

export interface Limits {
  canStart: boolean;
  why: string | null;
  /** Sandboxes that may run at once, and how many run now (all of the account's). */
  maxActive: number;
  active: number;
  /** Starts left this minute. */
  startsLeft: number;
  /** Whether workers' type may be started. */
  typeOk: boolean;
}

export async function limits(): Promise<Limits> {
  const said = await boat(["limits"]);
  const starts = (said.starts as { minute?: { remaining?: unknown } } | undefined)?.minute?.remaining;
  const types = Array.isArray(said.machineTypes) ? (said.machineTypes as { type?: unknown; available?: unknown; reason?: unknown }[]) : [];
  const type = types.find((one) => one.type === BOAT.workerType);
  const blocked = typeof said.startBlockedReason === "string" ? said.startBlockedReason : typeof said.blockedReason === "string" ? said.blockedReason : null;
  return {
    canStart: said.canStart === true,
    why: said.canStart === true ? (type?.available === false ? (typeof type.reason === "string" ? type.reason : `${BOAT.workerType} machines aren't available`) : null) : (blocked ?? "boat says no machine may start"),
    maxActive: Number(said.maxActiveSandboxes ?? 0),
    active: Number(said.activeSandboxes ?? 0),
    startsLeft: typeof starts === "number" ? starts : 0,
    typeOk: type === undefined || type.available === true,
  };
}

const idOf = (value: Record<string, unknown>): string | null => (typeof value.id === "string" ? value.id : (JSON.stringify(value).match(/"(bx_[a-z0-9]+)"/)?.[1] ?? null));

// ---------------------------------------------------------------------------
// The head: its workers, one chunk on each at a time.

/** A worker VM, as the head keeps it. */
interface Box {
  id: string;
  name: string;
  /** Running a chunk now. */
  busy: boolean;
  /** When its last chunk ended (or it was made). */
  idleSince: number;
  extendedAt: number;
  /** It was brought to the head's build by hand: the snapshot is saved again from it once it's idle. */
  pushed: boolean;
}

/** What the head says of the cluster each heartbeat (farm/index.ts `beatArgs`). */
export interface ClusterBeat {
  slots: number;
  cores: number;
  memoryBytes: number;
}

export class Cluster {
  readonly boxes = new Map<string, Box>();
  /** Leases waiting for a worker, oldest first. */
  private queue: { take: (box: Box) => void; fail: (error: Error) => void }[] = [];
  /** Workers being made. */
  private making = 0;
  /** Starts made in the last minute. */
  private starts: number[] = [];
  private limit: { value: Limits | null; at: number } = { value: null, at: 0 };
  /** When a chunk was last placed on or run by the head. */
  lastWork: number;
  private stopped = false;
  /** When the head's own lifetime was last extended (boat stops it an hour after). */
  private extendedAt: number;
  private timer: ReturnType<typeof setInterval> | null = null;
  private ticking = false;
  /** The snapshot is being saved again (one at a time). */
  private saving = false;

  constructor(private readonly home: string) {
    this.lastWork = hooks.now();
    this.extendedAt = hooks.now();
  }

  /** Workers it may run now: `BOAT.most`, within boat's active sandboxes (the head is one); at least 1 (the head renders itself when no worker can be had). */
  slots(): number {
    const limit = this.limit.value;
    if (limit === null) return BOAT.most;
    if (!limit.canStart || !limit.typeOk) return 1;
    return Math.max(1, Math.min(BOAT.most, limit.maxActive - 1));
  }

  beat(): ClusterBeat {
    const slots = this.slots();
    return { slots, cores: slots * BOAT.workerCores, memoryBytes: slots * BOAT.workerMemory };
  }

  /** Boat's limits, read again once a minute at most. */
  async limits(force = false): Promise<Limits | null> {
    if (!force && this.limit.value !== null && hooks.now() - this.limit.at < MINUTE) return this.limit.value;
    try {
      this.limit = { value: await limits(), at: hooks.now() };
    } catch (error) {
      diag.warn("farm", `boat limits: ${diag.messageOf(error)}`);
    }
    return this.limit.value;
  }

  /** Starts the head's own look every `TICK_MS`: idle workers deleted, kept ones extended, the head stopped when there's nothing. Workers left by an earlier run go first. */
  start(): void {
    if (this.timer !== null) return;
    void (async () => {
      try {
        for (const one of await listCluster()) if (one.name.startsWith(BOAT.workerPrefix)) await boat(["delete", one.id, "--yes"]);
      } catch (error) {
        diag.warn("farm", `boat: clearing workers left behind: ${diag.messageOf(error)}`);
      }
      await this.limits(true);
    })();
    this.timer = setInterval(() => {
      if (this.ticking) return;
      this.ticking = true;
      void this.tick()
        .catch((error: unknown) => diag.warn("farm", `boat cluster: ${diag.messageOf(error)}`))
        .finally(() => (this.ticking = false));
    }, TICK_MS);
    this.timer.unref?.();
  }

  /**
   * Renders one chunk on a worker (`edit render-chunk` with its job's URLs alone), or here when boat won't start a
   * worker (its plan, its limits). A chunk already in R2 is left as it is.
   */
  async render(app: App, snapshotKey: string, chunk: exportFarm.PlannedChunk, io: TaskIo): Promise<void> {
    this.lastWork = hooks.now();
    const job = await hooks.job(app, snapshotKey, chunk, io.signal);
    if (job === null) return;
    let box: Box;
    try {
      box = await this.lease(io.signal);
    } catch (error) {
      if (!(error instanceof BoatRefused && error.account)) throw error;
      io.log(`rendered on the head: ${error.message}`);
      return hooks.renderHere(app, snapshotKey, chunk, io.signal);
    }
    io.log(`on ${box.name}`);
    try {
      await this.exec(box, job, io.signal);
    } finally {
      this.giveBack(box);
    }
    if (!(await hooks.landed(job))) throw new Error(`${box.name} finished but the chunk isn't in the cloud`);
  }

  /**
   * A free worker, made if none is and there's room; else the first given back. Ends when one is had, the cluster
   * stops, or `signal` stops the task; with no worker at all and none to be made this minute, it looks again every
   * `LOOK_MS`.
   */
  async lease(signal: AbortSignal): Promise<Box> {
    for (;;) {
      if (this.stopped) throw new Error("the boat cluster was stopped");
      if (signal.aborted) throw signal.reason instanceof Error ? signal.reason : new Error("cancelled");
      const free = [...this.boxes.values()].find((box) => !box.busy);
      if (free !== undefined) {
        free.busy = true;
        return free;
      }
      if (this.boxes.size + this.making < this.slots()) {
        const now = hooks.now();
        while (this.starts.length > 0 && now - this.starts[0]! >= MINUTE) this.starts.shift();
        const limit = await this.limits();
        if (limit !== null && (!limit.canStart || !limit.typeOk)) {
          if (this.boxes.size + this.making === 0) throw new BoatRefused(limit.why ?? "boat says no machine may start", true);
        } else if (this.starts.length < BOAT.startsPerMinute && (limit === null || Math.min(limit.startsLeft, limit.maxActive - limit.active) > 0)) {
          this.starts.push(now);
          this.making += 1;
          try {
            const box = await this.fork();
            box.busy = true;
            this.boxes.set(box.id, box);
            return box;
          } catch (error) {
            this.limit.at = 0;
            if (this.boxes.size === 0) throw error;
            diag.warn("farm", `boat: making a worker: ${diag.messageOf(error)}; waiting for one of the others`);
          } finally {
            this.making -= 1;
          }
        }
      }
      if (this.boxes.size + this.making === 0) {
        await pause(LOOK_MS, signal);
        continue;
      }
      // Ends when a worker is given back (giveBack hands it straight over), the cluster stops, or the task does.
      return new Promise<Box>((resolve, reject) => {
        const quit = () => {
          this.queue = this.queue.filter((one) => one !== waiter);
          reject(signal.reason instanceof Error ? signal.reason : new Error("cancelled"));
        };
        const waiter = {
          take: (box: Box) => {
            signal.removeEventListener("abort", quit);
            resolve(box);
          },
          fail: (error: Error) => {
            signal.removeEventListener("abort", quit);
            reject(error);
          },
        };
        signal.addEventListener("abort", quit, { once: true });
        this.queue.push(waiter);
      });
    }
  }

  giveBack(box: Box): void {
    const next = this.queue.shift();
    if (next !== undefined && this.boxes.has(box.id) && !this.stopped) {
      next.take(box);
      return;
    }
    box.busy = false;
    box.idleSince = hooks.now();
  }

  /** A new worker from the snapshot, on the head's build (its binaries pushed when the snapshot's are another's). */
  private async fork(): Promise<Box> {
    const name = `${BOAT.workerPrefix}${hooks.now().toString(36)}${Math.floor(Math.random() * 1296).toString(36)}`;
    const made = await boat(
      ["new", "--from", BOAT.workerSnapshot, "--type", BOAT.workerType, "--name", name, "--environment", BOAT.env, "--no-env", "--no-monitoring", "--inbound", "boat-only", "--network", "allow", ...BOAT.r2.flatMap((host) => ["--allow", host]), "--ttl", String(BOAT.ttlS), "--wait"],
      10 * MINUTE,
    );
    const id = idOf(made);
    if (id === null) throw new Error("boat didn't say the new worker's id");
    const box: Box = { id, name, busy: false, idleSince: hooks.now(), extendedAt: hooks.now(), pushed: false };
    const version = await hooks.run(["exec", id, "--timeout", "60", "--", BOAT.workerEdit, "--version"], 90_000);
    if (version.code !== 0 || !version.stdout.includes(BUILD)) {
      // The snapshot is another build's: this one is given the head's own Edit (its folder: edit, edit-ffmpeg, edit-ffprobe).
      const pushed = await hooks.run(["push", id, path.dirname(process.execPath), "--to", path.dirname(BOAT.workerEdit)], 10 * MINUTE);
      if (pushed.code !== 0) {
        await boat(["delete", id, "--yes"]).catch(() => {});
        throw new Error(`bringing ${name} to ${BUILD}: ${pushed.stderr.trim().split("\n")[0] ?? "boat push failed"}`);
      }
      box.pushed = true;
      diag.info("farm", `boat: ${name} brought to ${BUILD} (the worker snapshot is saved again once it's idle)`);
    }
    diag.info("farm", `boat: ${name} made (${this.boxes.size + 1} workers)`);
    return box;
  }

  /** `edit render-chunk` on `box` with `job` (its URLs: never logged). Ends when it does, after `BOAT.chunkS`, or `signal` stops it there too. */
  private async exec(box: Box, job: exportFarm.ChunkJob, signal: AbortSignal): Promise<void> {
    const encoded = Buffer.from(JSON.stringify(job)).toString("base64");
    const ran = await hooks.run(["exec", box.id, "--timeout", String(BOAT.chunkS), "--", BOAT.workerEdit, "render-chunk", encoded], (BOAT.chunkS + 60) * 1000, signal);
    if (signal.aborted) {
      // Stopped here: its render there too.
      void hooks.run(["exec", box.id, "--timeout", "30", "--", "pkill", "-f", "edit render-chunk"]).catch(() => {});
      throw signal.reason instanceof Error ? signal.reason : new Error("cancelled");
    }
    if (ran.code !== 0) throw new Error(`${box.name}: ${diag.scrub(ran.stderr.trim().split("\n").at(-1) ?? `exit ${ran.code}`)}`);
  }

  /** One look: idle workers deleted (or saved as the snapshot first), kept ones extended, and the head stopped when nothing wants it. */
  async tick(): Promise<void> {
    if (this.stopped) return;
    const now = hooks.now();
    for (const box of [...this.boxes.values()]) {
      if (box.busy) {
        if (now - box.extendedAt >= BOAT.extendEveryMs) {
          await boat(["extend", box.id, "--ttl", String(BOAT.ttlS)]).then(() => (box.extendedAt = now), (error: unknown) => diag.warn("farm", `boat extend ${box.name}: ${diag.messageOf(error)}`));
        }
        continue;
      }
      if (now - box.idleSince < BOAT.idleStopMs) continue;
      this.boxes.delete(box.id);
      if (box.pushed && !this.saving) await this.saveSnapshot(box);
      await boat(["delete", box.id, "--yes"]).catch((error: unknown) => diag.warn("farm", `boat delete ${box.name}: ${diag.messageOf(error)}`));
    }
    if (now - this.extendedAt >= BOAT.extendEveryMs) {
      const here = boatHere(this.home);
      if (here !== null) await boat(["extend", here.sandbox, "--ttl", String(BOAT.ttlS)]).then(() => (this.extendedAt = now), (error: unknown) => diag.warn("farm", `boat: extending the head: ${diag.messageOf(error)}`));
    }
    const demand = hooks.demand();
    if ((await this.runningHere()) > 0 || demand.chunkTasksWaiting > 0) this.lastWork = now;
    if (this.boxes.size === 0 && this.making === 0 && now - this.lastWork >= BOAT.headIdleMs) await this.shutDown("nothing wants it");
  }

  /** Tasks the head runs now (its worker claims what's placed on it at once). */
  private async runningHere(): Promise<number> {
    const { current } = await import("./index.ts");
    return current()?.running.size ?? 0;
  }

  /** A worker brought to the head's build becomes the snapshot new workers come from (its Edit's, nothing else of its). */
  private async saveSnapshot(box: Box): Promise<void> {
    this.saving = true;
    try {
      await boat(["exec", box.id, "--timeout", "60", "--", "sh", "-c", "rm -rf ~/.edit"]);
      await boat(["stop", box.id], 10 * MINUTE);
      await boat(["snapshot", box.id, BOAT.workerSnapshot], 10 * MINUTE);
      diag.info("farm", `boat: the worker snapshot is ${BUILD}'s now`);
    } catch (error) {
      diag.warn("farm", `boat: saving the worker snapshot from ${box.name}: ${diag.messageOf(error)}`);
    } finally {
      this.saving = false;
    }
  }

  /**
   * The cluster ends here: every worker deleted, then the head stopped. Kicked (`forGood`), it takes nothing more in
   * this run; idle, it carries on as it was should the head come back as it was (the provider wakes it).
   */
  async shutDown(why: string, forGood = false): Promise<void> {
    if (this.stopped) return;
    if (forGood) {
      this.stopped = true;
      if (this.timer !== null) clearInterval(this.timer);
      for (const waiter of this.queue.splice(0)) waiter.fail(new Error(`the boat cluster stopped (${why})`));
    }
    diag.info("farm", `boat: the cluster stops (${why})`);
    for (const box of [...this.boxes.values()]) {
      this.boxes.delete(box.id);
      await boat(["delete", box.id, "--yes"]).catch((error: unknown) => diag.warn("farm", `boat delete ${box.name}: ${diag.messageOf(error)}`));
    }
    const here = boatHere(this.home);
    if (here !== null) await boat(["stop", here.sandbox]).catch((error: unknown) => diag.warn("farm", `boat: stopping the head: ${diag.messageOf(error)}`));
    // Woken again as it was: a full idle wait before it stops itself again.
    this.lastWork = hooks.now();
  }
}

let cluster: Cluster | null = null;

/** On the cluster's head: its cluster (started on first ask); null on any other machine. */
export function clusterHere(app: Pick<App, "store">): Cluster | null {
  if (boatHere(app.store.home)?.role !== "head") return null;
  if (cluster === null) {
    cluster = new Cluster(app.store.home);
    cluster.start();
  }
  return cluster;
}

/** On a boat machine: what the setup wrote (`<home>/farm/boat-machine.json`); null on any other. The farm's heartbeat names the machine by it, with `kind: "boat"`. */
export function boatHere(home: string): { sandbox: string; name: string; role: "head" } | null {
  try {
    const value = JSON.parse(fs.readFileSync(join(home, "farm", "boat-machine.json"), "utf8")) as { sandbox?: unknown; name?: unknown };
    return typeof value.sandbox === "string" && typeof value.name === "string" ? { sandbox: value.sandbox, name: value.name, role: "head" } : null;
  } catch {
    return null;
  }
}

// ---------------------------------------------------------------------------
// The provider: wakes the head, and ends the cluster when it's kicked.

export interface Demand {
  chunkTasksWaiting: number;
  chunkSecondsWaiting: number;
  ownMachinesFree: number;
}

/** Whether chunks wait that the team's free machines won't take, enough to wake the head for. */
export function wanted(demand: Demand): boolean {
  return demand.chunkTasksWaiting > demand.ownMachinesFree && demand.chunkSecondsWaiting >= BOAT.workPerWake;
}

/** What the provider keeps of the head, across ticks and restarts (`<home>/farm/boat.json`). */
export interface Kept {
  failures: number;
  /** When it last ran (resumed, or seen up). */
  lastRunAt: number;
  /** When it was last resumed by this provider (null: not since it last stopped). */
  startedAt: number | null;
  /** Failed wakes in a row reached `failuresBeforeRest` at this time. */
  restingSince: number | null;
}

export interface HeadView extends Kept {
  id: string;
  up: Up;
  /** Its farm row: kicked by an admin; when it last reported (null: no row yet). */
  kicked: boolean;
  seenAt: number | null;
}

export type Step = { kind: "resume" | "stop" | "end"; why: string } | { kind: "held"; why: string } | null;

/** What to do now with the head for `demand` within `limit` (pure; see the top). */
export function decide(head: HeadView, demand: Demand, limit: Limits | null, now: number): Step {
  if (head.kicked) return { kind: "end", why: "it was kicked" };
  const running = head.up === "up" || head.up === "starting";
  if (running) {
    const since = Math.max(head.startedAt ?? 0, head.seenAt ?? 0);
    const silent = head.startedAt !== null ? (head.seenAt === null || head.seenAt < head.startedAt) && now - head.startedAt > BOAT.reportWithinMs : head.seenAt !== null && now - since > BOAT.reportWithinMs;
    return silent ? { kind: "stop", why: head.startedAt !== null && (head.seenAt === null || head.seenAt < head.startedAt) ? "it never reported to the farm" : "it stopped reporting to the farm" } : null;
  }
  if (head.up === "error") return { kind: "stop", why: "it's in error" };
  if (head.up !== "stopped") return null;
  if (head.restingSince !== null && now - head.restingSince < BOAT.restMs) return null;
  const keepAlive = now - head.lastRunAt >= BOAT.keepAliveMs;
  if (!wanted(demand) && !keepAlive) return null;
  if (limit === null) return { kind: "held", why: "boat didn't answer" };
  if (!limit.canStart) return { kind: "held", why: limit.why ?? "boat says no machine may start" };
  if (limit.startsLeft <= 0 || limit.maxActive - limit.active <= 0) return { kind: "held", why: "boat's limits: the head waits for the next minute" };
  return { kind: "resume", why: keepAlive ? "keeping its sign-in alive" : "chunks wait" };
}

interface State {
  /** Set by `scripts/boat-farm.ts on|off`: whether this machine wakes the cluster. */
  on: boolean;
  head: Kept;
}

const stateFile = (home: string): string => join(home, "farm", "boat.json");
const fresh = (now: number): Kept => ({ failures: 0, lastRunAt: now, startedAt: null, restingSince: null });

export function readState(home: string, now = hooks.now()): State {
  try {
    const value = JSON.parse(fs.readFileSync(stateFile(home), "utf8")) as Partial<State>;
    const head = typeof value.head === "object" && value.head !== null ? { ...fresh(now), ...value.head } : fresh(now);
    return { on: value.on === true, head };
  } catch {
    return { on: false, head: fresh(now) };
  }
}

function writeState(home: string, state: State): void {
  fs.mkdirSync(join(home, "farm"), { recursive: true });
  writeAtomic(stateFile(home), JSON.stringify(state, null, 1));
}

/** What was last said of why the head couldn't wake (said once, not every tick). */
let saidHeld: string | null = null;

/** After a resume: the head's Edit asked to update itself once it answers (it serves on its own loopback). */
export const AFTER_RESUME =
  "for i in $(seq 1 60); do curl -fsS http://127.0.0.1:7700/api/health >/dev/null 2>&1 && break; sleep 2; done; curl -fsS -X POST http://127.0.0.1:7700/api/update >/dev/null 2>&1 || true";

/** One look at the queue and the head, and what it calls for done (see the top). */
export async function tick(home: string): Promise<Step> {
  const state = readState(home);
  if (!state.on) return null;
  const now = hooks.now();
  const boxes = await listCluster();
  const box = boxes.find((one) => one.name === BOAT.head);
  if (box === undefined) {
    if (saidHeld !== "no head") diag.warn("farm", "boat: there's no cluster head (scripts/boat-farm.ts setup makes it)");
    saidHeld = "no head";
    return null;
  }
  let row: MachineRow | undefined;
  try {
    row = (await hooks.machines(home)).find((one) => one.kind === "boat");
  } catch (error) {
    diag.warn("farm", `boat: the farm's machines didn't answer (${diag.messageOf(error)})`);
    return null;
  }
  const up = upOf(box.state);
  const kept = state.head;
  const seenAt = row?.lastSeen ?? null;
  // Reported since it was started: it works, whatever came before.
  if (kept.startedAt !== null && seenAt !== null && seenAt >= kept.startedAt) Object.assign(kept, { failures: 0, restingSince: null });
  if (up === "up") kept.lastRunAt = now;
  if (up === "stopped") kept.startedAt = null;
  const view: HeadView = { ...kept, id: box.id, up, kicked: row?.status === "kicked", seenAt };
  const demand = hooks.demand();
  let limit: Limits | null = null;
  if (up === "stopped" && (wanted(demand) || now - kept.lastRunAt >= BOAT.keepAliveMs)) {
    try {
      limit = await limits();
    } catch (error) {
      diag.warn("farm", `boat limits: ${diag.messageOf(error)}`);
    }
  }
  const step = decide(view, demand, limit, now);
  const workers = boxes.filter((one) => one.name.startsWith(BOAT.workerPrefix));
  const quietly = async (args: string[]) => boat(args).catch((error: unknown) => diag.warn("farm", `boat ${args[0]}: ${diag.messageOf(error)}`));
  if (step?.kind === "end") {
    diag.warn("farm", "boat: the cluster was kicked: every machine of it deleted (scripts/boat-farm.ts setup makes it again)");
    for (const one of [...workers, box]) await quietly(["delete", one.id, "--yes"]);
  } else if (step?.kind === "stop") {
    kept.failures += 1;
    if (kept.failures >= BOAT.failuresBeforeRest) kept.restingSince = now;
    diag.warn("farm", `boat: the head ${step.why}: stopped with its workers (${kept.failures} failures${kept.restingSince === now ? `; left for ${BOAT.restMs / MINUTE} minutes` : ""})`);
    for (const one of workers) await quietly(["delete", one.id, "--yes"]);
    await quietly(["stop", box.id]);
    kept.startedAt = null;
  } else if (step?.kind === "resume") {
    try {
      await boat(["resume", box.id, "--no-wait", "--ttl", String(BOAT.ttlS)]);
      Object.assign(kept, { startedAt: now, lastRunAt: now });
      diag.info("farm", `boat: the head woken (${step.why})`);
      // Not waited on: the head's Edit updates itself once it answers.
      void hooks.run(["exec", box.id, "--detach", "--", "sh", "-c", AFTER_RESUME]).catch(() => {});
    } catch (error) {
      diag.warn("farm", `boat resume: ${diag.messageOf(error)}`);
      if (!(error instanceof BoatRefused && error.account)) kept.failures += 1;
    }
  }
  const held = step?.kind === "held" ? step.why : null;
  if (held !== saidHeld) {
    if (held !== null) diag.info("farm", `boat: ${held}`);
    saidHeld = held;
  }
  writeState(home, { on: true, head: kept });
  return step;
}

/** Whether this server may drive the cluster: a released build on the live relay, with the boat CLI here, and not the head itself. */
export function mayProvide(home: string): boolean {
  return RELEASE && relay.url() === relay.DEFAULT_RELAY && BOAT.bin !== "boat" && boatHere(home) === null;
}

/** Runs the provider every `TICK_MS` on this server, when it's the one set up for it (see the top). */
export function startBoat(app: App): () => void {
  if (!mayProvide(app.store.home)) return () => {};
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

/** For tests. */
export function reset(): void {
  saidHeld = null;
  cluster = null;
}
