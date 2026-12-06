// The team's feed on the page (the server's team_feed.ts): a teammate's change to a list the page shows ("projects",
// "later", "notes"…) comes on the events socket as `{type: "team", topics}` and the list is read again at once; the
// server's ping says whether the feed is live (`team: true`), and while it is the page's polls slow to the
// reconciliation rate, which heals a notice lost on the way. Without it (an older relay, the line down, the socket
// to the server down), every poll keeps its old rate.

export type Topic = "projects" | "scripts" | "seen" | "later" | "notes" | "reviews" | "ideas" | "thumbnails";

/** A poll's rate while the feed is live (the server's RECONCILE_MS). */
export const RECONCILE_MS = 10 * 60_000;

let live = false;

/** What the server's ping said (lib/store.ts), and that the socket to it closed (not live until it says so again). */
export function heardPing(event: { team?: unknown } | null): void {
  live = event !== null && event.team === true;
}

export const teamLive = (): boolean => live;

/** `topics` from a `team` event, handed to every page following them (lib/store.ts). */
export function heardTeam(topics: unknown): void {
  if (!Array.isArray(topics)) return;
  window.dispatchEvent(new CustomEvent("edit:team", { detail: topics.filter((one): one is string => typeof one === "string") }));
}

/** `read` on each notice of one of `topics`, until stopped. */
export function onTeam(topics: Topic[], read: () => void): () => void {
  const listener = (event: Event) => {
    const said = (event as CustomEvent<string[]>).detail;
    if (said.some((one) => (topics as string[]).includes(one))) read();
  };
  window.addEventListener("edit:team", listener);
  return () => window.removeEventListener("edit:team", listener);
}

/** Whether a poll ticking every `oldMs`, last read at `last`, reads on this tick (every tick without the feed). */
export function teamDue(oldMs: number, last: number, now = Date.now()): boolean {
  return now - last >= (live ? Math.max(oldMs, RECONCILE_MS) : oldMs) - Math.min(1_000, oldMs / 2);
}

/**
 * A poll of the team's `topics` every `oldMs` while the page is shown (its first read is the caller's): read at once
 * on a notice, and only at the reconciliation rate while the feed is live, unless `slows` is false (a list that also
 * shows what isn't the feed's, as the ideas' Trello places). A notice while hidden reads at the next tick shown.
 */
export function teamPoll(topics: Topic[], oldMs: number, read: () => void, slows = true): () => void {
  let last = Date.now();
  const run = () => {
    last = Date.now();
    read();
  };
  const timer = setInterval(() => {
    if (!document.hidden && (!slows || teamDue(oldMs, last))) run();
  }, oldMs);
  const stop = onTeam(topics, () => {
    if (document.hidden) last = 0;
    else run();
  });
  return () => {
    clearInterval(timer);
    stop();
  };
}
