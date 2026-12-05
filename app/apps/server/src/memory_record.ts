// What Edit held, minute by minute, so the next time a machine runs out of
// memory it names the culprit (Nov 30: systemd-oomd killed a Linux Edit and
// nothing said what had grown). Three things, all in `<home>/memory/`:
//
// - The record: every minute the server's own memory and its children's by
//   kind (Chrome, FFmpeg, finder, Claude Code…: memory.ts `processKind`),
//   with the machine's level and what was available, one JSON line each in
//   `record.jsonl`, turned over at 256 KB into `record.1.jsonl` (two files
//   at most: about a day). The last hour is kept here too for `edit status`.
// - A snapshot when memory gets tight (at most every 10 minutes, the last
//   five kept): every process of Edit's with its command line, and the ten
//   biggest on the machine, whoever's they are.
// - Estimates by kind of work, learned from past runs (`trackMemory` around a
//   run, `memoryEstimate` before one): the biggest it took, eased down 30% a
//   run when it takes less, so placement (farm/) and the guard (headroom.ts
//   `mayRun`'s memoryBytes) know what a kind needs here before starting it.
//
// Resident memory (`ps`'s RSS) throughout: cheap enough to read every minute,
// where a Mac's footprint (`top`) takes half a second.
//
//   GET /api/memory/record   memoryRecord()

import * as fs from "node:fs";
import { join } from "node:path";

import type { App } from "./app.ts";
import * as diag from "./diag.ts";
import * as headroom from "./headroom.ts";
import { json } from "./http/errors.ts";
import type { Router } from "./http/router.ts";
import * as isolate from "./isolate.ts";
import * as memory from "./memory.ts";

const MB = 1024 ** 2;
const GB = 1024 ** 3;

/**
 * What a kind of work takes before a run here says: an export's render in the server grew it by 0.4–0.6 GB for a
 * 2-minute 1080p edit (Nov 30, on an M4), longer and bigger edits more; a headless Chrome 0.2–0.3 GB in its four processes, a map's more; an agent's turn is
 * Claude Code's 150–330 MB and the tools it calls.
 */
export const DEFAULT_ESTIMATES: Record<string, number> = {
  export: 3072 * MB,
  "export-chunk": 2048 * MB,
  review: 2048 * MB,
  agent: 1024 * MB,
  command: 300 * MB,
  playback: 1536 * MB,
  chrome: 800 * MB,
};
/** Any other kind, until a run says. */
const DEFAULT_ESTIMATE = 1024 * MB;

export const MINUTE_MS = 60_000;
const KEPT_MINUTES = 60;
export const RECORD_BYTES = 256 * 1024;
export const SNAPSHOT_EVERY_MS = 10 * 60_000;
export const SNAPSHOTS_KEPT = 5;

/** One process as `ps` lists it. */
export interface Row {
  pid: number;
  ppid: number;
  bytes: number;
  command: string;
}

/** Edit's processes of one kind. */
export interface Part {
  kind: string;
  count: number;
  bytes: number;
}

/** A minute of the record. */
export interface Minute {
  at: number;
  level: memory.Level;
  availableBytes: number;
  totalBytes: number;
  /** The server's own resident memory, and of it the JavaScript heap. */
  server: number;
  heap: number;
  parts: Part[];
  /** The server and every child. */
  total: number;
}

export const hooks = {
  /** Every process: pid, parent, resident KB, command line. */
  processes: () => memory.output(process.platform === "darwin" ? ["ps", "-axo", "pid=,ppid=,rss=,command="] : ["ps", "-eo", "pid=,ppid=,rss=,args="]),
  now: () => Date.now(),
  pid: () => process.pid,
  usage: (fallbackRss?: number) => memory.usageNow(fallbackRss),
  /**
   * How many files the server holds open (Linux; null elsewhere, or when even that can't be read): Bun's "Failed to get
   * memory usage" (#94) is most likely its read of /proc failing with none left to open.
   */
  openFiles: async (): Promise<number | null> => (process.platform === "linux" ? fs.promises.readdir("/proc/self/fd").then((names) => names.length, () => null) : null),
};

