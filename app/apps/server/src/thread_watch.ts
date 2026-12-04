// A watch on the server's thread from beside it. thread.ts and wake.ts log a
// hold once it's over, and the hourly heap line runs on the same thread, so a
// hold that never ends logs nothing at all (Nov 27: mandalorian's server
// stuck 222 min under four Cuffed & Caught renders, heap and GC suspected,
// nothing in its log to say what it was doing).
//
// So a Worker (its own thread and event loop, started once at the start:
// serve.ts) watches a beat the server's thread gives every second (the time,
// its JavaScript heap's size and the longest gap between its beats, in a
// SharedArrayBuffer: a few atomic stores).
// The Worker looks every 5 s. When the beat is 60 s late, it writes one line
// itself to the server's log (`[thread] stalled 60 s: …`), with the process's
// resident memory, the heap at its last reading (every 15 s), and which threads used the
// processor meanwhile: on Linux each thread by name from /proc (JSC's
// collector is `HeapHelper`, its compiler `JITWorker`, the server's own thread
// `main`), on a Mac `ps -M`'s per-thread CPU (no names there: the main thread
// and the rest). Again every 5 min while it lasts, and one line as the beat
// comes back, with how long it was gone. A stall's lines reach the report's
// memory (diag.remember) once the thread is back.
//
// It never waits on the server's thread and nothing it does can throw into
// it. A Worker's gap between its own looks of more than three looks is the
// machine asleep, not a stall: that look is skipped. The Worker is made from
// a string (the function below and diag's own two formatting helpers), so a
// `bun build --compile` binary carries it with no separate entry point (it
// uses nothing of this module's but what it's handed: checked compiled and
// minified, Dec 3).

import * as jsc from "bun:jsc";

import * as diag from "./diag.ts";

export interface WatchOptions {
  /** The log the lines go to (the server's: diag.logPath()). */
  logPath: string;
  /** How late the beat is before it's a stall (tests shorten these). */
  stalledMs?: number;
  /** Said again this often while it lasts. */
  againMs?: number;
  /** How often the Worker looks. */
  checkMs?: number;
  /** How often the server's thread beats. */
  beatMs?: number;
}

const STALLED_MS = 60_000;
const AGAIN_MS = 5 * 60_000;
const CHECK_MS = 5_000;
const BEAT_MS = 1_000;
/** How often a beat also reads the heap's size (said in a stall's lines). */
const HEAP_EVERY_MS = 15_000;

let running: { stop: () => void } | null = null;

/** Starts the watch (once per process; later calls return the first one's stop). */
export function watch(options: WatchOptions): () => void {
  if (running !== null) return running.stop;
  try {
    // [the last beat's time, the heap's size then, the longest gap between beats since the Worker last took it].
    const shared = new BigInt64Array(new SharedArrayBuffer(24));
    // The heap's size is read every `HEAP_EVERY_MS`, not each beat: it walks the heap's blocks, and on an 8 GB M1 short
    // of memory (pages of the heap swapped out) it was most of the JavaScript sampled in holds of seconds (Dec 4,
    // "heapSize ← beat2", 30 to 86% of it).
    let heapAt = Number.NEGATIVE_INFINITY;
    const beat = () => {
      const now = BigInt(Date.now());
      const gap = now - Atomics.exchange(shared, 0, now);
      if (gap > Atomics.load(shared, 2)) Atomics.store(shared, 2, gap);
      if (Number(now) - heapAt < HEAP_EVERY_MS) return;
      heapAt = Number(now);
      Atomics.store(shared, 1, BigInt(jsc.heapSize()));
    };
    Atomics.store(shared, 0, BigInt(Date.now()));
    beat();
    const beatMs = options.beatMs ?? BEAT_MS;
    const timer = setInterval(beat, beatMs);
    timer.unref?.();
    const source = `(${watcher.toString()})(${diag.stamp.toString()}, ${diag.human.toString()})`;
    const url = URL.createObjectURL(new Blob([source], { type: "application/javascript" }));
    const worker = new Worker(url, { smol: true });
    worker.unref();
    worker.onmessage = (event: MessageEvent<diag.Line>) => diag.remember(event.data);
    worker.onerror = (event) => {
      event.preventDefault?.();
      diag.warn("thread", `the thread's watch stopped: ${event.message}`);
    };
    worker.postMessage({
      shared,
      logPath: options.logPath,
      stalledMs: options.stalledMs ?? STALLED_MS,
      againMs: options.againMs ?? AGAIN_MS,
      checkMs: options.checkMs ?? CHECK_MS,
      beatMs,
    });
    const stop = () => {
      clearInterval(timer);
      worker.terminate();
      URL.revokeObjectURL(url);
      running = null;
    };
    running = { stop };
    return stop;
  } catch (error) {
    diag.warn("thread", `watching the thread: ${diag.messageOf(error)}`);
    return () => {};
  }
}

