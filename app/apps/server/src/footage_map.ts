// STUB (agent 1, host): agent 5 owns this module (the footage map); this holds only its interface so `edit projects`
// and `edit project` compile and show no machines until it lands. The integrator keeps agent 5's version.

import type { App } from "./app.ts";

export async function footageHeld(_app: App): Promise<{ projects: Record<string, { bytes: number; complete: boolean }>; totalBytes: number }> {
  return { projects: {}, totalBytes: 0 };
}

export async function footageWhere(_projectId: string): Promise<{ machine: string; bytes: number; complete: boolean; lastSeen: number }[]> {
  return [];
}
