// Whether this Mac is short of memory, as macOS judges it (Nov 4: JJ's Mac,
// "0.1 GB free"; the free-pages count says that on any Mac, so it's never the
// measure). macOS's own pressure level is the one Activity Monitor colours:
// normal, warn (yellow), critical (red). The window shows a quiet "Low memory"
// chip in its top bar while it's low, naming the app (other than Edit) using
// the most, so the person can quit it themselves.
//
// Low once the pressure has been yellow for 30 s, or at once when it's red;
// over after a minute back at normal, so a passing spike doesn't flicker it.
// Read every 5 s, only once a window has asked. On Linux the kernel's own
// measures stand in for macOS's level (`linuxPressure`). Also
// here: what a report says of memory (Edit's part, the biggest apps), and the
// Claude Code questions held to three at once while memory is short.
//
// Since Nov 30 also the whole machine's memory as headroom.ts reads it
// (`readMemory`, `levelOf`: ok, low, tight), and what Edit lets go of when
// it's tight or nobody needs Edit (`whenShort`, `letGo`).
//
//   GET /api/memory   { low: false } | { low: true, critical, app: { name, bytes } | null }

import * as jsc from "bun:jsc";
import * as fs from "node:fs";
import * as os from "node:os";

import type { App } from "./app.ts";
import * as diag from "./diag.ts";
import { json } from "./http/errors.ts";
import type { Router } from "./http/router.ts";
import * as thread from "./thread.ts";
import { appBundle } from "./update.ts";

/** macOS's `kern.memorystatus_vm_pressure_level`: 1 normal, 2 warn, 4 critical. */
export type Pressure = 1 | 2 | 4;

export interface MemoryState {
  low: boolean;
  critical: boolean;
  /** When the pressure last went above normal (null while normal). */
  raisedAt: number | null;
  /** When it came back to normal while low (null otherwise). */
  calmAt: number | null;
}

export const WARN_FOR_MS = 30_000;
export const CALM_FOR_MS = 60_000;
const READ_EVERY_MS = 5_000;
/** The biggest app is looked up again at most this often while low (`top` takes about half a second). */
const APP_EVERY_MS = 30_000;

export const calm: MemoryState = { low: false, critical: false, raisedAt: null, calmAt: null };

/** The state after reading `pressure` at `now`. */
export function judge(state: MemoryState, pressure: Pressure, now: number): MemoryState {
  if (pressure === 1) {
    if (!state.low) return calm;
    const calmAt = state.calmAt ?? now;
    return now - calmAt >= CALM_FOR_MS ? calm : { low: true, critical: false, raisedAt: null, calmAt };
  }
  const raisedAt = state.raisedAt ?? now;
  const critical = pressure === 4;
  return { low: state.low || critical || now - raisedAt >= WARN_FOR_MS, critical, raisedAt, calmAt: null };
}

export interface BigApp {
  name: string;
  bytes: number;
}

/** Each process's footprint (`top`'s MEM, what Activity Monitor shows) by pid. */
export function footprints(text: string): Map<number, number> {
  const used = new Map<number, number>();
  for (const line of text.split("\n")) {
    const match = /^\s*(\d+)\s+(\d+(?:\.\d+)?)([BKMG])\+?-?\s*$/.exec(line);
    if (match === null) continue;
    const unit = { B: 1, K: 1024, M: 1024 ** 2, G: 1024 ** 3 }[match[3] as "B" | "K" | "M" | "G"];
    used.set(Number(match[1]), Number(match[2]) * unit);
  }
  return used;
}

/**
 * The apps using the most memory, other than Edit, most first: footprints
 * summed by the outermost `.app` each executable is in (`ps -axo pid=,comm=`),
 * so Chrome's helpers count as Chrome. Processes outside an app (Edit's server,
 * Claude Code) aren't named.
 */
export function biggestApps(top: string, paths: string, edit: string | null, count = 3): BigApp[] {
  const used = footprints(top);
  const apps = new Map<string, number>();
  for (const line of paths.split("\n")) {
    const match = /^\s*(\d+)\s+(.+)$/.exec(line);
    if (match === null) continue;
    const bundle = /^(.*?\.app)(?:\/|$)/.exec(match[2]!)?.[1];
    if (bundle === undefined || bundle === edit) continue;
    apps.set(bundle, (apps.get(bundle) ?? 0) + (used.get(Number(match[1])) ?? 0));
  }
  return [...apps]
    .filter(([, bytes]) => bytes > 0)
    .sort((a, b) => b[1] - a[1])
    .slice(0, count)
    .map(([bundle, bytes]) => ({ name: bundle.slice(bundle.lastIndexOf("/") + 1, -".app".length), bytes }));
}

