// How many agent turns run at once on this machine (#40, Dec 1: two `edit do`s and a first edit each started a full
// agent, beside effect renders, on an 8 GB MacBook Air). Edit decides it from the machine's memory, no setting: one
// turn for every 8 GB (an 8 GB Air one, a 16 GB Mac two, at most four), and none new while memory is short. What
// waits for a slot is work nobody is watching start: a new project's first message (first_prompt.ts) and the farm's
// agent tasks (farm/run.ts); each starts, oldest first, as a slot frees. A person's own message in the window is
// never held (they're there, waiting on it).
//
// A slot is taken (`takeSlot`) in the same step as it's found free, and held until the turn it's for shows as running
// or its start failed: two starters in one tick (the farm's agent task and a first message) never both see the last
// slot free (the review of #40: both checked, neither had registered, and an 8 GB Mac ran two turns).
//
// A turn's budget (`edit do --budget`) rides its own message (agent.ts `Queued.budget`), never this machine's state:
// a message refused or sent twice leaves nothing behind for the next turn.

import * as os from "node:os";

import type { App } from "./app.ts";
import { quietly, headroom } from "./headroom.ts";

const GB = 1e9;
/** Memory a turn is given, for the cap (Claude Code, its MCP calls, the renders and frames it asks for). */
const PER_TURN_BYTES = 8 * GB;
const MOST = 4;

/** The most agent turns this machine runs at once. */
export function agentCap(totalBytes = os.totalmem()): number {
  return Math.min(MOST, Math.max(1, Math.floor(totalBytes / PER_TURN_BYTES)));
}

/** The projects whose agent turn runs here now. */
export function turnsRunning(app: App): string[] {
  const agents = app.agents as { runningProjects?: () => string[] } | undefined;
  try {
    return agents?.runningProjects?.() ?? [];
  } catch {
    return [];
  }
}

/** Why a turn nobody is watching start can't start here now, or null when it may (`running`: the projects with turns). */
export function slotWhy(running: readonly string[], cap = agentCap(), memory: "ok" | "low" | "tight" = quietly(headroom).memory.level): string | null {
  if (running.length >= cap) return `${running.length} agent turn${running.length === 1 ? "" : "s"} running here, the most this machine runs at once`;
  if (memory !== "ok") return `memory is ${memory === "tight" ? "nearly out" : "short"} here`;
  return null;
}

/** Slots taken for turns about to start, by taker (one project may be taken for twice: each lets its own go). */
const taken = new Map<symbol, string>();

/** What a turn being started holds until it's running or its start failed. */
export interface Slot {
  release(): void;
}

/**
 * A slot for a new turn on `project`, taken now, or why it waits. Taken, the caller lets it go once the turn's start
 * has returned (the turn is then running, so counted as one) or failed. Its own chat's turn running, the message
 * waits for that one anyway, not for a slot: nothing is taken. `cap` and `memory` stand in, in tests.
 */
export function takeSlot(app: App, project: string, cap = agentCap(), memory?: "ok" | "low" | "tight"): Slot | { why: string } {
  const running = turnsRunning(app);
  if (running.includes(project)) return { release: () => {} };
  const busy = [...new Set([...running, ...taken.values()])];
  const why = slotWhy(busy, cap, memory);
  if (why !== null) return { why };
  const key = Symbol(project);
  taken.set(key, project);
  return { release: () => void taken.delete(key) };
}

/** The budget of `project`'s turn running now, else of its next queued message; undefined: the usual limits. */
export function budgetOf(app: App, project: string): number | undefined {
  const agents = app.agents as { budgetOf?: (project: string) => number | undefined } | undefined;
  try {
    return agents?.budgetOf?.(project);
  } catch {
    return undefined;
  }
}
