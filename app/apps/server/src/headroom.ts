// How much this machine has to give right now, and whether a piece of work may
// take it (Sphe, Nov 30: heavy work waits for ~15 minutes of nobody at the
// machine, small work may run beside the person while the load is flat and
// memory allows, laptops on battery take nothing, and work yields the moment
// the person gets busy). The farm's placement, its worker, idle pre-render and
// the memory guard all ask here; nothing else reads idle time or power.
//
// Read every 5 s while anything has asked in the last two minutes, else every
// minute (the memory record's pace), each read a few cheap programs or files
// run off the server's thread:
// - idle: a Mac's IOHIDSystem `HIDIdleTime` (any key, click or touch); Linux's
//   logind (`loginctl show-user`: IdleHint, IdleSinceHint, and Display, the
//   user's graphical session). A Linux machine with no graphical session is a
//   server nobody sits at: idle since it started. Under WSL logind knows
//   nothing of Windows' keyboard, so only Edit's own window counts there.
//   Edit's window used (presence.ts) counts as the person everywhere.
// - load: the minute's load average, kept for five minutes; its trend is the
//   last third against the first.
// - memory: memory.ts `readMemory`, judged with macOS's own hysteresis
//   (`judge`) into ok, low and tight (`levelOf`).
// - power: `pmset -g ps` on a Mac; /sys/class/power_supply on Linux (no
//   battery at all is a desktop or a server: mains). Every 30 s.
// - GPU: a Mac's IOAccelerator "Device Utilization %"; Linux's NVIDIA
//   `nvidia-smi` or a card's `gpu_busy_percent`. Every 30 s; null elsewhere.
//
// `onHeadroomChange` fires when an answer of `mayRun` may have changed (the
// person came back, memory tightened), so work waiting on it looks again and
// work running on it yields. The memory guard lives here too: memory tight →
// memory.ts `letGo` at once; no window and no work for two minutes → `letGo`
// once, until something happens again.

import * as fs from "node:fs";
import * as os from "node:os";

import * as diag from "./diag.ts";
import * as events from "./events.ts";
import * as memory from "./memory.ts";
import * as presence from "./presence.ts";

// What each kind of work takes (learned from its runs) and what Edit held lately: memory_record.ts's, here beside
// `mayRun` for placement (farm/) and `edit status`.
export { memoryEstimate, memoryRecord, trackMemory } from "./memory_record.ts";

export type Headroom = {
  /** Since last user input (Mac: IOHIDSystem HIDIdleTime; Linux: logind IdleHint/IdleSinceHint or X/Wayland idle). */
  idleSeconds: number;
  userActive: boolean;
  /** Whole machine, last few minutes. */
  load: { now: number; trend: "flat" | "rising" | "falling"; cores: number };
  memory: { availableBytes: number; totalBytes: number; level: "ok" | "low" | "tight" };
  power: "mains" | "battery" | "unknown";
  /** 0..1 where measurable. */
  gpuBusy: number | null;
};

/** Heavy work (exports, renders) waits for this much of nobody at the machine. */
export const HEAVY_IDLE_SECONDS = 15 * 60;
/** Input within this long is the person at the machine now. */
export const ACTIVE_SECONDS = 60;
/** Memory kept free beside any work that says what it needs (the person's apps, the system). */
export const RESERVE_BYTES = 1024 ** 3;
/** How long the load's trend looks back. */
export const TREND_MS = 5 * 60_000;
/** Read this often while something asks (`mayRun`, `headroom`), else every `SLOW_EVERY_MS`. */
const EVERY_MS = 5_000;
const SLOW_EVERY_MS = 60_000;
const ASKED_WITHIN_MS = 2 * 60_000;
/** Power and the GPU change slowly and cost a program each: read this often at most. */
const SLOW_PARTS_MS = 30_000;
/** No window and no work this long: Edit lets go of what it keeps warm (once, until something happens). */
export const IDLE_LET_GO_MS = 2 * 60_000;

// ── Reading the machine (pure, so Linux's paths are tested anywhere) ──

/** A Mac's `ioreg -c IOHIDSystem -r -d 1 -k HIDIdleTime`: seconds since the last input (nanoseconds there). */
export function macIdleSeconds(ioreg: string): number | null {
  const found = /"HIDIdleTime"\s*=\s*(\d+)/u.exec(ioreg);
  return found === null ? null : Number(found[1]) / 1e9;
}

