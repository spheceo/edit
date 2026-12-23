import { admin, person, Refusal, validId, type MachinePort, type MachinesCtx } from "./kit";
import { v } from "./values";

/**
 * Edit's remote support in the Machines object (D1_REWRITE.md, step 3, `Machines`): every function of accounts'
 * convex/editSupport.ts, line for line, on the object's SQLite (docs.ts). Updates, diagnostics, resume and run: what
 * an admin asks of a Mac, which the Mac claims and finishes. A claim and a finish are each one transaction, so a
 * command is claimed once, and one failed while still pending can't then be claimed.
 *
 * Only builds before nightly-141 still ask here, and they know nothing of "Let admins access my computers" (the
 * server's support.ts), so since Dec 23 nobody asks anything of a computer that isn't their own through this queue, and
 * a command another person left in it is never handed out or claimed. An admin reaches a computer at its own door.
 */

const DEVICES = "editSupportDevices";
const COMMANDS = "editSupportCommands";

const device = (ctx: MachinesCtx, deviceId: string) => ctx.db.unique(DEVICES, "by_device", [deviceId]);
const command = (ctx: MachinesCtx, commandId: string) => ctx.db.unique(COMMANDS, "by_command", [commandId]);
const pendingOf = (ctx: MachinesCtx, deviceId: string, now: number, take: number, where?: Record<string, string>) =>
  ctx.db.index(COMMANDS, "by_device_state_expiry", { eq: [deviceId, "pending"], range: { gt: now }, take, ...(where === undefined ? {} : { where }) });
const claimedOf = (ctx: MachinesCtx, deviceId: string, take: number, where?: Record<string, string>) =>
  ctx.db.index(COMMANDS, "by_device_state_expiry", { eq: [deviceId, "claimed"], take, ...(where === undefined ? {} : { where }) });

/** The computer, for its owner alone. */
const own = (ctx: MachinesCtx, deviceId: string, subject: string) => {
  const target = device(ctx, deviceId);
  if (target !== null && target.owner !== subject) throw new Refusal("Only its owner can ask this of a computer here. Update Edit: an admin reaches one directly, when its owner allows it.");
  if (!target?.enabled) throw new Refusal("Device has not enabled support.");
  return target;
};

const register: MachinePort = {
  kind: "mutation",
  args: { deviceId: v.string(), label: v.string(), build: v.string(), enabled: v.boolean(), onlyIfNew: v.optional(v.boolean()) },
  run(ctx, caller, args) {
    const who = person(caller);
    const a = args as { deviceId: string; label: string; build: string; enabled: boolean; onlyIfNew?: boolean };
    validId(a.deviceId);
    if (!a.label.trim() || a.label.length > 120 || a.build.length > 120) throw new Refusal("Invalid device details.");
    const old = device(ctx, a.deviceId);
    // Kicked (editFarm:machine): it never turns itself back on.
    if (old?.kicked) throw new Refusal("An admin removed this device.");
    if (old && old.owner !== who.subject) throw new Refusal("Device belongs to another account.");
    // A first-start registration can lose its acknowledgement. Retrying it
    // must never reverse a disable/revocation that arrived in the meantime.
    if (old && a.onlyIfNew) return { enabled: old.enabled };
    const data = { owner: who.subject, label: a.label, build: a.build, enabled: a.enabled, updatedAt: ctx.now() };
    if (old) ctx.db.patch(DEVICES, old._id, data);
    else ctx.db.insert(DEVICES, { deviceId: a.deviceId, ...data });
    if (!a.enabled) {
      const queued = pendingOf(ctx, a.deviceId, ctx.now(), 50);
      for (const item of queued) ctx.db.patch(COMMANDS, item._id, { state: "failed", detail: "The owner disabled remote support." });
    }
    return { enabled: a.enabled };
  },
};

const devices: MachinePort = {
  kind: "query",
  args: {},
  run(ctx, caller) {
    const who = admin(caller);
    return ctx.db.all(DEVICES, 500).filter((one) => one.owner === who.subject);
  },
};

