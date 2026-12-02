// Edit's farm on this machine (Sphe, Nov 30): a signed-in person's own
// machines, and a boat cluster's head signed in as them, take tasks from one
// queue in mamagi's Convex (editFarm.ts in the accounts repo). This starts the
// worker (worker.ts) on a prod Edit only: never a dev server (its projects are
// dev's and never go to the farm) nor a trial server. What this machine says
// of itself each heartbeat is built here. A boat cluster's head (boat.ts
// `boatHere`) is one machine of `kind: "boat"` with a slot per worker it may
// run (its cores and memory theirs); it never runs Claude.

import * as fs from "node:fs";
import * as os from "node:os";

import * as accounts from "../accounts.ts";
import type { App } from "../app.ts";
import * as busy from "../busy.ts";
import * as diag from "../diag.ts";
import { encodersHere } from "../export_farm.ts";
import * as speeds from "../export_speeds.ts";
import { footageHeld } from "../footage_map.ts";
import { headroom, mayRun, onHeadroomChange, quietly } from "../headroom.ts";
import * as machine from "../machine.ts";
import { join } from "../paths.ts";
import * as relay from "../relay.ts";
import { BUILD } from "../version.ts";
import { boatHere, clusterHere } from "./boat.ts";
import { convex } from "./convex.ts";
import { demandWanted, noteDemand, type Demand } from "./demand.ts";
import { diskWhy } from "./disk.ts";
import { execute } from "./run.ts";
import { Worker } from "./worker.ts";

/** Whether Claude's sign-in is looked at again (it starts the Claude CLI). */
const CLAUDE_EVERY_MS = 10 * 60_000;
/** Frames a second, to send export_speeds' seconds a frame as seconds a second of video. */
const TYPICAL_FPS = 30;

let worker: Worker | null = null;

/** Whether this Edit takes farm work: prod's relay, not a trial server. */
export function farmRuns(env: Record<string, string | undefined> = process.env): boolean {
  return (env.EDIT_RELAY_URL ?? relay.DEFAULT_RELAY) === relay.DEFAULT_RELAY && env.EDIT_TRIALS !== "1";
}

/** Whether this Edit is a dev one (another relay): its projects never go to the farm. */
export function devEdit(env: Record<string, string | undefined> = process.env): boolean {
  return (env.EDIT_RELAY_URL ?? relay.DEFAULT_RELAY) !== relay.DEFAULT_RELAY;
}

export function kindHere(home: string): "own" | "boat" {
  if (boatHere(home) !== null) return "boat";
  try {
    return (JSON.parse(fs.readFileSync(join(home, "farm.json"), "utf8")) as { kind?: unknown }).kind === "boat" ? "boat" : "own";
  } catch {
    return "own";
  }
}

/** This Edit's remote-support device (remote_support.ts's file), for `edit on` and a kick. */
export function supportDevice(home: string): string | undefined {
  try {
    const device = (JSON.parse(fs.readFileSync(join(home, "remote-support.json"), "utf8")) as { device?: unknown }).device;
    return typeof device === "string" && /^[a-zA-Z0-9_-]{1,120}$/u.test(device) ? device : undefined;
  } catch {
    return undefined;
  }
}

let claude: { ready: boolean; at: number } = { ready: false, at: 0 };
async function claudeReady(kind: "own" | "boat"): Promise<boolean> {
  if (kind === "boat") return false;
  if (Date.now() - claude.at < CLAUDE_EVERY_MS) return claude.ready;
  claude = { ready: claude.ready, at: Date.now() };
  try {
    const { checkClaude } = await import("../claude.ts");
    claude = { ready: (await checkClaude()).ready === true, at: Date.now() };
  } catch (error) {
    diag.warn("farm", `looking for Claude: ${diag.messageOf(error)}`);
  }
  return claude.ready;
}

/** New heavy work's yes or no with the disk counted: no while less is free than the smallest need refused here (disk.ts `diskWhy`). */
function mayHeavy(may: { ok: true } | { ok: false; why: string }): { ok: true } | { ok: false; why: string } {
  if (!may.ok) return may;
  const disk = diskWhy();
  return disk === null ? may : { ok: false, why: `waiting for ${disk}` };
}

