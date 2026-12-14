// The script import's footage pipeline rules, in one place (Nov 8 audit,
// item F): how long each step may take, and when a step that stood still or
// ran past its time is taken as stuck. The disk import and the cloud import
// differ only by where the original is (script.ts `footageToDisk` /
// `footageToCloud`); both read these.
//
// A step past its time (or one standing still, `whileMoving`) fails as
// passing, so the file waits and is tried again by itself rather than keeping
// the import running with nothing moving. What a failure is, and when it's
// tried again, is failure.ts's (`kindOf`, `nextTry`): passing, the person's,
// the plan's credit, the encoder, Drive's daily limit, room, a sign-in.

import * as fs from "node:fs";

import * as diag from "./diag.ts";
import * as encoder from "./encoder.ts";
import * as failure from "./failure.ts";
import { CREDIT, DAILY, StepTimedOut } from "./failure.ts";
import * as wake from "./wake.ts";

/** How long each step may take before it's taken as stuck (ms). */
export const LIMITS = {
  /** Reading a file here (probe.ts): its length, its keyframes. */
  probe: 2 * 60_000,
  /**
   * The same over the network (a presigned URL): a few range reads, but on a slow line the index at a file's end is
   * megabytes (JJ's Axon files: 616 kB; with the front of the file, 3.4 MB before a cut's output grows). A probe gives no
   * progress to watch, so its bound is long: slow is never stuck (the bad-day run's slow-cut, Nov 19).
   */
  probeRemote: 15 * 60_000,
  /** Cutting an excerpt (picture copied, sound encoded) from a file here: a base plus a second per second cut. Over the network a cut runs for as long as it moves (`whileMoving`). */
  cut: (seconds: number) => 10 * 60_000 + Math.max(seconds, 0) * 1000,
  /** A proxy encode (~200 fps at 1080p on the M1; slower from R2, slower still beside an export): a base plus two seconds per second of footage. */
  proxy: (seconds: number) => 15 * 60_000 + Math.max(seconds, 0) * 2000,
  /** The relay's Drive-to-R2 copy in all: a base plus the file at 2 MB/s (its own stall rule ends a copy standing still sooner). */
  relayCopy: (bytes: number | null) => 30 * 60_000 + Math.max(bytes ?? 0, 0) / 2_000,
  /** The relay not answering about its copy for this long counts as the copy standing still. */
  relayUnreachable: 10 * 60_000,
  /** The voice-over: every cut-in spoken and split across them. */
  voiceover: 30 * 60_000,
  /** The wait for the footage's words before the edit is laid out without them (transcription carries on). */
  transcript: 30 * 60_000,
};

/** What a failure is: failure.ts's kinds, the one rule both imports read. */
export type Why = failure.Kind;

export { DriveLimit, NeedsPerson, nextMidnightUtc, StepTimedOut, StoodStill } from "./failure.ts";

/** Whether a failure of this kind waits by itself (everything but the person's and Edit's own bug). */
export const waitsByItself = failure.waitsByItself;

/**
 * When a failure of this kind is tried again by itself (ms since the epoch), or null: the encoder's while it's busy,
 * Edit's own bug, or a passing one (the import's own retry loop times those). Read from failure.ts `nextTry`.
 */
export function retryAt(why: Why, now: number, error?: unknown): number | null {
  if (why === "passing") return null;
  return failure.nextTry(why, 0, now, error);
}

/** "14:30": a time of day on this computer. */
export function clock(ms: number): string {
  const at = new Date(ms);
  return `${String(at.getHours()).padStart(2, "0")}:${String(at.getMinutes()).padStart(2, "0")}`;
}

/**
 * What Edit says while hearing waits on something outside it, plainly: the
 * service, that an admin adds credit (or the day's reset), and when Edit
 * tries again by itself. For a person and the agent alike.
 */
export function hearingWaits(error: unknown, at: number, now?: number): string {
  const words = typeof error === "string" ? error : diag.messageOf(error);
  // A time already gone (read back after a restart, a lid closed past it) is never shown: it's now (Nov 20).
  const when = now !== undefined && at <= now ? "now" : `at ${clock(at)}`;
  if (CREDIT.test(words)) return `The transcription plan (ElevenLabs) is out of credit: an admin adds credit, and Edit tries again by itself ${when}.`;
  if (DAILY.test(words)) return `Today's transcription allowance is used up; Edit tries again by itself ${when}${when === "now" ? "" : ", when it resets"}.`;
  return `Transcription is busy right now; Edit tries again by itself ${when}.`;
}

/**
 * Runs `work` within `ms`: past it, `work`'s signal is aborted (an FFmpeg
 * given it is ended) and the step fails with `StepTimedOut`, saying whether
 * the encoder was someone else's at the time (`self`: the step's own hold).
 * Work that can't be stopped (the addon's encode) is left to finish, its
 * answer ignored.
 */
