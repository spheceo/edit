// Home keeps a small working set across stages. Seen belongs to the viewer,
// while the agent's result belongs to the project. Looking at a preview changes neither.
import type { ProjectStatus } from "./api";

export type CurrentProject = {
  key: string;
  title: string;
  at: number;
  channel?: string | null;
  mine: boolean;
  kind: "Edit" | "Script" | "Thumbnail" | "Idea";
  detail?: string;
  open: () => void;
  image?: string;
  script?: string;
  excerpt?: string;
  running?: string;
  attention?: string;
  finished?: number;
  comments?: number;
};

export function editActivity(state?: ProjectStatus) {
  const job = state?.importing;
  return {
    attention: state?.needs_input || job?.error ? "Needs your input" : undefined,
    running: state?.working ? "Agent editing" : job ? "Importing" : undefined,
    finished: state?.agent_finished_ms ?? undefined,
    comments: state?.feedback,
  };
}

export function runActivity(run: string | null, label: string) {
  return {
    running: run === "running" ? label : run === "queued" ? "Queued" : undefined,
    attention: run === "failed" ? "Run failed" : undefined,
  };
}

export function currentProjects(rows: CurrentProject[], seen: Record<string, number>, query: string) {
  const words = query.trim().toLowerCase();
  const matches = rows.filter(row => words ? row.title.toLowerCase().includes(words) : row.mine || seen[row.key] !== undefined);
  const recent = (row: CurrentProject) => Math.max(row.at, seen[row.key] ?? 0, row.finished ?? 0);
  const priority = (row: CurrentProject) => Number(Boolean(row.running || row.attention));
  matches.sort((a, b) => priority(b) - priority(a) || recent(b) - recent(a));
  return words ? matches : matches.slice(0, 5);
}
