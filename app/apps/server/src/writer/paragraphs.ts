// Clock times and reading pace shared across Script mode.

/** Narration is read at about this pace. */
export const WORDS_PER_MINUTE = 150;

/**
 * A clip time as plans and timed transcripts write it: "m:ss" or "h:mm:ss",
 * seconds always two digits, a tenth after a point kept ("01:43.5").
 */
export function parseTime(text: string): number | null {
  const parts = text.trim().split(":");
  if (parts.length < 2 || parts.length > 3) return null;
  const [whole, fraction = ""] = parts.at(-1)!.split(/\.(.*)/s);
  if (!/^\d{2}$/.test(whole!) || !/^\d*$/.test(fraction)) return null;
  const seconds = Number(whole);
  if (seconds >= 60) return null;
  let ms = seconds * 1000 + (fraction === "" ? 0 : Number(fraction[0]) * 100);
  const numbers = parts.slice(0, -1).map((part) => (/^\d{1,3}$/.test(part) ? Number(part) : null));
  if (numbers.some((value) => value === null)) return null;
  const [first, second] = numbers as number[];
  if (numbers.length === 1) return ms + first! * 60_000;
  if (second! >= 60) return null;
  ms += first! * 3_600_000 + second! * 60_000;
  return ms;
}

/** A moment as m:ss (h:mm:ss from an hour), whole seconds rounded down. */
export function clock(ms: number): string {
  const seconds = Math.floor(ms / 1000);
  const minutes = Math.floor(seconds / 60);
  const ss = String(seconds % 60).padStart(2, "0");
  return minutes >= 60 ? `${Math.floor(minutes / 60)}:${String(minutes % 60).padStart(2, "0")}:${ss}` : `${minutes}:${ss}`;
}