/** The app using the most memory, other than Edit (`biggestApps`' first). */
export function biggestApp(top: string, paths: string, edit: string | null): BigApp | null {
  return biggestApps(top, paths, edit, 1)[0] ?? null;
}

/** What Edit's server and the work it runs (its child processes, by kind) use: footprints, from `ps -axo pid=,ppid=,comm=` and `top`. */
export function editUse(top: string, tree: string, server: number): { server: number; parts: { kind: string; count: number; bytes: number }[] } {
  const used = footprints(top);
  const rows = tree.split("\n").flatMap((line) => {
    const match = /^\s*(\d+)\s+(\d+)\s+(.+)$/.exec(line);
    return match === null ? [] : [{ pid: Number(match[1]), ppid: Number(match[2]), comm: match[3]!.trim() }];
  });
  const mine = new Set([server]);
  for (let grew = true; grew; ) {
    grew = false;
    for (const row of rows) if (!mine.has(row.pid) && mine.has(row.ppid)) { mine.add(row.pid); grew = true; }
  }
  const kinds = new Map<string, { count: number; bytes: number }>();
  for (const row of rows) {
    if (row.pid === server || !mine.has(row.pid)) continue;
    const kind = processKind(row.comm);
    const one = kinds.get(kind) ?? { count: 0, bytes: 0 };
    one.count++;
    one.bytes += used.get(row.pid) ?? 0;
    kinds.set(kind, one);
  }
  // Under 50 MB says nothing a reader acts on (caffeinate, a `top`).
  return { server: used.get(server) ?? 0, parts: [...kinds].map(([kind, one]) => ({ kind, ...one })).filter((one) => one.bytes >= 50 * 1024 ** 2).sort((a, b) => b.bytes - a.bytes) };
}

const gb = (bytes: number) => `${(bytes / 1024 ** 3).toFixed(1)} GB`;

/** A report's line: "Edit 1.4 GB (server 0.6 GB · Claude Code ×3 0.7 GB · FFmpeg ×2 0.1 GB) · biggest apps: Google Chrome 9.4 GB, Slack 1.1 GB". */
export function useLine(use: ReturnType<typeof editUse>, apps: BigApp[]): string {
  const total = use.server + use.parts.reduce((sum, one) => sum + one.bytes, 0);
  const parts = [`server ${gb(use.server)}`, ...use.parts.map((one) => `${one.kind}${one.count > 1 ? ` ×${one.count}` : ""} ${gb(one.bytes)}`)];
  const biggest = apps.length === 0 ? "" : ` · biggest apps: ${apps.map((app) => `${app.name} ${gb(app.bytes)}`).join(", ")}`;
  return `Edit ${gb(total)} (${parts.join(" · ")})${biggest}`;
}

/** This Mac's memory use for a report (macOS only; null elsewhere or when it can't be read). */
export async function useNow(): Promise<string | null> {
  if (process.platform !== "darwin") return null;
  const [top, tree] = await Promise.all([output(["top", "-l", "1", "-stats", "pid,mem"]), output(["ps", "-axo", "pid=,ppid=,comm="])]);
  if (top === "" || tree === "") return null;
  const paths = tree.replace(/^(\s*\d+)\s+\d+/gm, "$1");
  return useLine(editUse(top, tree, process.pid), biggestApps(top, paths, editBundle()));
}

/** A program's output, "" when it can't run; ended after `timeoutMs` (what ends a wait on it). */
export async function output(command: string[], timeoutMs = 5_000): Promise<string> {
  try {
    const child = Bun.spawn(command, { stdin: "ignore", stdout: "pipe", stderr: "ignore", timeout: timeoutMs });
    const text = await new Response(child.stdout).text();
    await child.exited;
    return text;
  } catch {
    return "";
  }
}

async function readPressure(): Promise<Pressure> {
  return (await readMemory())?.pressure ?? 1;
}

// ── The whole machine's memory now ──
//
// What the machine has to give now, whoever holds the rest: headroom.ts reads it every few seconds for its level
// (`levelOf`), export_capacity.ts for a second export, the memory record for its minutes. A Mac's in one `sysctl`
// (macOS's own available share, never the free-pages count, and its pressure level); Linux's from /proc
// (MemAvailable, never MemFree, and PSI's stalls). Never a blocking read.

