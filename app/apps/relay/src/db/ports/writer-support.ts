import { AGAIN, changed, checkArgs, docsOf, newRowId, PortError, retried, uniqueBy, v, type Port, type PortCtx } from "../port-kit";
import { afterChange } from "../d1";
import { insertUnlessOf, patchOf } from "../rows";

/**
 * Writer's remote support on D1 (accounts' convex/writerSupport.ts, D1_REWRITE.md
 * step 3): each signed-in Writer Mac (`register`), and an admin's diagnostics
 * or resume for it (`requestAction`), which the Mac picks up (`pending`,
 * `claim`), reports (`finish`) or fails after a restart (`claimed`); `devices`
 * and `history` for the operator. Called by Writer's own relay (writer-relay),
 * which names who's asking as `actor` ({sub, admin}, from their verified
 * sign-in); Edit's relay never calls these. Its tables are D1's, not the
 * `Machines` object's (that one is Edit's farm and support).
 *
 * Refusals are Convex's bare `ConvexError("…")` strings, word for word
 * (port-kit.ts `PortError` with a string). Queries answer whole documents, as
 * Convex's `ctx.db` gives them (`_id`, `_creationTime` included).
 *
 * - A command is created only while none has its id (`NOT EXISTS`), so a
 *   repeat is "Command already exists." however close together;
 * - a claim moves only a pending command (`WHERE state = 'pending'`), so two
 *   claims of one command give one `true`;
 * - a finish moves the command from the state it read and then stamps the
 *   device's build, guarded on the first (`changes()`), so the device is
 *   stamped only by the finish that landed. A guard that matches nothing
 *   reads again (`retried`), as Convex re-runs a mutation.
 */

const DEVICE_LIMIT = 500;
const COMMAND_LIMIT = 50;
const COMMAND_MS = 600_000;

const ACTOR = v.object({ sub: v.string, admin: v.boolean });
const KIND = v.literal("diagnostics", "resume");
type Actor = { sub: string; admin: boolean };

const refused = (message: string) => new PortError<string>(message);

function person(who: Actor): Actor {
  if (!who.sub) throw refused("Writer sign-in required.");
  return who;
}
function admin(who: Actor): Actor {
  if (!person(who).admin) throw refused("Admin access required.");
  return who;
}
function validId(id: string): void {
  if (!/^[a-zA-Z0-9_-]{1,120}$/u.test(id)) throw refused("Invalid id.");
}

const deviceOf = (ctx: PortCtx, deviceId: unknown) => uniqueBy(ctx, "writerSupportDevices", "deviceId", deviceId);
const commandOf = (ctx: PortCtx, commandId: unknown) => uniqueBy(ctx, "writerSupportCommands", "commandId", commandId);

/** At every start and sign-in: this Mac, its name and build, for whoever's signed in on it (a Mac someone else signs in on is theirs now). */
const register: Port = {
  kind: "mutation",
  async run(ctx, args) {
    checkArgs(args, { actor: ACTOR, deviceId: v.string, label: v.string, build: v.string });
    const who = person(args.actor as Actor);
    const deviceId = args.deviceId as string;
    validId(deviceId);
    const label = args.label as string;
    const build = args.build as string;
    if (!label.trim() || label.length > 120 || build.length > 120) throw refused("Invalid device details.");
    return retried(async () => {
      const data = { owner: who.sub, label, build, updatedAt: ctx.now() };
      const old = await deviceOf(ctx, deviceId);
      if (old) {
        const { set, values } = patchOf("writerSupportDevices", data);
        await ctx.db.prepare(`UPDATE "writerSupportDevices" SET ${set} WHERE "_id" = ?`).bind(...values, old._id).run();
      } else {
        const { sql, values } = insertUnlessOf("writerSupportDevices", { _id: await newRowId(ctx, "writerSupportDevices"), _creationTime: ctx.now(), deviceId, ...data }, "deviceId");
        if (!changed(await ctx.db.prepare(sql).bind(...values).run())) return AGAIN;
      }
      return null;
    });
  },
};

const devices: Port = {
  kind: "query",
  async run(ctx, args) {
    checkArgs(args, { actor: ACTOR });
    admin(args.actor as Actor);
    const docs = await docsOf(ctx, "writerSupportDevices", 'SELECT * FROM "writerSupportDevices" ORDER BY "_creationTime", "_id" LIMIT ?', DEVICE_LIMIT);
    return docs;
  },
};

/** Commands a previous run claimed and never reported (it closed): the device fails them. */
const claimed: Port = {
  kind: "query",
  async run(ctx, args) {
    checkArgs(args, { actor: ACTOR, deviceId: v.string });
    const who = person(args.actor as Actor);
    const target = await deviceOf(ctx, args.deviceId);
    if (!target || target.owner !== who.sub) return [];
    const items = await docsOf(ctx, "writerSupportCommands", `SELECT * FROM "writerSupportCommands" WHERE "deviceId" = ? AND "state" = 'claimed' ORDER BY "expiresAt", "_creationTime", "_id" LIMIT ?`, args.deviceId, COMMAND_LIMIT);
    return items.filter((item) => item.owner === who.sub);
  },
};

