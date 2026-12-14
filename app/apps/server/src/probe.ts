// What media holds: its streams and format, packets and keyframes, as ffprobe
// said them, read by the addon (`edit_engine::probe`) instead. An MP4 or MOV
// on disk is read from its boxes in about a millisecond; anything else (an
// MKV, a DVR's AVI or TS, a WAV, a link) by FFmpeg's own reading of it, which
// Edit ships anyway: Edit no longer ships or runs ffprobe (Dec 2026, 60 MB of
// a second FFmpeg). The answers keep ffprobe's fields and meanings, so what's
// read from them reads as it did.
//
// Every read is bounded: `timeoutMs` (else two minutes) ends the FFmpeg behind
// it and fails with `ProbeTimedOut`; `signal` stops the wait at once (the
// engine's FFmpeg still ends by its own limit).

import { native, type KeyframeSpan, type ProbeInfo, type ProbePacket, type ProbeStream } from "./native/index.ts";

export type { KeyframeSpan, ProbeInfo, ProbePacket, ProbeStream };

/** What ends a read: its own time, or the work it's part of. */
export interface Limits {
  readonly timeoutMs?: number;
  readonly signal?: AbortSignal;
}

/** A read past its `timeoutMs` (FFmpeg stopped). */
export class ProbeTimedOut extends Error {
  override readonly name = "ProbeTimedOut";
  constructor(readonly afterMs: number) {
    super(`reading the media took over ${Math.round(afterMs / 1000)} s and was stopped`);
  }
}

/** The engine's two minutes when no `timeoutMs` is given. */
const ENGINE_MS = 120_000;

async function bounded<T>(limits: Limits, read: (limitMs: number | null) => Promise<T>): Promise<T> {
  const { timeoutMs, signal } = limits;
  signal?.throwIfAborted();
  const reading = read(timeoutMs ?? null).catch((error: unknown) => {
    // The engine's limit, said as this one.
    if (error instanceof Error && /took over \d+ s/.test(error.message)) throw new ProbeTimedOut(timeoutMs ?? ENGINE_MS);
    throw error;
  });
  if (signal === undefined) return reading;
  let aborted: (() => void) | undefined;
  const stopped = new Promise<never>((_, reject) => {
    aborted = () => reject(signal.reason);
    signal.addEventListener("abort", aborted, { once: true });
  });
  try {
    return await Promise.race([reading, stopped]);
  } finally {
    signal.removeEventListener("abort", aborted!);
  }
}

/** What `path` (a file or an http(s) link) holds: ffprobe's `-show_format -show_streams` JSON. */
export const info = (path: string, limits: Limits = {}): Promise<ProbeInfo> => bounded(limits, (ms) => native().probeInfo(path, ms));

/** The first packet of `select` (`v:0`, `a:0`): ffprobe's `-read_intervals %+#1`. Null: none. */
export const firstPacket = (path: string, select: string, limits: Limits = {}): Promise<ProbePacket | null> =>
  bounded(limits, () => native().probeFirstPacket(path, select));

/** Every packet of `select` (`v`, `v:0`…), in the order read, its key flag as FFmpeg's parser set it. */
export const packets = (path: string, select: string, limits: Limits = {}): Promise<ProbePacket[]> => bounded(limits, (ms) => native().probePackets(path, select, ms));

/** Where `select`'s last packet ends (seconds: its pts plus duration, the most of any), reading from `from` when given; null: none. */
export const packetsEnd = (path: string, select: string, from: number | null, limits: Limits = {}): Promise<number | null> =>
  bounded(limits, (ms) => native().probePacketsEnd(path, select, from, ms));

/** How many packets of `select` there are (ffprobe's `-count_packets`). */
export const countPackets = (path: string, select: string, limits: Limits = {}): Promise<number> => bounded(limits, (ms) => native().probeCountPackets(path, select, ms));

/**
 * The first picture's keyframes in `span`: their times (ffprobe's `-skip_frame nokey` frames' `pts_time`), or with
 * `bestEffort` FFmpeg's guess where a picture has none (a DVR's AVI: `best_effort_timestamp_time`).
 */
export const keyframes = (path: string, span: KeyframeSpan, bestEffort: boolean, limits: Limits = {}): Promise<number[]> =>
  bounded(limits, (ms) => native().probeKeyframes(path, span, bestEffort, ms));

/** The first picture's codec setup (its SPS and PPS: ffprobe's `extradata`); null without a picture. */
export const setup = (path: string, limits: Limits = {}): Promise<Buffer | null> => bounded(limits, () => native().probeSetup(path));

/** The stream `select` names (`v:0`, `a:0`; `v` or `a`: the first of them), as ffprobe's `-select_streams`. */
export function stream(read: ProbeInfo, select: string): ProbeStream | null {
  const [kind = "", which] = select.split(":");
  const type = { v: "video", a: "audio", s: "subtitle", d: "data", t: "attachment" }[kind];
  const index = which === undefined ? 0 : Number(which);
  return read.streams.filter((one) => one.codec_type === type)[index] ?? null;
}

/** A number ffprobe wrote as text (`"12.5"`, `"30000/1001"`), or null for none (or `0/0`). */
export function numberOf(value: string | number | undefined | null): number | null {
  if (value === undefined || value === null) return null;
  if (typeof value === "number") return Number.isFinite(value) ? value : null;
  const [top, bottom] = value.split("/");
  const n = bottom === undefined ? Number(top) : Number(top) / Number(bottom);
  return value !== "" && Number.isFinite(n) ? n : null;
}

/** Seconds the file lasts by its format (ffprobe's `format=duration`), or null. */
export const durationOf = (read: ProbeInfo): number | null => numberOf(read.format.duration);
