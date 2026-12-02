// Which projects an export is waiting on right now: their removal pieces are taken first, in the order they were
// queued, ahead of projects nobody is waiting on (Nov 27, four Cuffed & Caught compilations on mandalorian: Gen Alpha's
// export waited on 14 LaMa stretches and 22 watermark cells queued behind 300 of the other three's, its edit otherwise
// done, while nobody waited on theirs yet).
//
// And the run each project's pieces are timed under (Sphe, Dec 2: know exactly how long each stage takes): a project's
// removal is one job, `edit timeline removal:<project>`, its looks, cells, tracks and finder reads stages of it.

import * as trace from "./trace.ts";

/** Projects with an export waiting on their pieces, and how many waits. */
const waiting = new Map<string, number>();

/** `id`'s export is waiting on its pieces until the returned function is called. */
export function waitedOn(id: string): () => void {
  waiting.set(id, (waiting.get(id) ?? 0) + 1);
  let released = false;
  return () => {
    if (released) return;
    released = true;
    const left = (waiting.get(id) ?? 1) - 1;
    if (left <= 0) waiting.delete(id);
    else waiting.set(id, left);
  };
}

export function isWaitedOn(id: string): boolean {
  return waiting.has(id);
}

/** The next piece off `queue`: the first one an export waits on, else the first one. */
export function takeNext<T extends { project: string }>(queue: T[]): T | undefined {
  if (queue.length === 0) return undefined;
  const at = waiting.size === 0 ? -1 : queue.findIndex((one) => waiting.has(one.project));
  return queue.splice(at >= 0 ? at : 0, 1)[0];
}

/**
 * `project`'s removal run, opened when there's none (removal_schedule.ts sets it: the run begins with the plan that
 * queued its first piece and ends once nothing is out); null where no schedule runs (tests of one worker).
 */
export const runs = { of: (_project: string): trace.Span | null => null };

/** What `project`'s removal work goes under now: the span it runs in when that's the project's, else its run. */
export function spanOf(project: string): trace.Span | null {
  const here = trace.current();
  return here !== null && here.kind === "removal" && here.subject === project && !here.ended ? here : runs.of(project);
}

/** Its stages are said in the log by what they're part of (each piece's line, the run's own): never on their own. */
export const SILENT = { silent: true } as const;
