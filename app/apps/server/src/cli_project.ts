// What a project has going on, in the `edit` command's words (project_state.ts is the server's side): `edit project`
// adds these lines under its footage and exports, `edit status` gives one block per project in flight, and
// `edit answer <p> <question> <value>` answers what its import asks.
//
//   edit answer <project> <question> <value>   another link for footage that couldn't come, skip/keep, or retry

import { ago, api, checkFlags, flags, resolveProject, wantHelp } from "./cli_client.ts";
import { agentStep } from "./turn_status.ts";

/** The server's `ProjectState` (project_state.ts), as the command reads it. */
export interface State {
  id: string;
  short: string;
  name: string;
  import: { state: string; done: number; total: number; line: string } | null;
  questions: { id: string; kind: string; asks: string; answers: string }[];
  /** `line`: its turn in words (turn_status.ts); absent from a server before #44. */
  agent: { running: boolean; since: number | null; line?: string | null; queued: number; budget: number | null; first: { at: number; why: string } | null };
  lock: { cloud: boolean; holder: string | null; here: boolean } | null;
  renders: string | null;
  /** Effect library copies being saved or failed; absent from a server before #117. */
  library?: string[];
  export: { state: string; progress: number; line: string } | null;
  share: string | null;
  waiting: string[];
}

/** A farm task of the project, for its lines (cli_farm.ts's `Task`, the fields read here). */
export interface ProjectTask {
  shortId: string;
  kind: string;
  state: string;
  projectId: string | null;
  progress: number;
  step: string | null;
  why: string | null;
  place?: string;
  machine: string | null;
  startedAt?: number | null;
}

export function getState(id: string): Promise<State> {
  return api<State>("GET", `/api/host/projects/${encodeURIComponent(id)}/state`);
}

/** The lines of what `state` has going on (none when it's quiet), farm tasks of it with them; indented by `pad`. */
export function stateLines(state: State, tasks: readonly ProjectTask[] = [], pad = ""): string[] {
  const lines: string[] = [];
  const say = (line: string) => lines.push(`${pad}${line}`);
  if (state.import !== null && state.import.state !== "done") say(`Import: ${state.import.line}`);
  const { agent } = state;
  if (agent.running) say(`Agent: ${agent.line ?? `working${agent.since === null ? "" : ` for ${ago(agent.since)}`}`}${agent.budget === null ? "" : ` (budget $${agent.budget})`}${agent.queued > 0 ? ` · ${agent.queued} message${agent.queued === 1 ? "" : "s"} queued` : ""}`);
  else if (agent.first !== null) say(`Agent: its first message waits (${agent.first.why})`);
  else if (agent.queued > 0) say(`Agent: ${agent.queued} message${agent.queued === 1 ? "" : "s"} queued`);
  if (state.lock !== null && state.lock.cloud && state.lock.holder !== null) say(`Lock: ${state.lock.here ? "held here" : `held by ${state.lock.holder}`}`);
  if (state.renders !== null) say(`Renders: ${state.renders}`);
  for (const line of state.library ?? []) say(`Library: ${line}`);
  if (state.export !== null) say(`Export: ${state.export.line}`);
  if (state.share !== null) say(`Share: ${state.share}`);
  for (const task of tasks.filter((one) => one.state === "queued" || one.state === "placed" || one.state === "running")) {
    const doing = task.kind === "agent" ? agentStep({ step: task.step, startedAt: task.startedAt ?? null }) : `${Math.round(task.progress * 100)}%${task.step ? ` ${task.step}` : ""}`;
    const where = task.state === "running" ? `${task.place ?? `on ${task.machine ?? "?"}`} · ${doing}` : task.state === "queued" ? (task.why ?? "waiting for a machine") : [task.place ?? `next on ${task.machine ?? "?"}`, task.why].filter((one) => typeof one === "string" && one !== "").join(" · ");
    say(`Farm: ${task.kind} ${task.shortId} ${task.state} · ${where}`);
  }
  for (const why of state.waiting) say(`Waiting: ${why}`);
  for (const question of state.questions) say(`Question ${question.id}: ${question.asks}\n${pad}  edit answer ${state.short} ${question.id} <${question.answers}>`);
  return lines;
}

/** The farm's tasks (none when the farm can't be read: it's never what a project's state waits on). */
export async function farmTasks(): Promise<ProjectTask[]> {
  try {
    return await api<ProjectTask[]>("GET", "/api/farm/tasks");
  } catch {
    return [];
  }
}

/**
 * `edit status`'s per-project part (#40): a block for each project with something going on here or on the farm, its
 * name and short id, then its lines. A farm task of a project not here is listed under its name alone.
 */
export async function inFlightLines(): Promise<{ projects: (State & { tasks: ProjectTask[] })[]; lines: string[] }> {
  const [{ projects }, tasks] = await Promise.all([api<{ projects: State[] }>("GET", "/api/host/inflight"), farmTasks()]);
  const live = tasks.filter((task) => task.state === "queued" || task.state === "placed" || task.state === "running");
  const out = projects.map((state) => ({ ...state, tasks: live.filter((task) => task.projectId === state.id) }));
  const lines: string[] = [];
  for (const state of out) lines.push(`${state.name} (${state.short})`, ...stateLines(state, state.tasks, "  "));
  const elsewhere = live.filter((task) => task.projectId === null || !projects.some((state) => state.id === task.projectId));
  for (const task of elsewhere) {
    const named = (task as ProjectTask & { projectName?: string | null }).projectName ?? task.projectId ?? "";
    lines.push(`${named}${task.projectId === null ? "" : " (on the farm)"}`, ...stateLines({ ...EMPTY, short: task.shortId }, [task], "  "));
  }
  if (lines.length > 0) lines.unshift("", "In flight:");
  return { projects: out, lines };
}

/** A project with nothing going on here (a farm task's own block). */
const EMPTY: State = { id: "", short: "", name: "", import: null, questions: [], agent: { running: false, since: null, queued: 0, budget: null, first: null }, lock: null, renders: null, library: [], export: null, share: null, waiting: [] };

const ANSWER_USAGE = "usage: edit answer <project> <question> <value>  (edit project <p> lists its questions)";

/** `edit answer <project> <question> <value>`. */
export async function run(args: string[]): Promise<void> {
  const given = flags(args);
  if (wantHelp(given)) {
    console.log(ANSWER_USAGE);
    return;
  }
  checkFlags(given, [], ANSWER_USAGE);
  const [project, question, ...value] = given.rest;
  if (project === undefined || question === undefined || value.length === 0) throw new Error(ANSWER_USAGE);
  const found = await resolveProject(project);
  const done = await api<{ done: string }>("POST", `/api/host/projects/${encodeURIComponent(found.id)}/answer`, { question, value: value.join(" ") });
  console.log(given.json ? JSON.stringify(done, null, 2) : `${found.name} (${found.shortId}): ${done.done}`);
}