/**
 * Linux's `loginctl show-user <uid> -p Display -p IdleHint -p IdleSinceHint` (IdleSinceHint in µs since 1970): the
 * seconds idle, or `headless` when the user has no graphical session (a server; idle since it started, `uptime`).
 * Null when it says nothing (no logind).
 */
export function logindIdle(text: string, nowMs: number, uptimeSeconds: number): { idleSeconds: number; headless: boolean } | null {
  const said = new Map(text.split("\n").flatMap((line) => {
    const at = line.indexOf("=");
    return at < 0 ? [] : [[line.slice(0, at).trim(), line.slice(at + 1).trim()] as const];
  }));
  if (!said.has("IdleHint") && !said.has("Display")) return null;
  if ((said.get("Display") ?? "") === "") return { idleSeconds: uptimeSeconds, headless: true };
  if (said.get("IdleHint") !== "yes") return { idleSeconds: 0, headless: false };
  const since = Number(said.get("IdleSinceHint") ?? "0") / 1000;
  return { idleSeconds: since > 0 ? Math.max(0, (nowMs - since) / 1000) : 0, headless: false };
}

/** A Mac's `pmset -g ps`: drawing from AC Power or Battery Power. */
export function macPower(pmset: string): Headroom["power"] {
  const from = /Now drawing from '([^']+)'/u.exec(pmset)?.[1];
  if (from === undefined) return "unknown";
  if (/AC Power/iu.test(from)) return "mains";
  if (/Battery/iu.test(from)) return "battery";
  return "unknown";
}

/** One of /sys/class/power_supply's entries: its `type`, and its `online` (mains) or `status` (a battery). */
export interface Supply {
  type: string;
  online?: string;
  status?: string;
}

/** Linux's power: on mains when a mains supply is online, or when there's no battery at all (a desktop, a server, a VM). */
export function linuxPower(supplies: Supply[]): Headroom["power"] {
  if (supplies.some((one) => /^(Mains|USB)/iu.test(one.type) && one.online?.trim() === "1")) return "mains";
  const batteries = supplies.filter((one) => /^Battery$/iu.test(one.type));
  if (batteries.length === 0) return "mains";
  if (batteries.some((one) => /Discharging/iu.test(one.status ?? ""))) return "battery";
  // Charging, full or "Not charging" with no mains listed online: plugged in, as far as anything says.
  return batteries.some((one) => /Charging|Full|Not charging/iu.test(one.status ?? "")) ? "mains" : "unknown";
}

/** The busiest of a Mac's GPUs (`ioreg -r -d 1 -c IOAccelerator`'s "Device Utilization %"), 0..1. */
export function macGpu(ioreg: string): number | null {
  const all = [...ioreg.matchAll(/"Device Utilization %"\s*=\s*(\d+)/gu)].map((one) => Number(one[1]));
  return all.length === 0 ? null : Math.min(1, Math.max(...all) / 100);
}

/** The busiest of the percentages `nvidia-smi --query-gpu=utilization.gpu --format=csv,noheader,nounits` or `gpu_busy_percent` give, 0..1. */
export function percentGpu(text: string): number | null {
  const all = text.split("\n").map((line) => Number.parseFloat(line)).filter((one) => Number.isFinite(one));
  return all.length === 0 ? null : Math.min(1, Math.max(...all) / 100);
}

/** The trend of the loads read over the last few minutes: the last third's average against the first's. */
export function trendOf(loads: { at: number; load: number }[], cores: number): Headroom["load"]["trend"] {
  if (loads.length < 3 || loads.at(-1)!.at - loads[0]!.at < 60_000) return "flat";
  const third = Math.max(1, Math.floor(loads.length / 3));
  const mean = (some: { load: number }[]) => some.reduce((sum, one) => sum + one.load, 0) / some.length;
  const change = mean(loads.slice(-third)) - mean(loads.slice(0, third));
  // A change worth a tenth of the machine (half a core at least) is a trend; less is noise.
  const worth = Math.max(0.5, 0.1 * cores);
  return change > worth ? "rising" : change < -worth ? "falling" : "flat";
}

const gb = (bytes: number) => `${(bytes / 1024 ** 3).toFixed(1)} GB`;

/**
 * Whether work of `size` may start on a machine standing as `room` (`memoryBytes`: what it's known to take, memory
 * `memoryEstimate`). Both sizes: never on battery, never while memory is low or tight, never without what it needs
 * and a gigabyte beside. Heavy: only after `HEAVY_IDLE_SECONDS` of nobody at the machine (a server nobody sits at
 * always is). Small: while the load isn't rising and the machine isn't already full.
 */