/** What this machine says of itself each heartbeat (editFarm:heartbeat's arguments). */
export async function beatArgs(app: App): Promise<Record<string, unknown>> {
  const home = app.store.home;
  // A minute-old reading is fine for the queue's placing (headroom.ts `quietly`).
  const room = quietly(headroom);
  const small = quietly(() => mayRun("small"));
  const heavy = mayHeavy(quietly(() => mayRun("heavy")));
  const held = await footageHeld(app);
  const measured = speeds.read(home);
  const kind = kindHere(home);
  const device = supportDevice(home);
  const why = !heavy.ok ? heavy.why : !small.ok ? small.why : undefined;
  // A boat cluster: one machine of its workers' slots, cores and memory.
  const cluster = clusterHere(app)?.beat();
  return {
    machineId: machine.id(),
    // A boat machine goes by its sandbox's name, which the boat provider (boat.ts) finds it by.
    label: boatHere(home)?.name ?? machine.name(),
    env: "prod",
    build: BUILD,
    platform: process.platform,
    cores: cluster?.cores ?? os.cpus().length,
    memoryBytes: cluster?.memoryBytes ?? os.totalmem(),
    ...(cluster === undefined ? {} : { slots: cluster.slots }),
    encoders: encodersHere(),
    kind,
    claude: await claudeReady(kind),
    ...(device === undefined ? {} : { supportDevice: device }),
    headroom: {
      idleSeconds: Math.min(1e9, Math.max(0, room.idleSeconds)),
      userActive: room.userActive,
      load: room.load.now,
      trend: room.load.trend,
      availableBytes: room.memory.availableBytes,
      totalBytes: room.memory.totalBytes,
      memory: room.memory.level,
      power: room.power,
      small: small.ok,
      heavy: heavy.ok,
      ...(why === undefined ? {} : { why: why.slice(0, 200) }),
    },
    speeds: {
      ...(measured.export_spf === undefined ? {} : { exportSpv: measured.export_spf * TYPICAL_FPS }),
      ...(measured.chunk_spv === undefined ? {} : { chunkSpv: measured.chunk_spv }),
      ...(measured.download_bps === undefined ? {} : { downloadBps: measured.download_bps }),
    },
    footage: {
      totalBytes: held.totalBytes,
      projects: Object.entries(held.projects)
        .sort((a, b) => b[1].bytes - a[1].bytes)
        .slice(0, 300)
        .map(([id, one]) => ({ id, bytes: one.bytes, complete: one.complete })),
    },
  };
}

/** Starts the farm's worker on a prod Edit (serve.ts); a dev or trial one takes no farm work. */
export function start(app: App): void {
  if (worker !== null || !farmRuns()) return;
  const backend = convex(app.store.home);
  const machineId = machine.id();
  const made = new Worker({
    backend,
    machineId,
    beat: async () => beatArgs(app),
    // Signed out: nothing to say as nobody, and nothing taken.
    signedIn: () => accounts.hasSession(),
    // Fresh readings (every 5 s) only while it runs farm work: then the person coming back must be seen at once.
    // Heavy work not taken yet waits, too, for the disk a task found short here (disk.ts). One running (asked with its
    // memory: worker.ts yieldIfBusy) counted its own room as it started and is never given back for another's need.
    mayRun: (size, memoryBytes) => {
      const may = made.busy() !== null ? mayRun(size, memoryBytes) : quietly(() => mayRun(size, memoryBytes));
      return size === "heavy" && memoryBytes === undefined ? mayHeavy(may) : may;
    },
    onHeadroomChange,
    execute: (task, io) => execute(app, { backend, machineId }, task, io),
    // Kicked: a boat cluster ends at once (its workers deleted, its head stopped).
    onRemoved: () => void clusterHere(app)?.shutDown("it was kicked", true),
    afterBeat: async () => {
      if (demandWanted()) noteDemand(await backend.query<Demand>("demand", {}));
    },
  });
  worker = made;
  busy.register(() => made.busy());
  accounts.onSessionChange((what) => {
    if (what === "signed-out") made.signedOut();
    else if (what === "signed-in") void made.beat();
  });
  made.start();
  diag.info("farm", `this machine takes farm work (${machineId.slice(0, 8)}, ${BUILD})`);
}

/** Edit quitting or restarting: this machine's tasks go back to the queue at once (serve.ts, within its quit budget). */
export async function shutdown(): Promise<void> {
  await worker?.releaseAll("Edit quit or restarted on that machine");
}

/** The running worker, if this Edit runs one. */
export function current(): Worker | null {
  return worker;
}
