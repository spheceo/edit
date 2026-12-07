// The machine-wide hardware-encoder budget cleans share with effect renders and exports (#75).
// The slots themselves live in gpu.ts and crates/edit-engine/src/gpu.rs (the same machine-wide
// folder); these pure rules decide how many encoder workers a clean may start with what is free.

/** Hardware-encoder sessions free on the machine; unbounded where there is no NVENC session limit. */
export function encoderRoom(input: { platform: string; nvidia: boolean; nvenc: boolean | null; held: number; cap: number }): number {
  if (input.platform !== "linux" || !input.nvidia || input.nvenc !== true) return Number.POSITIVE_INFINITY;
  return Math.max(0, input.cap - input.held);
}

/**
 * Clean encoder workers bounded by what is free. Zero free still starts as one worker: the engine
 * tries to claim its encoder slot itself and takes the libx264 path when the machine's budget is
 * full, rather than exceeding it or throwing the clean away.
 */
export function boundedCleanWorkers(requested: number, room: number): number | undefined {
  if (!Number.isFinite(room)) return requested > 0 ? requested : undefined;
  const most = Math.max(1, Math.min(8, Math.floor(room)));
  return requested > 0 ? Math.max(1, Math.min(requested, most)) : most;
}
