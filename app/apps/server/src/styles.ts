import type { Style } from "./model.ts";

const VOICES: Partial<Record<Style, string>> = {
  courtroom: "vVj9i7yXuhHiV9JHF0kj",
  commentary: "QWUeV5PUhJjaGUhu0cKp",
};

export function voiceFor(style: Style): string | null {
  return VOICES[style] ?? null;
}