/** The machine's memory as read once: its pressure level, what's available now, and all of it. */
export interface Reading {
  pressure: Pressure;
  availableBytes: number;
  totalBytes: number;
}

/** A Mac's `sysctl -n kern.memorystatus_level kern.memorystatus_vm_pressure_level`: the available share (0–100), then the level. */
export function macReading(text: string, totalBytes: number): Reading | null {
  const [share, level] = text.trim().split(/\s+/u).map((one) => Number.parseInt(one, 10));
  if (share === undefined || !Number.isFinite(share) || share < 0 || share > 100) return null;
  return { pressure: level === 4 ? 4 : level === 2 ? 2 : 1, availableBytes: Math.round((share / 100) * totalBytes), totalBytes };
}

/** Linux's /proc/meminfo and /proc/pressure/memory as a reading (null without MemAvailable). */
export function linuxReading(meminfo: string, psi: string): Reading | null {
  const kb = (name: string) => Number(new RegExp(`^${name}:\\s+(\\d+)`, "mu").exec(meminfo)?.[1] ?? Number.NaN);
  const available = kb("MemAvailable") * 1024;
  const total = kb("MemTotal") * 1024;
  if (!Number.isFinite(available) || !Number.isFinite(total) || total <= 0) return null;
  return { pressure: linuxPressure(meminfo, psi), availableBytes: available, totalBytes: total };
}

/** How the machine's memory is read: a program's output, a file's text (tests stand in for both). */
export const readHooks = {
  platform: process.platform as string,
  output: (command: string[]) => output(command),
  file: (path: string) => fs.promises.readFile(path, "utf8").catch(() => ""),
};

/** This machine's memory now; null where it can't be read (neither a Mac nor Linux, or the read failed). */
export async function readMemory(): Promise<Reading | null> {
  if (readHooks.platform === "linux") {
    const [meminfo, psi] = await Promise.all([readHooks.file("/proc/meminfo"), readHooks.file("/proc/pressure/memory")]);
    return linuxReading(meminfo, psi);
  }
  if (readHooks.platform !== "darwin") return null;
  return macReading(await readHooks.output(["sysctl", "-n", "kern.memorystatus_level", "kern.memorystatus_vm_pressure_level"]), os.totalmem());
}

/** The machine's memory in a word: enough (`ok`), short (`low`: no heavy work starts), or nearly out (`tight`: Edit lets go of what it can). */
export type Level = "ok" | "low" | "tight";

/** Under this much available the machine is nearly out, whatever its share or the system's level. */
export const TIGHT_BYTES = 1024 ** 3;
/** Under this much (or under `LOW_SHARE` of it all, when that's more) it's short. */
export const LOW_BYTES = 2 * 1024 ** 3;
export const LOW_SHARE = 0.08;

/**
 * The level from the judged pressure (`judge`: yellow for 30 s or red, over after a calm minute) and what's available
 * now: tight on red or under 1 GB; low while the system says short or under 2 GB (8% of a big machine); else ok.
 */
export function levelOf(state: MemoryState, reading: Reading): Level {
  if (state.critical || reading.availableBytes < TIGHT_BYTES) return "tight";
  if (state.low || reading.availableBytes < Math.max(LOW_BYTES, LOW_SHARE * reading.totalBytes)) return "low";
  return "ok";
}

// ── Letting go ──
//
// What Edit holds that it can give back and make again: the Chromes kept warm for effects' looks, a smooth playback
// render under way (asked again, it carries on from its chunks). Each module says so as it loads (`whenShort`), and
// is asked to let go (`letGo`) when memory gets tight, or once Edit has had no window and no work for a while
// (headroom.ts says when). Then the JavaScript heap is collected.

/** Why Edit lets go: the machine is nearly out of memory, or nobody needs Edit's warm things now. */
export type LetGoWhy = "tight" | "idle";

const shedders: { what: string; shed: (why: LetGoWhy) => boolean | void | Promise<boolean | void> }[] = [];

/** `shed` lets go of `what` when asked (answering false when it held nothing); the function returned stops asking. */
export function whenShort(what: string, shed: (why: LetGoWhy) => boolean | void | Promise<boolean | void>): () => void {
  const one = { what, shed };
  shedders.push(one);
  return () => {
    const at = shedders.indexOf(one);
    if (at >= 0) shedders.splice(at, 1);
  };
}