/** What's waiting for the device, of the kinds it carries out (a kind added later never reaches an older build). */
const pending: Port = {
  kind: "query",
  async run(ctx, args) {
    checkArgs(args, { actor: ACTOR, deviceId: v.string, kinds: v.array(KIND) });
    const who = person(args.actor as Actor);
    const target = await deviceOf(ctx, args.deviceId);
    if (!target || target.owner !== who.sub) return [];
    const items = await docsOf(ctx, "writerSupportCommands", `SELECT * FROM "writerSupportCommands" WHERE "deviceId" = ? AND "state" = 'pending' AND "expiresAt" > ? ORDER BY "expiresAt", "_creationTime", "_id" LIMIT ?`, args.deviceId, ctx.now(), COMMAND_LIMIT);
    const kinds = args.kinds as string[];
    return items.filter((item) => item.owner === who.sub && kinds.includes(item.kind as string));
  },
};

/** Diagnostics or a resume, for the next ten minutes (the Mac must be on, Writer open). */
const requestAction: Port = {
  kind: "mutation",
  async run(ctx, args) {
    checkArgs(args, { actor: ACTOR, deviceId: v.string, commandId: v.string, kind: KIND, scriptId: v.optional(v.string) });
    const who = admin(args.actor as Actor);
    validId(args.commandId as string);
    const scriptId = args.scriptId as string | undefined;
    if (args.kind === "resume") {
      if (!scriptId) throw refused("Name the script to resume.");
      validId(scriptId);
    }
    return retried(async () => {
      const target = await deviceOf(ctx, args.deviceId);
      if (!target) throw refused("No such device.");
      if (await commandOf(ctx, args.commandId)) throw refused("Command already exists.");
      const now = ctx.now();
      const { sql, values } = insertUnlessOf(
        "writerSupportCommands",
        { _id: await newRowId(ctx, "writerSupportCommands"), _creationTime: now, commandId: args.commandId, deviceId: args.deviceId, owner: target.owner, operator: who.sub, kind: args.kind, ...(scriptId ? { scriptId } : {}), state: "pending", createdAt: now, expiresAt: now + COMMAND_MS },
        "commandId",
      );
      if (!changed(await ctx.db.prepare(sql).bind(...values).run())) return AGAIN;
      return null;
    });
  },
};

/** The device takes a pending command of its owner's that hasn't expired: true once, false for anything else. */
const claim: Port = {
  kind: "mutation",
  async run(ctx, args) {
    checkArgs(args, { actor: ACTOR, deviceId: v.string, commandId: v.string });
    const who = person(args.actor as Actor);
    return retried(async () => {
      const target = await deviceOf(ctx, args.deviceId);
      const item = await commandOf(ctx, args.commandId);
      if (!target || target.owner !== who.sub || !item || item.deviceId !== args.deviceId || item.owner !== who.sub || item.state !== "pending" || (item.expiresAt as number) <= ctx.now()) return false;
      if (!changed(await ctx.db.prepare(`UPDATE "writerSupportCommands" SET "state" = 'claimed' WHERE "_id" = ? AND "state" = 'pending'`).bind(item._id).run())) return AGAIN;
      return true;
    });
  },
};

/** The device reports a command done or failed (a pending one may only fail), and its build. */
const finish: Port = {
  kind: "mutation",
  async run(ctx, args) {
    checkArgs(args, { actor: ACTOR, deviceId: v.string, commandId: v.string, state: v.literal("complete", "failed"), detail: v.string, build: v.string });
    const who = person(args.actor as Actor);
    return retried(async () => {
      const target = await deviceOf(ctx, args.deviceId);
      const item = await commandOf(ctx, args.commandId);
      if (!target || target.owner !== who.sub || !item || item.owner !== who.sub || item.deviceId !== args.deviceId) throw refused("Command unavailable.");
      if (item.state === args.state) return null;
      // Completion needs a claim; a pending one may only be failed.
      if (item.state !== "claimed" && !(item.state === "pending" && args.state === "failed")) throw refused("Command unavailable.");
      const command = patchOf("writerSupportCommands", { state: args.state, detail: (args.detail as string).slice(0, 2000) });
      const device = patchOf("writerSupportDevices", { build: (args.build as string).slice(0, 120), updatedAt: ctx.now() });
      const [moved] = await ctx.db.batch([
        ctx.db.prepare(`UPDATE "writerSupportCommands" SET ${command.set} WHERE "_id" = ? AND "state" = ?`).bind(...command.values, item._id, item.state),
        // Only by the finish that moved the command.
        ctx.db.prepare(`UPDATE "writerSupportDevices" SET ${device.set} WHERE ${afterChange('"_id" = ?')}`).bind(...device.values, target._id),
      ]);
      return changed(moved!) ? null : AGAIN;
    });
  },
};

/** A device's last fifty commands, newest first: its owner's, or any admin's. */
const history: Port = {
  kind: "query",
  async run(ctx, args) {
    checkArgs(args, { actor: ACTOR, deviceId: v.string });
    const who = person(args.actor as Actor);
    const target = await deviceOf(ctx, args.deviceId);
    if (!target || (!who.admin && target.owner !== who.sub)) throw refused("Device unavailable.");
    const items = await docsOf(ctx, "writerSupportCommands", 'SELECT * FROM "writerSupportCommands" WHERE "deviceId" = ? ORDER BY "_creationTime" DESC, "_id" DESC LIMIT ?', args.deviceId, COMMAND_LIMIT);
    return items;
  },
};

export const writerSupportPorts: [string, Port][] = [
  ["writerSupport:register", register],
  ["writerSupport:devices", devices],
  ["writerSupport:claimed", claimed],
  ["writerSupport:pending", pending],
  ["writerSupport:requestAction", requestAction],
  ["writerSupport:claim", claim],
  ["writerSupport:finish", finish],
  ["writerSupport:history", history],
];
