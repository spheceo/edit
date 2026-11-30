// STUB (agent 2, for agent 3's export_farm.ts): the owner's version replaces it on merge. Until then nothing
// splits: planChunks says so, and the farm exports whole on one machine.

import type { App } from "./app.ts";

export type EncoderProfile = "hw-videotoolbox" | "hw-nvenc" | "sw-x264";
export type PlannedChunk = { key: string; from: number; to: number; estSeconds: number; cached: boolean };

const NOT_YET = "chunked exports aren't in this build";

export async function planChunks(_app: App, _projectId: string, _settings: unknown, _encoder: EncoderProfile): Promise<{ snapshotKey: string; chunks: PlannedChunk[]; footageBytes: number }> {
  throw new Error(NOT_YET);
}

export async function renderChunk(_app: App, _snapshotKey: string, _chunk: PlannedChunk, _encoder: EncoderProfile, _signal: AbortSignal): Promise<void> {
  throw new Error(NOT_YET);
}

export async function assemble(_app: App, _snapshotKey: string, _chunkKeys: string[], _signal: AbortSignal): Promise<{ path: string }> {
  throw new Error(NOT_YET);
}

export function encodersHere(): EncoderProfile[] {
  return process.platform === "darwin" ? ["hw-videotoolbox", "sw-x264"] : ["sw-x264"];
}