/**
 * The Worker's whole program, run from its source (so it uses nothing from this module: only what it's handed and
 * what any Bun thread has).
 */
function watcher(stamp: (at: number) => string, human: (ms: number) => string): void {
  // Not `require`: a bundler makes that a name of the module this was written in, which a Worker's source hasn't got.
  const fs = process.getBuiltinModule("node:fs");
  const MB = 1 << 20;
  const size = (bytes: number) => (bytes >= 1024 * MB ? `${(bytes / 1024 / MB).toFixed(1)} GB` : `${Math.round(bytes / MB)} MB`);

  interface Setup {
    shared: BigInt64Array;
    logPath: string;
    stalledMs: number;
    againMs: number;
    checkMs: number;
    beatMs: number;
  }
  /** Each thread's processor time so far (ms), by a key, with what to call it. */
  type Threads = Map<string, { name: string; ms: number }>;

  /** Linux: every thread of the process, named (`main` for the server's own), from /proc. */
  function linuxThreads(): Threads {
    const threads: Threads = new Map();
    for (const tid of fs.readdirSync("/proc/self/task")) {
      try {
        const stat = fs.readFileSync(`/proc/self/task/${tid}/stat`, "utf8");
        // After "pid (comm) ": state is field 3, utime 14 and stime 15 (in clock ticks, 100 a second).
        const fields = stat.slice(stat.lastIndexOf(")") + 2).split(" ");
        const ms = (Number(fields[11]) + Number(fields[12])) * 10;
        const name = Number(tid) === process.pid ? "main" : fs.readFileSync(`/proc/self/task/${tid}/comm`, "utf8").trim();
        threads.set(tid, { name, ms });
      } catch {
        // Gone meanwhile.
      }
    }
    return threads;
  }

  /** A Mac: `ps -M`'s threads, the first the main one; its %CPU, as no times per thread are cheap to diff by name. */
  async function macThreads(): Promise<string> {
    const ps = Bun.spawn(["ps", "-M", "-p", String(process.pid)], { stdout: "pipe", stderr: "ignore" });
    const text = await new Response(ps.stdout).text();
    const cpus = text
      .split("\n")
      .slice(1)
      .flatMap((line) => {
        const cpu = line.split(/\s+/).find((token) => /^\d+\.\d+$/.test(token));
        return cpu === undefined ? [] : [Number(cpu)];
      });
    if (cpus.length === 0) return "";
    const [main, ...rest] = cpus;
    const busy = rest.filter((cpu) => cpu >= 1).sort((a, b) => b - a);
    const restSum = rest.reduce((sum, cpu) => sum + cpu, 0);
    return `; processor now: main ${Math.round(main ?? 0)}%, its ${rest.length} other threads ${Math.round(restSum)}%${busy.length === 0 ? "" : ` (the busiest: ${busy.slice(0, 5).map((cpu) => `${Math.round(cpu)}%`).join(", ")})`}`;
  }

  /** Linux: what each thread name used between two readings, the busiest first. */
  function linuxSpent(before: Threads, after: Threads, ms: number): string {
    const byName = new Map<string, { count: number; ms: number }>();
    for (const [tid, now] of after) {
      const used = now.ms - (before.get(tid)?.ms ?? 0);
      const one = byName.get(now.name) ?? { count: 0, ms: 0 };
      one.count += 1;
      one.ms += Math.max(used, 0);
      byName.set(now.name, one);
    }
    const all = [...byName.values()].reduce((sum, one) => sum + one.ms, 0);
    const share = (used: number) => `${Math.round((used / Math.max(ms, 1)) * 100)}%`;
    const busiest = [...byName]
      .filter(([name, one]) => name === "main" || one.ms >= ms * 0.01)
      .sort((a, b) => b[1].ms - a[1].ms)
      .slice(0, 6)
      .map(([name, one]) => `${name}${one.count > 1 ? ` ×${one.count}` : ""} ${share(one.ms)}`);
    return `; processor over the last ${human(ms)}: ${busiest.join(", ")} (all ${after.size} threads ${share(all)})`;
  }

  /** The process's memory: resident now (and its peak, on Linux), and the heap as the server's thread last said. */
  function memory(shared: BigInt64Array): string {
    let peak = "";
    if (process.platform === "linux") {
      try {
        const hwm = /VmHWM:\s+(\d+) kB/.exec(fs.readFileSync("/proc/self/status", "utf8"));
        if (hwm) peak = ` (peak ${size(Number(hwm[1]) * 1024)})`;
      } catch {
        // Not there: said without it.
      }
    }
    return `resident ${size(process.memoryUsage.rss())}${peak}, JavaScript heap ${size(Number(Atomics.load(shared, 1)))} at its last reading`;
  }

  function say(setup: Setup, level: "info" | "warn", message: string): void {
    const at = Date.now();
    const text = `${stamp(at)} ${level === "info" ? "INFO" : "WARN"} [thread] ${message}\n`;
    try {
      // Opened by its path each time: the server sets its log aside (diag.ts rotation) and starts a fresh one.
      fs.appendFileSync(setup.logPath, text);
    } catch {
      // Nowhere to write: still said below.
    }
    if (level !== "info") console.error(`${stamp(at)} edit: thread: ${message}`);
    postMessage({ at, level, area: "thread", message });
  }

  function start(setup: Setup): void {
    const { shared, stalledMs, againMs, checkMs } = setup;
    const linux = process.platform === "linux";
    let lastLook = Date.now();
    /** The stall being watched: when the beat was last seen, when it was last said, and the threads then (Linux). */
    let stall: { since: number; saidAt: number | null; threads: Threads | null; threadsAt: number } | null = null;

    const look = async () => {
      const now = Date.now();
      const asleep = now - lastLook > checkMs * 3;
      lastLook = now;
      const beat = Number(Atomics.load(shared, 0));
      const late = now - beat;
      if (late < setup.beatMs * 3) {
        // The stall's length to the millisecond: the gap the beat that ended it found (taken every look, so a sleep
        // between looks isn't counted for a later stall).
        const gap = Number(Atomics.exchange(shared, 2, 0n));
        if (stall?.saidAt != null) say(setup, "info", `the server's thread is back after ${human(Math.max(gap, stall.saidAt - stall.since))} stalled; ${memory(shared)}`);
        stall = null;
        return;
      }
      // The machine slept (this Worker missed its own looks too): the beat gets its turn first.
      if (asleep) return;
      if (stall === null) {
        stall = { since: beat, saidAt: null, threads: linux ? linuxThreads() : null, threadsAt: now };
        return;
      }
      const due = stall.saidAt === null ? late >= stalledMs : now - stall.saidAt >= againMs;
      if (!due) return;
      let threads = "";
      if (linux) {
        const after = linuxThreads();
        threads = linuxSpent(stall.threads ?? new Map(), after, now - stall.threadsAt);
        stall.threads = after;
        stall.threadsAt = now;
      } else {
        threads = await macThreads().catch(() => "");
      }
      const first = stall.saidAt === null;
      stall.saidAt = now;
      say(setup, "warn", `stalled ${human(late)}: ${first ? "" : "still "}nothing in Edit has run since ${stamp(stall.since).slice(11, 19)}; ${memory(shared)}${threads}`);
    };

    const next = () =>
      setTimeout(() => {
        look()
          .catch((error: unknown) => console.error(`edit: thread: the watch: ${error instanceof Error ? error.message : String(error)}`))
          .finally(next);
      }, checkMs);
    next();
  }

  const scope = globalThis as unknown as { onmessage: ((event: MessageEvent<Setup>) => void) | null };
  scope.onmessage = (event) => {
    scope.onmessage = null;
    start(event.data);
  };
}

/** Tests: whatever watch is running (a server started earlier in the same run) stopped, so a test starts its own. */
export function stopForTests(): void {
  running?.stop();
}
