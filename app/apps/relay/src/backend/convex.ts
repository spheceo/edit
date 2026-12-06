// The store behind the relay as it is until the switch: mamagi's Convex (accounts repo, convex/). Its HTTP API for
// one call, and its own client (its sync WebSocket) for live reads.
//
// Two ways of being asked, as before this door existed:
// - as the relay itself, with the service token added to the arguments (`args.token`, checked by `edit:`, `cleanup:`,
//   `footage:` and `writer:` functions): the cleanup queue, the sweep, the Drive copy's registration, the project and
//   review checks;
// - as a person, with their own access token as the call's sign-in (`Authorization: Bearer`, Convex's customJwt for
//   aud "edit", accounts' convex/auth.config.ts): the farm's and remote support's functions, which read who's asking
//   from `ctx.auth` (editSupport.ts `person`). The relay has checked the token already (auth.ts); Convex checks it
//   again, so nothing changes in what the store allows. This is what lets every Edit build since this one reach the
//   farm and support through the relay with no change to Convex, while older builds still reach Convex directly.

import { ConvexClient } from "convex/browser";
import { makeFunctionReference } from "convex/server";

import { StoreUnreachable, type Answer, type Area, type Backend, type CleanupRow, type Kind, type Session, type SessionAuth } from "./index";

export interface ConvexEnv {
  /** The Convex deployment (https://….convex.cloud). */
  CONVEX_URL?: string;
  /** Passed as `args.token` to every function the relay calls as itself. */
  CONVEX_SERVICE_TOKEN?: string;
  /** "1" while the database moves to its new home (cloud.ts `convexPaused`): a Drive copy isn't registered. */
  CONVEX_PAUSED?: string;
}

/**
 * Convex's answer as the relay passes it on or logs it, without the relay's own token. Convex refuses an argument a
 * function doesn't take by quoting every argument back ("ArgumentValidationError: Object contains extra field … Object:
 * {…, token: "…"}"), the service token among them (found Dec 6, recording relay-old-clients' fixtures from a real
 * deployment): passed on as it came, anyone signed in could read the token off a refusal.
 */
export function withoutToken(text: string, env: { CONVEX_SERVICE_TOKEN?: string }): string {
  const token = env.CONVEX_SERVICE_TOKEN;
  return token === undefined || token === "" ? text : text.split(token).join("[the relay's token]");
}

/** Each area's Convex module (accounts' convex/editFarm.ts and convex/editSupport.ts). */
const MODULE: Record<Area, string> = { farm: "editFarm", support: "editSupport" };

const isObject = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);
const messageOf = (error: unknown) => (error instanceof Error ? error.message : String(error));

export function convexBackend(env: ConvexEnv): Backend {
  const base = (env.CONVEX_URL ?? "").replace(/\/+$/, "");

  /** One call: Convex's parsed answer, or `StoreUnreachable` when it couldn't be reached or didn't answer in JSON. */
  async function post(kind: string, path: string, args: Record<string, unknown>, token?: string): Promise<{ status: number; parsed: unknown }> {
    let answer: Response;
    try {
      answer = await fetch(`${base}/api/${kind}`, {
        method: "POST",
        headers: { "content-type": "application/json", ...(token === undefined ? {} : { authorization: `Bearer ${token}` }) },
        body: JSON.stringify({ path, args, format: "json" }),
      });
    } catch (error) {
      throw new StoreUnreachable(`Convex: ${messageOf(error)}`);
    }
    const text = await answer.text();
    try {
      return { status: answer.status, parsed: JSON.parse(text) as unknown };
    } catch {
      throw new StoreUnreachable(withoutToken(`Convex: ${text.slice(0, 300) || `HTTP ${answer.status}`}`, env));
    }
  }

  /** A call as the relay itself: its value, or undefined when it failed (what the cron's work wants). */
  async function asRelay(kind: string, path: string, args: Record<string, unknown>): Promise<unknown> {
    if (!env.CONVEX_SERVICE_TOKEN) return undefined;
    try {
      const { parsed } = await post(kind, path, { ...args, token: env.CONVEX_SERVICE_TOKEN });
      return isObject(parsed) && parsed.status === "success" ? (parsed.value ?? null) : undefined;
    } catch {
      return undefined;
    }
  }

  /** A call as the relay itself whose failure is the caller's (the route answers 502). */
  async function needed(path: string, args: Record<string, unknown>, failed: string): Promise<unknown> {
    if (!env.CONVEX_SERVICE_TOKEN) throw new StoreUnreachable("Convex is not configured on the relay yet.");
    const { parsed } = await post("query", path, { ...args, token: env.CONVEX_SERVICE_TOKEN });
    if (!isObject(parsed) || parsed.status !== "success") throw new StoreUnreachable(failed);
    return parsed.value ?? null;
  }

  return {
    async machines(area: Area, kind: Kind, name: string, args: Record<string, unknown>, token: string): Promise<Answer> {
      const { status, parsed } = await post(kind, `${MODULE[area]}:${name}`, args, token);
      if (isObject(parsed) && parsed.status === "success") return { status: "success", value: parsed.value ?? null };
      if (isObject(parsed) && parsed.status === "error") {
        // A ConvexError's own words (its data, e.g. "An admin removed this machine from the farm."), never the
        // "[Request ID …] Uncaught ConvexError:" around them: Edit matches on those words (farm/worker.ts `failed`).
        const data = parsed.errorData;
        return { status: "error", errorMessage: typeof data === "string" ? data : String(parsed.errorMessage ?? "unknown error").trim(), ...(data === undefined ? {} : { errorData: data }) };
      }
      // Refused before the function ran ({code, message}: a sign-in Convex didn't take, a gateway's error).
      if (isObject(parsed) && typeof parsed.code === "string") return { status: "error", errorMessage: `${parsed.code}: ${String(parsed.message ?? "")}`.trim() };
      throw new StoreUnreachable(`Convex answered ${status} with no answer`);
    },

    session(auth: SessionAuth): Session {
      return new ConvexSession(base, auth);
    },

    async project(projectId: string): Promise<Record<string, unknown> | null> {
      const value = await needed("edit:getProject", { projectId }, "Convex couldn't say whose project that is.");
      return isObject(value) ? value : null;
    },

    async review(projectId: string): Promise<unknown> {
      return needed("reviews:get", { app: "edit", sourceId: projectId }, "Convex couldn't say whether that review is still there.");
    },

    async projects(): Promise<unknown[] | null> {
      const value = await asRelay("query", "edit:listProjects", {});
      return Array.isArray(value) ? value : null;
    },

    async cleanupsDue(limit: number, prefix: string): Promise<CleanupRow[] | null> {
      const value = await asRelay("query", "cleanup:due", { limit, prefix });
      return Array.isArray(value) ? (value as CleanupRow[]) : null;
    },

    async settleCleanup(id: string, error: string | null): Promise<void> {
      await asRelay("mutation", "cleanup:settle", { id, error });
    },

    async scripts(): Promise<unknown[] | null> {
      const value = await asRelay("query", "writer:listScripts", {});
      return Array.isArray(value) ? value : null;
    },

    async sweepFootage(writerShared: { scriptId: string; text: string }[]): Promise<unknown> {
      return asRelay("action", "footage:sweep", { writerShared });
    },

    async sweepUploads(): Promise<null> {
      // Convex's own daily cron does it (accounts' convex/crons.ts).
      return null;
    },

    async registerDriveCopy(media: { source: string; name: string; originalKey: string; size: number }): Promise<void> {
      // While the database moves, a copy isn't registered (Edit registers footage again when it's next used).
      if (!env.CONVEX_SERVICE_TOKEN || env.CONVEX_PAUSED === "1") return;
      const { status, parsed } = await post("mutation", "edit:putMedia", { ...media, originalReady: true, token: env.CONVEX_SERVICE_TOKEN });
      if (!isObject(parsed) || parsed.status !== "success") throw new Error(withoutToken(`Convex: ${isObject(parsed) && typeof parsed.errorMessage === "string" ? parsed.errorMessage : status}`, env));
    },
  };
}

