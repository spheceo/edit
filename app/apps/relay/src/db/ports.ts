import { uploadUrlPort } from "./bodies";
import type { D1 } from "./d1";
import { convexOrder } from "./docs";
import { report } from "./logged";
import { MACHINE_FUNCTIONS } from "./machines/store";
import { ArgsError, livePortCtx, PortError, type Port, type PortCtx } from "./port-kit";
import { noticesOf, recording } from "./topics";
import { accountsPorts } from "./ports/accounts";
import { channelInternalPorts, channelPorts } from "./ports/channels";
import { groupPorts } from "./ports/groups";
import { ideaPorts } from "./ports/ideas";
import { libraryInternalPorts, libraryPorts } from "./ports/library";
import { cleanupPorts } from "./ports/cleanup";
import { footagePorts } from "./ports/footage";
import { scriptArchivePorts } from "./ports/script-archive";
import { laterPorts } from "./ports/later";
import { mediaPorts } from "./ports/media";
import { notePorts } from "./ports/notes";
import { projectPorts } from "./ports/projects";
import { projectsPagePorts } from "./ports/projects-page";
import { reviewPagePorts } from "./ports/review-page";
import { reviewsPorts } from "./ports/reviews";
import { markActivity } from "./ports/activity";
import { seenPorts } from "./ports/seen";
import { scriptPorts } from "./ports/scripts";

/**
 * The Convex functions as D1 runs them (D1_REWRITE.md, "Each write's real
 * contract"): one port per function, by its Convex name, taking the same
 * arguments (`caller` included, as the relay adds it) and answering the same
 * value or the same typed refusal (port-kit.ts). Step 3 of the plan fills
 * this area by area, each port proved against Convex by the scenarios
 * (scripts/d1/scenarios/; ports/seen.ts is the example).
 *
 * Only reached while the backend state (backend.ts) is "d1", which it can't
 * be until every function the relay forwards has a port (`missingPorts`).
 * Every refusal and failure is logged as Convex's `logged` wrapper logged it
 * (logged.ts).
 */

/** The ported functions, by Convex name. */
/** The ports by name; a name two areas both port is a mistake caught as the relay starts, not one silently shadowing the other. */
function portsOf(list: [string, Port][]): Map<string, Port> {
  const ports = new Map<string, Port>();
  for (const [name, port] of list) {
    if (ports.has(name)) throw new Error(`Two ports for ${name}.`);
    ports.set(name, port);
  }
  return ports;
}

export const PORTS = portsOf([
  ...seenPorts,
  ["edit:markActivity", markActivity],
  uploadUrlPort,
  // The library, channels and groups (convex/edit.ts, channels.ts, groups.ts).
  ...libraryPorts,
  ...channelPorts,
  ...groupPorts,
  // Later, notes, footage, its cleanup and sweep, Repack's projects page (convex/edit.ts, cleanup.ts, footage.ts, footageSweep.ts, projectsPage.ts).
  ...laterPorts,
  ...notePorts,
  ...mediaPorts,
  ...cleanupPorts,
  ...footagePorts,
  ...scriptArchivePorts,
  ...projectsPagePorts,
  // Reviews and the review site's page (convex/reviews.ts, reviewPage.ts).
  ...reviewsPorts,
  ...reviewPagePorts,
  // Projects, locks, bodies and their sweep (convex/edit.ts).
  ...projectPorts,
  // Ideas, thumbnails and scripts (convex/ideas.ts, thumbnails.ts, and the scripts' functions).
  ...ideaPorts,
  ...scriptPorts,
  // Accounts (convex/accounts.ts), the accounts Worker's store.
  ...accountsPorts,
]);

/**
 * Convex's internal functions, ported: what `npx convex run` ran (the library reset, a skill set where Edit is made,
 * a channel's key moved). Never reachable from Edit (not in `PORTS`): an admin runs them on D1 through
 * `/v1/admin/run` (index.ts), as `answerOf(path, "mutation", ctx, args, { internal: true })`.
 */
export const INTERNAL_PORTS = portsOf([...libraryInternalPorts, ...channelInternalPorts]);

