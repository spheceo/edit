// The NVIDIA card, shared by every Edit on this machine (#113, Dec 6). On mandalorian (RTX 4060) production's
// imports (`-hwaccel cuda`, NVENC), a dev server's test run (an NVENC check from every /tmp/edit-test-run-* home) and
// ~15 effect renders' Chromes on Vulkan held 30+ GPU contexts at once; the driver ran out of address space and wedged
// until a reboot. Its `nvidia-smi` checks hung in D state and piled up, and Edit never said the card was gone.
//
// - One budget for the card's contexts (`CAP`), across processes: production, dev, trial and test homes alike. A slot
//   is a file in a fixed machine-wide folder (`DIR`, never the temp folder, which tests move), named
//   `<ms>-<pid>-<tag>` and holding what it's for; one whose process is gone is removed by whoever looks next. The
//   engine (crates/edit-engine gpu.rs) keeps the same folder the same way. Work that finds no slot takes the CPU path
//   at once (libx264 or libx265, FFmpeg's own decoder, Chrome on SwiftShader, FFmpeg's smoothing for RIFE, Chrome for
//   Linux's WebKit): no wait, so nothing to name an end for. Work whose encoder can't change part-way (a render's or
//   a working copy's later pieces, an export) is counted beyond the cap instead (`hold`).
// - One `nvidia-smi` in flight on the whole machine, with a hard end (`timing.probeMs`): the one running is a file (`probe`,
//   its pid and start). One that outlives its end marks the card down (`down.json`: since when, why, this boot) and
//   is never waited on; nothing starts another while it lives. A later answer marks it up again.
// - While it's down, no new work is put on it, and `edit status`, `edit project` and remote support say so:
//   "GPU not responding since 14:41 — restart the computer".
// - A Mac's card (VideoToolbox, Metal) is outside all of this, as before: `video` and `card` give its slot for free.
//   So is a Linux machine without NVIDIA's driver.
// - Tests leave the card alone (`hooks.allowed`, test/setup.ts); a test about the card turns it on and goes through
//   the same budget.

import * as fs from "node:fs";
import { join } from "node:path";

import * as diag from "./diag.ts";
import * as events from "./events.ts";
import * as budget from "./gpu_budget.ts";

/** Linux’s NVIDIA driver, or Windows’ GPU device exposed to WSL. */
function nvidiaHere(): boolean {
  return process.platform === "linux" && (fs.existsSync("/dev/nvidiactl") || fs.existsSync("/dev/dxg"));
}

/**
 * GPU contexts at once on the machine (CUDA decodes, NVENC encodes, Chromes on the card). Six on a consumer card: a
 * 1080p NVDEC+NVENC FFmpeg holds 300-500 MB of an 8 GB RTX 4060 and a Chrome on Vulkan 100-200 MB, leaving the
 * desktop its own; GeForce drivers allow 8 NVENC sessions. 30+ wedged it (#113). An export already under way holds
 * one beyond it (the engine's `hold`).
 */
export const CAP = 6;
/** Safer cap when NVIDIA PCI BAR1 is <= 256 MiB (Resizable BAR off): prevents BAR1 exhaustion & driver wedges. */
export const SMALL_BAR1_CAP = 3;