export function decide(room: Headroom, size: "small" | "heavy", memoryBytes?: number): { ok: true } | { ok: false; why: string } {
  if (room.power === "battery") return { ok: false, why: "on battery" };
  const { level, availableBytes } = room.memory;
  if (level === "tight") return { ok: false, why: `memory is nearly out (${gb(availableBytes)} available)` };
  if (level === "low") return { ok: false, why: `memory is short (${gb(availableBytes)} available)` };
  if (memoryBytes !== undefined && memoryBytes > 0 && memoryBytes + RESERVE_BYTES > availableBytes) {
    return { ok: false, why: `needs about ${gb(memoryBytes)} of memory, ${gb(availableBytes)} available` };
  }
  if (size === "heavy") {
    if (room.idleSeconds < HEAVY_IDLE_SECONDS) return { ok: false, why: `in use (idle ${Math.floor(room.idleSeconds / 60)} of ${HEAVY_IDLE_SECONDS / 60} minutes)` };
    return { ok: true };
  }
  if (room.load.trend === "rising") return { ok: false, why: `the load is rising (${room.load.now.toFixed(1)} on ${room.load.cores} cores)` };
  if (room.load.now >= 0.9 * room.load.cores) return { ok: false, why: `busy (load ${room.load.now.toFixed(1)} on ${room.load.cores} cores)` };
  return { ok: true };
}

/**
 * Whether another of something heavy may start beside `running` of it now, needing `bytes` (watermark cells, a
 * finder's read): the first unless memory is nearly out, another only while memory is ok and has room for it.
 * Null when it may; else what it waits for.
 */
export function roomForAnother(running: number, bytes: number, room: Headroom | null = sample): string | null {
  if (room === null) return null;
  const { level, availableBytes } = room.memory;
  if (level === "tight") return `waiting for memory (${gb(availableBytes)} available)`;
  if (running === 0) return null;
  if (level === "low" || bytes + RESERVE_BYTES > availableBytes) return `waiting for memory (${gb(availableBytes)} available, about ${gb(bytes)} needed)`;
  return null;
}

// ── The readers (tests stand in for them) ──

export const hooks = {
  platform: process.platform as string,
  /** Whether this Linux is WSL, where logind can't see Windows' keyboard. */
  wsl: process.platform === "linux" && (process.env.WSL_DISTRO_NAME !== undefined || fs.existsSync("/dev/dxg")),
  now: () => Date.now(),
  uptime: () => os.uptime(),
  cores: () => os.availableParallelism(),
  load: () => os.loadavg()[0] ?? 0,
  output: (command: string[]) => memory.output(command, 3_000),
  file: (path: string) => fs.promises.readFile(path, "utf8").catch(() => ""),
  dir: (path: string) => fs.promises.readdir(path).catch(() => [] as string[]),
  which: (name: string) => Bun.which(name),
  readMemory: () => memory.readMemory(),
  /** When Edit's window was last used (presence.ts). */
  windowUsedAt: () => presence.lastUsedAt(),
};

async function readIdle(): Promise<{ idleSeconds: number; headless: boolean } | null> {
  if (hooks.platform === "darwin") {
    const seconds = macIdleSeconds(await hooks.output(["ioreg", "-c", "IOHIDSystem", "-r", "-d", "1", "-k", "HIDIdleTime"]));
    return seconds === null ? null : { idleSeconds: seconds, headless: false };
  }
  if (hooks.platform !== "linux") return null;
  if (hooks.wsl) return null;
  const uid = process.getuid?.() ?? 0;
  const said = logindIdle(await hooks.output(["loginctl", "show-user", String(uid), "-p", "Display", "-p", "IdleHint", "-p", "IdleSinceHint"]), hooks.now(), hooks.uptime());
  // No logind at all (a container, a minimal server): nobody sits at it.
  return said ?? { idleSeconds: hooks.uptime(), headless: true };
}

async function readPower(): Promise<Headroom["power"]> {
  if (hooks.platform === "darwin") return macPower(await hooks.output(["pmset", "-g", "ps"]));
  if (hooks.platform !== "linux") return "unknown";
  const root = "/sys/class/power_supply";
  const names = await hooks.dir(root);
  const supplies = await Promise.all(
    names.map(async (name) => {
      const [type, online, status] = await Promise.all(["type", "online", "status"].map((part) => hooks.file(`${root}/${name}/${part}`)));
      return { type: type!.trim(), online: online!.trim(), status: status!.trim() };
    }),
  );
  return linuxPower(supplies);
}

