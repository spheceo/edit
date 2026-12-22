import { describe, expect, it } from "vitest";

import { heldGain, heldPoints } from "./mutes";

describe("mutes", () => {
  const mutes = [{ from: 2, to: 2.5 }];
  it("silences inside, ramps over 12 ms outside, leaves the rest", () => {
    expect(heldGain({ mutes }, 2.2)).toBe(0);
    expect(heldGain({ mutes }, 1.9)).toBe(1);
    expect(heldGain({ mutes }, 2.506)).toBeCloseTo(0.5, 5);
    expect(heldGain({ mutes }, 1.994)).toBeCloseTo(0.5, 5);
  });
  it("gives ramp points only where a mute is near", () => {
    const points = heldPoints({ mutes }, 1, 3);
    expect(points[0]).toEqual([1, 1]);
    expect(points.find(([time]) => time === 2)?.[1]).toBe(0);
    expect(points.at(-1)?.[1]).toBe(1);
    expect(heldPoints({ mutes }, 3, 4)).toEqual([[3, 1]]);
    // Starting inside a mute starts silent.
    expect(heldPoints({ mutes }, 2.1, 3)[0]).toEqual([2.1, 0]);
  });
});

describe("lowered stretches", () => {
  const lowered = [{ from: 2, to: 2.5, db: -30 }];
  const db = (gain: number) => 20 * Math.log10(gain);
  it("goes down before, stays quieter and comes back slowly, as edit-core's", () => {
    expect(db(heldGain({ lowered }, 2.2))).toBeCloseTo(-30, 5);
    expect(db(heldGain({ lowered }, 1.994))).toBeCloseTo(-15, 5);
    expect(db(heldGain({ lowered }, 2.53))).toBeCloseTo(-15, 5);
    expect(heldGain({ lowered }, 1.98)).toBe(1);
    expect(heldGain({ lowered }, 2.57)).toBe(1);
  });
  it("still silences a mute inside one", () => {
    expect(heldGain({ lowered, mutes: [{ from: 2.1, to: 2.3 }] }, 2.2)).toBe(0);
  });
  it("gives points through both ramps", () => {
    const points = heldPoints({ lowered }, 1, 3);
    expect(db(points.find(([time]) => time === 2)![1])).toBeCloseTo(-30, 5);
    expect(points.at(-1)![1]).toBeCloseTo(1, 5);
    expect(points.length).toBeGreaterThan(16);
  });
});
