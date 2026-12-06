import * as access from "../../../../apps/relay/src/db/access";
import { callerOf, type Port } from "../../../../apps/relay/src/db/port-kit";
import { channelGrant, emailKey, grantAdder, heldChannelGrants, kickMachine, letMachineBack, MACHINE_ON_MS, OPEN_APPS, STARTING_CATALOG, userCodeKey } from "../../../../apps/relay/src/db/ports/accounts";
import { mutation, query } from "../../../../apps/relay/src/db/guarded";
import { probe } from "./access-probe";

/** The D1 side of convex-probe.ts: the same functions, as ports over the relay's access.ts and accounts' helpers. */

const s = (args: Record<string, unknown>, name: string) => String(args[name]);

export const D1_PROBE: [string, Port][] = [
  ["probe:check", { kind: "query", run: (ctx, args) => query(ctx, (tx) => probe(access as never, tx, callerOf({ caller: args.who })!)) }],
  ["probe:grant", { kind: "mutation", run: (ctx, args) => mutation(ctx, async (tx) => (await grantAdder(tx, s(args, "sub"), s(args, "key"), s(args, "title"))) ?? null) }],
  ["probe:held", { kind: "query", run: (ctx, args) => query(ctx, (tx) => heldChannelGrants(tx, s(args, "sub"))) }],
  ["probe:kick", { kind: "mutation", run: (ctx, args) => mutation(ctx, (tx) => kickMachine(tx, s(args, "app"), s(args, "machine"), s(args, "by"))) }],
  ["probe:letBack", { kind: "mutation", run: (ctx, args) => mutation(ctx, async (tx) => (await letMachineBack(tx, s(args, "app"), s(args, "machine"))) ?? null) }],
  ["probe:pure", { kind: "query", run: async (_ctx, args) => ({ emailKey: emailKey(s(args, "email")), userCodeKey: userCodeKey(s(args, "code")), channelGrant: channelGrant(s(args, "feature")), open: [...OPEN_APPS], catalog: STARTING_CATALOG, on: MACHINE_ON_MS }) }],
];

export const CONVEX_PROBE = { probe: new URL("./convex-probe.ts", import.meta.url).pathname };
