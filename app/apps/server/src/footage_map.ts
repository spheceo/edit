// STUB (agent 2, for agent 5's footage_map.ts): the owner's version replaces it on merge.

import type { App } from "./app.ts";

export async function footageHeld(_app: App): Promise<{ projects: Record<string, { bytes: number; complete: boolean }>; totalBytes: number }> {
  return { projects: {}, totalBytes: 0 };
}

export async function footageWhere(_projectId: string): Promise<{ machine: string; bytes: number; complete: boolean; lastSeen: number }[]> {
  return [];
}
