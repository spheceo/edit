// Which projects' agent work is paused (#134). Pause is deliberately a hold,
// not a lost conversation: the running turn is interrupted after its current
// tool call and its queued messages stay; resume starts a new turn on the same
// Claude thread, told to carry on. While held, the scheduler does not start
// that project's queued renders or cleans; work already running (an export,
// a render mid-flight) finishes rather than being thrown away and paid for
// again.
const held = new Set<string>();

export function hold(project: string): void {
  held.add(project);
}

export function release(project: string): void {
  held.delete(project);
}

export function paused(project: string): boolean {
  return held.has(project);
}

export function reset(): void {
  held.clear();
}
