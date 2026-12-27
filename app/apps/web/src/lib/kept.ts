import { useCallback, useState } from "react";

import { hosted, selected } from "./devices";

/**
 * The last answer each screen had: at once on coming back to it, on a reload, and in Edit on this computer the next time
 * it opens too, so Home is there as it was left while the team's lists are read again. The website and another
 * computer's Edit keep it for the tab alone (a browser that may not be this person's).
 */
const memory = new Map<string, unknown>();
const store = (): Storage => (hosted || selected !== null ? sessionStorage : localStorage);
/** Longer than this isn't kept (characters): drafts and settings share the same few MB. */
const MOST = 1_000_000;
/** What each key holds in the store now: a poll that brought nothing new writes nothing. */
const written = new Map<string, string>();
/** Whose it is has been said (`keepFor`): until then nothing kept from an earlier time is shown. */
let known = false;

export function load<T>(key: string, initial: T): T {
  if (memory.has(key)) return memory.get(key) as T;
  if (!known) return initial;
  try {
    const saved = store().getItem(`edit.kept.${key}`);
    if (saved !== null) {
      const value = JSON.parse(saved) as T;
      memory.set(key, value);
      written.set(key, saved);
      return value;
    }
  } catch {
    // Nothing kept, or not readable: start from `initial`.
  }
  return initial;
}

export function keep(key: string, value: unknown) {
  memory.set(key, value);
  try {
    const text = JSON.stringify(value);
    if (written.get(key) === text) return;
    written.set(key, text);
    if (text.length > MOST) store().removeItem(`edit.kept.${key}`);
    else store().setItem(`edit.kept.${key}`, text);
  } catch {
    // No room: kept in memory only.
  }
}

const WHO = "edit.kept.who";

/**
 * What's kept is the signed-in account's alone: when someone else signs in on
 * this Mac (or their kinds change), it all goes, so nothing of the last
 * account's shows. True when it went because the account changed.
 */
export function keepFor(who: string): boolean {
  let was: string | null = null;
  try {
    was = store().getItem(WHO);
  } catch {
    // No storage: memory only.
  }
  known = true;
  if (was === who) return false;
  memory.clear();
  written.clear();
  try {
    const kept = store();
    for (const key of Object.keys(kept)) if (key.startsWith("edit.kept.")) kept.removeItem(key);
    kept.setItem(WHO, who);
  } catch {
    // As above.
  }
  return was !== null;
}

/**
 * State that outlives the screen: coming back shows what was there at once
 * (state A), and the fresh answer replaces it when it comes (state B), never a
 * blank screen between (the user, Oct 30: "keep state A and then just append
 * state B to state A").
 */
export function useKept<T>(key: string, initial: T): [T, (next: T | ((previous: T) => T)) => void] {
  const [value, setValue] = useState<T>(() => load(key, initial));
  const set = useCallback(
    (next: T | ((previous: T) => T)) => {
      setValue((previous) => {
        const value = typeof next === "function" ? (next as (previous: T) => T)(previous) : next;
        keep(key, value);
        return value;
      });
    },
    [key],
  );
  return [value, set];
}