let cachedBar1Mib: number | null | undefined;
/** Reads the NVIDIA GPU's PCI BAR1 aperture size (MiB) from Linux sysfs without spawning nvidia-smi. */
export function bar1Mib(): number | null {
  if (cachedBar1Mib !== undefined) return cachedBar1Mib;
  if (process.platform !== "linux") return (cachedBar1Mib = null);
  try {
    for (const dev of fs.readdirSync("/sys/bus/pci/devices")) {
      const base = join("/sys/bus/pci/devices", dev);
      if (fs.readFileSync(join(base, "vendor"), "utf8").trim() !== "0x10de") continue;
      const cls = fs.readFileSync(join(base, "class"), "utf8").trim();
      if (!cls.startsWith("0x0300") && !cls.startsWith("0x0302")) continue;
      const line = fs.readFileSync(join(base, "resource"), "utf8").split("\n")[1];
      if (!line) continue;
      const [startHex, endHex] = line.trim().split(/\s+/);
      if (!startHex || !endHex) continue;
      const start = BigInt(startHex);
      const end = BigInt(endHex);
      if (end > start) {
        cachedBar1Mib = Number((end - start + 1n) / (1024n * 1024n));
        if (cachedBar1Mib <= 256) {
          diag.info("gpu", `NVIDIA BAR1 is ${cachedBar1Mib} MiB (Resizable BAR off): capping concurrent GPU jobs at ${SMALL_BAR1_CAP}`);
        }
        return cachedBar1Mib;
      }
    }
  } catch {
    // Non-PCI (e.g. WSL) or restricted sysfs.
  }
  return (cachedBar1Mib = null);
}

/** Effective machine-wide GPU context cap (3 when NVIDIA BAR1 <= 256 MiB, else `CAP`). */
export function cap(): number {
  if (hooks.cap !== null) return hooks.cap();
  const mib = bar1Mib();
  return mib !== null && mib <= 256 ? SMALL_BAR1_CAP : CAP;
}
/** How long `nvidia-smi` gets to answer before the card counts as not responding (tests: less). */
export const timing = { probeMs: 10_000 };
/** The machine-wide folder (per user: another user's files can't be removed here). */
export const DIR = `/tmp/edit-gpu-${process.getuid?.() ?? 0}`;

export const hooks = {
  platform: process.platform as string,
  /** NVIDIA's driver here (Linux, or WSL's device). */
  nvidia: () => nvidiaHere(),
  /** Off in tests (test/setup.ts): nothing goes on the card. */
  allowed: true,
  /** Whether FFmpeg's NVENC answered here (the engine's check, native/index.ts `encodersListed`); null until known. */
  nvenc: null as boolean | null,
  /** Asks the engine again (native/index.ts sets it), after the card came back. */
  learn: null as (() => void) | null,
  /** Tells the engine whether it may use the card (native/index.ts sets it). */
  tellEngine: null as ((allowed: boolean) => void) | null,
  /** Override machine-wide GPU cap (tests). */
  cap: null as (() => number) | null,
  dir: DIR,
  now: () => Date.now(),
  alive: (pid: number): boolean => {
    try {
      process.kill(pid, 0);
      return true;
    } catch (error) {
      return (error as NodeJS.ErrnoException).code === "EPERM";
    }
  },
  smi: () => Bun.which("nvidia-smi"),
  bootId: (() => {
    let id: string | null = null;
    return () => (id ??= (() => {
      try {
        return fs.readFileSync("/proc/sys/kernel/random/boot_id", "utf8").trim();
      } catch {
        return "";
      }
    })());
  })(),
};

/** Turns the card on or off for this process and its engine (tests). */
export function allow(on: boolean): void {
  hooks.allowed = on;
  hooks.tellEngine?.(on);
}

// ── The card down ──

export interface Down {
  since: number;
  why: string;
}

let down: Down | null = null;
let downReadAt = 0;

function downFile(): string {
  return join(hooks.dir, "down.json");
}

/** The card as last known down (this machine's `down.json`, read at most every two seconds), or null. */
export function isDown(): Down | null {
  if (hooks.platform !== "linux" || !hooks.nvidia()) return null;
  const now = hooks.now();
  if (now - downReadAt < 2_000) return down;
  downReadAt = now;
  let read: Down | null = null;
  try {
    const parsed = JSON.parse(fs.readFileSync(downFile(), "utf8")) as Down & { boot?: string };
    // Marked before the last restart of the computer: that restart was the fix.
    if (parsed.boot === hooks.bootId() && typeof parsed.since === "number") read = { since: parsed.since, why: String(parsed.why ?? "") };
  } catch {
    read = null;
  }
  changed(read);
  return down;
}