/** `ps`'s rows (pid, ppid, RSS in KB, command line). */
export function parseProcesses(text: string): Row[] {
  return text.split("\n").flatMap((line) => {
    const match = /^\s*(\d+)\s+(\d+)\s+(\d+)\s+(.+)$/u.exec(line);
    return match === null ? [] : [{ pid: Number(match[1]), ppid: Number(match[2]), bytes: Number(match[3]) * 1024, command: match[4]!.trim() }];
  });
}

/** `root` and everything it started, by pid (`root` first). */
export function treeOf(rows: Row[], root: number): Row[] {
  const mine = new Set([root]);
  for (let grew = true; grew; ) {
    grew = false;
    for (const row of rows) if (!mine.has(row.pid) && mine.has(row.ppid)) { mine.add(row.pid); grew = true; }
  }
  return rows.filter((row) => mine.has(row.pid)).sort((a, b) => (a.pid === root ? -1 : b.pid === root ? 1 : 0));
}

/** The server's children summed by kind, most first. */
export function partsOf(children: Row[]): Part[] {
  const kinds = new Map<string, Part>();
  for (const row of children) {
    const kind = memory.processKind(row.command);
    const one = kinds.get(kind) ?? { kind, count: 0, bytes: 0 };
    one.count += 1;
    one.bytes += row.bytes;
    kinds.set(kind, one);
  }
  return [...kinds.values()].sort((a, b) => b.bytes - a.bytes);
}

/** Children of under this much a kind are said together at the end of the line (a `ps`, a `caffeinate`). */
const SMALL_PART = 50 * MB;

/** The children's part of the "nearly out" line: ", Chrome ×12 4.1 GB, node ×6 3.2 GB, and 9 more 0.1 GB" ("" for none). */
export function partsLine(parts: Part[]): string {
  const big = parts.filter((one) => one.bytes >= SMALL_PART);
  const small = parts.filter((one) => one.bytes < SMALL_PART);
  const said = big.map((one) => `${one.kind}${one.count > 1 ? ` ×${one.count}` : ""} ${(one.bytes / GB).toFixed(1)} GB`);
  const count = small.reduce((sum, one) => sum + one.count, 0);
  if (count > 0) said.push(`${big.length === 0 ? "" : "and "}${count} more ${(small.reduce((sum, one) => sum + one.bytes, 0) / GB).toFixed(1)} GB`);
  return said.length === 0 ? "" : `, ${said.join(", ")}`;
}

/** An estimate after a run that took `peak` at most: up to it at once, down 30% of the way a run. */
export function learned(before: number | undefined, peak: number): number {
  if (before === undefined) return Math.round(peak);
  return Math.round(peak >= before ? peak : 0.7 * before + 0.3 * peak);
}

// ── The state ──

let home: string | null = null;
let minutes: Minute[] = [];
let minuteAt = 0;
let snapshotAt = 0;
let snapshot: string | null = null;
let estimates: Record<string, { bytes: number; runs: number }> = {};
let stopSampling: (() => void) | null = null;

interface Tracker {
  kind: string;
  pid: number | undefined;
  base: number;
  peak: number;
}
const trackers = new Set<Tracker>();

const dir = () => (home === null ? null : join(home, "memory"));

/** Starts the record in `<home>/memory` (serve.ts, once): learned estimates read back, a minute on each reading. */
export function start(at: string): void {
  home = at;
  writing = writing.then(() =>
    fs.promises
      .readFile(join(at, "memory", "estimates.json"), "utf8")
      .then((text) => {
        const read = JSON.parse(text) as unknown;
        if (read !== null && typeof read === "object") estimates = { ...(read as typeof estimates), ...estimates };
      })
      .catch(() => {}),
  );
  stopSampling?.();
  stopSampling = headroom.onSample((room) => {
    const now = hooks.now();
    writing = writing.then(() => onSample(room, now));
  });
}

