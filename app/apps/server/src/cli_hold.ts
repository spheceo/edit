// `edit hold` and `edit release <project>` (#35): which cloud projects this machine holds the lock of, what keeps each
// here, and letting one go, through this machine's running server (cloud_projects.ts `heldHere`, `releaseHere`):
//
//   edit hold                   the projects held here: name, short id, and what keeps each (the editor, an agent turn,
//                               Edit's own work, changes not pushed yet)
//   edit release <project>      its changes pushed, then its lock let go (refused while an agent turn runs on it here)
//
// Kenobi, Dec 1: nothing said it held SMART Cops while mandalorian exported it; the only clue was the render folders'
// times under ~/.edit/media.

import { api, checkFlags, flags, resolveProject, table, wantHelp } from "./cli_client.ts";
import { shortId } from "./short_id.ts";

const USAGE = "usage: edit hold [--json] | edit release <project> [--json]";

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
  checkFlags(given, [], USAGE);
  const out = (value: unknown, text: string) => console.log(given.json ? JSON.stringify(value, null, 2) : text);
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
