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
const LINK = /https?:\/\/\S+/gi;
const REUSE = /\bre-?use[ds]?\b/i;
/** Where a reused case was: said beside its video, never a video itself. */
const EARLIER = /trello\.com\/c\/|docs\.google\.com\/document\//i;

/**
 * The cases a paste numbers and gives no link for, as it titles them, so a compilation missing one is known before its
 * footage comes in (the server's script/ready.rs; a Trello card's are read the same way, trello.rs `unlinked_cases`).
 * A case's links are on its own line or below it, up to the next case. Links outside the cases (above them, or after
 * the whole list of them) are for the cases without their own, whichever: only as many as they fall short are missing.
 * A case that says it's reused needs no link; the word anywhere else is only a word.
 */
export function unlinkedCases(lines: string[]): string[] {
  type Case = { title: string; links: number; reused: boolean };
  const cases = new Map<string, Case>();
  let open: Case | null = null;
  let loose = 0;
  let headings = 0;
  /** How many were named before the first link on a line of its own; a case's own line says whose its link is. */
  let before: number | null = null;
  for (const line of lines) {
    const number = line.match(CASE)?.[1];
    if (number !== undefined) {
      headings++;
      open = cases.get(String(Number(number))) ?? { title: line, links: 0, reused: false };
      cases.set(String(Number(number)), open);
    }
    if (open !== null && REUSE.test(line)) open.reused = true;
    const links = new Set((line.match(LINK) ?? []).filter((url) => !EARLIER.test(url))).size;
    if (links === 0) continue;
    if (open === null) loose += links;
    else {
      before ??= number === undefined ? headings : 0;
      open.links += links;
    }
  }
  const all = [...cases.values()];
  if (headings > 1 && before === headings && open !== null) {
    loose += open.links;
    open.links = 0;
    open.reused = false;
  }
  const without = all.filter((one) => one.links === 0 && !one.reused).map((one) => one.title);
  const short = Math.max(0, without.length - loose);
  if (short === without.length) return without;
  const which = `${without.slice(0, -1).join(", ")} and ${without.at(-1)}`;
  return Array.from({ length: short }, (_, at) => `${at === 0 ? "One" : "Another"} of ${which}`);
}

/** The two shapes as New project offers them: the value, the chip's words, and what it makes (the chip's tooltip). */
export const SHAPES: readonly [Shape, string, string][] = [
  ["case", "One case, several videos", "One hearing filmed as several videos (its angles, its parts), joined in order and written as one case"],
  ["compilation", "A compilation, a case each", "Each video its own case, written and divided as a compilation"],
];
