// What a project's agent turn is doing now, in one line, for everything that shows a running turn: `edit tasks`,
// `edit task`, `edit wait`, `edit agents`, `edit project`/`edit status`, and Home's "Agent working" (#44, Dec 2: an
// `edit do` turn read a fixed 10% for its whole run, and a time left worked out from it grew ~9 minutes a minute, "4.5
// h" for a turn of 34 minutes). A turn has no measure of how far it is, so none is given: no fraction and no time
// left, only how long it has run, whether it's waiting on renders now (`whileWaiting`), and the
// agent's latest words, the turn's own milestones ("Hearing screen is built"):
//
//   working · 34 min so far · waiting on renders · last: “Graphics and music are done…”
//
// A time left from past turns was weighed and left out: a "trim this cut" and a whole polish pass are the same kind of
// turn on the same video, minutes against half an hour, so any prior would be a guess dressed as a number.
//
// Type imports and trace.ts (no server modules): the `edit` command's tables use the words here too.

import type { App } from "./app.ts";
import type { AgentPanel } from "./seams.ts";
import * as trace from "./trace.ts";

/** The projects whose turn is blocked now on work it waits for, with how many such waits are open (a tool's calls may overlap). */
const waiting = new Map<string, number>();

/**
 * Runs `work`, a wait of `project`'s turn on work it doesn't do itself (`what`: renders, an export), its agent slot lent
 * meanwhile (agent_slots.ts); timed as that wait under the tool call it's in (trace.ts).
 */
export async function whileWaiting<T>(project: string, work: () => Promise<T>, what = "renders"): Promise<T> {
  waiting.set(project, (waiting.get(project) ?? 0) + 1);
  try {
    return await trace.wait(what, work);
  } finally {
    const left = (waiting.get(project) ?? 1) - 1;
    if (left <= 0) waiting.delete(project);
    else waiting.set(project, left);
  }
}

/** Whether `project`'s turn is blocked now on work it waits for. */
export function waitsNow(project: string): boolean {
  return waiting.has(project);
}

/** The longest the agent's latest words run in a line. */
const LAST_MOST = 90;

export interface TurnStatus {
  running: boolean;
  /** When the turn began (its message's time), null when not known or not running. */
  since: number | null;
  /** The agent's latest words in this turn, in a line; null before it has said any. */
  last: string | null;
  /** Blocked now on renders or an export it waits for. */
  waiting: boolean;
}

/** `project`'s turn now, read from its chat as kept here (cheap: no chat built). */
export function turnStatus(app: App, project: string): TurnStatus {
  let turn: { running: boolean; entries: readonly { kind?: string; text?: string; at?: number }[] } | undefined;
  try {
    const panel = app.agents as AgentPanel | undefined;
    turn = panel?.turn !== undefined ? panel.turn(project) : (panel?.chat(project) as typeof turn);
  } catch {
    turn = undefined;
  }
  if (turn?.running !== true) return { running: false, since: null, last: null, waiting: false };
  const entries = turn.entries;
  const asked = entries.findLastIndex((entry) => entry.kind === "user");
  const said = entries.slice(asked + 1).findLast((entry) => entry.kind === "assistant" && (entry.text ?? "").trim() !== "");
  return { running: true, since: asked < 0 ? null : (entries[asked]!.at ?? null), last: said === undefined ? null : lastLine(said.text!), waiting: waitsNow(project) };
}

/** The first line of what the agent said, cut to a line's length. */
export function lastLine(text: string): string {
  const line = (text.trim().split(/\n/u)[0] ?? "").replace(/[*_`#>]+/gu, "").replace(/\s+/gu, " ").trim();
  return line.length > LAST_MOST ? `${line.slice(0, LAST_MOST - 1).trimEnd()}…` : line;
}

/** "<1 min", "34 min", "1 h 5 min": how long, by the minute. */
export function span(ms: number): string {
  const minutes = Math.floor(Math.max(0, ms) / 60_000);
  if (minutes < 1) return "<1 min";
  if (minutes < 60) return `${minutes} min`;
  return `${Math.floor(minutes / 60)} h${minutes % 60 === 0 ? "" : ` ${minutes % 60} min`}`;
}

/** "working · 34 min so far · waiting on renders · last: “…”" (`since` falls back to `from`, a task's start). */
export function workingLine(status: Pick<TurnStatus, "since" | "last" | "waiting">, now = Date.now(), from: number | null = null): string {
  const began = status.since ?? from;
  return ["working", ...(began === null ? [] : [`${span(now - began)} so far`]), ...(status.waiting ? ["waiting on renders"] : []), ...(status.last === null ? [] : [`last: “${status.last}”`])].join(" · ");
}

/**
 * A running agent task's step as its machine says it (`workingLine`, kept current by farm/run.ts), or how long it has
 * run when its machine says nothing of use (a build before #44 said "the agent is working" at a fixed 10%).
 */
export function agentStep(task: { step: string | null; startedAt: number | null }, now = Date.now()): string {
  if (task.step !== null && task.step !== "" && task.step !== "the agent is working") return task.step;
  return workingLine({ since: task.startedAt, last: null, waiting: false }, now);
}
