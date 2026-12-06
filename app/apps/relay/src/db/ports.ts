import { uploadUrlPort } from "./bodies";
import { ArgsError, PortError, type Port, type PortCtx } from "./port-kit";
import { channelInternalPorts, channelPorts } from "./ports/channels";
import { groupPorts } from "./ports/groups";
import { libraryInternalPorts, libraryPorts } from "./ports/library";
import { seenPorts } from "./ports/seen";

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
 */

/** The ported functions, by Convex name. */
export const PORTS = new Map<string, Port>([...seenPorts, uploadUrlPort, ...libraryPorts, ...channelPorts, ...groupPorts]);

/**
 * Convex's internal functions, ported: what `npx convex run` ran (the library reset, a skill set where Edit is made,
 * a channel's key moved). Never reachable from Edit (not in `PORTS`): an admin runs them on D1 through
 * `/v1/admin/run` (index.ts), as `answerOf(path, "mutation", ctx, args, INTERNAL_PORTS)`.
 */
export const INTERNAL_PORTS = new Map<string, Port>([...libraryInternalPorts, ...channelInternalPorts]);

/** The relay's forwarded functions that have no port yet: while any is left, the backend can't be D1. */
export function missingPorts(callable: Iterable<string>): string[] {
  return [...callable].filter((path) => !PORTS.has(path)).sort();
}

/**
 * A port's answer as Convex's HTTP API gives one, which the relay passes on:
 * `{status: "success", value}`, or `{status: "error", errorMessage,
 * errorData}` (a refusal's data; none for bad arguments).
 */
export async function answerOf(path: string, kind: string, ctx: PortCtx, args: Record<string, unknown>, ports: Map<string, Port> = PORTS): Promise<Record<string, unknown>> {
  const port = ports.get(path);
  if (port === undefined || port.kind !== kind) return { status: "error", errorMessage: `Could not find public function for '${path}'.` };
  try {
    return { status: "success", value: (await port.run(ctx, args)) ?? null };
  } catch (error) {
    if (error instanceof PortError) return { status: "error", errorMessage: `Uncaught ConvexError: ${JSON.stringify(error.data)}`, errorData: error.data };
    if (error instanceof ArgsError) return { status: "error", errorMessage: `ArgumentValidationError: ${error.message}` };
    throw error;
  }
}
