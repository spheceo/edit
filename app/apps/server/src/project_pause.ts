// Which projects' agent work is paused (#134). Pause is deliberately a hold,
// not a lost conversation: the running turn is interrupted after its current
// tool call and its queued messages stay; resume starts a new turn on the same
// Claude thread, told to carry on. While held, the scheduler does not start
// that project's queued renders or cleans; work already running (an export,
// a render mid-flight) finishes rather than being thrown away and paid for
// again. Kept in the home's `paused.json` too, so a restart doesn't quietly
// resume what a person paused (`load` at the agents' start).

import { readState, writeAtomic } from "./files.ts";
import { join } from "./paths.ts";

const held = new Set<string>();
let file: string | null = null;

/** The home's pauses, read once as the agents start: a project paused before a restart stays paused. */
export function load(home: string | null): void {
  if (home === null) return;
  file = join(home, "paused.json");
  const saved = readState(file);
  if (Array.isArray(saved)) for (const one of saved) if (typeof one === "string" && one !== "") held.add(one);
}

function save(): void {
  if (file === null) return;
  try {
    writeAtomic(file, JSON.stringify([...held].sort()));
  } catch {
    // Kept in memory still: a pause that couldn't be written holds until the next restart.
  }
}

export function hold(project: string): void {
  held.add(project);
  save();
}

const released = new Set<() => void>();

/** Called on every release: the scheduler looks again at the renders and cleans it held back. */
export function onRelease(listener: () => void): void {
  released.add(listener);
}

export function release(project: string): void {
  if (!held.delete(project)) return;
  save();
  for (const listener of released) listener();
}

export function paused(project: string): boolean {
  return held.has(project);
}

export function reset(): void {
  held.clear();
  file = null;
}