/** What's being written (a minute, a snapshot, the estimates), one after another. */
let writing: Promise<void> = Promise.resolve();

/** Once everything asked of the record so far is written (tests). */
export function recorded(): Promise<void> {
  return writing;
}

async function onSample(room: headroom.Headroom, now: number): Promise<void> {
  const minuteDue = now - minuteAt >= MINUTE_MS;
  const snapshotDue = room.memory.level === "tight" && now - snapshotAt >= SNAPSHOT_EVERY_MS;
  if (!minuteDue && !snapshotDue && trackers.size === 0) return;
  try {
    // Not the `ps` reading them.
    const rows = parseProcesses(await hooks.processes()).filter((row) => !/^(\/bin\/)?ps\s+-/u.test(row.command));
    const server = hooks.pid();
    const tree = treeOf(rows, server);
    const usage = hooks.usage(tree[0]?.pid === server ? tree[0].bytes : 0);
    for (const tracker of trackers) tracker.peak = Math.max(tracker.peak, use(tracker, rows, usage.rss));
    if (minuteDue) {
      minuteAt = now;
      const parts = partsOf(tree.slice(1));
      const minute: Minute = {
        at: now,
        level: room.memory.level,
        availableBytes: room.memory.availableBytes,
        totalBytes: room.memory.totalBytes,
        server: usage.rss,
        heap: usage.heapUsed,
        parts,
        total: usage.rss + parts.reduce((sum, one) => sum + one.bytes, 0),
      };
      minutes.push(minute);
      if (minutes.length > KEPT_MINUTES) minutes.shift();
      await append(minute);
    }
    if (snapshotDue) {
      snapshotAt = now;
      await writeSnapshot(room, rows, tree, usage, now);
    }
  } catch (error) {
    diag.warn("memory", `the memory record: ${diag.messageOf(error)}`);
  }
}

/** What a tracked run holds now: its own process tree, or what the server grew by since it started. */
function use(tracker: Tracker, rows: Row[], serverRss: number): number {
  if (tracker.pid === undefined) return Math.max(0, serverRss - tracker.base);
  return treeOf(rows, tracker.pid).reduce((sum, row) => sum + row.bytes, 0);
}

async function append(minute: Minute): Promise<void> {
  const folder = dir();
  if (folder === null) return;
  await fs.promises.mkdir(folder, { recursive: true });
  const file = join(folder, "record.jsonl");
  const size = await fs.promises.stat(file).then((stat) => stat.size).catch(() => 0);
  if (size >= RECORD_BYTES) await fs.promises.rename(file, join(folder, "record.1.jsonl")).catch(() => {});
  await fs.promises.appendFile(file, `${JSON.stringify(minute)}\n`);
}

async function writeSnapshot(room: headroom.Headroom, rows: Row[], tree: Row[], usage: ReturnType<typeof hooks.usage>, now: number): Promise<void> {
  const folder = dir();
  if (folder === null) return;
  await fs.promises.mkdir(folder, { recursive: true });
  const mine = new Set(tree.map((row) => row.pid));
  const taken = {
    at: new Date(now).toISOString(),
    headroom: room,
    isolation: isolate.isolation(),
    server: { pid: hooks.pid(), rss: usage.rss, heap: usage.heapUsed, external: usage.external, open_files: await hooks.openFiles() },
    edit: tree.map((row) => ({ pid: row.pid, kind: memory.processKind(row.command), bytes: row.bytes, command: row.command.slice(0, 300) })),
    biggest: rows
      .filter((row) => !mine.has(row.pid))
      .sort((a, b) => b.bytes - a.bytes)
      .slice(0, 10)
      .map((row) => ({ pid: row.pid, bytes: row.bytes, command: row.command.slice(0, 120) })),
  };
  const file = join(folder, `tight-${taken.at.replace(/[:.]/gu, "-")}.json`);
  await fs.promises.writeFile(file, JSON.stringify(taken, null, 1));
  snapshot = file;
  const kept = (await fs.promises.readdir(folder)).filter((name) => /^tight-.*\.json$/u.test(name)).sort();
  for (const old of kept.slice(0, Math.max(0, kept.length - SNAPSHOTS_KEPT))) await fs.promises.rm(join(folder, old), { force: true });
  diag.warn(
    "memory",
    `memory is nearly out (${(room.memory.availableBytes / GB).toFixed(1)} GB available): Edit holds ${(usage.rss / GB).toFixed(1)} GB in its server${partsLine(partsOf(tree.slice(1)))}; the biggest on the machine: ${taken.biggest.slice(0, 3).map((one) => `${one.command.split(/\s+/u)[0]!.split("/").at(-1)} ${(one.bytes / GB).toFixed(1)} GB`).join(", ")} (${file})`,
  );
}