/**
 * One Edit's live reads on Convex's own client: one sync WebSocket from the relay's `Machines` object to Convex per
 * Edit connection, signed in with that Edit's token. Convex re-runs a query when what it read changes and pushes the
 * new answer, as it did to the Mac itself before. Convex asks for a token itself before the one it holds runs out
 * (`auth.fresh`: a newer one the Edit sent, or the Edit is asked over its socket).
 *
 * `initialAuthTokenReuse`: without it Convex's client asks for a fresh token as soon as it's signed in with the one
 * held, and signing in again on each token the Edit sends made that a loop (Dec 6, the dev relay: a fresh token asked
 * for every ~300 ms, each one a renewal at the accounts site, until it answered 429). So a renewed token is only
 * given again when Convex gave the sign-in up (Dec 5: it never asks again after that); one Convex holds is left alone,
 * and Convex takes the newer token from `auth` when it next asks.
 */
export class ConvexSession implements Session {
  private client: ConvexClient | null = null;
  private authed = false;
  private gaveUp = false;
  private watching = 0;

  constructor(
    private readonly base: string,
    private readonly auth: SessionAuth,
    /** Convex's client (tests stand one in). */
    private readonly make: (base: string, options: ConstructorParameters<typeof ConvexClient>[1]) => ConvexClient = (url, options) => new ConvexClient(url, options),
  ) {}

  private signIn(client: ConvexClient): void {
    this.gaveUp = false;
    client.setAuth(
      async ({ forceRefreshToken }) => (forceRefreshToken ? await this.auth.fresh() : this.auth.token()),
      (authenticated) => {
        this.authed = authenticated;
        this.gaveUp = !authenticated;
      },
    );
  }

  private connected(): ConvexClient {
    if (this.client === null) {
      this.client = this.make(this.base, { unsavedChangesWarning: false, initialAuthTokenReuse: true });
      this.signIn(this.client);
    }
    return this.client;
  }

  watch(area: Area, name: string, args: Record<string, unknown>, onValue: (value: unknown) => void, onError: (message: string) => void): () => void {
    const client = this.connected();
    let ended = false;
    this.watching++;
    const end = () => {
      if (ended) return;
      ended = true;
      this.watching--;
      stop();
    };
    const stop = client.onUpdate(
      makeFunctionReference<"query">(`${MODULE[area]}:${name}`),
      args,
      (value) => {
        if (!ended) onValue(value ?? null);
      },
      (error) => {
        if (ended) return;
        end();
        // Convex keeps a query's error as its answer and never asks again: the watch has ended (Edit makes it again).
        const data = (error as { data?: unknown }).data;
        onError(typeof data === "string" ? data : messageOf(error));
      },
    );
    return end;
  }

  healthy(): boolean {
    if (this.watching === 0 || this.client === null) return true;
    return this.authed && this.client.connectionState().isWebSocketConnected;
  }

  renewed(_token: string): void {
    // Only a sign-in Convex gave up is given again (the fetcher reads the token held, which the connection has just
    // replaced); one it holds takes the newer token when it next asks.
    if (this.client !== null && this.gaveUp) this.signIn(this.client);
  }

  close(): void {
    const client = this.client;
    this.client = null;
    this.watching = 0;
    if (client !== null) void client.close().catch(() => {});
  }
}
