// STUB, until headroom and memory's own module lands (the farm's agent 4 owns this file; its version replaces this one
// whole). It has the farm's agreed signatures so export_farm.ts builds against them, and it says no to every heavy
// job: with nothing measured, the idle pre-render never starts.

import * as os from "node:os";

export type Headroom = {
  /** Seconds since the last user input. */
  idleSeconds: number;
  userActive: boolean;
  /** The whole machine, over the last few minutes. */
  load: { now: number; trend: "flat" | "rising" | "falling"; cores: number };
  memory: { availableBytes: number; totalBytes: number; level: "ok" | "low" | "tight" };
  power: "mains" | "battery" | "unknown";
  /** 0..1 where measurable. */
  gpuBusy: number | null;
};

export function headroom(): Headroom {
  return {
    idleSeconds: 0,
    userActive: true,
    load: { now: os.loadavg()[0] ?? 0, trend: "flat", cores: os.cpus().length },
    memory: { availableBytes: os.freemem(), totalBytes: os.totalmem(), level: "ok" },
    power: "unknown",
    gpuBusy: null,
  };
}

export function mayRun(_size: "small" | "heavy", _memoryBytes?: number): { ok: true } | { ok: false; why: string } {
  return { ok: false, why: "the machine's headroom isn't measured yet" };
}

/** Fires when `mayRun`'s answers may have changed (the person came back, memory tightened). */
export function onHeadroomChange(_fn: () => void): () => void {
  return () => {};
}
