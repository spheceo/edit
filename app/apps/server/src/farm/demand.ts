// What the farm's queue wants, for boat's provider (farm/boat.ts) to scale its
// machines to: chunk tasks waiting (and their seconds of video), and how many
// of the person's own machines are free for them. Read from Convex
// (editFarm:demand) at the worker's heartbeats, but only while something has
// asked in the last WANTED_MS, so machines nobody scales from don't ask.

/** Asked for within this long: refreshed at each heartbeat. */
const WANTED_MS = 5 * 60_000;

export type Demand = { chunkTasksWaiting: number; chunkSecondsWaiting: number; ownMachinesFree: number };

let latest: Demand = { chunkTasksWaiting: 0, chunkSecondsWaiting: 0, ownMachinesFree: 0 };
let wanted = 0;

/** The latest answer (zeros until the first heartbeat after the first ask). `chunkSecondsWaiting` is seconds of video. */
export function queueDemand(): Demand {
  wanted = Date.now();
  return latest;
}

/** Whether the next heartbeat should refresh it. */
export function demandWanted(now = Date.now()): boolean {
  return wanted > 0 && now - wanted < WANTED_MS;
}

export function noteDemand(value: Demand): void {
  latest = value;
}
