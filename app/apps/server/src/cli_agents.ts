// `edit agents`: the agent turns running and waiting, here and on the farm (#40, Dec 1: `edit do` on two projects
// started two full agents on one 8 GB machine, and nothing listed them).
//
//   edit agents        here: each turn running (project, for how long, its budget) and the most this machine runs
//                      at once (agent_slots.ts: from its memory); the first messages waiting for their import or a
//                      slot; then the farm's agent tasks, queued or running, and where

import { ago, api, flags, table } from "./cli_client.ts";
import { farmTasks } from "./cli_project.ts";
import { agentStep } from "./turn_status.ts";

type Here = {
  cap: number;
  /** `line`: the turn in words (turn_status.ts); absent from a server before #44. */
  running: { project: string; short: string; name: string; since: number | null; line?: string; budget: number | null }[];
  waiting: { project: string; short: string; name: string; since: number; why: string }[];
};

const cut = (text: string, most: number) => (text.length > most ? `${text.slice(0, most - 1)}…` : text);

/** `edit agents` (`args` after the command's name). */
export async function run(args: string[]): Promise<void> {
  const given = flags(args);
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
    lines.push(table(here.running.map((one) => ({ id: one.short, project: cut(one.name, 40), working: one.line === undefined ? ago(one.since) : cut(one.line, 120), budget: one.budget === null ? "" : `$${one.budget}` })), ["id", "project", "working", "budget"]));
  }
  if (here.waiting.length > 0) {
    lines.push("", "Waiting to start here:");
    lines.push(table(here.waiting.map((one) => ({ id: one.short, project: cut(one.name, 40), since: ago(one.since), for: one.why })), ["id", "project", "since", "for"]));
  }
  if (farm.length > 0) {
    lines.push("", "On the farm:");
    lines.push(
      table(
        farm.map((task) => ({
          task: task.shortId,
          project: cut(task.projectName ?? "", 32),
          state: task.state,
          where: task.state === "queued" ? (task.why ?? "waiting for a machine") : (task.place ?? task.machine ?? ""),
          doing: task.state === "running" ? cut(agentStep({ step: task.step ?? null, startedAt: task.startedAt ?? null }), 110) : "",
          since: ago(task.startedAt ?? task.createdAt ?? null),
        })),
        ["task", "project", "state", "where", "since", "doing"],
      ),
    );
  }
  console.log(lines.join("\n"));
}