/** "GPU not responding since 14:41 — restart the computer", or null while it answers. */
export function downWords(): string | null {
  const now = isDown();
  return now === null ? null : `GPU not responding since ${clock(now.since)} — restart the computer`;
}

/** 14:41 today, else Dec 5 14:41. */
export function clock(ms: number, today = hooks.now()): string {
  const at = new Date(ms);
  const time = `${String(at.getHours()).padStart(2, "0")}:${String(at.getMinutes()).padStart(2, "0")}`;
  return new Date(today).toDateString() === at.toDateString() ? time : `${at.toLocaleString("en-US", { month: "short" })} ${at.getDate()} ${time}`;
}

const watchers = new Set<(now: Down | null) => void>();

/** Calls `fn` as the card goes down (its `Down`) or comes back (null): serve.ts tells the person. The function returned stops it. */
export function onChange(fn: (now: Down | null) => void): () => void {
  watchers.add(fn);
  return () => watchers.delete(fn);
}

function changed(now: Down | null): void {
  const was = down;
  down = now;
  if ((was === null) !== (now === null)) {
    for (const fn of [...watchers]) {
      try {
        fn(now);
      } catch (error) {
        diag.warn("gpu", diag.messageOf(error));
      }
    }
  }
  if (was === null && now !== null) {
    diag.warn("gpu", `the card isn't responding since ${clock(now.since)} (${now.why}): new work runs on the CPU until it answers again`);
    events.publish("machine", `GPU not responding since ${clock(now.since)} — restart the computer`, { severity: "warn", data: { gpu: "down", since: now.since } });
  } else if (was !== null && now === null) {
    diag.info("gpu", "the card answers again: new work goes on it");
    events.publish("machine", "GPU responding again", { severity: "info", data: { gpu: "up" } });
    // Whether NVENC answers is asked again: the engine may have been asked while it was down.
    hooks.nvenc = null;
    hooks.learn?.();
  }
}

function markDown(since: number, why: string): void {
  if (down !== null && down.since <= since) return;
  try {
    fs.mkdirSync(hooks.dir, { recursive: true });
    fs.writeFileSync(downFile(), JSON.stringify({ since, why, boot: hooks.bootId() }));
  } catch (error) {
    diag.warn("gpu", `couldn't note the card down: ${diag.messageOf(error)}`);
  }
  downReadAt = hooks.now();
  changed({ since, why });
}

function markUp(): void {
  fs.rmSync(downFile(), { force: true });
  downReadAt = hooks.now();
  changed(null);
}

// ── The budget ──

export interface Slot {
  /** A slot of NVIDIA's (counted in the budget); false for a Mac's or another card's, which nothing counts. */
  readonly nvidia: boolean;
  /** Gives it back (once; again does nothing). */
  release(): void;
  /** Gives it back when `done` settles (the FFmpeg or Chrome that used it ended). */
  until(done: Promise<unknown>): void;
}

const FREE: Slot = { nvidia: false, release() {}, until() {} };
let seq = 0;

function slotsDir(): string {
  return join(hooks.dir, "slots");
}

/** Hardware-encoder sessions free on the machine right now, unbounded off Linux/NVENC (#75). */
export function encoderRoom(): number {
  return budget.encoderRoom({ platform: hooks.platform, nvidia: hooks.nvidia(), nvenc: hooks.nvenc, held: held().length, cap: cap() });
}

/** The slots held on the machine now, oldest first; those whose process is gone are removed on the way. */
export function held(): { name: string; pid: number; label: string }[] {
  let names: string[];
  try {
    names = fs.readdirSync(slotsDir());
  } catch {
    return [];
  }
  const out: { name: string; pid: number; label: string }[] = [];
  for (const name of names.sort()) {
    const pid = Number(name.split("-")[1]);
    if (!Number.isInteger(pid) || pid <= 0 || !hooks.alive(pid)) {
      fs.rmSync(join(slotsDir(), name), { force: true });
      continue;
    }
    let label = "";
    try {
      label = fs.readFileSync(join(slotsDir(), name), "utf8");
    } catch {
      continue;
    }
    out.push({ name, pid, label });
  }
  return out;
}

