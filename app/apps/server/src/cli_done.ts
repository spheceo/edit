// `edit done` (#130): Home's own Done state from the CLI. Marking a project
// done sets `edit:<project>` in Later (later.ts, the same row Home's Done
// button sets); `--undo` moves it back. When the project came from a Writer
// script, the script's row is marked too, so `edit scripts` says it. If that
// project carries the Trello card it started from, the server moves the card
// to its board's Done or Published list when there is one (#187, trello_stages.ts);
// with neither, it stays where it is.

import { api, checkFlags, flags, resolveProject, wantHelp, type WriterScriptRef } from "./cli_client.ts";

export const DONE_USAGE = "usage: edit done <project|script|review link> [--undo] [--json]";

type LaterEntry = { key: string; done?: boolean };

/** The keys Later holds done, for `edit projects` and `edit scripts` to show. */
export async function doneKeys(): Promise<Set<string>> {
  const answer = await api<{ entries: LaterEntry[] }>("GET", "/api/later").catch(() => ({ entries: [] }));
  return new Set(answer.entries.filter((one) => one.done === true).map((one) => one.key));
}

export async function run(args: string[]): Promise<void> {
  const given = flags(args);
  if (wantHelp(given)) {
    console.log(DONE_USAGE);
    return;
  }
  checkFlags(given, ["undo"], DONE_USAGE);
  const [ref, ...extra] = given.rest;
  if (ref === undefined || extra.length > 0) throw new Error(DONE_USAGE);
  const project = await resolveProject(ref);
  const undo = given.has("undo");
  const key = `edit:${project.id}`;
  // The server moves the project's Trello card to its board's Done or Published list, when there is one (trello_stages.ts).
  const marked = await api<{ trello?: { listName?: string; problem?: string } }>("POST", "/api/later", undo ? { key, back: true } : { key, done: true });
  const { scripts } = await api<{ scripts: WriterScriptRef[] }>("GET", "/api/host/writer-scripts").catch(() => ({ scripts: [] }));
  const script = scripts.find((one) => one.editProject?.id === project.id) ?? null;
  if (script !== null) {
    await api("POST", "/api/later", undo ? { key: `script:${script.id}`, back: true } : { key: `script:${script.id}`, done: true }).catch(() => undefined);
  }
  const move = { listName: marked.trello?.listName ?? null, problem: marked.trello?.problem ?? null };
  console.log(
    given.json
      ? JSON.stringify({ project: project.id, name: project.name, done: !undo, script: script?.id ?? null, trelloMovedTo: move.listName, trelloMoveProblem: move.problem }, null, 2)
      : `${project.name} (${project.shortId}): ${undo ? "reopened" : "done"}${move.listName === null ? "" : `; Trello card moved to ${move.listName}`}${move.problem === null ? "" : `; Trello card not moved: ${move.problem}`}`,
  );
}
