// After a write on D1: who's told (the team's "changed: <topic>" feed, db/topics.ts; a review's live pages, feedback.ts).

import { tellReviews } from "./feedback";

type Namespace = { idFromName(name: string): unknown; get(id: unknown): { fetch(request: Request): Promise<Response> } };

/** How long the tell to `Machines` is waited for before the write's answer goes without it (servers heal on their reconciliation read). */
export const TELL_MS = 2_000;

/**
 * After a write on D1 has answered: the reviews it changed told to their live pages, and its topics to `Machines` in
 * one call, which ends when the object answers (it sends to its sockets and answers at once) or `TELL_MS` go by.
 * Never fails the write. The call says the store is D1 (`x-edit-backend`, as every request to `Machines` does): an
 * instance still running a build from before the feed (it lingers a few minutes after a deploy, seen on dev, Dec 6)
 * takes it for one of its sockets' requests, and without the header read the store as Convex and closed every Edit's
 * socket at each write.
 */
export async function tellChanged(env: { REVIEWS?: Namespace; MACHINES?: Namespace }, notices: Set<string> | undefined): Promise<void> {
  if (notices === undefined || notices.size === 0) return;
  const topics = [...notices].filter((notice) => notice.startsWith("changed:")).map((notice) => notice.slice("changed:".length));
  const machines = env.MACHINES;
  await Promise.all([
    tellReviews(env, notices),
    machines === undefined || topics.length === 0
      ? undefined
      : machines
          .get(machines.idFromName("machines"))
          .fetch(new Request("https://machines/changed", { method: "POST", headers: { "content-type": "application/json", "x-edit-backend": "d1" }, body: JSON.stringify({ topics }), signal: AbortSignal.timeout(TELL_MS) }))
          .then((answer) => answer.body?.cancel())
          .catch((error: unknown) => console.log(JSON.stringify({ changedNotice: topics, failed: error instanceof Error ? error.message : String(error) }))),
  ]);
}
