// The server's one thread. Everything Edit answers waits its turn on it: a
// page, the player's reads, a progress line, a timer, the events socket. Work
// that keeps it for seconds is felt everywhere at once, as a freeze "out of
// nowhere" (Nov 20, Sphe's Linux Edit: `GET /api/health` took 27.6 s with
// nothing listed as running; Script mode's cloud round was writing its whole
// ledger once a script, 20 to 30 seconds of every minute, and had since Oct
// 29; joining a cloud file's whole copy held it for the length of the file).
//
// Two things live here:
// - `breather`: a long loop over many small synchronous steps gives the rest
//   of Edit its turn every few milliseconds. An `await` on something already
//   settled does NOT do that (it goes on in the same turn), which is how a
//   loop of awaits froze the server.
// - `note` and `held`: work that may take the thread says what it is as it
//   starts, and a hold of two seconds or more is logged with the last thing
//   that said so, and kept for this Mac's report, so the next freeze names
//   itself instead of being found by a person.
// - `sampleHolds` and `drain`: what last said it was starting is often not
//   what kept the thread (Dec 1, #26: kenobi's 550 holds in ten hours named
//   GET /api/health, /api/memory and whatever page asked last, none of them
//   the work). So the server's JavaScript is sampled while it runs (JSC's
//   sampling profiler: a stack every 2 ms the thread runs JavaScript,
//   nothing while it waits; under 1% of its time, measured), the samples are
//   let go at every beat (wake.ts), and a hold names the functions its own
//   samples were in, and how much of it was JavaScript at all (the rest is
//   garbage collection, a native call, or the disk).
//
// `GET /api/health` answers on this thread too, and so waits out a hold like
// everything else. Answering it during one would take a second listener (a
// Worker on a port of its own, or a file the CLI reads): not done (Dec 2,
// #26), as the CLI already reads a held port with its running.json as
// running (69ad33f8) and nothing else needs it more than the rest of Edit
// does. The fix is the holds: nightly-108's named them (Script mode's
// storage round parsing every script, the cleaner's pass for room run on the
// thread, the house words read from an effect's sound data), and none of
// those holds the thread now.

import * as jsc from "bun:jsc";

import * as diag from "./diag.ts";

/**
 * A breath for a loop: `await breathe()` in each pass returns at once until `everyMs` has gone by since the last
 * breath, then lets everything waiting on the thread go first (a turn of the event loop, not a microtask).
 */
export function breather(everyMs = 8): () => Promise<void> {
  let last = performance.now();
  return async () => {
    if (performance.now() - last < everyMs) return;
    await new Promise<void>((resolve) => setImmediate(resolve));
    last = performance.now();
  };
}

/** What last said it was starting on the thread, and when. */
let last: { what: string; at: number } | null = null;

/** Work that may keep the thread says what it is, as it starts (cheap: a variable). */
export function note(what: string): void {
  last = { what, at: performance.now() };
}

/** A hold of the thread: when it ended, how long nothing else ran, and what had last said it was starting. */
export interface Hold {
  at: number;
  ms: number;
  /** Processor time the whole process used meanwhile (its other threads' too). */
  busyMs: number;
  during: string | null;
  /** What its sampled JavaScript was in (`sampled`), when the thread was being sampled. */
  ran?: Ran;
}

/** One sample: the thread's stack, innermost frame first. */
interface Trace {
  timestamp: number;
  frames: { name: string; sourceURL?: string; line: number }[];
}

let sampling = false;
let interval = 0.002;

/** Its samples since they were last taken, let go of: Bun's, not in its types (none in a Bun without it). */
const takeSamples = (jsc as unknown as { samplingProfilerStackTraces?: () => unknown }).samplingProfilerStackTraces;

/** JSC's sampler (tests stand in for it: once started it can't be stopped, and nothing would drain it after a test). */
export const sampler = {
  /** A sample every 2 ms the thread runs JavaScript. */
  start: (): void => void jsc.startSamplingProfiler(undefined, 2_000),
  take: (): unknown => takeSamples?.() ?? { traces: [] },
  available: takeSamples !== undefined,
};

/**
 * From now on the thread's JavaScript is sampled, for holds to name. Only with the beat running (wake.ts), which lets
 * the samples go every second: undrained, they'd pile up for as long as the server runs. Nothing in a Bun that can't
 * hand the samples back.
 */
export function sampleHolds(): void {
  if (sampling || !sampler.available) return;
  sampler.start();
  sampling = true;
}

/** The samples taken since the last drain (none when the thread isn't sampled), let go of. */
export function drain(): Trace[] {
  if (!sampling) return [];
  const taken = sampler.take() as { interval?: number; traces?: Trace[] };
  if (typeof taken.interval === "number" && taken.interval > 0) interval = taken.interval;
  return Array.isArray(taken.traces) ? taken.traces : [];
}

