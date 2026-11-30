// STUB (agent 2, for agent 4's headroom.ts): the owner's version replaces it on merge. It measures nothing (no
// idle time, power unknown) and says yes; the real one watches input, the load's trend, memory and power.

import * as os from "node:os";

export type Headroom = {
  idleSeconds: number;
  userActive: boolean;
  load: { now: number; trend: "flat" | "rising" | "falling"; cores: number };
  memory: { availableBytes: number; totalBytes: number; level: "ok" | "low" | "tight" };
  power: "mains" | "battery" | "unknown";
  gpuBusy: number | null;
};

export function headroom(): Headroom {
  return {
    idleSeconds: 0,
    userActive: false,
    load: { now: os.loadavg()[0] ?? 0, trend: "flat", cores: os.cpus().length },
    memory: { availableBytes: os.freemem(), totalBytes: os.totalmem(), level: "ok" },
    power: "unknown",
    gpuBusy: null,
  };
}

export function mayRun(_size: "small" | "heavy", _memoryBytes?: number): { ok: true } | { ok: false; why: string } {
  return { ok: true };
}

export function onHeadroomChange(_fn: () => void): () => void {
  return () => {};
}
