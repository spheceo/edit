import { beforeEach, describe, expect, it, vi } from "vitest";

// The engine's polish stands in as a running sum, so what came before (the preroll) shows in what's played.
const ran = vi.hoisted(() => ({ calls: [] as { preset: string; rate: number; length: number }[] }));
vi.mock("../engine/pkg/edit_wasm", () => ({
  polishVoice: (preset: string, rate: number, left: Float32Array, right: Float32Array) => {
    ran.calls.push({ preset, rate, length: left.length });
    let sum = 0;
    for (let index = 0; index < left.length; index++) {
      sum += left[index]!;
      left[index] = sum;
      right[index] = -sum;
    }
  },
}));

import type { PcmChunk } from "./decoder.protocol";
import { polishedChunk, polishFrom, POLISH_PREROLL } from "./voicePolish";

/** Chunk `n` of a 10 Hz "file": half a second, five samples, each 1. */
function chunkAt(n: number): PcmChunk {
  return { start: n * 0.5, sampleRate: 10, channels: [new Float32Array(5).fill(1), new Float32Array(5).fill(1)] };
}

const asIs = (pcm: PcmChunk) => pcm.channels;

describe("a polished voice in the page's player", () => {
  beforeEach(() => { ran.calls = []; });

  it("runs from its preroll, never before its sound starts, and plays its own chunk", () => {
    const sound = { voice: "crisp" as const, source_in: 1.2, speed: 1 };
    expect(polishFrom(sound, 10)).toBe(10 - POLISH_PREROLL);
    expect(polishFrom(sound, 2)).toBe(1.2);
    // Chunk 4 (2.0–2.5 s) from 1.2 s: chunk 2's last 3 samples, chunk 3's 5, then its own 5.
    const out = polishedChunk(sound, 4, 1, chunkAt, asIs)!;
    expect(ran.calls).toEqual([{ preset: "crisp", rate: 10, length: 13 }]);
    expect([...out[0]!]).toEqual([9, 10, 11, 12, 13]);
    expect([...out[1]!]).toEqual([-9, -10, -11, -12, -13]);
    // The chunk the sound starts in: what's before its start is left as decoded (it isn't played).
    ran.calls = [];
    expect([...polishedChunk(sound, 2, 1, chunkAt, asIs)![0]!]).toEqual([1, 1, 1, 2, 3]);
  });

  it("puts the mutes in first, and stops at a chunk not decoded", () => {
    const sound = { voice: "crisp" as const, source_in: 0, speed: 1, mutes: [{ from: 1.0, to: 1.3 }] };
    const decoded = (n: number) => (n === 1 ? undefined : chunkAt(n));
    // Chunk 2 alone (chunk 1 isn't here): 1.0–1.3 s silenced, its edges ramped.
    const out = polishedChunk(sound, 2, 1, decoded, asIs)!;
    expect(ran.calls[0]!.length).toBe(5);
    expect([...out[0]!].map((value) => Math.round(value * 100) / 100)).toEqual([0, 0, 0, 0, 1]);
    expect(polishedChunk(sound, 1, 1, decoded, asIs)).toBeNull();
  });
});
