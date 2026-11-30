// The farm's arithmetic on Edit's side: what a task is expected to take (sent
// with it, for placement in Convex: editFarmPlace.ts in the accounts repo),
// and whether an export finishes sooner split into chunks over the free
// machines than whole on the machine it was placed on. Splitting is decided
// by simulating the chunks handed out one by one to whichever machine would
// finish each first (its queue, its x264 speed, its share of the footage to
// fetch), then the join by stream copy; it splits only when that beats the
// whole export here by a margin (so a near tie never pays the snapshot's
// upload and the join for nothing).

import type { Project } from "../model.ts";

import { duration, fps } from "../project.ts";

/** Seconds of video in a chunk (agent 3's cap; the real ones come from planChunks). */
export const CHUNK_S = 30;
/** Joining the chunks by stream copy and muxing the sound: seconds per second of video, and a fixed start. */
const JOIN_SPV = 0.02;
const JOIN_S = 20;
/** Splitting must save at least this share of the time. */
const MARGIN = 0.15;
/** An export's memory while it runs (no measurement yet: headroom.ts learns it). */
export const EXPORT_MEMORY = 2e9;
/** A chunk's. */
export const CHUNK_MEMORY = 1.5e9;

/** What a task is expected to take: video seconds for exports, its footage's bytes. */
export function exportEstimates(project: Project): { seconds: number; memoryBytes: number; footageBytes: number } {
  const seconds = duration(project) / fps(project);
  let footageBytes = 0;
  for (const media of project.media) footageBytes += media.cloud?.size ?? 0;
  return { seconds: Math.round(seconds * 10) / 10, memoryBytes: EXPORT_MEMORY, footageBytes };
}

/** A machine that could render chunks now, as Convex's `pool` gives it. */
export interface PoolMachine {
  machineId: string;
  label: string;
  /** Seconds until it's free of what it holds. */
  freeIn: number;
  /** Seconds a second of video takes it (sw-x264). */
  spv: number;
  /** Seconds to fetch the whole project's missing footage there. */
  fetchSeconds: number;
}

/** Seconds until `videoSeconds` split into chunks over `pool` is joined, and how many machines take a chunk. */
export function splitSeconds(pool: PoolMachine[], videoSeconds: number, chunkS = CHUNK_S): { seconds: number; machines: number } {
  if (pool.length === 0 || videoSeconds <= 0) return { seconds: Infinity, machines: 0 };
  const free = pool.map((m) => m.freeIn);
  const used = new Set<number>();
  for (let from = 0; from < videoSeconds; from += chunkS) {
    const length = Math.min(chunkS, videoSeconds - from);
    let best = 0;
    let bestAt = Infinity;
    pool.forEach((m, i) => {
      const at = free[i]! + m.spv * length + m.fetchSeconds * (length / videoSeconds);
      if (at < bestAt) {
        bestAt = at;
        best = i;
      }
    });
    free[best] = bestAt;
    used.add(best);
  }
  const last = Math.max(...[...used].map((i) => free[i]!));
  return { seconds: last + JOIN_S + JOIN_SPV * videoSeconds, machines: used.size };
}

/** Whether to split: only when it beats the whole export here (`wholeSeconds`) by the margin, over two machines or more. */
export function shouldSplit(pool: PoolMachine[], videoSeconds: number, wholeSeconds: number): { split: boolean; splitSeconds: number; wholeSeconds: number; machines: number } {
  const { seconds, machines } = splitSeconds(pool, videoSeconds);
  return { split: machines >= 2 && seconds < wholeSeconds * (1 - MARGIN), splitSeconds: seconds, wholeSeconds, machines };
}

/** "1:02:05" / "4:05". */
export function clock(seconds: number): string {
  const s = Math.max(0, Math.round(seconds));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const r = String(s % 60).padStart(2, "0");
  return h > 0 ? `${h}:${String(m).padStart(2, "0")}:${r}` : `${m}:${r}`;
}
