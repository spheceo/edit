import type { Docs } from "./docs";
import type { Validator } from "../validate";

/**
 * What the Machines object's ports are made of (D1_REWRITE.md, step 3, `Machines`): accounts' convex/editFarm.ts and
 * convex/editSupport.ts, each function by its Convex name, run in the object's SQLite (docs.ts) as one synchronous
 * transaction (store.ts), with the same arguments, answers and refusals.
 *
 * Who's asking is the person whose Edit token the relay verified (auth.ts `caller`), as Convex read it from
 * `ctx.auth` (editSupport.ts `person`): their id (`subject`), whether they're an admin, their permissions and name.
 * A refusal is Convex's `ConvexError` with a sentence as its data (`Refusal`): Edit matches on those words
 * (farm/worker.ts), so they're kept word for word.
 */

export type Who = { subject: string; admin: boolean; perms: string[]; name?: string };

/** Convex's `ConvexError(message)`: its data is the sentence. */
export class Refusal extends Error {
  constructor(readonly data: string) {
    super(data);
  }
}

export type MachinesCtx = { db: Docs; now(): number };

/**
 * A kick or an unkick's denial record (accountKicked in D1, which the accounts Worker and the relay read), written
 * between the port's two halves: the checks before it, `complete` after it, each its own transaction (store.ts).
 */
export type Denial = { action: "kick" | "unkick"; machineId: string; by: string; at: number };
export class Deferred {
  constructor(
    readonly denial: Denial,
    readonly complete: (ctx: MachinesCtx) => unknown,
  ) {}
}

export type MachinePort = {
  kind: "query" | "mutation" | "internal";
  args: Record<string, Validator>;
  run(ctx: MachinesCtx, who: Who | null, args: Record<string, unknown>): unknown;
};

// ---------------------------------------------------------------- editSupport.ts's checks, shared with the farm

/** The Edit sign-in asking (any person with Edit), as `person` in editSupport.ts. */
export function person(who: Who | null): Who {
  if (who === null) throw new Refusal("Edit sign-in required.");
  if (who.admin !== true && (!Array.isArray(who.perms) || !who.perms.includes("use"))) throw new Refusal("Edit access required.");
  return who;
}

export function admin(who: Who | null): Who {
  const identity = person(who);
  if (identity.admin !== true) throw new Refusal("Admin access required.");
  return identity;
}

export function validId(id: string): void {
  if (!/^[a-zA-Z0-9_-]{1,120}$/u.test(id)) throw new Refusal("Invalid id.");
}