// ── For others ──

/** What `kind` of work is expected to take here: the biggest of its runs, eased down (`learned`), or a default until one ran. */
export function memoryEstimate(kind: string): number {
  return estimates[kind]?.bytes ?? DEFAULT_ESTIMATES[kind] ?? DEFAULT_ESTIMATE;
}

/**
 * Measures a run of `kind` for its estimate: `pid`'s process tree when it's a child of its own (a Chrome, the finder),
 * else what the server grows by while it runs. Call what's returned when it ends (once).
 */
export function trackMemory(kind: string, pid?: number): () => void {
  const tracker: Tracker = { kind, pid, base: hooks.usage().rss, peak: 0 };
  trackers.add(tracker);
  // Read at headroom's quick pace while it runs (every 5 s, not every minute).
  headroom.headroom();
  let open = true;
  return () => {
    if (!open) return;
    open = false;
    trackers.delete(tracker);
    if (pid === undefined) tracker.peak = Math.max(tracker.peak, hooks.usage().rss - tracker.base);
    // A run too short to be read (no reading while it ran, or nothing grown) teaches nothing.
    if (tracker.peak <= 0) return;
    const before = estimates[kind];
    estimates[kind] = { bytes: learned(before?.bytes, tracker.peak), runs: (before?.runs ?? 0) + 1 };
    writing = writing.then(save);
  };
}

async function save(): Promise<void> {
  const folder = dir();
  if (folder === null) return;
  try {
    await fs.promises.mkdir(folder, { recursive: true });
    const file = join(folder, "estimates.json");
    const tmp = `${file}.${process.pid}.tmp`;
    await fs.promises.writeFile(tmp, JSON.stringify(estimates, null, 1));
    await fs.promises.rename(tmp, file);
  } catch (error) {
    diag.warn("memory", `keeping what work takes: ${diag.messageOf(error)}`);
  }
}

/**
 * What `edit status` shows of memory: the last minute, the hour's biggest minute, the last tight snapshot, how heavy
 * work is kept apart, and what each kind of work is expected to take.
 */
export function memoryRecord(): {
  now: Minute | null;
  peak: Minute | null;
  snapshot: string | null;
  isolation: ReturnType<typeof isolate.isolation>;
  estimates: Record<string, number>;
} {
  const kinds = new Set([...Object.keys(DEFAULT_ESTIMATES), ...Object.keys(estimates)]);
  return {
    now: minutes.at(-1) ?? null,
    peak: minutes.reduce<Minute | null>((most, one) => (most === null || one.total > most.total ? one : most), null),
    snapshot,
    isolation: isolate.isolation(),
    estimates: Object.fromEntries([...kinds].sort().map((kind) => [kind, memoryEstimate(kind)])),
  };
}

export function routes(router: Router<App>): void {
  router.get("/api/memory/record", () => json(memoryRecord()));
}

/** Tests: nothing recorded, learned or tracked. */
export function resetForTests(): void {
  stopSampling?.();
  stopSampling = null;
  home = null;
  minutes = [];
  minuteAt = 0;
  snapshotAt = 0;
  snapshot = null;
  estimates = {};
  trackers.clear();
  writing = Promise.resolve();
}
