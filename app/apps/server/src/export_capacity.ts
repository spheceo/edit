// How many exports this Mac renders at once (Sphe, Nov 2: "setup a system
// where if theres enough capacity, we export on the mac many if not we que").
// One at a time was the rule since Nov 2's stall: two whole renders started
// side by side on JJ's M4 Pro, and its encoder stalled. Measured the same day
// (off Modal): an Apple chip has one video encode engine (M1–M4 and
// their Pros), two on a Max, four on an Ultra, and two exports on one engine
// share it, each going half as fast: a slot for every 12 GB of memory, the
// rule until then, counted the wrong thing. Now one export per encode engine (`encodeEngines`,
// from the chip's name; EDIT_LOCAL_EXPORTS overrides), and another starts
// beside the ones running only while the Mac has room for it too:
//
//   - memory macOS calls available (`kern.memorystatus_level`, its own measure:
//     the free-pages count says "0.1 GB free" on a Mac with half its memory
//     to give) at least 35%, and at least 6 GB of it;
//   - the CPU not already busy (the minute's load under three quarters of the
//     cores).
//
// Otherwise it waits in line, saying what for ("waiting for the encoder"), and
// is looked at again as the room changes. While any export runs, background
// work (light previews, smoothing, the censor check's frames) stops; an
// import's proxy and a preview don't (someone waits on them: Nov 3, imports
// sat at 99% behind a queue of exports). Smooth playback's render takes a
// place as an export does (exports.ts `takeTurn`), ahead of the ones in line.
//
// Memory is what the machine has available now, the same measure on a Mac and
// on Linux (headroom.ts's reading, a few seconds old: macOS's own available
// share; Linux's MemAvailable), never a program run on the server's thread.
// While it's nearly out (headroom's `tight`) even the first export waits, for
// at most `TIGHT_WAIT_MS`: someone asked for it, and a wait for ever is worse.

import * as os from "node:os";
import * as headroom from "./headroom.ts";
import { THE_MACHINE, THIS_MACHINE } from "./machine.ts";

const GB = 1024 ** 3;
/** The longest the first export waits for memory that's nearly out; then it goes anyway. */
export const TIGHT_WAIT_MS = 10 * 60_000;

export interface Machine {
  /** The chip's name: "Apple M4 Pro". */
  chip: string;
  totalBytes: number;
  cores: number;
  /** The share of memory the system calls available, 0–100; null when it can't be read. */
  availablePercent(): number | null;
  /** The last minute's load average. */
  load(): number;
  /** The machine's memory level now (headroom.ts); none: never nearly out. */
  level?(): "ok" | "low" | "tight";
}

/** When memory was first seen nearly out with the first export waiting on it (null: it isn't). */
let tightSince: number | null = null;

export const machine: Machine = {
  // Bun's own read of `machdep.cpu.brand_string` on a Mac ("Apple M4 Pro"), the CPU's model elsewhere: no program run for it.
  chip: os.cpus()[0]?.model ?? "",
  totalBytes: os.totalmem(),
  cores: os.cpus().length,
  availablePercent: () => {
    const { availableBytes, totalBytes } = headroom.headroom().memory;
    return totalBytes > 0 ? Math.round((availableBytes / totalBytes) * 100) : null;
  },
  load: () => os.loadavg()[0] ?? 0,
  level: () => headroom.headroom().memory.level,
};

/** Memory as a teammate's report says it: macOS's own available share, never the free-pages count (it reads "0.1 GB free" on a Mac with half its memory to give: JJ's report, Nov 4). */
export function memorySummary(given: Machine = machine): string {
  const percent = given.availablePercent();
  return `${percent === null ? "?" : `${percent}%`} available of ${(given.totalBytes / 1e9).toFixed(1)} GB`;
}


/** The video encode engines of a chip by its name: an Ultra four, a Max two, any other one (Apple's M1–M4, their Pros, and any chip not Apple's). */
export function encodeEngines(chip: string): number {
  if (/\bUltra\b/i.test(chip)) return 4;
  if (/\bMax\b/i.test(chip)) return 2;
  return 1;
}

/** The most exports this Mac renders at once: one per encode engine. */
export function mostAtOnce(given: Machine = machine, env: Record<string, string | undefined> = process.env): number {
  const set = Number.parseInt(env.EDIT_LOCAL_EXPORTS ?? "", 10);
  if (Number.isInteger(set) && set >= 1) return Math.min(set, 6);
  return encodeEngines(given.chip);
}

/** Why another export can't start beside the `running` ones now (null: it can). */
export function noRoom(running: number, given: Machine = machine, env: Record<string, string | undefined> = process.env, now = Date.now()): string | null {
  if (running === 0) {
    if (given.level?.() !== "tight") {
      tightSince = null;
      return null;
    }
    tightSince ??= now;
    if (now - tightSince >= TIGHT_WAIT_MS) return null;
    return `waiting for memory (${THIS_MACHINE} is nearly out)`;
  }
  const most = mostAtOnce(given, env);
  if (running >= most) return most === 1 ? `waiting for the encoder (${THIS_MACHINE} has one)` : `waiting for an encoder (${THIS_MACHINE} has ${most})`;
  const percent = given.availablePercent();
  if (percent === null) return `${THIS_MACHINE}'s free memory can't be read`;
  const available = (percent / 100) * given.totalBytes;
  if (percent < 35 || available < 6 * GB) return `waiting for memory (${Math.round(percent)}% free, ${(available / GB).toFixed(1)} GB)`;
  const busy = given.load() / Math.max(1, given.cores);
  if (busy > 0.75) return `waiting for ${THE_MACHINE} to be less busy (load ${given.load().toFixed(1)} on ${given.cores} cores)`;
  return null;
}

/** How the Mac stood when an export started beside others, for the log. */
export function standing(given: Machine = machine): string {
  const percent = given.availablePercent();
  return `${percent === null ? "?" : Math.round(percent)}% memory free, load ${given.load().toFixed(1)} on ${given.cores} cores`;
}
