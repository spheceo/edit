// A voice's polish in the page's player (#32): an audio clip's `voice` run on
// its decoded sound by the engine's own code (edit-core voice.rs, through the
// browser engine's `polishVoice`), as the export's mix runs it (mix.rs
// `Polished`): mutes in first, one side picked, then the chain, from up to
// POLISH_PREROLL seconds of the clip's own sound before the stretch played so
// its filters and levels are where the export's are there.

import { polishVoice } from "../engine/pkg/edit_wasm";
import { AUDIO_CHUNK_SECONDS, type PcmChunk } from "./decoder.protocol";
import { heldGain, isHeld } from "./mutes";
import type { VoicePolish } from "@edit/types";
import type { Lowered, Mute } from "./types";

/** Seconds of a clip's sound run before a stretch (edit-core voice.rs `POLISH_PREROLL`). */
export const POLISH_PREROLL = 4;

/** What a sound's polish needs of its clip: where its sound starts in the source, its speed, mutes, lowered stretches and side. */
export interface Polishing {
  voice: VoicePolish;
  /** Source seconds of the sound's first sample (a crossfade's lead included). */
  source_in: number;
  speed: number;
  mutes?: Mute[];
  lowered?: Lowered[];
}

/** Where a polished sound's decoding starts for a play from source second `time`: its preroll's start. */
export function polishFrom(sound: Pick<Polishing, "source_in" | "speed">, time: number): number {
  return Math.max(sound.source_in, time - POLISH_PREROLL * sound.speed);
}

/**
 * Chunk `chunk`'s channels polished: the chunks before it back to the preroll's
 * start (those decoded, without a gap) run first and let go. `pcm` reads a
 * decoded chunk; `pick` turns one into the channels heard (one side, both, or
 * as they are); `stretch` is how much faster than recorded the chunks play.
 * Null when the engine isn't loaded or the chunk isn't decoded.
 */
export function polishedChunk(
  sound: Polishing,
  chunk: number,
  stretch: number,
  pcm: (chunk: number) => PcmChunk | undefined,
  pick: (pcm: PcmChunk) => Float32Array[],
): Float32Array<ArrayBuffer>[] | null {
  const own = pcm(chunk);
  if (own === undefined) return null;
  const from = polishFrom(sound, own.start);
  // The decoded chunks without a gap back to the preroll's start.
  let first = chunk;
  while (first > 0 && (first - 1) * AUDIO_CHUNK_SECONDS + AUDIO_CHUNK_SECONDS > from && pcm(first - 1)?.sampleRate === own.sampleRate) first--;
  const pieces: { pcm: PcmChunk; channels: Float32Array[]; skip: number }[] = [];
  for (let index = first; index <= chunk; index++) {
    const piece = pcm(index)!;
    const channels = pick(piece);
    // Samples before the clip's sound starts (or the preroll's) aren't run.
    const skip = Math.min(channels[0]?.length ?? 0, Math.max(0, Math.ceil(((from - piece.start) / stretch) * piece.sampleRate - 1e-6)));
    pieces.push({ pcm: piece, channels, skip });
  }
  const held = isHeld(sound);
  const total = pieces.reduce((sum, piece) => sum + (piece.channels[0]?.length ?? 0) - piece.skip, 0);
  const left = new Float32Array(total);
  const right = new Float32Array(total);
  let at = 0;
  for (const piece of pieces) {
    const [l, r = l] = piece.channels as [Float32Array, Float32Array?];
    for (let index = piece.skip; index < l.length; index++, at++) {
      const gain = held ? heldGain(sound, piece.pcm.start + (index / piece.pcm.sampleRate) * stretch) : 1;
      left[at] = l[index]! * gain;
      right[at] = r[index]! * gain;
    }
  }
  try {
    polishVoice(sound.voice, own.sampleRate, left, right);
  } catch {
    // The engine not loaded yet (or a polish it doesn't know): heard as recorded.
    return null;
  }
  // This chunk's own samples; those before the sound starts stay as decoded (never played).
  const ownChannels = pieces[pieces.length - 1]!.channels;
  const length = ownChannels[0]?.length ?? 0;
  const ownSkip = pieces[pieces.length - 1]!.skip;
  const start = total - (length - ownSkip);
  const out = ownChannels.map((channel, index) => {
    const copy = new Float32Array(channel.length);
    copy.set(channel.subarray(0, ownSkip));
    copy.set((index === 0 ? left : right).subarray(start), ownSkip);
    return copy;
  });
  return out;
}