/** Asks everything that said it can let go (`whenShort`) to, then collects the heap: what let go, for the log. */
export async function letGo(why: LetGoWhy): Promise<string[]> {
  const went: string[] = [];
  for (const one of [...shedders]) {
    try {
      if ((await one.shed(why)) !== false) went.push(one.what);
    } catch (error) {
      diag.warn("memory", `letting go of ${one.what}: ${diag.messageOf(error)}`);
    }
  }
  // A full collection keeps the thread a moment (tens of ms on Edit's heap): only when nobody's using Edit, or memory is nearly out.
  thread.note(`letting go of memory (${why})`);
  Bun.gc(true);
  diag.info("memory", `${why === "tight" ? "memory is nearly out" : "no window and no work"}: let go of ${went.length === 0 ? "nothing kept" : went.join(", ")}`);
  return went;
}

/**
 * What a process of Edit's is, by its command line: what the memory record and a report count it as. One of no kind
 * here is its program's own name (a shell's is "shell"): until Dec 5 it was "other", and a Linux machine nearly out
 * of memory said "other ×31 10.0 GB" of what Edit had started, which named nothing (#94).
 */
export function processKind(command: string): string {
  const program = command.trim().split(/\s+/u)[0] ?? "";
  const name = program.slice(program.lastIndexOf("/") + 1);
  if (/^ff(mpeg|probe)$/u.test(name)) return "FFmpeg";
  if (/claude/iu.test(name) || /claude-code|claude-agent-sdk/iu.test(command)) return "Claude Code";
  if (/chrom|Google Chrome|msedge/iu.test(command)) return "Chrome";
  if (/webkit/iu.test(name)) return "WebKit";
  if (/^(Edit|edit-window)$/u.test(name)) return "window";
  if (/^python/iu.test(name)) return "Python";
  if (/^-?(sh|bash|zsh|dash|fish)$/u.test(name)) return "shell";
  // A login shell's "-bash", a program in brackets (a kernel thread's, never Edit's), an interpreter's version.
  const own = name.replace(/^[-[(]+|[\])]+$/gu, "").slice(0, 32);
  return own === "" ? "other" : own;
}

/**
 * The server's own resident memory and its JavaScript heap now, never throwing: Bun's `process.memoryUsage()` can fail
 * ("Failed to get memory usage", #94: on a Linux server with 1,343 tasks, and the memory record stopped there). Then
 * the heap is JavaScriptCore's own count and the resident memory `fallbackRss` (`ps`'s, when the caller has it), else 0.
 */
export function usageNow(fallbackRss = 0): { rss: number; heapUsed: number; external: number } {
  try {
    const usage = process.memoryUsage();
    return { rss: usage.rss, heapUsed: usage.heapUsed, external: usage.external };
  } catch {
    let heap = 0;
    try {
      heap = jsc.heapStats().heapSize;
    } catch {
      // Left at 0.
    }
    return { rss: fallbackRss, heapUsed: heap, external: 0 };
  }
}

/**
 * macOS's three levels from Linux's measures: the share of memory the kernel
 * calls available (MemAvailable, never MemFree, which the page cache keeps
 * near zero), and the share of the last 10 s that work stalled waiting for
 * memory (PSI: `some`, a task waited; `full`, all of them did). Red under 5%
 * available or a tenth of the time fully stalled; yellow under 12% or a fifth
 * of the time partly stalled.
 */
export function linuxPressure(meminfo: string, psi: string): Pressure {
  const kb = (name: string) => Number(new RegExp(`^${name}:\\s+(\\d+)`, "mu").exec(meminfo)?.[1] ?? Number.NaN);
  const share = (kb("MemAvailable") / kb("MemTotal")) * 100;
  const stalled = (kind: string) => Number(new RegExp(`^${kind} avg10=([\\d.]+)`, "mu").exec(psi)?.[1] ?? 0);
  if (share < 5 || stalled("full") >= 10) return 4;
  if (share < 12 || stalled("some") >= 20) return 2;
  return 1;
}

/** Linux's biggest app other than Edit (its process and everything it started): the command using the most resident memory, its processes added up. */
async function readBiggestLinuxApp(): Promise<BigApp | null> {
  const rows = (await output(["ps", "-eo", "pid=,ppid=,rss=,comm="])).split("\n").flatMap((line) => {
    const parts = /^\s*(\d+)\s+(\d+)\s+(\d+)\s+(.+)$/u.exec(line);
    return parts === null ? [] : [{ pid: Number(parts[1]), ppid: Number(parts[2]), bytes: Number(parts[3]) * 1024, name: parts[4]!.trim() }];
  });
  const edits = new Set([process.pid]);
  for (let grew = true; grew; ) {
    grew = false;
    for (const row of rows) {
      if (edits.has(row.pid) || !edits.has(row.ppid)) continue;
      edits.add(row.pid);
      grew = true;
    }
  }
  const byName = new Map<string, number>();
  for (const row of rows) if (!edits.has(row.pid)) byName.set(row.name, (byName.get(row.name) ?? 0) + row.bytes);
  const [name, bytes] = [...byName].sort((a, b) => b[1] - a[1])[0] ?? [];
  return name === undefined || bytes === undefined ? null : { name: name === "chrome" ? "Google Chrome" : name, bytes };
}

