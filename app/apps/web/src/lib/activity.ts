// A visit needs navigation AND a loaded, visible editor. Project lists, hover
// fetches, restored windows, lease heartbeats and saves never send one.
// Real input in a restored editor still counts as work. Keep failed deliveries
// by machine and original event time, so reconnecting doesn't restart the clock.
import { useEffect } from "react";
import { machineFetch, selected } from "./devices";
import { consumeEntry } from "./route";
import { seenKeyOf } from "./seen";

const PREFIX = `edit:activity:${selected ?? "local"}:`;
const MINUTE = 60_000;
type EventKind = "open" | "work";

async function send(key: string, event: EventKind, at: number) {
  const id = PREFIX + event + ":" + key;
  try {
    const result = await machineFetch("/api/activity", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ key, event, at }),
      keepalive: true,
    });
    if (result.ok && (await result.json()).ok && localStorage.getItem(id) === String(at)) localStorage.removeItem(id);
  } catch {
    // A retry can race a newer event. Both clocks on the server only move forward.
  }
}

function record(key: string, event: EventKind, at: number) {
  try {
    localStorage.setItem(PREFIX + event + ":" + key, String(at));
  } catch {
    // Storage may be full. Still send the mark.
  }
  void send(key, event, at);
}

export function retryActivity() {
  function flush() {
    try {
      for (const id of Object.keys(localStorage)) {
        if (!id.startsWith(PREFIX)) continue;
        const match = /^(open|work):((?:edit|script):[\w-]+)$/.exec(id.slice(PREFIX.length));
        const at = Number(localStorage.getItem(id));
        if (!match || !Number.isSafeInteger(at) || at <= 0 || Date.now() - at > 15 * 24 * 60 * MINUTE) localStorage.removeItem(id);
        else void send(match[2]!, match[1] as EventKind, at);
      }
    } catch {
      // No local storage.
    }
  }
  flush();
  window.addEventListener("online", flush);
  const timer = window.setInterval(flush, 5 * MINUTE);
  return () => {
    window.removeEventListener("online", flush);
    window.clearInterval(timer);
  };
}

export function watchActivity(key: string) {
  const here = () => !document.hidden && seenKeyOf(location.pathname) === key;
  function entered() {
    if (here() && consumeEntry()) record(key, "open", Date.now());
  }
  entered();
  let next = 0;
  function work(event: Event) {
    if (!event.isTrusted || Date.now() < next || !here()) return;
    const at = Date.now();
    next = at + MINUTE;
    record(key, "work", at);
  }
  const events = ["pointerdown", "keydown", "input", "wheel"];
  for (const event of events) document.addEventListener(event, work, { capture: true, passive: true });
  document.addEventListener("visibilitychange", entered);
  return () => {
    for (const event of events) document.removeEventListener(event, work, true);
    document.removeEventListener("visibilitychange", entered);
  };
}

export function useProjectActivity(key: string | null) {
  useEffect(() => (key === null ? undefined : watchActivity(key)), [key]);
}