/** A place in the budget for `label`, or null when the card is off, down, or (unless `over`) full. */
function claim(label: string, over = false): Slot | null {
  if (!hooks.allowed || isDown() !== null) return null;
  const limit = cap();
  if (!over && held().length >= limit) return null;
  const name = `${String(hooks.now()).padStart(13, "0")}-${process.pid}-t${++seq}`;
  const path = join(slotsDir(), name);
  try {
    fs.mkdirSync(slotsDir(), { recursive: true });
    fs.writeFileSync(path, label, { flag: "wx" });
  } catch (error) {
    diag.warn("gpu", `couldn't take a slot for ${label}: ${diag.messageOf(error)}`);
    return null;
  }
  // Two that looked at once: the older names keep theirs.
  if (!over && held().findIndex((one) => one.name === name) >= limit) {
    fs.rmSync(path, { force: true });
    return null;
  }
  let given = false;
  const release = () => {
    if (given) return;
    given = true;
    fs.rmSync(path, { force: true });
  };
  return {
    nvidia: true,
    release,
    until: (done) => {
      void done.finally(release).catch(() => {});
    },
  };
}

/**
 * The card for an FFmpeg's decode or encode (`label`: what it's for). A Mac's VideoToolbox: always, uncounted. NVIDIA:
 * a slot while the card answers, NVENC does and the budget has room; else null, and the work runs on the CPU (tools.ts
 * `videoHardware` reads the slot). Given back once the FFmpeg ends (`until`).
 */
export function video(label: string): Slot | null {
  if (hooks.platform === "darwin") return FREE;
  if (hooks.platform !== "linux" || !hooks.nvidia()) return null;
  if (hooks.nvenc !== true) {
    if (hooks.nvenc === null) hooks.learn?.();
    return null;
  }
  return claim(label);
}

/**
 * As `video`, for work already on the card whose encoder can't change part-way (a render's later chunks, joined as one
 * encoder's): counted, beyond `CAP` when it must be; null only when the card is off or down.
 */
export function hold(label: string): Slot | null {
  if (hooks.platform === "darwin") return FREE;
  if (hooks.platform !== "linux" || !hooks.nvidia() || hooks.nvenc !== true) return null;
  return claim(label, true);
}

/**
 * The card for a headless Chrome's drawing. A Mac's, or a Linux card that isn't NVIDIA's: always, uncounted (as
 * before). NVIDIA: a slot as `video`'s; null draws on the CPU.
 */
export function card(label: string): Slot | null {
  if (hooks.platform !== "linux" || !hooks.nvidia()) return hooks.allowed || hooks.platform === "darwin" ? FREE : null;
  return claim(label);
}

// ── Asking the card ──

/** The `nvidia-smi` running now (this process's), if any. */
let asking: Promise<string | null> | null = null;

function probeFile(): string {
  return join(hooks.dir, "probe");
}

/**
 * Claims the machine's one `nvidia-smi` (the `probe` file, created only if absent, so two Edits asking at once can't
 * both start one), else false: another's is alive, and past `timing.probeMs` that marks the card down. A file whose
 * process is gone is cleared and claimed again. A folder that can't be written asks anyway, unnoted.
 */
function claimProbe(now: number): boolean {
  for (let tries = 0; tries < 3; tries++) {
    try {
      fs.mkdirSync(hooks.dir, { recursive: true });
      // Made whole beside it, then linked in (only if absent): never seen empty by another Edit, which took an empty
      // one for a dead one's and cleared it, and two ran at once (CI, Dec 10).
      const made = `${probeFile()}.${process.pid}`;
      fs.writeFileSync(made, `${process.pid} ${now}`);
      try {
        fs.linkSync(made, probeFile());
      } finally {
        fs.rmSync(made, { force: true });
      }
      return true;
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "EEXIST") return true;
    }
    let text: string;
    try {
      text = fs.readFileSync(probeFile(), "utf8");
    } catch {
      continue; // Gone as it was read: claimed again.
    }
    const [pid, started] = text.trim().split(" ").map(Number);
    // One naming this process is left over (its asks are one at a time, `asking`), so it's cleared like a gone one's.
    if (pid !== undefined && started !== undefined && Number.isFinite(pid) && Number.isFinite(started) && pid !== process.pid && hooks.alive(pid)) {
      if (now - started > timing.probeMs) markDown(started, `nvidia-smi (pid ${pid}) hasn't answered since ${clock(started)}`);
      return false;
    }
    dropProbe(text);
  }
  return false;
}

