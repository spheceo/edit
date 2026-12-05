// The farm's and remote support's line through the relay (D1_REWRITE.md, "Before the switch": machines_line.ts, the
// relay's machines.ts): its socket to the relay's `Machines` object broken three ways while an admin asks this Mac
// for something, which must be taken within its minute (editSupport's shortest command, a run asked with one minute)
// however the socket fares. The command is a resume of a project that isn't here: it fails in words, harmlessly; what's
// checked is that it was taken, and when.
//
// Remote support doesn't run on a trial server, so these cases run Edit as a team Mac's (EDIT_TRIALS "0").

import type { Command } from "../../../apps/server/test/helpers/machines_relay.ts";
import type { Case, Context } from "./index.ts";

/** A command's life: what an admin asks for runs out after this (requestRun with `minutes: 1`). */
const DEADLINE_MS = 60_000;

/** This Mac registered for remote support, and its socket open with the watch for its commands on: its device. */
async function listening(context: Context): Promise<string | null> {
  const { cloud } = context;
  const device = await context.waitFor("Edit registered for remote support", () => [...cloud.support.devices.keys()][0] ?? null, 60_000);
  if (device === null) return null;
  const watching = await context.waitFor(
    "its socket open with the watch for commands",
    () => [...cloud.machines.hub.connections].some((connection) => connection.watches.size > 0) || null,
    60_000,
  );
  context.log(`device ${device}, socket ${watching === null ? "NOT open" : "open"} (${cloud.machines.opened} opened so far)`);
  return watching === null ? null : device;
}

/** Waits for `command` to be taken and its outcome reported; checks both against its deadline. */
async function taken(context: Context, command: Command, how: string): Promise<void> {
  const left = command.askedAt + DEADLINE_MS - Date.now();
  const claimed = await context.waitFor("the command taken", () => command.claimedAt ?? null, Math.max(left, 1_000));
  context.check(
    `taken within its minute (${how})`,
    claimed !== null && claimed - command.askedAt < DEADLINE_MS,
    claimed === null ? `not taken ${Math.round(DEADLINE_MS / 1000)} s after it was asked (state ${command.state})` : `taken ${((claimed - command.askedAt) / 1000).toFixed(1)} s after it was asked`,
  );
  const finished = await context.waitFor("its outcome reported", () => command.finishedAt ?? null, 30_000);
  context.check("its outcome reported", finished !== null, finished === null ? `state ${command.state}` : `${command.state}: ${(command.detail ?? "").slice(0, 120)}`);
}

export const machinesCases: Case[] = [
  {
    name: "socket-drop",
    change: "D1_REWRITE.md: everything through one boundary (machines_line.ts)",
    spec: "The line goes down for 15 s (every connection reset, new ones refused), dropping remote support's socket to the relay, just as an admin asks this Mac for something. It's taken within its minute (by a read once the line is back, or the new socket's first answer), and the socket is open again after.",
    env: { EDIT_TRIALS: "0" },
    async run(context) {
      const { cloud, line } = context;
      const device = await listening(context);
      if (device === null) return context.check("remote support listening", false, "never registered with its socket open");
      const before = cloud.machines.opened;
      line.set("down");
      const command = cloud.support.ask(device, "resume", { projectId: "bad-day-none", minutes: 1 });
      await context.sleep(15_000);
      line.set("up");
      await taken(context, command, "the socket dropped");
      const back = await context.waitFor("the socket open again", () => (cloud.machines.opened > before && cloud.machines.open > 0) || null, 60_000);
      context.check("the socket open again", back !== null, `${cloud.machines.opened - before} new socket(s), ${cloud.machines.open} open`);
    },
  },
  {
    name: "socket-lost-notice",
    change: "D1_REWRITE.md: everything through one boundary (machines_line.ts)",
    spec: "A command is written and its push to this Mac is lost while the socket stays open (nothing drops). The next pong's numbers show an answer missed and it's sent again: taken within its minute, on the same socket, with no extra read.",
    env: { EDIT_TRIALS: "0" },
    async run(context) {
      const { cloud } = context;
      const device = await listening(context);
      if (device === null) return context.check("remote support listening", false, "never registered with its socket open");
      const sockets = cloud.machines.opened;
      const reads = cloud.machines.readsOf("support", "pending");
      cloud.machines.loseNext = true;
      const command = cloud.support.ask(device, "resume", { projectId: "bad-day-none", minutes: 1 });
      await taken(context, command, "its push lost");
      context.check("on the same socket", cloud.machines.opened === sockets, `${cloud.machines.opened - sockets} new socket(s)`);
      context.check("caught by the pong, not a read", cloud.machines.readsOf("support", "pending") === reads, `${cloud.machines.readsOf("support", "pending") - reads} read(s) of its commands meanwhile`);
    },
  },
  {
    name: "socket-silent",
    change: "D1_REWRITE.md: everything through one boundary (machines_line.ts)",
    spec: "The line goes silent for 35 s (connections held, nothing passes: Wi-Fi with no internet) as an admin asks this Mac for something: longer than a ping and its answer take (PING_MS + PONG_MS, 30 s), so the unanswered ping closes the socket. The command is taken within its minute once the line passes bytes again, and a new socket opens.",
    env: { EDIT_TRIALS: "0" },
    async run(context) {
      const { cloud, line } = context;
      const device = await listening(context);
      if (device === null) return context.check("remote support listening", false, "never registered with its socket open");
      const before = cloud.machines.opened;
      line.set("silent");
      const command = cloud.support.ask(device, "resume", { projectId: "bad-day-none", minutes: 1 });
      await context.sleep(35_000);
      line.set("up");
      await taken(context, command, "the line silent");
      const back = await context.waitFor("a new socket", () => (cloud.machines.opened > before && cloud.machines.open > 0) || null, 60_000);
      context.check("a new socket once it passed bytes again", back !== null, `${cloud.machines.opened - before} new socket(s)`);
    },
  },
];
