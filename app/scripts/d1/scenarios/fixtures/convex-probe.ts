import { join } from "node:path";

import { needAccounts } from "../../paths";
import { probe } from "./access-probe";

/**
 * The Convex side of the probe scenarios (accounts-access, accounts-helpers):
 * accounts' own access.ts and the helpers accounts.ts gives other modules,
 * each called from a function of this module (`probe:<name>`), which the
 * runner adds to accounts' modules in convex-test. d1-probe.ts is its twin.
 */

const convexDir = join(needAccounts(), "convex");
const server = (await import(join(convexDir, "_generated/server.js"))) as { mutation: (definition: unknown) => unknown; query: (definition: unknown) => unknown };
const { v } = (await import(import.meta.resolve("convex/values", `file://${convexDir}/`))) as { v: Record<string, (...args: unknown[]) => unknown> };
const accounts = (await import(join(convexDir, "accounts.ts"))) as Record<string, (...args: any[]) => any>;
const access = (await import(join(convexDir, "access.ts"))) as Record<string, (...args: any[]) => any>;

/** The runner gives every Convex call the service token. */
const token = v.optional(v.string());
const caller = v.object({ sub: v.string(), admin: v.boolean(), perms: v.array(v.string()) });

export const check = server.query({ args: { token, who: caller }, handler: (ctx: unknown, args: { who: { sub: string; admin: boolean; perms: string[] } }) => probe(access, ctx, args.who) });
export const grant = server.mutation({ args: { token, sub: v.string(), key: v.string(), title: v.string() }, handler: async (ctx: unknown, a: Record<string, string>) => (await accounts.grantAdder(ctx, a.sub, a.key, a.title)) ?? null });
export const held = server.query({ args: { token, sub: v.string() }, handler: (ctx: unknown, a: Record<string, string>) => accounts.heldChannelGrants(ctx, a.sub) });
export const kick = server.mutation({ args: { token, app: v.string(), machine: v.string(), by: v.string() }, handler: (ctx: unknown, a: Record<string, string>) => accounts.kickMachine(ctx, a.app, a.machine, a.by) });
export const letBack = server.mutation({ args: { token, app: v.string(), machine: v.string() }, handler: async (ctx: unknown, a: Record<string, string>) => (await accounts.letMachineBack(ctx, a.app, a.machine)) ?? null });
export const pure = server.query({
  args: { token, email: v.string(), code: v.string(), feature: v.string() },
  handler: (_ctx: unknown, a: Record<string, string>) => ({ emailKey: accounts.emailKey(a.email), userCodeKey: accounts.userCodeKey(a.code), channelGrant: accounts.channelGrant(a.feature), open: [...(accounts.OPEN_APPS as unknown as Set<string>)], catalog: accounts.STARTING_CATALOG, on: accounts.MACHINE_ON_MS }),
});
