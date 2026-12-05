// The farm's line to mamagi's Convex (accounts repo, convex/editFarm.ts), as
// the person signed in to this Edit: always prod's deployment, whichever relay
// this Edit uses, since the farm only runs prod (a dev Edit may still send
// prod tasks and read the queue). One connection, made when first needed and
// made again after a sign-out or another person's sign-in. Every call gives up
// after CALL_MS (it may still have arrived: the farm's calls are safe to
// repeat). Tests put in their own `Backend`.
//
// Convex gives a sign-in up when it can't renew it and never asks again (Dec 5: accounts couldn't reach Convex,
// `accounts:refresh` answered 500, and the farm said "Edit sign-in required" until Edit restarted, long after the
// sign-in itself was renewed). So a connection keeps whether Convex holds its sign-in (`Line.signedIn`), and each
// sign-in renewed is given again to one that lost it (`renewed`). One that holds it is left alone: Convex renews it
// itself, and giving it again would sign the connection in again (its live queries run again) every few minutes.

import { ConvexClient } from "convex/browser";
import { makeFunctionReference } from "convex/server";

import * as accounts from "../accounts.ts";
import * as diag from "../diag.ts";

/** mamagi's prod deployment (docs/mamagi.md in the accounts repo). */
export const PROD_CONVEX = "https://unique-shrimp-228.eu-west-1.convex.cloud";
/** How long one call waits for its answer. */
const CALL_MS = 25_000;
/** How long signing the connection in may take. */
const AUTH_MS = 20_000;

export interface Backend {
  query<T>(name: string, args: Record<string, unknown>): Promise<T>;
  mutation<T>(name: string, args: Record<string, unknown>): Promise<T>;
  /** A live query: `onValue` with each answer until stopped, `onError` once if it ends. */
  watch<T>(name: string, args: Record<string, unknown>, onValue: (value: T) => void, onError: (error: Error) => void): () => void;
}

/** A connection, whose it is, and whether Convex holds its sign-in now. */
export interface Line {
  c: Pick<ConvexClient, "setAuth">;
  owner: string;
  signedIn: boolean;
}

export type TokenFetcher = (args: { forceRefreshToken: boolean }) => Promise<string | null | undefined>;

/** Gives `line` the sign-in; `first` once Convex takes it. What Convex says after (renewed, or given up) is kept in `signedIn`. */
export function signIn(line: Line, fetchToken: TokenFetcher, first?: () => void): void {
  line.c.setAuth(fetchToken, (authenticated) => {
    line.signedIn = authenticated;
    if (authenticated) first?.();
  });
}

/** A sign-in renewed: given again to a line whose sign-in Convex gave up. Whether it was. */
export function renewed(line: Line | null, fetchToken: TokenFetcher): boolean {
  if (line === null || line.signedIn) return false;
  signIn(line, fetchToken);
  return true;
}

/** The person's token, renewed first when Convex asks for a fresh one (as remote_support.ts `authTokenFetcher`). */
const tokenFor =
  (home: string): TokenFetcher =>
  async ({ forceRefreshToken }) => {
    if (forceRefreshToken || !accounts.accessToken()) await accounts.renew(home);
    return accounts.accessToken();
  };

let client: (Line & { c: ConvexClient }) | null = null;
let making: Promise<ConvexClient> | null = null;
let observing = false;

function drop(): void {
  const was = client;
  client = null;
  if (was) void was.c.close().catch((error: unknown) => diag.warn("farm", diag.messageOf(error)));
}

async function connection(home: string): Promise<ConvexClient> {
  if (!observing) {
    observing = true;
    accounts.onSessionChange((what) => {
      if (client !== null && accounts.creator()?.sub !== client.owner) drop();
      else if (what !== "signed-out" && renewed(client, tokenFor(home))) diag.info("farm", "Convex had given up the farm's sign-in: given the renewed one");
    });
  }
  const owner = accounts.creator()?.sub;
  if (client !== null && client.owner === owner) return client.c;
  if (client !== null) drop();
  if (making !== null) return making;
  making = (async () => {
    if (!accounts.accessToken()) await accounts.renew(home);
    const who = accounts.creator()?.sub;
    if (!accounts.accessToken() || who === undefined) throw new Error("Sign in to Edit first.");
    const c = new ConvexClient(PROD_CONVEX, { initialAuthTokenReuse: true });
    const line = { c, owner: who, signedIn: false };
    try {
      // Ends when Convex takes the sign-in, or after AUTH_MS.
      await new Promise<void>((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error("The farm's sign-in to Convex timed out.")), AUTH_MS);
        signIn(line, tokenFor(home), () => {
          clearTimeout(timer);
          resolve();
        });
      });
    } catch (error) {
      await c.close();
      throw error;
    }
    client = line;
    return c;
  })();
  try {
    return await making;
  } finally {
    making = null;
  }
}

/** A call's answer, or an error after CALL_MS (Convex's message without its "[CONVEX …]" wrapping). */
async function answer<T>(work: Promise<T>): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([work, new Promise<never>((_, reject) => (timer = setTimeout(() => reject(new Error("Convex didn't answer in time.")), CALL_MS)))]);
  } catch (error) {
    const data = (error as { data?: unknown }).data;
    throw new Error(typeof data === "string" ? data : diag.messageOf(error));
  } finally {
    if (timer) clearTimeout(timer);
  }
}

/** The farm in prod's Convex, as whoever is signed in to `home`'s Edit. */
export function convex(home: string): Backend {
  return {
    query: async <T>(name: string, args: Record<string, unknown>) => answer((await connection(home)).query(makeFunctionReference<"query">(`editFarm:${name}`), args) as Promise<T>),
    mutation: async <T>(name: string, args: Record<string, unknown>) => answer((await connection(home)).mutation(makeFunctionReference<"mutation">(`editFarm:${name}`), args) as Promise<T>),
    watch: <T>(name: string, args: Record<string, unknown>, onValue: (value: T) => void, onError: (error: Error) => void) => {
      let stop: (() => void) | null = null;
      let ended = false;
      void connection(home).then(
        (c) => {
          if (ended) return;
          stop = c.onUpdate(makeFunctionReference<"query">(`editFarm:${name}`), args, (value) => {
            if (!ended) onValue(value as T);
          }, (error) => {
            if (ended) return;
            ended = true;
            stop?.();
            onError(new Error(diag.messageOf(error)));
          });
        },
        (error: unknown) => {
          if (ended) return;
          ended = true;
          onError(new Error(diag.messageOf(error)));
        },
      );
      return () => {
        ended = true;
        stop?.();
      };
    },
  };
}

/** editSupport's calls (the run channel `edit on` sends through), on the same connection. */
export async function support<T>(home: string, kind: "query" | "mutation", name: string, args: Record<string, unknown>): Promise<T> {
  const c = await connection(home);
  return answer((kind === "query" ? c.query(makeFunctionReference<"query">(`editSupport:${name}`), args) : c.mutation(makeFunctionReference<"mutation">(`editSupport:${name}`), args)) as Promise<T>);
}

/** Closes the connection (Edit quitting, tests). */
export function close(): void {
  drop();
}
