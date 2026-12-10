// `edit hold`, `edit release <project>` (#35) and `edit take <project>` (#89): which cloud projects this machine holds
// the lock of, what keeps each here, letting one go, and bringing one here, through this machine's running server
// (cloud_projects.ts `heldHere`, `releaseHere`, `takeHere`):
//
//   edit hold                   the projects held here: name, short id, and what keeps each (the editor, an agent turn,
//                               Edit's own work, changes not pushed yet)
//   edit release <project>      its changes pushed, then its lock let go (refused while an agent turn runs on it here)
//   edit take <project> [--wait] [--lock]
//                               a cloud project brought here as opening it does, and its footage (edit footage pull),
//                               saying who's editing it; --wait follows the footage down. Its lock comes with the first
//                               change made here (Dec 4, #89: a cloud project never opened here could only be brought
//                               by opening it in the web page; every read of it said "No project"); --lock takes that
//                               lock now, from whoever holds it (the window's Take over, for renders waiting to land)
//
// Kenobi, Dec 1: nothing said it held SMART Cops while mandalorian exported it; the only clue was the render folders'
// times under ~/.edit/media.

import { api, checkFlags, flags, resolveProject, table, wantHelp } from "./cli_client.ts";
import { run as footage } from "./cli_footage.ts";
import { shortId } from "./short_id.ts";

const USAGE = "usage: edit hold [--json] | edit release <project> [--json] | edit take <project> [--wait] [--lock] [--json]";

interface Taken {
  brought: boolean;
  cloud: boolean;
  holder: string | null;
}

/** What `edit take` did, in words: brought or already here, and who's editing it when it isn't this machine. */
export function takenText(project: { name: string; shortId: string }, taken: Taken): string {
  const where = !taken.cloud ? "is on this machine (only here, not a cloud project)" : taken.brought ? "is brought here from the cloud" : "was here already";
  const who = taken.holder === null ? "" : `\n${taken.holder} is editing it: what's changed here waits until they let go (Take over in Edit's window takes it from them)`;
  return `${project.name} (${project.shortId}) ${where}${who}`;
}

interface Held {
  id: string;
  name: string | null;
  rev: number;
  confirmed: boolean;
  keeping: string[];
  /** Its renewals failing: how long it has gone unrenewed (s) of its two-minute lease (#96). */
  unrenewed_s?: number;
}

function keptWords(one: Held): string {
  return one.keeping.length > 0 ? one.keeping.join("; ") : one.confirmed ? "nothing: let go within a minute" : "a lock from before a restart: renewed or let go now";
}

export async function run(args: string[]): Promise<void> {
  const [command, ...rest] = args;
  const given = flags(rest);
  if (wantHelp(given)) {
    console.log(USAGE);
    return;
  }
  checkFlags(given, command === "take" ? ["wait", "lock"] : [], USAGE);
  const out = (value: unknown, text: string) => console.log(given.json ? JSON.stringify(value, null, 2) : text);
  if (command === "take") {
    const [which] = given.rest;
    if (which === undefined || given.rest.length > 1) throw new Error("usage: edit take <project> [--wait] [--lock]");
    const project = await resolveProject(which);
    const taken = await api<Taken>("POST", `/api/projects/${encodeURIComponent(project.id)}/cloud/take`);
    // --lock is the window's Take over: explicit, because a teammate's edit goes on hold when it's taken (#146).
    const locked = given.has("lock") ? await api<Record<string, unknown>>("POST", `/api/projects/${encodeURIComponent(project.id)}/cloud/takeover`) : null;
    // One JSON answer: what was taken with its footage's state; followed with --wait, the footage's end (cli_footage.ts).
    if (given.json && !given.has("wait")) return out({ ...taken, ...(locked === null ? {} : { lock: locked }), footage: await api("POST", `/api/projects/${encodeURIComponent(project.id)}/footage/pull`) }, "");
    if (given.json) console.error(`edit: ${takenText(project, taken)}`);
    else out(taken, `${takenText(project, taken)}${locked === null ? "" : "\nIts lock is held here now"}`);
    await footage(["pull", project.id, ...(given.has("wait") ? ["--wait"] : []), ...(given.json ? ["--json"] : [])]);
    return;
  }
  if (command === "release") {
    const [which] = given.rest;
    if (which === undefined) throw new Error("usage: edit release <project>");
    const project = await resolveProject(which);
    const done = await api<{ released: boolean; lock?: string; note?: string }>("POST", `/api/projects/${encodeURIComponent(project.id)}/cloud/release`);
    const words = done.released ? `Let go of ${project.name} (${project.shortId})${done.note === undefined ? "" : `: ${done.note}`}` : `${project.name} (${project.shortId}) isn't held here`;
    return out(done, words);
  }
  if (given.rest.length > 0) throw new Error("usage: edit hold, or edit release <project>");
  const { held } = await api<{ held: Held[] }>("GET", "/api/cloud/held");
  out(
    held,
    held.length === 0
      ? "This machine holds no cloud project"
      : table(
          held.map((one) => ({ id: shortId(one.id), name: one.name ?? "", rev: one.rev, kept: `${keptWords(one)}${one.unrenewed_s === undefined ? "" : ` · NOT RENEWED for ${one.unrenewed_s} s of its 120 s lease (the cloud isn't answering)`}` })),
          ["id", "name", "rev", "kept"],
          ["kept", "name"],
        ),
  );
}
