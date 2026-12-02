// How many agent turns run at once on this machine (#40, Dec 1: two `edit do`s and a first edit each started a full
// agent, beside effect renders, on an 8 GB MacBook Air). Edit decides it from the machine's memory, no setting: one
// turn for every 8 GB (an 8 GB Air one, a 16 GB Mac two, at most four), and none new while memory is short. What
// waits for a slot is work nobody is watching start: a new project's first message (first_prompt.ts) and the farm's
// agent tasks (farm/run.ts); each starts, oldest first, as a slot frees. A person's own message in the window is
// never held (they're there, waiting on it).
//
// A turn's budget (`edit do --budget`): kept here for the project's next turn, read once by agent.ts as it starts.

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

/** Whether a new turn on `project` may start here now: null, or why it waits. */
export function mayStartTurn(app: App, project: string): string | null {
  const running = turnsRunning(app);
  // Its own chat's turn running: the message waits for that one anyway, not for a slot.
  if (running.includes(project)) return null;
  return slotWhy(running);
}

/** The next turn's budget by project (US dollars), until it starts. */
const budgets = new Map<string, number>();

/** `edit do --budget`: the project's next turn stops once it has spent `usd`. */
export function setBudget(project: string, usd: number): void {
  if (Number.isFinite(usd) && usd > 0) budgets.set(project, usd);
}

/** The budget of the turn that started last on each project (`edit agents` shows it beside the turn running). */
const started = new Map<string, number>();

/** The budget for the turn starting now on `project` (taken: the one after it has none), or undefined. */
export function takeBudget(project: string): number | undefined {
  const usd = budgets.get(project);
  budgets.delete(project);
  if (usd === undefined) started.delete(project);
  else started.set(project, usd);
  return usd;
}

/** The budget of `project`'s turn running now, else of its next one; undefined: the usual limits. */
export function budgetOf(project: string): number | undefined {
  return budgets.get(project) ?? started.get(project);
}