/** The probe file, only while it still says `prefix` (a newer claim is left alone). */
function dropProbe(prefix: string): void {
  try {
    if (fs.readFileSync(probeFile(), "utf8").startsWith(prefix)) fs.rmSync(probeFile(), { force: true });
  } catch {}
}

/**
 * `nvidia-smi` with `args`, its output; null when it can't be asked now (no NVIDIA, no nvidia-smi, the card down, or
 * another Edit asking this moment). One at a time on the machine, `timing.probeMs` at most: one that doesn't answer in time
 * marks the card down and is left (killed, never waited on); its file keeps every other Edit from starting another
 * while it lives. An answer marks it up.
 */
export function ask(args: string[]): Promise<string | null> {
  if (hooks.platform !== "linux" || !hooks.nvidia()) return Promise.resolve(null);
  asking ??= askOnce(args).finally(() => {
    asking = null;
  });
  return asking;
}

async function askOnce(args: string[]): Promise<string | null> {
  const program = hooks.smi();
  if (program === null) return null;
  const now = hooks.now();
  // The machine's one ask, claimed before anything starts: another Edit's, answered soon or hung since it started.
  if (!claimProbe(now)) return null;
  // Down and nothing left running that says so: asked again, to see whether it came back.
  let child: ReturnType<typeof Bun.spawn>;
  try {
    child = Bun.spawn([program, ...args], { stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  } catch (error) {
    diag.warn("gpu", `nvidia-smi: ${diag.messageOf(error)}`);
    dropProbe(`${process.pid} `);
    return null;
  }
  // Still ours (claimed above): it now names the child, whose life is the claim's.
  try {
    // Replaced whole (renamed over it), never truncated where another Edit could read it empty.
    const made = `${probeFile()}.${process.pid}`;
    fs.writeFileSync(made, `${child.pid} ${now}`);
    fs.renameSync(made, probeFile());
  } catch {
    // Unnoted: this one's hang is still caught here.
  }
  // Its file goes when it ends, whenever that is: a hung one's stays, and keeps the machine from asking again.
  void child.exited.then(() => {
    dropProbe(`${child.pid} `);
  });
  let timer: ReturnType<typeof setTimeout> | undefined;
  const ended = new Promise<"late">((resolve) => {
    timer = setTimeout(() => resolve("late"), timing.probeMs);
  });
  const answer = (async () => {
    const [out, err] = await Promise.all([new Response(child.stdout as ReadableStream).text(), new Response(child.stderr as ReadableStream).text()]);
    return { code: await child.exited, out, err };
  })();
  const got = await Promise.race([answer, ended]);
  clearTimeout(timer);
  if (got === "late") {
    child.kill("SIGKILL");
    markDown(now, `nvidia-smi didn't answer in ${timing.probeMs / 1000} s`);
    return null;
  }
  if (got.code !== 0) {
    // NVIDIA's driver is here and can't be reached ("Driver/library version mismatch", "GPU has fallen off the bus").
    markDown(now, (got.err || got.out).trim().split("\n")[0]?.slice(0, 200) || `nvidia-smi exited ${got.code}`);
    return null;
  }
  if (down !== null || isDown() !== null) markUp();
  return got.out;
}

/** Tests: nothing known, nothing held by this process. */
export function resetForTests(): void {
  down = null;
  downReadAt = 0;
  asking = null;
  hooks.nvenc = null;
}