/**
 * Functions the relay still lets an older build call that Convex no longer has: Convex answers that it can't find
 * them, and so does D1 (`answerOf`), so there's nothing to port. `reviews:fixProgress` went with the "Ready for
 * changes" flow (Dec 3); the relay keeps it callable for nightly-110 (cloud.ts REVIEW_CALLS).
 */
export const GONE = new Set(["reviews:fixProgress"]);

/** The relay's forwarded functions that have no port yet: while any is left, the backend can't be D1. The farm's and remote support's are the Machines object's (machines/store.ts). */
export function missingPorts(callable: Iterable<string>): string[] {
  const machines = new Set(MACHINE_FUNCTIONS);
  return [...callable].filter((path) => !PORTS.has(path) && !GONE.has(path) && !machines.has(path)).sort();
}

/**
 * A port's answer as Convex's HTTP API gives one, which the relay passes on:
 * `{status: "success", value}`, or `{status: "error", errorMessage,
 * errorData}` (a refusal's data; none for bad arguments). An internal
 * function only with `internal` (the relay's own jobs, the scenarios), as
 * Convex's HTTP API never reached one.
 */
export async function answerOf(path: string, kind: string, ctx: PortCtx, args: Record<string, unknown>, options: { internal?: boolean } = {}): Promise<Record<string, unknown>> {
  const port = PORTS.get(path) ?? (options.internal === true ? INTERNAL_PORTS.get(path) : undefined);
  if (port === undefined || port.kind !== kind || (port.internal === true && options.internal !== true)) return { status: "error", errorMessage: `Could not find public function for '${path}'.` };
  // A write's tables are noted as they commit, and their topics named for the team's feed (topics.ts), even when the
  // port refuses after a batch went in.
  const written = new Set<string>();
  const run = port.kind === "query" ? ctx : { ...ctx, db: recording(ctx.db, written), notices: (ctx.notices ??= new Set()) };
  try {
    // Arguments and answers cross as Convex's do: every object's fields in order of name (docs.ts `convexOrder`).
    return { status: "success", value: convexOrder((await port.run(run, convexOrder(args))) ?? null) };
  } catch (error) {
    report(path, error, args);
    if (error instanceof PortError) return { status: "error", errorMessage: `Uncaught ConvexError: ${typeof error.data === "string" ? error.data : JSON.stringify(error.data)}`, errorData: error.data };
    if (error instanceof ArgsError) return { status: "error", errorMessage: `ArgumentValidationError: ${error.message}` };
    throw error;
  } finally {
    if (written.size > 0) for (const notice of noticesOf(written, whoOf(args))) ctx.notices!.add(notice);
  }
}

/** Who the relay says is calling (its verified `caller`); undefined for the relay itself and the review site. */
function whoOf(args: Record<string, unknown>): string | undefined {
  const caller = args.caller;
  return typeof caller === "object" && caller !== null && typeof (caller as { sub?: unknown }).sub === "string" ? (caller as { sub: string }).sub : undefined;
}

/**
 * A port's answer as the relay's routes pass it on: 200 with Convex's shape,
 * or 502 when D1 itself failed (it couldn't be reached, or a row kept
 * changing under a write), as the routes answer when Convex couldn't be
 * reached, so Edit keeps its work and asks again instead of reading an error
 * page.
 */
export async function portResponse(path: string, kind: string, ctx: PortCtx, args: Record<string, unknown>): Promise<Response> {
  try {
    return Response.json(await answerOf(path, kind, ctx, args));
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    console.error(`${path} on D1: ${message}`);
    return Response.json({ error: `D1: ${message}` }, { status: 502 });
  }
}

/** A port's context live (port-kit.ts), for the routes that import it from here. */
export { livePortCtx };

/**
 * One port's value as the relay itself asks it (no caller: what it reads to
 * judge a call, ideas.ts and script_cloud.ts): undefined when it refused,
 * isn't there or failed, as a Convex call that didn't answer.
 */
export async function portValue(db: D1, kind: string, path: string, args: Record<string, unknown>): Promise<unknown> {
  try {
    const answer = await answerOf(path, kind, livePortCtx(db, ""), args);
    return answer.status === "success" ? (answer.value ?? null) : undefined;
  } catch (error) {
    console.error(`${path} on D1: ${error instanceof Error ? error.message : String(error)}`);
    return undefined;
  }
}