/** Startup never changes the owner's support preference. */
const checkIn: MachinePort = {
  kind: "mutation",
  args: { deviceId: v.string(), label: v.string(), build: v.string() },
  run(ctx, caller, args) {
    const who = person(caller);
    const a = args as { deviceId: string; label: string; build: string };
    const target = device(ctx, a.deviceId);
    if (!target || target.owner !== who.subject) throw new Refusal("Device unavailable.");
    ctx.db.patch(DEVICES, target._id, { label: a.label.slice(0, 120), build: a.build.slice(0, 120), updatedAt: ctx.now() });
    return { enabled: target.enabled };
  },
};

/** A previous process may have lost its claim acknowledgement before journaling it. */
const claimed: MachinePort = {
  kind: "query",
  args: { deviceId: v.string() },
  run(ctx, caller, args) {
    const who = person(caller);
    const target = device(ctx, args.deviceId as string);
    if (!target || target.owner !== who.subject) throw new Refusal("Device unavailable.");
    return claimedOf(ctx, args.deviceId as string, 50);
  },
};

const kind = v.union(v.literal("update"), v.literal("diagnostics"), v.literal("resume"), v.literal("run"));
/** A run's request: at most this long (its answer goes to R2, not here). */
const PAYLOAD_MAX = 64_000;

const pending: MachinePort = {
  // What the device carries out. Builds from before diagnostics and resume
  // send none and treat every command as an update: they only get updates.
  kind: "query",
  args: { deviceId: v.string(), kinds: v.optional(v.array(kind)) },
  run(ctx, caller, args) {
    const who = person(caller);
    const a = args as { deviceId: string; kinds?: string[] };
    const target = device(ctx, a.deviceId);
    if (!target || !target.enabled || target.owner !== who.subject) return [];
    const kinds = a.kinds ?? ["update"];
    const items = pendingOf(ctx, a.deviceId, ctx.now(), 50);
    return items.filter((item) => item.operator === who.subject && kinds.includes(item.kind as string));
  },
};

const requestUpdate: MachinePort = {
  kind: "mutation",
  args: { deviceId: v.string(), commandId: v.string() },
  run(ctx, caller, args) {
    const who = admin(caller);
    const a = args as { deviceId: string; commandId: string };
    validId(a.commandId);
    const target = own(ctx, a.deviceId, who.subject);
    if (command(ctx, a.commandId)) throw new Refusal("Command already exists.");
    if (pendingOf(ctx, a.deviceId, ctx.now(), 1, { kind: "update" })[0]) throw new Refusal("This device already has a pending update.");
    if (claimedOf(ctx, a.deviceId, 1, { kind: "update" })[0]) throw new Refusal("This device already has an update in progress.");
    const now = ctx.now();
    ctx.db.insert(COMMANDS, { ...a, owner: target.owner, operator: who.subject, kind: "update", state: "pending", createdAt: now, expiresAt: now + 3600000 });
    return null;
  },
};

/** Diagnostics or a resume, for the next ten minutes (the device must be on). */
const requestAction: MachinePort = {
  kind: "mutation",
  args: { deviceId: v.string(), commandId: v.string(), kind: v.union(v.literal("diagnostics"), v.literal("resume")), projectId: v.optional(v.string()) },
  run(ctx, caller, args) {
    const who = admin(caller);
    const a = args as { deviceId: string; commandId: string; kind: string; projectId?: string };
    validId(a.commandId);
    if (a.kind === "resume") {
      if (!a.projectId) throw new Refusal("Name the project to resume.");
      validId(a.projectId);
    }
    const target = own(ctx, a.deviceId, who.subject);
    if (command(ctx, a.commandId)) throw new Refusal("Command already exists.");
    const now = ctx.now();
    ctx.db.insert(COMMANDS, {
      commandId: a.commandId,
      deviceId: a.deviceId,
      owner: target.owner,
      operator: who.subject,
      kind: a.kind,
      ...(a.projectId ? { projectId: a.projectId } : {}),
      state: "pending",
      createdAt: now,
      expiresAt: now + 600000,
    });
    return null;
  },
};

