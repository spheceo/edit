// The machine's headroom (headroom.ts) and the memory guard, the memory record and its estimates (memory_record.ts),
// and heavy children kept apart from the server (isolate.ts). Linux's paths run here against stand-ins for loginctl,
// /proc and /sys, whatever machine runs the tests.

import { afterEach, beforeEach, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import { join } from "node:path";

import * as capacity from "../src/export_capacity.ts";
import * as failure from "../src/failure.ts";
import * as headroom from "../src/headroom.ts";
import * as isolate from "../src/isolate.ts";
import * as memory from "../src/memory.ts";
import * as record from "../src/memory_record.ts";

const GB = 1024 ** 3;
const saved = { ...headroom.hooks };
const savedIsolate = { ...isolate.hooks };
const savedRecord = { ...record.hooks };

beforeEach(() => {
  headroom.resetForTests();
  record.resetForTests();
  isolate.resetForTests();
});
afterEach(() => {
  Object.assign(headroom.hooks, saved);
  Object.assign(isolate.hooks, savedIsolate);
  Object.assign(record.hooks, savedRecord);
  headroom.resetForTests();
  record.resetForTests();
  isolate.resetForTests();
});

const room = (over: Partial<headroom.Headroom> = {}): headroom.Headroom => ({
  idleSeconds: 3600,
  userActive: false,
  load: { now: 1, trend: "flat", cores: 8 },
  memory: { availableBytes: 20 * GB, totalBytes: 32 * GB, level: "ok" },
  power: "mains",
  gpuBusy: null,
  ...over,
});

test("reads idle time, power and the GPU as a Mac and Linux say them", () => {
  expect(headroom.macIdleSeconds('    |   "HIDIdleTime" = 992623166\n')).toBeCloseTo(0.99, 2);
  expect(headroom.macIdleSeconds("")).toBeNull();
  const now = 1_800_000_000_000;
  // A desktop session idle since 20 minutes ago (µs since 1970), one in use, and a server with no graphical session.
  expect(headroom.logindIdle(`Display=2\nIdleHint=yes\nIdleSinceHint=${(now - 20 * 60_000) * 1000}\n`, now, 99)).toEqual({ idleSeconds: 1200, headless: false });
  expect(headroom.logindIdle("Display=2\nIdleHint=no\nIdleSinceHint=0\n", now, 99)).toEqual({ idleSeconds: 0, headless: false });
  expect(headroom.logindIdle("Display=\nIdleHint=no\nIdleSinceHint=0\n", now, 99)).toEqual({ idleSeconds: 99, headless: true });
  expect(headroom.logindIdle("", now, 99)).toBeNull();
  expect(headroom.macPower("Now drawing from 'AC Power'\n -InternalBattery-0 100%; charged")).toBe("mains");
  expect(headroom.macPower("Now drawing from 'Battery Power'\n -InternalBattery-0 52%; discharging")).toBe("battery");
  expect(headroom.macPower("")).toBe("unknown");
  expect(headroom.linuxPower([])).toBe("mains");
  expect(headroom.linuxPower([{ type: "Mains", online: "1" }, { type: "Battery", status: "Charging" }])).toBe("mains");
  expect(headroom.linuxPower([{ type: "Mains", online: "0" }, { type: "Battery", status: "Discharging" }])).toBe("battery");
  expect(headroom.linuxPower([{ type: "Battery", status: "Full" }])).toBe("mains");
  expect(headroom.macGpu('"PerformanceStatistics" = {"Device Utilization %"=32,"Renderer Utilization %"=30}')).toBe(0.32);
  expect(headroom.percentGpu("12\n87\n")).toBe(0.87);
  expect(headroom.percentGpu("")).toBeNull();
});

test("the load's trend is the last third of five minutes against the first, a tenth of the machine at least", () => {
  const at = (loads: number[]) => loads.map((load, index) => ({ at: index * 30_000, load }));
  expect(headroom.trendOf(at([2, 2, 2, 2.2, 2.1, 2, 2, 2.3, 2.2]), 8)).toBe("flat");
  expect(headroom.trendOf(at([1, 1, 1, 2, 3, 4, 5, 5, 6]), 8)).toBe("rising");
  expect(headroom.trendOf(at([6, 6, 5, 4, 3, 2, 1, 1, 1]), 8)).toBe("falling");
  // Too little to say: flat.
  expect(headroom.trendOf(at([1, 8]), 8)).toBe("flat");
});

test("heavy work waits for 15 minutes of nobody, small work for a flat load; neither on battery or short of memory", () => {
  expect(headroom.decide(room(), "heavy")).toEqual({ ok: true });
  expect(headroom.decide(room({ idleSeconds: 600, userActive: false }), "heavy")).toEqual({ ok: false, why: "in use (idle 10 of 15 minutes)" });
  expect(headroom.decide(room({ idleSeconds: 5, userActive: true }), "small")).toEqual({ ok: true });
  expect(headroom.decide(room({ load: { now: 4, trend: "rising", cores: 8 } }), "small")).toMatchObject({ ok: false, why: expect.stringContaining("rising") });
  expect(headroom.decide(room({ load: { now: 7.5, trend: "flat", cores: 8 } }), "small")).toMatchObject({ ok: false, why: expect.stringContaining("busy") });
  expect(headroom.decide(room({ power: "battery" }), "small")).toEqual({ ok: false, why: "on battery" });
  expect(headroom.decide(room({ memory: { availableBytes: 3 * GB, totalBytes: 32 * GB, level: "low" } }), "small")).toMatchObject({ ok: false, why: expect.stringContaining("short") });
  expect(headroom.decide(room({ memory: { availableBytes: 0.5 * GB, totalBytes: 32 * GB, level: "tight" } }), "heavy")).toMatchObject({ ok: false, why: expect.stringContaining("nearly out") });
  // What it needs and a gigabyte beside.
  expect(headroom.decide(room(), "heavy", 19.5 * GB)).toMatchObject({ ok: false, why: expect.stringContaining("needs about 19.5 GB") });
  expect(headroom.decide(room(), "heavy", 18 * GB)).toEqual({ ok: true });
});

test("memory: a Mac's and Linux's readings, and the level from them", () => {
  expect(memory.macReading("33\n2\n", 16 * GB)).toEqual({ pressure: 2, availableBytes: Math.round(0.33 * 16 * GB), totalBytes: 16 * GB });
  expect(memory.macReading("", 16 * GB)).toBeNull();
  const meminfo = "MemTotal:       16000000 kB\nMemFree:          100000 kB\nMemAvailable:    8000000 kB\n";
  expect(memory.linuxReading(meminfo, "")).toEqual({ pressure: 1, availableBytes: 8_000_000 * 1024, totalBytes: 16_000_000 * 1024 });
  expect(memory.linuxReading("", "")).toBeNull();
  const reading = (available: number, total = 16 * GB): memory.Reading => ({ pressure: 1, availableBytes: available, totalBytes: total });
  expect(memory.levelOf(memory.calm, reading(8 * GB))).toBe("ok");
  expect(memory.levelOf(memory.calm, reading(1.5 * GB))).toBe("low");
  // 8% of a big machine: 5 GB of 64 is short.
  expect(memory.levelOf(memory.calm, reading(5 * GB, 64 * GB))).toBe("low");
  expect(memory.levelOf(memory.calm, reading(0.8 * GB))).toBe("tight");
  expect(memory.levelOf({ ...memory.calm, low: true }, reading(8 * GB))).toBe("low");
  expect(memory.levelOf({ ...memory.calm, low: true, critical: true }, reading(8 * GB))).toBe("tight");
  expect(memory.processKind("/home/sphe/.edit/bin/chrome-headless-shell --type=renderer")).toBe("Chrome");
  expect(memory.processKind("/opt/edit/venv/bin/python script.py")).toBe("Python");
  expect(memory.processKind("/usr/bin/ffmpeg -i x")).toBe("FFmpeg");
  expect(memory.processKind("claude --output-format stream-json")).toBe("Claude Code");
  // One of no kind here is named by its program (#94: "other ×31 10.0 GB" named nothing).
  expect(memory.processKind("/usr/bin/caffeinate -i")).toBe("caffeinate");
  expect(memory.processKind("/home/sphe/.edit/bin/yt-dlp --no-warnings -f bv")).toBe("yt-dlp");
  expect(memory.processKind("/bin/bash -c edit status")).toBe("shell");
  expect(memory.processKind("-bash")).toBe("shell");
  expect(memory.processKind("")).toBe("other");
  expect(record.partsLine([])).toBe("");
  expect(
    record.partsLine([
      { kind: "Chrome", count: 12, bytes: 4.1 * GB },
      { kind: "node", count: 6, bytes: 3.2 * GB },
      { kind: "shell", count: 9, bytes: 40 * 1024 ** 2 },
      { kind: "ps", count: 1, bytes: 2 * 1024 ** 2 },
    ]),
  ).toBe(", Chrome ×12 4.1 GB, node ×6 3.2 GB, and 10 more 0.0 GB");
});

test("the server's memory is read even when Bun can't say it (#94: \"Failed to get memory usage\")", () => {
  const usage = process.memoryUsage;
  try {
    process.memoryUsage = (() => {
      throw new Error("Failed to get memory usage");
    }) as unknown as typeof process.memoryUsage;
    const read = memory.usageNow(614400 * 1024);
    expect(read.rss).toBe(614400 * 1024);
    expect(read.heapUsed).toBeGreaterThan(0);
    expect(memory.usageNow().rss).toBe(0);
  } finally {
    process.memoryUsage = usage;
  }
  expect(memory.usageNow().rss).toBeGreaterThan(0);
});

/** A Linux machine as headroom.ts reads it: loginctl's answer, /proc and /sys, `now` and the load set by the test. */
function linux(state: { idle: string; available: number; now: number; load?: number; supplies?: Record<string, Record<string, string>> }): void {
  Object.assign(headroom.hooks, {
    platform: "linux",
    wsl: false,
    now: () => state.now,
    uptime: () => 86_400,
    cores: () => 8,
    load: () => state.load ?? 1,
    windowUsedAt: () => null,
    which: () => null,
    output: async (command: string[]) => (command[0] === "loginctl" ? state.idle : ""),
    dir: async (path: string) => (path === "/sys/class/power_supply" ? Object.keys(state.supplies ?? {}) : []),
    file: async (path: string) => {
      const [, name, part] = /power_supply\/([^/]+)\/(\w+)$/u.exec(path) ?? [];
      return name === undefined ? "" : (state.supplies?.[name]?.[part!] ?? "");
    },
    readMemory: async () => ({ pressure: 1, availableBytes: state.available, totalBytes: 32 * GB }),
  });
}

test("on Linux: a desktop's idle time from logind, a server with no session always idle, a laptop on battery takes nothing", async () => {
  const now = 1_800_000_000_000;
  const state = { idle: "Display=2\nIdleHint=no\nIdleSinceHint=0\n", available: 20 * GB, now, supplies: { AC: { type: "Mains", online: "1" }, BAT0: { type: "Battery", status: "Charging" } } };
  linux(state);
  expect(headroom.mayRun("small")).toEqual({ ok: false, why: "still reading this machine's headroom" });
  await headroom.refresh();
  expect(headroom.headroom()).toMatchObject({ idleSeconds: 0, userActive: true, power: "mains", memory: { level: "ok" } });
  expect(headroom.mayRun("small")).toEqual({ ok: true });
  expect(headroom.mayRun("heavy")).toMatchObject({ ok: false });
  let changes = 0;
  const stop = headroom.onHeadroomChange(() => changes++);
  // The person walked away 20 minutes ago: heavy work may go, and those waiting on it hear so.
  state.idle = `Display=2\nIdleHint=yes\nIdleSinceHint=${(now - 20 * 60_000) * 1000}\n`;
  state.now += 5_000;
  await headroom.refresh();
  expect(headroom.mayRun("heavy")).toEqual({ ok: true });
  expect(changes).toBe(1);
  // Back at the keyboard: told at once.
  state.idle = "Display=2\nIdleHint=no\nIdleSinceHint=0\n";
  state.now += 5_000;
  await headroom.refresh();
  expect(headroom.mayRun("heavy")).toMatchObject({ ok: false, why: expect.stringContaining("in use") });
  expect(changes).toBe(2);
  stop();
  // A server: no graphical session, idle since it started.
  headroom.resetForTests();
  state.idle = "Display=\nIdleHint=no\nIdleSinceHint=0\n";
  await headroom.refresh();
  expect(headroom.headroom().idleSeconds).toBe(86_400);
  expect(headroom.headlessMachine()).toBe(true);
  expect(headroom.mayRun("heavy")).toEqual({ ok: true });
  // No logind at all: the same.
  headroom.resetForTests();
  state.idle = "";
  await headroom.refresh();
  expect(headroom.mayRun("heavy")).toEqual({ ok: true });
  // A laptop on battery takes nothing.
  headroom.resetForTests();
  state.supplies = { AC: { type: "Mains", online: "0" }, BAT0: { type: "Battery", status: "Discharging" } };
  await headroom.refresh();
  expect(headroom.mayRun("small")).toEqual({ ok: false, why: "on battery" });
});

/** Until `done` says so, or 2 s. */
async function settled(done: () => boolean): Promise<void> {
  const until = Date.now() + 2_000;
  while (!done() && Date.now() < until) await Bun.sleep(10);
}

test("the guard lets go when memory gets tight, and once after two minutes of no window and no work", async () => {
  const state = { idle: "Display=\n", available: 20 * GB, now: 1_800_000_000_000 };
  linux(state);
  const asked: memory.LetGoWhy[] = [];
  const stop = memory.whenShort("a test's warm things", (why) => void asked.push(why));
  let quiet = false;
  try {
    headroom.start({ idle: () => quiet });
    await headroom.refresh();
    expect(asked).toEqual([]);
    state.available = 0.5 * GB;
    state.now += 5_000;
    await headroom.refresh();
    expect(headroom.headroom().memory.level).toBe("tight");
    // The let-go runs after it (memory.ts `letGo`, behind whatever else said it can let go): waited for, 2 s at most.
    await settled(() => asked.length > 0);
    expect(asked).toEqual(["tight"]);
    // Still tight: not again.
    state.now += 5_000;
    await headroom.refresh();
    expect(asked).toEqual(["tight"]);
    state.available = 20 * GB;
    quiet = true;
    state.now += 5_000;
    await headroom.refresh();
    state.now += headroom.IDLE_LET_GO_MS;
    await headroom.refresh();
    await settled(() => asked.length > 1);
    expect(asked).toEqual(["tight", "idle"]);
    state.now += headroom.IDLE_LET_GO_MS;
    await headroom.refresh();
    expect(asked).toEqual(["tight", "idle"]);
  } finally {
    stop();
  }
});

test("the first export waits while memory is nearly out, ten minutes at most", () => {
  const mac = (level: "ok" | "low" | "tight"): capacity.Machine => ({ chip: "Apple M4", totalBytes: 16 * GB, cores: 10, availablePercent: () => 5, load: () => 1, level: () => level });
  expect(capacity.noRoom(0, mac("low"), {}, 0)).toBeNull();
  expect(capacity.noRoom(0, mac("tight"), {}, 1_000)).toContain("waiting for memory");
  expect(capacity.noRoom(0, mac("tight"), {}, 1_000 + capacity.TIGHT_WAIT_MS - 1)).toContain("waiting for memory");
  expect(capacity.noRoom(0, mac("tight"), {}, 1_000 + capacity.TIGHT_WAIT_MS)).toBeNull();
  // Over, and tight again later: a fresh wait.
  expect(capacity.noRoom(0, mac("ok"), {}, 2 * capacity.TIGHT_WAIT_MS)).toBeNull();
  expect(capacity.noRoom(0, mac("tight"), {}, 3 * capacity.TIGHT_WAIT_MS)).toContain("waiting for memory");
  expect(capacity.noRoom(0, mac("ok"), {}, 3 * capacity.TIGHT_WAIT_MS)).toBeNull();
});

test("on Linux heavy children get a scope of their own and a high out-of-memory score; as they are elsewhere", async () => {
  const ran: string[][] = [];
  let written = 0;
  Object.assign(isolate.hooks, {
    platform: "linux",
    exists: () => true,
    run: async (command: string[]) => (ran.push(command), 0),
    writeScore: async (score: number) => ((written = score), false),
    readScore: async () => 0,
  });
  const chrome = ["/usr/bin/google-chrome", "--headless=new", "about:blank"];
  // Before it's asked whether scopes work: the score alone.
  expect(isolate.heavyCommand(chrome, "chrome")).toEqual(["/bin/sh", "-c", `echo ${isolate.CHILD_OOM_SCORE} > /proc/self/oom_score_adj 2>/dev/null; exec "$@"`, "edit-chrome", ...chrome]);
  await isolate.prepare();
  expect(ran[0]!.slice(0, 3)).toEqual(["systemd-run", "--user", "--scope"]);
  expect(written).toBe(isolate.SERVER_OOM_SCORE);
  const scoped = isolate.heavyCommand(chrome, "chrome");
  expect(scoped.slice(0, 5)).toEqual(["systemd-run", "--user", "--scope", "--quiet", "--collect"]);
  expect(scoped[5]).toMatch(/^--unit=edit-chrome-\d+-1$/u);
  expect(scoped.slice(-3)).toEqual(chrome);
  expect(isolate.isolation()).toEqual({ scopes: true, childScore: isolate.CHILD_OOM_SCORE, serverScore: 0 });
  // No user systemd (a container): the score alone.
  isolate.resetForTests();
  isolate.hooks.run = async () => 1;
  await isolate.prepare();
  expect(isolate.heavyCommand(chrome, "render")[0]).toBe("/bin/sh");
  // A program that isn't there is started as it is, so its absence says so.
  isolate.hooks.exists = () => false;
  expect(isolate.heavyCommand(chrome, "chrome")).toEqual(chrome);
  isolate.hooks.platform = "darwin";
  isolate.hooks.exists = () => true;
  expect(isolate.heavyCommand(chrome, "chrome")).toEqual(chrome);
  // A child killed outright is passing: tried again by itself, never counted as Edit's own bug.
  expect(isolate.killedOutright("SIGKILL", null)).toBe(true);
  expect(isolate.killedOutright(null, 137)).toBe(true);
  expect(isolate.killedOutright("SIGTERM", 143)).toBe(false);
  expect(failure.surely(new Error(isolate.killedWords("The finder")))).toBe("passing");
});

test("the record: a line a minute of what Edit's processes hold, a snapshot when tight, turned over and kept small", async () => {
  const home = fs.mkdtempSync(join(os.tmpdir(), "memory-record-"));
  try {
    let now = 1_800_000_000_000;
    record.hooks.now = () => now;
    record.hooks.pid = () => 100;
    record.hooks.usage = () => ({ rss: 600 * 1024 ** 2, heapUsed: 200 * 1024 ** 2, heapTotal: 0, external: 0, arrayBuffers: 0 });
    record.hooks.processes = async () =>
      [
        "  1     0   1000 /sbin/init",
        "100     1 614400 /home/sphe/.edit/bin/edit serve",
        "101   100 409600 /home/sphe/.edit/bin/chrome-headless-shell --remote-debugging-port=0",
        "102   101 204800 /home/sphe/.edit/bin/chrome-headless-shell --type=renderer",
        "103   100 102400 /usr/bin/ffmpeg -i a.mp4",
        "200     1 9000000 /usr/lib/slack/slack",
      ].join("\n");
    // The record takes its minutes on headroom.ts's readings: a stand-in Linux machine read as the test says.
    record.start(home);
    const take = async (available = 20 * GB) => {
      linux({ idle: "Display=\n", available, now });
      await headroom.refresh();
      await record.recorded();
    };
    await take();
    const first = record.memoryRecord().now!;
    expect(first.server).toBe(600 * 1024 ** 2);
    expect(first.parts).toEqual([{ kind: "Chrome", count: 2, bytes: 600 * 1024 ** 2 }, { kind: "FFmpeg", count: 1, bytes: 100 * 1024 ** 2 }]);
    expect(first.total).toBe(1300 * 1024 ** 2);
    // Within the minute: nothing more written.
    now += 5_000;
    await take();
    const lines = () => fs.readFileSync(join(home, "memory", "record.jsonl"), "utf8").trim().split("\n");
    expect(lines().length).toBe(1);
    now += record.MINUTE_MS;
    await take();
    expect(lines().length).toBe(2);
    // Tight: a snapshot naming Edit's processes and the machine's biggest.
    now += record.MINUTE_MS;
    await take(0.5 * GB);
    const snapshot = record.memoryRecord().snapshot!;
    const taken = JSON.parse(fs.readFileSync(snapshot, "utf8")) as { edit: { kind: string }[]; biggest: { command: string }[]; server: { open_files: number | null } };
    // How many files the server holds open, where that's read (Linux): what's left of them when Bun can't read its memory.
    if (process.platform === "linux") expect(taken.server.open_files).toBeGreaterThan(0);
    expect(taken.edit.map((one) => one.kind)).toEqual(["edit", "Chrome", "Chrome", "FFmpeg"]);
    expect(taken.biggest[0]!.command).toContain("slack");
    // Turned over past its size: two files at most.
    fs.writeFileSync(join(home, "memory", "record.jsonl"), "x".repeat(record.RECORD_BYTES));
    now += record.MINUTE_MS;
    await take();
    expect(fs.existsSync(join(home, "memory", "record.1.jsonl"))).toBe(true);
    expect(lines().length).toBe(1);
    // The server's own memory unread (Bun's "Failed to get memory usage", #94): its `ps` row says it, and the record goes on.
    record.hooks.usage = (fallback = 0) => ({ rss: fallback, heapUsed: 0, external: 0 });
    now += record.MINUTE_MS;
    await take();
    expect(record.memoryRecord().now!.server).toBe(614400 * 1024);
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
});

test("each kind of work's memory is learned from its runs: up to its biggest at once, eased down after", async () => {
  const home = fs.mkdtempSync(join(os.tmpdir(), "memory-estimates-"));
  try {
    record.start(home);
    expect(record.memoryEstimate("export")).toBe(record.DEFAULT_ESTIMATES.export!);
    expect(record.memoryEstimate("something new")).toBe(GB);
    expect(record.learned(undefined, 2 * GB)).toBe(2 * GB);
    expect(record.learned(2 * GB, 4 * GB)).toBe(4 * GB);
    expect(record.learned(4 * GB, 2 * GB)).toBe(Math.round(3.4 * GB));
    // A run in the server: what it grew by while it ran.
    let rss = 1 * GB;
    record.hooks.usage = () => ({ rss, heapUsed: 0, heapTotal: 0, external: 0, arrayBuffers: 0 });
    const done = record.trackMemory("export");
    rss = 5.5 * GB;
    done();
    done();
    expect(record.memoryEstimate("export")).toBe(4.5 * GB);
    await record.recorded();
    expect(JSON.parse(fs.readFileSync(join(home, "memory", "estimates.json"), "utf8"))).toEqual({ export: { bytes: 4.5 * GB, runs: 1 } });
    expect(record.memoryRecord().estimates.export).toBe(4.5 * GB);
    // Read back by the next server.
    record.resetForTests();
    record.start(home);
    await record.recorded();
    expect(record.memoryEstimate("export")).toBe(4.5 * GB);
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
});