export async function bounded<T>(what: string, ms: number, work: (signal: AbortSignal) => Promise<T>, self?: number): Promise<T> {
  const stop = new AbortController();
  let timer: ReturnType<typeof setTimeout> | undefined;
  let fail: (error: unknown) => void = () => {};
  const late = new Promise<never>((_, reject) => {
    fail = reject;
  });
  // The time it's had, counted while the machine is awake: a lid closed mid-step gives the step its time back on
  // waking (Nov 20: a timer runs on through a sleep, so a two-hour lid close ended a step that was fine). Its end is
  // set again from what's left.
  let left = ms;
  let since = Date.now();
  const arm = () => {
    clearTimeout(timer);
    timer = setTimeout(() => {
      const shared = encoder.shared(self);
      stop.abort();
      fail(new StepTimedOut(what, ms, shared));
    }, Math.max(left, 0));
  };
  arm();
  const away = wake.onWake((sleptMs) => {
    const now = Date.now();
    left -= Math.max(now - since - sleptMs, 0);
    since = now;
    arm();
  });
  try {
    return await Promise.race([work(stop.signal), late]);
  } finally {
    clearTimeout(timer);
    away();
  }
}

/** How long a step over the network may stand still (no new bytes) before it's stopped and tried again (tests set it). */
export const STILL_MS = { value: 5 * 60_000 };

/**
 * Runs `work`, read over the network, for as long as it moves: stopped (its signal aborted, an FFmpeg given it
 * ended) only once `progress()` (bytes: the cut's file growing, a copy's count rising) has stood still for
 * `stillMs`, failing with `StoodStill`, passing. A line slower than any fixed limit assumed is never "stuck"
 * (honest council change 5, Nov 19: JJ's "Genius" Killer's first file, cut five times on nightly-90 and each
 * stopped at 15 to 18 minutes on "Cutting an excerpt took more than 16 min", about 85 minutes of his line thrown
 * away). A pause longer than a beat (the machine asleep, the process frozen) starts its clock again: a step isn't
 * stuck for the time the lid was shut.
 */
export async function whileMoving<T>(what: string, progress: () => number, work: (signal: AbortSignal) => Promise<T>, stillMs = STILL_MS.value, signal?: AbortSignal): Promise<T> {
  if (signal?.aborted) throw new Error("cancelled");
  const stop = new AbortController();
  const onAbort = () => stop.abort();
  signal?.addEventListener("abort", onAbort, { once: true });
  // Never under two minutes, the bad-day speed switch included: FFmpeg reads a file's index and front (megabytes,
  // shared by the cuts beside it on a slow line) before its output grows at all.
  const still = Math.max(failure.scaled(stillMs), Math.min(stillMs, 120_000));
  const beat = Math.max(Math.min(5_000, Math.floor(still / 10)), 20);
  let seen = progress();
  let movedAt = Date.now();
  let tickedAt = movedAt;
  let stalled: failure.StoodStill | null = null;
  const timer = setInterval(() => {
    const now = Date.now();
    // Asleep or frozen between beats: the clock starts again.
    if (now - tickedAt > Math.max(10_000, beat * 3)) movedAt = now;
    tickedAt = now;
    const at = progress();
    if (at !== seen) {
      seen = at;
      movedAt = now;
      return;
    }
    if (now - movedAt >= still) {
      clearInterval(timer);
      stalled = new failure.StoodStill(what, still);
      stop.abort();
    }
  }, beat);
  timer.unref?.();
  // Raced against its own stop, as `bounded` is (Nov 20): work that doesn't end on its signal (a wait on another's
  // download) is stopped all the same, its answer ignored. Work that does end on it (an FFmpeg killed) is given a
  // moment to, so what it leaves is cleaned up before this returns.
  let grace: ReturnType<typeof setTimeout> | undefined;
  const ended = new Promise<never>((_, reject) => {
    stop.signal.addEventListener("abort", () => (grace = setTimeout(() => reject(new Error("stopped")), STOP_GRACE_MS)), { once: true });
  });
  ended.catch(() => {});
  try {
    const result = await Promise.race([work(stop.signal), ended]);
    if (signal?.aborted) throw new Error("cancelled");
    return result;
  } catch (error) {
    if (signal?.aborted) throw new Error("cancelled");
    if (stalled !== null) throw stalled;
    throw error;
  } finally {
    clearInterval(timer);
    clearTimeout(grace);
    signal?.removeEventListener("abort", onAbort);
  }
}

/** How long work stopped by `whileMoving` has to end on its signal before it's left behind. */
const STOP_GRACE_MS = 2_000;

/** A probe's bound for `path`: a file here, or over the network. */
export const probeLimit = (path: string): number => (/^https?:\/\//u.test(path) ? LIMITS.probeRemote : LIMITS.probe);

/** The size of `path` now, 0 while it isn't there: a cut's or a download's progress. */
export function sizeOf(path: string): number {
  try {
    return fs.statSync(path).size;
  } catch {
    return 0;
  }
}

/** An encode from here: its turn on the encoder taken first (background: after exports, review copies and smooth playback, encoder.ts), held while it runs and bounded by `ms`, contention said if it runs out. */
export async function encoding<T>(what: string, ms: number, work: (signal: AbortSignal) => Promise<T>): Promise<T> {
  const hold = await encoder.turn(what);
  try {
    return await bounded(what, ms, work, hold.token);
  } finally {
    hold.release();
  }
}
