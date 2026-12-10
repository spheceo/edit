// `edit done` (#130): Home's own Done state from the CLI. Marking a project
// done sets `edit:<project>` in Later (later.ts, the same row Home's Done
// button sets); `--undo` moves it back. When the project came from a Writer
// script, the script's row is marked too, so `edit scripts` says it. If that
// script carries the Trello card it started from, the card is moved to a
// clearly named Done or Published list on its board when there is one (#187);
// with neither, it stays where it is.

import { api, checkFlags, flags, resolveProject, wantHelp, type WriterScriptRef } from "./cli_client.ts";

export const DONE_USAGE = "usage: edit done <project|script|review link> [--undo] [--json]";

type LaterEntry = { key: string; done?: boolean };

/** The keys Later holds done, for `edit projects` and `edit scripts` to show. */
export async function doneKeys(): Promise<Set<string>> {
  const answer = await api<{ entries: LaterEntry[] }>("GET", "/api/later").catch(() => ({ entries: [] }));
  return new Set(answer.entries.filter((one) => one.done === true).map((one) => one.key));
}

/** Moves a script's Trello card to a clearly matching finished list, when its board has one; why not, when Trello itself failed. */
export async function moveFinishedCard(card: string): Promise<{ listName: string | null; problem: string | null }> {
  let problem: string | null = null;
  for (const list of ["done", "published"]) {
    try {
      const moved = await api<{ listName: string }>("POST", "/api/writer/trello/move", { link: card, list });
      return { listName: moved.listName, problem: null };
    } catch (error) {
      const said = error instanceof Error ? error.message : String(error);
      // No exact list of that name: try the next, then leave the card where it is. Anything else is worth saying.
      if (!/has no list called/iu.test(said)) problem = said;
    }
  }
  return { listName: null, problem };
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
  await api("POST", "/api/later", undo ? { key, back: true } : { key, done: true });
  const [{ scripts }, { projects }] = await Promise.all([
    api<{ scripts: WriterScriptRef[] }>("GET", "/api/host/writer-scripts").catch(() => ({ scripts: [] })),
    api<{ projects: { id: string; script_source?: string | null }[] }>("GET", "/api/host/projects").catch(() => ({ projects: [] })),
  ]);
  const script = scripts.find((one) => one.editProject?.id === project.id) ?? null;
  if (script !== null) {
    await api("POST", "/api/later", undo ? { key: `script:${script.id}`, back: true } : { key: `script:${script.id}`, done: true }).catch(() => undefined);
  }
  const card = typeof script?.trello === "string" ? script.trello : (projects.find((one) => one.id === project.id)?.script_source ?? null);
  const move = !undo && typeof card === "string" && card.includes("trello.com/c/") ? await moveFinishedCard(card) : { listName: null, problem: null };
  console.log(
    given.json
      ? JSON.stringify({ project: project.id, name: project.name, done: !undo, script: script?.id ?? null, trelloMovedTo: move.listName, trelloMoveProblem: move.problem }, null, 2)
      : `${project.name} (${project.shortId}): ${undo ? "reopened" : "done"}${move.listName === null ? "" : `; Trello card moved to ${move.listName}`}${move.problem === null ? "" : `; Trello card not moved: ${move.problem}`}`,
  );
}