async function readGpu(): Promise<number | null> {
  if (hooks.platform === "darwin") return macGpu(await hooks.output(["ioreg", "-r", "-d", "1", "-c", "IOAccelerator"]));
  if (hooks.platform !== "linux") return null;
  if (hooks.which("nvidia-smi") !== null) {
    const busy = percentGpu(await hooks.output(["nvidia-smi", "--query-gpu=utilization.gpu", "--format=csv,noheader,nounits"]));
    if (busy !== null) return busy;
  }
  const cards = (await hooks.dir("/sys/class/drm")).filter((name) => /^card\d+$/u.test(name));
  const read = await Promise.all(cards.map((card) => hooks.file(`/sys/class/drm/${card}/device/gpu_busy_percent`)));
  return percentGpu(read.join("\n"));
}

// ── The sample ──

let sample: Headroom | null = null;
let headless = false;
let loads: { at: number; load: number }[] = [];
let judged: memory.MemoryState = memory.calm;
let power: Headroom["power"] = "unknown";
let gpu: number | null = null;
let slowAt = 0;
let askedAt = 0;
let reading: Promise<void> | null = null;
let timer: ReturnType<typeof setTimeout> | null = null;
let lastKey = "";
const changed = new Set<() => void>();
const sampled = new Set<(room: Headroom) => void>();
/** The guard's: whether Edit has no window and no work now (serve.ts gives it), and since when. */
let idleNow: (() => boolean) | null = null;
let idleSince: number | null = null;
let letGoIdle = false;

/** Reads the machine once (one read at a time; a second ask joins it). */
export function refresh(): Promise<void> {
  reading ??= read().finally(() => {
    reading = null;
  });
  return reading;
}

async function read(): Promise<void> {
  const now = hooks.now();
  const slow = now - slowAt >= SLOW_PARTS_MS;
  const [idle, measured, newPower, newGpu] = await Promise.all([
    readIdle().catch(() => null),
    hooks.readMemory().catch(() => null),
    slow ? readPower().catch(() => "unknown" as const) : Promise.resolve(power),
    slow ? readGpu().catch(() => null) : Promise.resolve(gpu),
  ]);
  if (slow) slowAt = now;
  power = newPower;
  gpu = newGpu;
  const cores = hooks.cores();
  loads.push({ at: now, load: hooks.load() });
  loads = loads.filter((one) => now - one.at <= TREND_MS);
  // Memory that can't be read holds nothing back (never os.freemem: on a Mac it says "0.1 GB free" with half to give).
  const memoryNow = measured ?? { pressure: 1 as const, availableBytes: os.totalmem(), totalBytes: os.totalmem() };
  judged = memory.judge(judged, memoryNow.pressure, now);
  const level = memory.levelOf(judged, memoryNow);
  headless = idle?.headless ?? false;
  // Edit's own window used counts as the person, wherever it was used from.
  const windowAt = hooks.windowUsedAt();
  const sinceWindow = windowAt === null ? Number.POSITIVE_INFINITY : Math.max(0, (now - windowAt) / 1000);
  const machineIdle = idle?.idleSeconds ?? (hooks.platform === "linux" && hooks.wsl ? Number.POSITIVE_INFINITY : 0);
  let idleSeconds = Math.min(machineIdle, sinceWindow);
  // Neither the machine nor a window has said (WSL, nothing used since Edit started): idle since Edit started.
  if (!Number.isFinite(idleSeconds)) idleSeconds = process.uptime();
  const before = sample;
  sample = {
    idleSeconds: Math.round(idleSeconds),
    userActive: idleSeconds < ACTIVE_SECONDS,
    load: { now: loads.at(-1)!.load, trend: trendOf(loads, cores), cores },
    memory: { availableBytes: memoryNow.availableBytes, totalBytes: memoryNow.totalBytes, level },
    power,
    gpuBusy: gpu,
  };
  if (before !== null && before.memory.level !== level) {
    diag.info("headroom", `memory ${level} (${gb(memoryNow.availableBytes)} available of ${gb(memoryNow.totalBytes)})`);
    events.publish("machine", `memory ${level}: ${gb(memoryNow.availableBytes)} free of ${gb(memoryNow.totalBytes)} (server ${gb(process.memoryUsage().rss)})`, { severity: level === "ok" ? "info" : "warn", data: { memory: level, available: memoryNow.availableBytes } });
  }
  for (const listen of [...sampled]) {
    try {
      listen(sample);
    } catch (error) {
      diag.warn("headroom", diag.messageOf(error));
    }
  }
  guard(before, sample, now);
  const key = [decide(sample, "small").ok, decide(sample, "heavy").ok, level, sample.userActive].join("|");
  if (key !== lastKey) {
    lastKey = key;
    for (const fire of [...changed]) {
      try {
        fire();
      } catch (error) {
        diag.warn("headroom", diag.messageOf(error));
      }
    }
  }
}