function editBundle(): string | null {
  try {
    return appBundle(fs.realpathSync(process.execPath));
  } catch {
    return null;
  }
}

async function readBiggestApp(): Promise<BigApp | null> {
  if (process.platform === "linux") return readBiggestLinuxApp();
  const [top, paths] = await Promise.all([output(["top", "-l", "1", "-stats", "pid,mem"]), output(["ps", "-axo", "pid=,comm="])]);
  return biggestApp(top, paths, editBundle());
}

let state = calm;
let app: BigApp | null = null;
let appAt = 0;
let readAt = 0;
let reading = false;

async function read(): Promise<void> {
  if (reading) return;
  reading = true;
  try {
    const now = Date.now();
    state = judge(state, await readPressure(), now);
    if (!state.low) {
      app = null;
      appAt = 0;
    } else if (now - appAt >= APP_EVERY_MS) {
      appAt = now;
      app = await readBiggestApp();
    }
  } finally {
    reading = false;
  }
}

export function routes(router: Router<App>): void {
  router.get("/api/memory", async () => {
    if (process.platform !== "darwin" && process.platform !== "linux") return json({ low: false });
    // Read as the pages ask (each every 10 s), at most once in READ_EVERY_MS however many ask: on a timer of its
    // own from the first ask on, a Mac's server ran sysctl every 5 s for good, a page open or not.
    if (Date.now() - readAt >= READ_EVERY_MS) {
      // Unread a while (no page asking): what was judged then is stale, and the holds start again from now.
      if (readAt !== 0 && Date.now() - readAt > 6 * READ_EVERY_MS) state = calm;
      readAt = Date.now();
      await read();
    }
    return json(state.low ? { low: true, critical: state.critical, app } : { low: false });
  });
}

// ── Claude Code while memory is short ──
//
// Each Claude Code process takes 150–330 MB (measured Nov 4: 150 MB fresh,
// 200–330 MB after a long session), and a fast script build starts eight at
// once, beside the agent, Ideas and Thumbnails. On a Mac that macOS already
// calls short (yellow or red), that's what tips it into swapping, which
// slows everything on it, playback and exports too. So while it's short,
// Script mode's, Ideas' and Thumbnails' questions (writer/claude.ts `ask`)
// start at most three at a time; the rest start as those end. With memory to
// spare nothing waits. The edit agent's own turn never waits here.

/** Claude Code processes at once while memory is short. */
export const CLAUDE_WHEN_SHORT = 3;
/** How often a question waiting looks again (memory may have come back). */
const CLAUDE_LOOK_MS = 5_000;

export const claudeGate = { pressure: readPressure, lookMs: CLAUDE_LOOK_MS };
let claudes = 0;
let woken: (() => void)[] = [];

/** Running Claude Code questions (for tests and reports). */
export const claudesRunning = (): number => claudes;

/**
 * A place for one Claude Code question: at once when memory isn't short or
 * fewer than three run, else when one ends or memory comes back. Call the
 * release when the question ends (once). `label` names it in the log.
 */
export async function claudeTurn(label: string, signal?: AbortSignal): Promise<() => void> {
  let said = false;
  while (claudes >= CLAUDE_WHEN_SHORT && (await claudeGate.pressure()) !== 1) {
    if (signal?.aborted) throw new Error("stopped");
    if (!said) {
      said = true;
      diag.info("memory", `${label}: waiting to start, as ${claudes} Claude Code questions are running and the system says memory is short`);
    }
    await new Promise<void>((resolve) => {
      const done = () => {
        clearTimeout(timer);
        signal?.removeEventListener("abort", done);
        resolve();
      };
      const timer = setTimeout(done, claudeGate.lookMs);
      woken.push(done);
      signal?.addEventListener("abort", done, { once: true });
    });
  }
  if (signal?.aborted) throw new Error("stopped");
  claudes++;
  let held = true;
  return () => {
    if (!held) return;
    held = false;
    claudes--;
    const waiting = woken;
    woken = [];
    for (const wake of waiting) wake();
  };
}
