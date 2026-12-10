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

const released = new Set<() => void>();

/** Called on every release: the scheduler looks again at the renders and cleans it held back. */
export function onRelease(listener: () => void): void {
  released.add(listener);
}

export function release(project: string): void {
  if (!held.delete(project)) return;
  for (const listener of released) listener();
}

export function paused(project: string): boolean {
  return held.has(project);
}

export function reset(): void {
  held.clear();
}