/** Anything an admin asks of a Mac (Edit's remote_control.ts): waits `minutes` (10 by default, at most 60) for it to be on. */
const requestRun: MachinePort = {
  kind: "mutation",
  args: { deviceId: v.string(), commandId: v.string(), payload: v.string(), minutes: v.optional(v.number()) },
  run(ctx, caller, args) {
    const who = admin(caller);
    const a = args as { deviceId: string; commandId: string; payload: string; minutes?: number };
    validId(a.commandId);
    if (a.payload.length === 0 || a.payload.length > PAYLOAD_MAX) throw new Refusal(`A request is 1 to ${PAYLOAD_MAX} characters.`);
    const target = own(ctx, a.deviceId, who.subject);
    if (command(ctx, a.commandId)) throw new Refusal("Command already exists.");
    const minutes = Math.min(60, Math.max(1, Math.round(a.minutes ?? 10)));
    const now = ctx.now();
    const name = typeof who.name === "string" ? who.name.slice(0, 120) : "";
    ctx.db.insert(COMMANDS, {
      commandId: a.commandId,
      deviceId: a.deviceId,
      owner: target.owner,
      operator: who.subject,
      ...(name ? { operatorName: name } : {}),
      kind: "run",
      payload: a.payload,
      state: "pending",
      createdAt: now,
      expiresAt: now + minutes * 60_000,
    });
    return null;
  },
};

const claim: MachinePort = {
  kind: "mutation",
  args: { deviceId: v.string(), commandId: v.string() },
  run(ctx, caller, args) {
    const who = person(caller);
    const a = args as { deviceId: string; commandId: string };
    const target = device(ctx, a.deviceId);
    const item = command(ctx, a.commandId);
    if (!target?.enabled || target.owner !== who.subject || !item || item.deviceId !== a.deviceId || item.owner !== who.subject || item.operator !== who.subject || item.state !== "pending" || (item.expiresAt as number) <= ctx.now()) return false;
    ctx.db.patch(COMMANDS, item._id, { state: "claimed" });
    return true;
  },
};

const finish: MachinePort = {
  kind: "mutation",
  args: { deviceId: v.string(), commandId: v.string(), state: v.union(v.literal("complete"), v.literal("failed")), detail: v.string(), build: v.string() },
  run(ctx, caller, args) {
    const who = person(caller);
    const a = args as { deviceId: string; commandId: string; state: string; detail: string; build: string };
    const target = device(ctx, a.deviceId);
    const item = command(ctx, a.commandId);
    if (!target || target.owner !== who.subject || !item || item.owner !== who.subject || item.deviceId !== a.deviceId) throw new Refusal("Command unavailable.");
    if (item.state === a.state) return null;
    // A timed-out claim may still be pending. Failing it transactionally makes
    // any delayed claim harmless; completion always requires an actual claim.
    if (item.state !== "claimed" && !(item.state === "pending" && a.state === "failed")) throw new Refusal("Command unavailable.");
    ctx.db.patch(COMMANDS, item._id, { state: a.state, detail: a.detail.slice(0, 500) });
    ctx.db.patch(DEVICES, target._id, { build: a.build.slice(0, 120), updatedAt: ctx.now() });
    return null;
  },
};

const history: MachinePort = {
  kind: "query",
  args: { deviceId: v.string() },
  run(ctx, caller, args) {
    const who = person(caller);
    const target = device(ctx, args.deviceId as string);
    if (!target || target.owner !== who.subject) throw new Refusal("Device unavailable.");
    return ctx.db.index(COMMANDS, "by_device", { eq: [args.deviceId], order: "desc", take: 50 });
  },
};

export const SUPPORT: Record<string, MachinePort> = { register, devices, checkIn, claimed, pending, requestUpdate, requestAction, requestRun, claim, finish, history };
