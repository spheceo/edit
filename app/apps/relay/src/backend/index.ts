// The relay's one door to the store behind Edit's cloud (D1_REWRITE.md, "Before the switch: everything through one
// boundary", items 1 and 2). What reaches the store from the relay's own work goes through here, never to Convex
// directly: the Drive workflow's registration (jobs.ts), the cleanup consumer and the footage sweep (cloud.ts, run by
// the crons in index.ts), the project and review checks behind the cloud's routes (cloud.ts), and every call and live
// read of the farm and remote support (machines.ts).
//
// Convex (convex.ts) stays the store until the switch; D1's ports (d1.ts) answer the relay's own jobs once the backend
// state says "d1" (`backendNow`), from the state its Durable Object holds, never from an env var; nothing else in the
// relay knows which store answers. The interface is narrow on purpose: each method is one thing the relay needs, with the
// store's answer in a shape that doesn't name the store.
//
// Still outside this door (their own forwarding, ported area by area in the plan's step 3): `/v1/cloud/convex`'s
// generic forwarding (cloud.ts `convex`), Script mode's (writer_cloud.ts), ideas (ideas.ts) and the channel list's
// follow-up (live_channels.ts). The first three read the backend state themselves and answer from D1's ports
// (db/ports.ts) when it's d1.

import { backendState, backendView, type BackendNamespace } from "../db/backend";
import type { D1 } from "../db/d1";
import type { FileStore } from "../db/port-kit";
import { projectCard, projectCards } from "../db/ports/projects";
import { convexBackend, type ConvexEnv } from "./convex";
import { d1Backend } from "./d1";

/** The two areas the relay's `Machines` object carries (machines.ts): the farm, and remote support. */
export type Area = "farm" | "support";
export type Kind = "query" | "mutation";

/** A store function's answer, as Edit's cloud calls have always had it (`/v1/cloud/convex`'s shape). */
export type Answer = { status: "success"; value: unknown } | { status: "error"; errorMessage: string; errorData?: unknown };

/** The store couldn't be reached, or answered with something that isn't an answer (the caller says 502). */
export class StoreUnreachable extends Error {}

/** How a live read signs in: the token held now, and a fresh one when the store asks for it (null: none came). */
export interface SessionAuth {
  token(): string;
  fresh(): Promise<string | null>;
}

/** One Edit's live reads (one connection to `Machines`), signed in as that Edit's person. */
export interface Session {
  /** `onValue` with each answer of `area`'s query `name` until stopped; `onError` once if the query fails (the watch has ended). */
  watch(area: Area, name: string, args: Record<string, unknown>, onValue: (value: unknown) => void, onError: (message: string) => void): () => void;
  /** Whether its line to the store is up and signed in (a session with nothing watched always is). */
  healthy(): boolean;
  /** A renewed token for the same person: a store that gave its sign-in up is signed in again with it; one that holds it takes it when it next asks (`SessionAuth.fresh`). */
  renewed(token: string): void;
  close(): void;
}

export interface CleanupRow {
  id: string;
  target: string;
  /** What queued it (`edit-footage`, `edit-sweep:<class>`…), when the store says. */
  kind?: string;
}

export interface Backend {
  /** One of the farm's or remote support's functions, as the person whose token this is (the store checks them itself). Throws `StoreUnreachable`. */
  machines(area: Area, kind: Kind, name: string, args: Record<string, unknown>, token: string): Promise<Answer>;
  /** A connection's live reads (machines.ts). */
  session(auth: SessionAuth): Session;
  /** A project's card (with its summary and who started it), or null when it isn't in the cloud. Throws `StoreUnreachable`. */
  project(projectId: string): Promise<Record<string, unknown> | null>;
  /** Edit's review of a project, or null when there's none. Throws `StoreUnreachable`. */
  review(projectId: string): Promise<unknown>;
  /** Every project's card, as the relay itself (null: the store didn't answer). */
  projects(): Promise<unknown[] | null>;
  /** The cleanup queue's due rows under `prefix` (null: the store didn't answer, or isn't set up for it). */
  cleanupsDue(limit: number, prefix: string): Promise<CleanupRow[] | null>;
  /** A cleanup row done (`error` null) or tried and failed (kept due, tried again later). */
  settleCleanup(id: string, error: string | null): Promise<void>;
  /** Writer's scripts with their files, as the relay itself (null: the store didn't answer). */
  scripts(): Promise<unknown[] | null>;
  /** The daily footage sweep, given what Writer's live scripts keep; its report (undefined: it didn't answer). */
  sweepFootage(writerShared: { scriptId: string; text: string }[]): Promise<unknown>;
  /** A Drive file copied to R2 by a cloud job, registered as its original (Edit's media registry). Throws on failure. */
  registerDriveCopy(media: { source: string; name: string; originalKey: string; size: number }): Promise<void>;
  /** Project uploads no commit kept, removed (Convex's daily cron `edit:sweepUploads`, the relay's on D1); null: the store does it itself. */
  sweepUploads(): Promise<{ removed: number } | null>;
}

export type BackendEnv = ConvexEnv & { DB?: D1; BACKEND?: BackendNamespace };

/**
 * The store this relay talks to, or null when none is set up (a relay under `wrangler dev` with no secrets). What's
 * been ported reads the backend state on each call and answers from D1 while it's "d1" (db/ports/), Convex otherwise:
 * so far a project's card and the projects' list (the cloud routes' access checks, cloud.ts `projectRow`).
 */
export function backendOf(env: BackendEnv): Backend | null {
  if (!env.CONVEX_URL) return null;
  const convex = convexBackend(env);
  const db = env.DB;
  if (db === undefined) return convex;
  const onD1 = async () => (await backendView(env)).reads === "d1";
  return {
    ...convex,
    async project(projectId) {
      return (await onD1()) ? projectCard(db, projectId) : convex.project(projectId);
    },
    async projects() {
      return (await onD1()) ? projectCards(db) : convex.projects();
    },
  };
}

/**
 * The store the relay reads from now, by the backend state: Convex as the relay itself (its service token) until the
 * state is "d1", and D1's ports once it is; while "frozen", the store it was frozen from (reads still answer while
 * writes wait: Convex on the way there, D1 on the way back). `files`: R2 for the D1 ports that read or delete stored
 * files.
 */
export async function backendReading(env: BackendEnv & { DB?: D1; BACKEND?: BackendNamespace }, files?: FileStore): Promise<Backend | null> {
  if ((await backendView(env)).reads === "d1") return env.DB === undefined ? null : d1Backend(env.DB, backendOf(env), files);
  return env.CONVEX_SERVICE_TOKEN ? backendOf(env) : null;
}

/**
 * The store the relay's own jobs use now (the cleanup consumer, the footage and upload sweeps, the Drive copy's
 * registration): `backendReading`'s, and none while the state is "frozen" (the switch's fence: the relay's jobs wait,
 * as Convex's crons do, and a Drive copy isn't registered, which Edit does again when it next uses the footage).
 */
export async function backendNow(env: BackendEnv & { DB?: D1; BACKEND?: BackendNamespace }, files?: FileStore): Promise<Backend | null> {
  return (await backendState(env)) === "frozen" ? null : backendReading(env, files);
}
