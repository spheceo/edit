// A status can appear in several top bars. Share its request until the last
// subscriber leaves, then cancel both the request and the next check.
import { useSyncExternalStore } from "react";

import { machineFetch } from "./devices";

export interface MemoryStatus {
  low: boolean;
  /** macOS's red: things will slow or stall now. */
  critical?: boolean;
  /** The app using the most memory, other than Edit. */
  app?: { name: string; bytes: number } | null;
}

export interface YoutubeWaiting {
  /** How many things wait, and when the soonest goes again (ms); null when nothing does. */
  waiting: { count: number; until: number } | null;
}

function machineStatus<T>(path: string, initial: T) {
  let value = initial;
  const listeners = new Set<() => void>();
  let active: AbortController | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;

  async function poll() {
    const request = new AbortController();
    active = request;
    timer = setTimeout(() => request.abort(), 5_000);
    try {
      const response = await machineFetch(path, { signal: request.signal });
      if (response.ok) {
        const next = await response.json() as T;
        if (!request.signal.aborted) {
          value = next;
          for (const changed of listeners) changed();
        }
      }
    } catch {
      // A timeout or an offline computer leaves the last known status visible.
    }
    if (active === request) {
      clearTimeout(timer);
      timer = setTimeout(() => void poll(), 10_000);
    }
  }

  function subscribe(changed: () => void) {
    listeners.add(changed);
    if (listeners.size === 1) void poll();
    return () => {
      listeners.delete(changed);
      if (listeners.size) return;
      clearTimeout(timer);
      active?.abort();
      active = undefined;
    };
  }

  return function useStatus() {
    return useSyncExternalStore(subscribe, () => value, () => initial);
  };
}

export const useMemory = machineStatus<MemoryStatus>("/api/memory", { low: false });
export const useYoutubeWaiting = machineStatus<YoutubeWaiting>("/api/youtube/waiting", { waiting: null });