/** What a hold's JavaScript was in: how long it ran, and the stacks it was most in, with their share of the hold. */
export interface Ran {
  jsMs: number;
  top: { where: string; ms: number }[];
}

/** A frame as said: its function's name, and where in Edit's own code, when it's Edit's. */
function said(frame: Trace["frames"][number]): string | null {
  const name = frame.name === "" ? null : frame.name;
  const url = frame.sourceURL ?? "";
  const file = url.includes("/src/") ? url.slice(url.lastIndexOf("/src/") + 5) : null;
  if (file !== null && frame.line > 0 && frame.line < 1e9) return `${name ?? "(anonymous)"} (${file}:${frame.line})`;
  return name;
}

/**
 * What `traces` were in: each one's innermost three named frames as one stack ("parse ← listedIn (writer/store.ts:237)
 * ← list"), the three most sampled first, each with the time it was sampled for.
 */
export function sampled(traces: Trace[], everyMs = interval * 1000): Ran {
  const counts = new Map<string, number>();
  for (const trace of traces) {
    const named = trace.frames.flatMap((frame) => {
      const one = said(frame);
      return one === null ? [] : [one];
    });
    const where = named.length === 0 ? "(no named function)" : named.slice(0, 3).join(" ← ");
    counts.set(where, (counts.get(where) ?? 0) + 1);
  }
  const top = [...counts]
    .sort((a, b) => b[1] - a[1])
    .slice(0, 3)
    .map(([where, count]) => ({ where, ms: Math.round(count * everyMs) }));
  return { jsMs: Math.round(traces.length * everyMs), top };
}

/** A hold's samples in words, each share of its JavaScript: "JavaScript for 9.8 s of it, most in: 61% parse ← listedIn (writer/store.ts:237) ← list, …". */
function ranLine(ran: Ran, ms: number): string {
  if (ran.jsMs < ms * 0.1) return `; JavaScript ran for only ${diag.human(ran.jsMs)} of it (the rest: garbage collection, a native call or the disk)`;
  const shares = ran.top.map((one) => `${Math.round((one.ms / Math.max(ran.jsMs, 1)) * 100)}% ${one.where}`).join("; ");
  return `; JavaScript for ${diag.human(ran.jsMs)} of it, most in: ${shares}`;
}

/** A gap between beats this long is a hold worth saying (a page's ask already feels late at half of it). */
export const HELD_MS = 2_000;
const KEPT = 50;
const holds: Hold[] = [];
/** Told of each hold as it's found (serve.ts: one during the start is a stage of its timings). */
export const heard = new Set<(hold: Hold) => void>();

/**
 * The thread was kept for `ms` (wake.ts's beat found the gap and that it wasn't a sleep): logged with what last said
 * it was starting, and kept for the report.
 */
export function held(ms: number, busyMs: number, traces: Trace[] = []): Hold {
  const during = last === null ? null : last.what;
  // Its samples: the beat drains them, so they're the gap's since the beat before (the hold and the beat's second).
  const ran = sampling ? sampled(traces) : undefined;
  const hold: Hold = { at: Date.now(), ms, busyMs, during, ...(ran === undefined ? {} : { ran }) };
  holds.push(hold);
  if (holds.length > KEPT) holds.shift();
  for (const listener of heard) listener(hold);
  diag.warn("thread", `the server's thread was held for ${diag.human(ms)} (${Math.round(busyMs)} ms of processor time): nothing else in Edit ran meanwhile${during === null ? "" : `; last started: ${during}`}${ran === undefined ? "" : ranLine(ran, ms)}`);
  return hold;
}

/** The holds of the last `withinMs`, oldest first. */
export function recentHolds(withinMs = 3_600_000): Hold[] {
  const since = Date.now() - withinMs;
  return holds.filter((hold) => hold.at >= since);
}

/** This Mac's holds in a line for its report, or null when there were none in the last hour. */
export function report(): string | null {
  const recent = recentHolds();
  if (recent.length === 0) return null;
  const longest = recent.reduce((most, hold) => (hold.ms > most.ms ? hold : most));
  const most = longest.ran?.top[0];
  return `Edit's server answered nothing ${recent.length} time${recent.length === 1 ? "" : "s"} in the last hour for 2 s or more (${diag.human(recent.reduce((sum, hold) => sum + hold.ms, 0))} in all; the longest ${diag.human(longest.ms)}${longest.during === null ? "" : `, last started: ${longest.during}`}${most === undefined ? "" : `, mostly in ${most.where}`}).`;
}

/** Tests: nothing noted or kept. */
export function resetForTests(): void {
  last = null;
  holds.length = 0;
  sampling = false;
}
