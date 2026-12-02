// Whether a project's agent turn is blocked now on work it waits for and doesn't do itself (renders, an export): the
// agent slot it holds is then lent (agent_slots.ts, #48 part 4).

/** The projects whose turn is blocked now on work it waits for, with how many such waits are open (a tool's calls may overlap). */
const waiting = new Map<string, number>();

/** Runs `work`, a wait of `project`'s turn on work it doesn't do itself (renders, an export), its agent slot lent meanwhile (agent_slots.ts). */
export async function whileWaiting<T>(project: string, work: () => Promise<T>): Promise<T> {
  waiting.set(project, (waiting.get(project) ?? 0) + 1);
  try {
    return await work();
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