/** The memory guard: tight → let go at once; no window and no work for `IDLE_LET_GO_MS` → let go once. */
function guard(before: Headroom | null, now: Headroom, at: number): void {
  if (now.memory.level === "tight" && before?.memory.level !== "tight") void memory.letGo("tight");
  let quiet = false;
  try {
    quiet = idleNow?.() === true;
  } catch (error) {
    diag.warn("headroom", `is Edit idle: ${diag.messageOf(error)}`);
  }
  if (!quiet) {
    idleSince = null;
    letGoIdle = false;
    return;
  }
  idleSince ??= at;
  if (!letGoIdle && at - idleSince >= IDLE_LET_GO_MS) {
    letGoIdle = true;
    void memory.letGo("idle");
  }
}

function schedule(): void {
  if (timer !== null) return;
  const every = hooks.now() - askedAt <= ASKED_WITHIN_MS ? EVERY_MS : SLOW_EVERY_MS;
  timer = setTimeout(() => {
    timer = null;
    void refresh().finally(schedule);
  }, every);
  timer.unref?.();
}

/**
 * Starts reading the machine (serve.ts, once): `idle` says whether Edit has no window and no work now, for the guard
 * to let go of what it keeps warm (none: never for idleness).
 */
export function start(options: { idle?: () => boolean } = {}): void {
  if (options.idle !== undefined) idleNow = options.idle;
  if (timer === null && reading === null) void refresh().finally(schedule);
}

let quiet = false;
/**
 * `fn`'s reads without quickening the pace: the farm's heartbeat and its look for work on an idle machine (farm/index.ts)
 * are fine with a reading up to a minute old, and asking every 15 s would read the machine every 5 s for good.
 */
export function quietly<T>(fn: () => T): T {
  quiet = true;
  try {
    return fn();
  } finally {
    quiet = false;
  }
}

function asked(): void {
  if (quiet) {
    if (timer === null && reading === null) start();
    return;
  }
  const was = askedAt;
  askedAt = hooks.now();
  // From the slow pace: read again soon, not a minute from the last.
  if (askedAt - was > ASKED_WITHIN_MS && timer !== null) {
    clearTimeout(timer);
    timer = null;
    schedule();
  }
  if (timer === null && reading === null) start();
}

/** The machine as last read (a few seconds old at most while asked). Before the first read: nothing known, the machine in use. */
export function headroom(): Headroom {
  asked();
  return (
    sample ?? {
      idleSeconds: 0,
      userActive: true,
      load: { now: hooks.load(), trend: "flat", cores: hooks.cores() },
      memory: { availableBytes: os.totalmem(), totalBytes: os.totalmem(), level: "ok" },
      power: "unknown",
      gpuBusy: null,
    }
  );
}

/** Whether work of `size` (needing `memoryBytes`, when known) may run here now, and if not, why (`decide`). */
export function mayRun(size: "small" | "heavy", memoryBytes?: number): { ok: true } | { ok: false; why: string } {
  asked();
  if (sample === null) return { ok: false, why: "still reading this machine's headroom" };
  return decide(sample, size, memoryBytes);
}

/** Whether this machine has nobody at it (a Linux server with no graphical session). */
export function headlessMachine(): boolean {
  return headless;
}

/** Fires when `mayRun`'s answers may have changed (the person came back, memory tightened); the function returned stops it. */
export function onHeadroomChange(fn: () => void): () => void {
  changed.add(fn);
  return () => changed.delete(fn);
}

/** Every reading, as it's taken (the memory record's minutes); the function returned stops it. */
export function onSample(fn: (room: Headroom) => void): () => void {
  sampled.add(fn);
  return () => sampled.delete(fn);
}

/** Tests: nothing read, nothing asked, nobody listening. */
export function resetForTests(): void {
  if (timer !== null) clearTimeout(timer);
  timer = null;
  sample = null;
  headless = false;
  loads = [];
  judged = memory.calm;
  power = "unknown";
  gpu = null;
  slowAt = 0;
  askedAt = 0;
  lastKey = "";
  changed.clear();
  sampled.clear();
  idleNow = null;
  idleSince = null;
  letGoIdle = false;
}
