import type { Kind } from "./types";

/** What several videos pasted into New project make: one case filmed as several videos, or a compilation, a case each. */
export type Shape = "case" | "compilation";

/**
 * Several videos in New project used to be a compilation every time, so a
 * Courtroom case that came as its angles and its parts was written as a case
 * per video (Marc, Nov 9: "the bot sometimes thinks it's compilation when it's
 * not, just because there is multiple POVs"). The count can't tell the two
 * apart, so the person says which, where the videos could be either; where
 * they can only be one thing, that is set for them and the other choice is
 * shown greyed, with why: a reused case belongs to a compilation; only
 * Courtroom joins videos into one case (the server's rule: a bodycam or
 * interrogation case's recordings come in as one Drive folder); and someone
 * who may write only one of the two gets that one. Until the person picks,
 * Courtroom videos are one case, unless the title starts with "When", which
 * is how Repack names a standard compilation.
 */
export function shapeOf({ kind, reused, title, picked, may, channel = null }: { kind: Kind | undefined; reused: boolean; title: string; picked: Shape | null; may: { single: boolean; compilation: boolean }; channel?: { compilation: boolean } | null }): { shape: Shape; fixed: string | null } {
  if (reused) return { shape: "compilation", fixed: "A case the channel already covered belongs in a compilation." };
  // A channel's videos are one case or a compilation as the channel makes them (Edit V2): set for the person, never asked.
  if (channel !== null) return { shape: channel.compilation ? "compilation" : "case", fixed: channel.compilation ? "This channel makes compilations." : "This channel makes one case a video." };
  if (kind !== "courtroom") return { shape: "compilation", fixed: "Separate videos of bodycam or interrogation footage are a compilation. One case's recordings go in as one Drive folder." };
  if (!may.compilation && may.single) return { shape: "case", fixed: "Your account writes Courtroom cases, not compilations." };
  if (!may.single && may.compilation) return { shape: "compilation", fixed: "Your account writes Courtroom compilations, not single cases." };
  if (picked !== null) return { shape: picked, fixed: null };
  return { shape: /^\s*["“'‘]?when\b/i.test(title) ? "compilation" : "case", fixed: null };
}

/** A line that names a numbered case: "Case 3: the park". */
const CASE = /^\W*case\s*(?:#|no\.?|number)?\s*(\d{1,2})\b/i;
const LINKED = /https?:\/\/|\bre-?use[ds]?\b/i;

/**
 * The cases a paste numbers and gives no link for, as it titles them, so a compilation missing one is known before its
 * footage comes in (the server's script/ready.rs). A case's links are on its own line or below it, up to the next
 * case. None when links stand outside the cases (above them, or all listed after them): they may be theirs.
 */
export function unlinkedCases(lines: string[]): string[] {
  const cases = new Map<string, { title: string; linked: boolean }>();
  let open: { title: string; linked: boolean } | null = null;
  let headings = 0;
  /** How many were named before the first link on a line of its own; a case's own line says whose its link is. */
  let before: number | null = null;
  for (const line of lines) {
    const number = line.match(CASE)?.[1];
    if (number !== undefined) {
      headings++;
      open = cases.get(String(Number(number))) ?? { title: line, linked: false };
      cases.set(String(Number(number)), open);
    }
    if (!LINKED.test(line)) continue;
    if (open === null) return [];
    before ??= number === undefined ? headings : 0;
    open.linked = true;
  }
  if (headings > 1 && before === headings) return [];
  return [...cases.values()].filter((one) => !one.linked).map((one) => one.title);
}

/** The two shapes as New project offers them: the value, the chip's words, and what it makes (the chip's tooltip). */
export const SHAPES: readonly [Shape, string, string][] = [
  ["case", "One case, several videos", "One hearing filmed as several videos (its angles, its parts), joined in order and written as one case"],
  ["compilation", "A compilation, a case each", "Each video its own case, written and divided as a compilation"],
];
