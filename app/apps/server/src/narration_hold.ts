// A per-project narration hold (#133): while it is on, Edit does not pay to
// voice narration. The agent first drafts the lines and ends its turn; a
// later turn (the person's answer) may voice them, which clears the hold.
// Kept beside the jobs table, not in the project model: this is a workflow
// hold on this machine, never part of the edit's picture or timeline.
// A channel can hold every project's narration (the `narration-approval`
// add-on): its projects start held, and a yes is kept as `approved_ms` so the
// add-on doesn't hold the same project again.

import * as addons from "./addons.ts";
import { readState, writeAtomic } from "./files.ts";
import type { Project } from "./model.ts";
import { join } from "./paths.ts";

export interface NarrationHold {
  since_ms: number;
  /** When the person said yes: the hold is over, and a channel's add-on doesn't put it back. */
  approved_ms?: number;
  /** How many person messages the chat had when the draft was shown. */
  drafted_turn?: number;
  lines?: string[];
}

const file = (home: string) => join(home, "narration-holds.json");

function read(home: string): Record<string, NarrationHold> {
  const value = readState(file(home));
  return typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, NarrationHold>) : {};
}

function write(home: string, holds: Record<string, NarrationHold>): void {
  writeAtomic(file(home), JSON.stringify(holds, null, 1));
}

export function get(home: string | null, project: string): NarrationHold | null {
  if (home === null) return null;
  const found = read(home)[project];
  return typeof found?.since_ms === "number" && found.approved_ms === undefined ? found : null;
}

/**
 * This project's hold, its channel's add-on counted: a project on a channel that holds narration and never approved is
 * held from here on (its record made now), as one held by `--hold-narration` is.
 */
export function heldFor(home: string | null, project: Project): NarrationHold | null {
  if (home === null) return null;
  const own = get(home, project.id);
  if (own !== null) return own;
  if (!addons.has(project, "narration-approval") || project.id in read(home)) return null;
  hold(home, project.id);
  return get(home, project.id);
}

/** The person's yes: the hold ends and stays ended for this project, whatever its channel holds. */
export function approve(home: string | null, project: string): void {
  if (home === null) return;
  const holds = read(home);
  holds[project] = { since_ms: holds[project]?.since_ms ?? Date.now(), approved_ms: Date.now() };
  write(home, holds);
}

export function held(home: string | null, project: string): boolean {
  return get(home, project) !== null;
}

export function hold(home: string | null, project: string): void {
  if (home === null) return;
  const holds = read(home);
  if (holds[project] === undefined || holds[project].approved_ms !== undefined) holds[project] = { since_ms: Date.now() };
  write(home, holds);
}

export function drafted(home: string | null, project: string, turn: number, lines: string[]): void {
  if (home === null) return;
  const holds = read(home);
  holds[project] = { ...(holds[project] ?? { since_ms: Date.now() }), drafted_turn: turn, lines };
  write(home, holds);
}

export function clear(home: string | null, project: string): void {
  if (home === null) return;
  const holds = read(home);
  if (!(project in holds)) return;
  delete holds[project];
  write(home, holds);
}
