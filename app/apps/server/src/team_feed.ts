// The team's feed on this Edit (Sphe, Dec 6; the relay's db/topics.ts): when a teammate's write on D1 changes a topic
// ("projects", "later", "reviews"…), the relay says so on the socket this Edit already keeps open to its `Machines`
// object (machines_line.ts), and the topic is read again at once instead of at its next poll.
//
// - A notice runs the topic's own refreshes (`on`: a poller's existing refresh, never a second way to read, so what it
//   reads and who may see it is what its poll read) and tells the pages (`{type: "team", topics}` on /api/ws, which
//   web/src/lib/team.ts hands to the page's own refresh). A burst is one read: DEBOUNCE_MS after its first notice, and
//   no sooner than the topic's GAP_MS after its last read.
// - `every(topic, oldMs)`: how often a poller reads now. The old rate while the feed isn't live (signed out, the line
//   down, or a relay without the feed: an older relay never says `hello`, one still on Convex sends nothing); the
//   topic's reconciliation rate (`RECONCILE_MS`) while it is, so a notice lost on the way still heals. The pages hear
//   whether it's live in /api/ws's ping (http/server.ts).
// - A line that drops and comes back says anything may have changed: every topic is read once.
//
// Who follows what, and their old rate (the reconciliation rate is RECONCILE_MS for all):
//   projects  Home's list (web, 60 s)                                 editProjects, projectSizes, editLocks (not renewals)
//   scripts   Script mode's pull (writer/cloud.ts, 120 s), Home's handoff list (web, 60 s)        writerScripts
//   seen      Home's New and Changed marks (web, 60 s), this person's only                          editSeen
//   later     Home's Later (web, 120 s)                                                             editLater
//   notes     an open edit's notes (web, 120 s)                                                     editNotes
//   reviews   Edit's reviews (reviews.ts, 120 s), Script mode's (writer/reviews.ts, 120 s)         reviews, reviewNotes, reviewVersions
//   ideas     the ideas list and an idea's page (web, 60 s)                                          ideas
//   thumbnails  the thumbnails list and a thumbnail's page (web, 45 s)                              thumbnails, thumbnailAssets
// Left polling as they were: the archive (archive.ts, 5 min: it reads every project for a rare flag, and projects
// change with every save), the check of a project someone else holds (cloud_projects.ts, 30 s: one project, bound by
// sync_core.ts's lease timing), the farm and remote support (pushed already), and the Trello boards (not D1).

import * as diag from "./diag.ts";
import { line } from "./machines_line.ts";
import * as relay from "./relay.ts";
import type { App } from "./app.ts";

export type Topic = "projects" | "scripts" | "seen" | "later" | "notes" | "reviews" | "ideas" | "thumbnails";

const TOPICS: Topic[] = ["projects", "scripts", "seen", "later", "notes", "reviews", "ideas", "thumbnails"];

/**
 * Each topic's reconciliation read while the feed is live: how long a lost notice can leave it stale. A notice is lost
 * only when the relay's tell to `Machines` fails or a frame goes missing on a socket that stays open (a socket that
 * drops reads everything again); nothing in these lists has a deadline, so ten minutes, as Sphe suggested.
 */
export const RECONCILE_MS = 10 * 60_000;

/** A notice's read waits this long for the rest of its burst. */
export const DEBOUNCE_MS = 250;

/**
 * The least time between a topic's reads on notices. Projects and scripts change with every save of every edit and
 * script open anywhere (an edit's push 6 s after its last change, sync_core.ts DEBOUNCE; a script's every few seconds
 * while someone types): read at most every 15 s, not every save. Ideas and thumbnails change at each step of a Claude
 * run: every 5 s. The rest change by hand, a few times a minute at most.
 */
export const GAP_MS: Record<Topic, number> = { projects: 15_000, scripts: 15_000, ideas: 5_000, thumbnails: 5_000, seen: 2_000, later: 2_000, notes: 2_000, reviews: 2_000 };

interface Pending {
  timer: ReturnType<typeof setTimeout> | null;
  lastAt: number;
}

const refreshes = new Map<Topic, Set<() => unknown>>();
const pending = new Map<Topic, Pending>(TOPICS.map((topic) => [topic, { timer: null, lastAt: 0 }]));
let app: App | null = null;
let unfollow: (() => void) | null = null;
let followed: string | null = null;

/** Follows the feed for this server (from serve.ts), on its relay's line, for as long as it runs. */
export function start(at: App): void {
  app = at;
  connect();
}

/** The line to this Edit's relay, followed once (and again if the relay it's pointed at changes). */
function connect(): void {
  if (app === null || !relay.cloudEnabled()) return;
  const base = relay.url();
  if (unfollow !== null && followed === base) return;
  unfollow?.();
  followed = base;
  unfollow = line(base, app.store.home).follow((topics) => heard(topics));
}

function heard(topics: string[] | null): void {
  for (const topic of TOPICS) if (topics === null || topics.includes(topic)) schedule(topic);
}

/** The topic's read: DEBOUNCE_MS from now, or GAP_MS after its last, whichever is later (one timer at a time). */
function schedule(topic: Topic): void {
  const one = pending.get(topic)!;
  if (one.timer !== null) return;
  const wait = Math.max(DEBOUNCE_MS, one.lastAt + GAP_MS[topic] - Date.now());
  // Ends when it fires: the topic is read then.
  one.timer = setTimeout(() => {
    one.timer = null;
    one.lastAt = Date.now();
    fire(topic);
  }, wait);
  one.timer.unref?.();
}

function fire(topic: Topic): void {
  app?.store.emit({ type: "team", topics: [topic] });
  for (const refresh of [...(refreshes.get(topic) ?? [])]) {
    try {
      const done = refresh();
      if (done instanceof Promise) done.catch((error: unknown) => diag.warn("feed", `${topic}: ${diag.messageOf(error)}`));
    } catch (error) {
      diag.warn("feed", `${topic}: ${diag.messageOf(error)}`);
    }
  }
}

/** `refresh` on each notice of `topic` (after its debounce and gap) until stopped. */
export function on(topic: Topic, refresh: () => unknown): () => void {
  let set = refreshes.get(topic);
  if (set === undefined) refreshes.set(topic, (set = new Set()));
  set.add(refresh);
  return () => void set.delete(refresh);
}

/** Whether the feed is live now: this Edit's relay sends it and the line is healthy. */
export function live(): boolean {
  connect();
  return app !== null && followed !== null && line(followed, app.store.home).feedLive();
}

/** How often a poller of `topic` reads now: `oldMs` without the feed, the reconciliation rate with it. */
export function every(_topic: Topic, oldMs: number): number {
  return live() ? Math.max(oldMs, RECONCILE_MS) : oldMs;
}

/** Whether a poller ticking every `oldMs` reads on this tick, its last read at `last`: every tick without the feed. */
export function due(topic: Topic, oldMs: number, last: number, now = Date.now()): boolean {
  // A tick comes a little early or late: the slack keeps a tick every `oldMs` reading on every one without the feed.
  return now - last >= every(topic, oldMs) - Math.min(1_000, oldMs / 2);
}

/** A notice as the line would hear it (tests). */
export const hearForTests = heard;

/** Forgets the server and every refresh (tests). */
export function resetForTests(): void {
  for (const one of pending.values()) {
    if (one.timer !== null) clearTimeout(one.timer);
    one.timer = null;
    one.lastAt = 0;
  }
  refreshes.clear();
  unfollow?.();
  unfollow = null;
  followed = null;
  app = null;
}
