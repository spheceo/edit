import { Listeners } from "./listeners";
import { useSyncExternalStore } from "react";
import { pageOn } from "./devices";

const listeners = new Listeners();
// An initial window (including session restore) has no navigation to consume.
// The destination consumes it once, after it actually opened successfully.
let entry: string | null = null;
export function consumeEntry(): boolean {
  if (entry !== location.pathname) return false;
  entry = null;
  return true;
}

window.addEventListener("popstate", (event) => {
  entry = event.isTrusted ? location.pathname : null;
  listeners.emit();
});

/** Goes to `path`; `replace` takes the current entry's place, so Back doesn't return to it. */
export function navigate(path: string, replace = false) {
  if (path === location.pathname) return;
  if (replace) history.replaceState(null, "", pageOn(path));
  else history.pushState(null, "", pageOn(path));
  entry = replace ? null : location.pathname;
  listeners.emit();
}

/** Calls `listener` whenever the page changes; returns how to stop. */
export const onPath = listeners.subscribe;

export function usePath() {
  return useSyncExternalStore(onPath, () => location.pathname);
}
