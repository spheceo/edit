// A per-project narration hold (#133): while it is on, Edit does not pay to
// voice narration. The agent first drafts the lines and ends its turn; a
// later turn (the person's answer) may voice them, which clears the hold.
// Kept beside the jobs table, not in the project model: this is a workflow
// hold on this machine, never part of the edit's picture or timeline.

import { readState, writeAtomic } from "./files.ts";
import { join } from "./paths.ts";

export interface NarrationHold {
  since_ms: number;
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
  return typeof found?.since_ms === "number" ? found : null;
}

export function held(home: string | null, project: string): boolean {
  return get(home, project) !== null;
}

export function hold(home: string | null, project: string): void {
  if (home === null) return;
  const holds = read(home);
  holds[project] ??= { since_ms: Date.now() };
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
