// The farm's line to the cloud (accounts repo, convex/editFarm.ts behind the relay), as the person signed in to this
// Edit: always the live relay's farm, whichever relay this Edit uses, since the farm only runs prod (a dev Edit may
// still send prod tasks and read the queue). Every call and every live answer goes through that relay
// (machines_line.ts: `/v1/machines/call` and the socket to its `Machines` object), never to Convex itself, so the
// store behind the farm can be switched in the relay alone (D1_REWRITE.md). Every call gives up after CALL_MS (it may
// still have arrived: the farm's calls are safe to repeat). Tests put in their own `Backend`.

import * as relay from "../relay.ts";
import { call, closeAll, line } from "../machines_line.ts";

/** The farm's relay: the live one (the farm runs prod only). */
export const FARM_RELAY = relay.DEFAULT_RELAY;

export interface Backend {
  query<T>(name: string, args: Record<string, unknown>): Promise<T>;
  mutation<T>(name: string, args: Record<string, unknown>): Promise<T>;
  /** A live query: `onValue` with each answer until stopped, `onError` once if it ends. */
  watch<T>(name: string, args: Record<string, unknown>, onValue: (value: T) => void, onError: (error: Error) => void): () => void;
}

/** The farm, as whoever is signed in to `home`'s Edit. */
export function farm(home: string, base = FARM_RELAY): Backend {
  return {
    query: <T>(name: string, args: Record<string, unknown>) => call<T>(base, "farm", "query", name, args),
    mutation: <T>(name: string, args: Record<string, unknown>) => call<T>(base, "farm", "mutation", name, args),
    watch: <T>(name: string, args: Record<string, unknown>, onValue: (value: T) => void, onError: (error: Error) => void) => line(base, home).watch<T>("farm", name, args, onValue, onError),
  };
}

/** editSupport's calls on the farm's relay (the run channel `edit on` sends through). */
export function support<T>(_home: string, kind: "query" | "mutation", name: string, args: Record<string, unknown>, base = FARM_RELAY): Promise<T> {
  return call<T>(base, "support", kind, name, args);
}

/** Closes the lines (Edit quitting, tests). */
export function close(): void {
  closeAll();
}
