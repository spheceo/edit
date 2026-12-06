// The store behind the relay once the backend state is "d1" (db/backend.ts): each of the relay's own needs answered by
// the Convex function's D1 port (db/ports.ts), called as the relay itself (no person, as Convex's service token was),
// so the relay's jobs keep Convex's contract word for word: the cleanup consumer reads due rows and settles them
// (`cleanup:due`, `cleanup:settle`, after deleting the R2 objects, cloud.ts `emptyCleanups`), the footage sweep is
// `footage:sweep`, the Drive copy registers with `edit:putMedia`, and the daily upload sweep is `edit:sweepUploads`,
// followed page by page. Every write appends to D1's change log in its own batch (the log's triggers).
//
// A function whose port isn't there yet answers as Convex does for an unknown function, which the relay treats as
// the store not answering (`StoreUnreachable`): the state can't be "d1" until every one has a port (`missingPorts`).
// The farm's and remote support's calls stay Convex's until the Machines object holds them (D1_REWRITE.md step 3).

import type { D1 } from "../db/d1";
import type { FileStore, PortCtx } from "../db/port-kit";
import { answerOf } from "../db/ports";
import { StoreUnreachable, type Backend, type CleanupRow } from "./index";

/** A port's context as the relay's own: D1, the clock, crypto, R2 for stored files when the job has it. */
export const relayPortCtx = (db: D1, files?: FileStore, effects?: PortCtx["effects"]): PortCtx => ({
  db,
  origin: "",
  now: () => Date.now(),
  random: (length) => crypto.getRandomValues(new Uint8Array(length)),
  ...(files === undefined ? {} : { files }),
  ...(effects === undefined ? {} : { effects }),
});

/** Upload sweep pages a run follows at most (200 files each). */
const SWEEP_PAGES = 50;

export function d1Backend(db: D1, convex: Backend | null, files?: FileStore): Backend {
  /** A port's value as the relay itself; its refusal or a missing port as `StoreUnreachable`. */
  async function call(kind: string, path: string, args: Record<string, unknown>, ctx = relayPortCtx(db, files), internal = false): Promise<unknown> {
    const answer = await answerOf(path, kind, ctx, args, { internal });
    if (answer.status !== "success") throw new StoreUnreachable(`D1: ${path}: ${String(answer.errorMessage ?? "refused")}`);
    return answer.value ?? null;
  }
  const orNull = async <T>(work: () => Promise<T>): Promise<T | null> => {
    try {
      return await work();
    } catch (error) {
      console.error(error instanceof Error ? error.message : String(error));
      return null;
    }
  };
  const viaConvex = () => {
    if (convex === null) throw new StoreUnreachable("The farm and remote support aren't on D1 yet, and Convex isn't configured on this relay.");
    return convex;
  };
  return {
    machines: (area, kind, name, args, token) => viaConvex().machines(area, kind, name, args, token),
    session: (auth) => viaConvex().session(auth),
    async project(projectId) {
      const value = await call("query", "edit:getProject", { projectId });
      return typeof value === "object" && value !== null ? (value as Record<string, unknown>) : null;
    },
    review: (projectId) => call("query", "reviews:get", { app: "edit", sourceId: projectId }),
    projects: () => orNull(async () => (await call("query", "edit:listProjects", {})) as unknown[]),
    cleanupsDue: (limit, prefix) => orNull(async () => (await call("query", "cleanup:due", { limit, prefix })) as CleanupRow[]),
    async settleCleanup(id, error) {
      await orNull(() => call("mutation", "cleanup:settle", { id, error }));
    },
    scripts: () => orNull(async () => (await call("query", "writer:listScripts", {})) as unknown[]),
    async sweepFootage(writerShared) {
      return (await orNull(() => call("action", "footage:sweep", { writerShared }))) ?? undefined;
    },
    async registerDriveCopy(media) {
      await call("mutation", "edit:putMedia", { ...media, originalReady: true });
    },
    async sweepUploads() {
      let removed = 0;
      let args: Record<string, unknown> = {};
      for (let page = 0; page < SWEEP_PAGES; page++) {
        const effects: NonNullable<PortCtx["effects"]> = [];
        const value = (await call("mutation", "edit:sweepUploads", args, relayPortCtx(db, files, effects), true)) as { removed: number };
        removed += value.removed;
        const next = effects.find((effect) => effect.name === "edit:sweepUploads");
        if (next === undefined) break;
        args = next.args;
      }
      return { removed };
    },
  };
}
