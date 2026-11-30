// STUB of agent 2's `farm/demand.ts` (the farm spec's interface, exactly): what the cluster's queue wants of the
// farm, read by the boat provider (boat.ts) to scale its machines. Agent 2's version, from the task queue, replaces
// this file when the farm merges; until then the queue is empty and boat starts nothing.

export function queueDemand(): { chunkTasksWaiting: number; chunkSecondsWaiting: number; ownMachinesFree: number } {
  return { chunkTasksWaiting: 0, chunkSecondsWaiting: 0, ownMachinesFree: 0 };
}
