// `edit agents`: the agent turns running and waiting, here and on the farm (#40, Dec 1: `edit do` on two projects
// started two full agents on one 8 GB machine, and nothing listed them).
//
//   edit agents        here: each turn running (project, for how long, its model, effort and spend against its budget) and the most this machine runs
//                      at once (agent_slots.ts: from its memory); the first messages waiting for their import or a
//                      slot; then the farm's agent tasks, queued or running, and where

import { ago, api, checkFlags, flags, table, turnWords, wantHelp, width } from "./cli_client.ts";
import { farmTasks } from "./cli_project.ts";
import { agentStep } from "./turn_status.ts";

const USAGE = "usage: edit agents [--json]";

type Here = {
  cap: number;
  /** `line`: the turn in words (turn_status.ts); absent from a server before #44. */
  running: { project: string; short: string; name: string; since: number | null; line?: string; budget: number | null }[];
  waiting: { project: string; short: string; name: string; since: number; why: string }[];
};


/**
 * A turn's model, effort and spend against its budget, "opus · high · $0.84 of $5" (agent_models.ts `TurnUse` here,
 * farm/routes.ts `withTurn` of a task; "" from a server before #47).
 */
function turnOf(one: object): string {
  const turn = (one as { turn?: { model: string | null; effort: string | null; budget_usd: number | null; spent_usd: number | null } | null }).turn;
  return turn == null ? "" : turnWords(turn);
}

/** `edit agents` (`args` after the command's name). */
export async function run(args: string[]): Promise<void> {
  const given = flags(args);
  if (wantHelp(given)) {
    console.log(USAGE);
    return;
  }
  checkFlags(given, [], USAGE);
  if (given.rest.length > 0) throw new Error(USAGE);
  const [here, tasks] = await Promise.all([api<Here>("GET", "/api/host/agents"), farmTasks()]);
  const farm = (tasks as unknown as { shortId: string; kind: string; state: string; projectName: string | null; what?: string; machine: string | null; place?: string; why: string | null; startedAt?: number | null; createdAt?: number; step?: string | null }[]).filter(
    (task) => task.kind === "agent" && (task.state === "queued" || task.state === "placed" || task.state === "running"),
  );
  if (given.json) {
    console.log(JSON.stringify({ here, farm }, null, 2));
    return;
  }
  const lines = [`Agent turns here: ${here.running.length} running, at most ${here.cap} at once on this machine`];
  if (here.running.length > 0) {
    lines.push(table(here.running.map((one) => ({ id: one.short, project: one.name, working: one.line === undefined ? ago(one.since) : one.line, budget: one.budget === null ? "" : `$${one.budget}`, turn: turnOf(one) })), ["id", "project", "working", "turn", "budget"], ["working", "project", "turn"], width(), ["budget", "turn"]));
  }
  if (here.waiting.length > 0) {
    lines.push("", "Waiting to start here:");
    lines.push(table(here.waiting.map((one) => ({ id: one.short, project: one.name, since: ago(one.since), for: one.why })), ["id", "project", "since", "for"], ["for", "project"]));
  }
  if (farm.length > 0) {
    lines.push("", "On the farm:");
    lines.push(
      table(
        farm.map((task) => ({
          task: task.shortId,
          project: task.projectName ?? "",
          state: task.state,
          where: task.state === "queued" ? (task.why ?? "waiting for a machine") : (task.place ?? task.machine ?? ""),
          doing: task.state === "running" ? agentStep({ step: task.step ?? null, startedAt: task.startedAt ?? null }) : "",
          since: ago(task.startedAt ?? task.createdAt ?? null),
          turn: turnOf(task),
        })),
        ["task", "project", "state", "where", "since", "turn", "doing"],
        ["doing", "where", "project", "turn"],
        width(),
        ["turn", "where", "doing"],
      ),
    );
  }
  console.log(lines.join("\n"));
}
