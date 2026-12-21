// The relay's door to D1 behind Edit's cloud: the Drive workflow's registration
// (jobs.ts), the cleanup consumer and footage/upload sweeps (cloud.ts), and
// project/review access checks.

import type { D1 } from "../db/d1";
import type { FileStore } from "../db/port-kit";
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
  /** Time of the original decision, unchanged across retries. */
  createdAt: number;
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
  /** Script mode's scripts with their files, as the relay itself (null: the store didn't answer). */
  scripts(): Promise<unknown[] | null>;
  /** The daily footage sweep, given what the live scripts keep; its report (undefined: it didn't answer). */
  sweepFootage(scriptShared: { scriptId: string; text: string }[]): Promise<unknown>;
  /** The daily archive of idle scripts' footage (db/ports/script-archive.ts), beside the sweep, handed what the last run kept of why scripts wait; its report and what to keep for the next (undefined: it didn't answer). */
  archiveScripts(known: unknown[]): Promise<unknown>;
  /** A Drive file copied to R2 by a cloud job, registered as its original (Edit's media registry). Throws on failure. */
  registerDriveCopy(media: { source: string; name: string; originalKey: string; size: number }): Promise<void>;
  /** Project uploads no commit kept, removed (Convex's daily cron `edit:sweepUploads`, the relay's on D1); null: the store does it itself. */
  sweepUploads(): Promise<{ removed: number } | null>;
}

export type BackendEnv = { DB?: D1 };

/** The D1 store this relay talks to, or null when no D1 database is bound. */
export function backendOf(env: BackendEnv, files?: FileStore): Backend | null {
  return env.DB === undefined ? null : d1Backend(env.DB, files);
}

export async function backendReading(env: BackendEnv, files?: FileStore): Promise<Backend | null> {
  return backendOf(env, files);
}

export async function backendNow(env: BackendEnv, files?: FileStore): Promise<Backend | null> {
  return backendOf(env, files);
}
