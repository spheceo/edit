// A project's Trello card follows its video (#187: an edited, exported video
// still sat in "Script in progress", so the board read wrong). When a
// project's review link is shared, and when it is marked done (Home's Done
// or `edit done`), the card it came from (its `script_source`, or its Writer
// script's card) moves to the board's list for that stage: the first of the
// names below the board really has, case aside. A board with none of them is
// left as it is, so nothing is set up and nothing moves where it shouldn't.

import type { App } from "./app.ts";
import * as diag from "./diag.ts";
import * as trello from "./writer/trello.ts";

export type Stage = "shared" | "done";

/** Each stage's lists, the likeliest first. */
export const STAGE_LISTS: Record<Stage, readonly string[]> = {
  shared: ["In review", "Review", "Ready for review", "Needs review", "Edited", "Edit done", "Editing done", "For review"],
  done: ["Done", "Published", "Posted", "Uploaded", "Complete", "Completed"],
};

const key = (name: string) => name.toLowerCase().replace(/\s+/gu, " ").trim();

/** The first of `wanted` the board's `lists` has (case and spacing aside), as the board names it; null when none. */
export function pickList(lists: readonly string[], wanted: readonly string[]): string | null {
  for (const one of wanted) {
    const found = lists.find((list) => key(list) === key(one));
    if (found !== undefined) return found;
  }
  return null;
}

/** The Trello card `projectId` came from: its own source, else its Writer script's card; null when none. */
export async function cardOf(app: App, projectId: string): Promise<string | null> {
  const source = app.store.get(projectId)?.project.script?.source;
  if (typeof source === "string" && source.includes("trello.com/c/")) return source;
  const { listWriterScripts } = await import("./project_state.ts");
  const script = (await listWriterScripts(app)).find((one) => one.editProject?.id === projectId);
  return typeof script?.trello === "string" && script.trello.includes("trello.com/c/") ? script.trello : null;
}

/** Moves `card` to its board's list for `stage`: where it went, why it couldn't, or null when the board has no such list. */
export async function moveCard(card: string, stage: Stage, move = trello.move): Promise<{ listName: string } | { problem: string } | null> {
  const wanted = STAGE_LISTS[stage];
  try {
    return { listName: (await move(card, wanted[0]!)).listName };
  } catch (error) {
    if (!(error instanceof trello.NoSuchList)) return { problem: diag.messageOf(error) };
    const list = pickList(error.lists, wanted);
    if (list === null) return null;
    try {
      return { listName: (await move(card, list)).listName };
    } catch (again) {
      return { problem: diag.messageOf(again) };
    }
  }
}

/** The project's card moved for `stage`, if it has one; said in the log either way, never thrown. */
export async function follow(app: App, projectId: string, stage: Stage): Promise<{ listName: string } | { problem: string } | null> {
  try {
    const card = await cardOf(app, projectId);
    if (card === null) return null;
    const moved = await moveCard(card, stage);
    const name = app.store.get(projectId)?.project.name ?? projectId;
    if (moved !== null && "listName" in moved) diag.info("trello", `${name}: its card moved to ${moved.listName} (${stage})`);
    else if (moved !== null) diag.warn("trello", `${name}: its card wasn't moved (${stage}): ${moved.problem}`);
    return moved;
  } catch (error) {
    diag.warn("trello", `${projectId}: its card wasn't moved (${stage}): ${diag.messageOf(error)}`);
    return { problem: diag.messageOf(error) };
  }
}
