import { LOWER_SECONDS, MUTE_FADE_SECONDS, RAISE_SECONDS, type Lowered, type Mute } from "./types";

/** What holds an audio clip's sound down: its silenced stretches and its lowered ones (seconds of the source). */
export interface Held {
  mutes?: Mute[];
  lowered?: Lowered[];
}

export const isHeld = (clip: Held) => Boolean(clip.mutes?.length || clip.lowered?.length);

/** The gain a clip's mutes and lowered stretches leave at `time` (seconds of the source), as edit-core's `held_gain`. */
export function heldGain({ mutes = [], lowered = [] }: Held, time: number) {
  let gain = 1;
  for (const mute of mutes) {
    const distance = Math.max(mute.from - time, time - mute.to, 0);
    gain = Math.min(gain, (1 - Math.cos(Math.PI * Math.min(distance / MUTE_FADE_SECONDS, 1))) / 2);
  }
  let db = 0;
  for (const part of lowered) {
    const away = time < part.from ? (part.from - time) / LOWER_SECONDS : Math.max(0, time - part.to) / RAISE_SECONDS;
    db = Math.min(db, part.db * (1 - Math.min(away, 1)));
  }
  return gain * 10 ** (db / 20);
}

/**
 * Points (source seconds, gain) between `from` and `to` that, joined by
 * straight ramps, follow the fades of the mutes and lowered stretches: the first is at `from`.
 */
export function heldPoints(held: Held, from: number, to: number, steps = 8): [number, number][] {
  const times = new Set<number>([from]);
  const add = (part: { from: number; to: number }, down: number, up: number) => {
    if (part.to + up < from || part.from - down > to) return;
    for (let i = 0; i <= steps; i++) {
      times.add(part.from - down + (down * i) / steps);
      times.add(part.to + (up * i) / steps);
    }
  };
  for (const mute of held.mutes ?? []) add(mute, MUTE_FADE_SECONDS, MUTE_FADE_SECONDS);
  for (const part of held.lowered ?? []) add(part, LOWER_SECONDS, RAISE_SECONDS);
  return [...times]
    .filter((time) => time >= from && time <= to)
    .sort((a, b) => a - b)
    .map((time) => [time, heldGain(held, time)]);
}
