import { getScript } from "./api";
import type { Script } from "./types";

/** Scripts kept: a big one is several MB, and a pointer crossing Home's list used to fetch and keep every one it met. */
const KEPT = 6;
/** How long the pointer rests on a row before its script is fetched, ms. */
const REST = 120;

const opened = new Map<string, Script>();

/** Scripts opened (or about to be) this session, shown at once when opened (memory only: the last few, they're big). */
export const lastOpened = {
  get: (id: string): Script | undefined => opened.get(id),
  set(id: string, script: Script): void {
    opened.delete(id);
    opened.set(id, script);
    for (const oldest of opened.keys()) {
      if (opened.size <= KEPT) break;
      opened.delete(oldest);
    }
  },
};

let resting: ReturnType<typeof setTimeout> | undefined;
const coming = new Set<string>();

/** Fetched once the pointer rests on its row, so opening it is instant. */
export function prefetchScript(id: string): void {
  clearTimeout(resting);
  resting = setTimeout(() => {
    if (opened.has(id) || coming.has(id)) return;
    coming.add(id);
    void getScript(id)
      .then((script) => lastOpened.set(id, script), () => {})
      .finally(() => coming.delete(id));
  }, REST);
}
