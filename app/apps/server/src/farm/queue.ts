// Where each of the farm's tasks stands in its machine's line, for `edit tasks` and `edit status` (#40, Dec 1: two
// exports each answered a task id, and nothing said whether they ran side by side, one after the other, or where):
// "2nd on kenobi, after l6ihm", when it should start and end, and what the machine waits on (someone using it, its
// memory, its disk). Worked out on Edit's side from what Convex answers (the tasks, the machines' heartbeats): Convex
// places, this only reads. A machine renders one export, review or chunk at a time (a boat cluster its slots);
// an agent turn runs beside them.

/** A task as Convex's `tasks` query answers it (the fields read here). */
export interface QueueTask {
  shortId: string;
  kind: string;
  state: string;
  machine: string | null;
  progress: number;
  createdAt: number;
  startedAt: number | null;
  endedAt: number | null;
  why: string | null;
}

/** A machine as Convex's `machines` query answers it (the fields read here). */
export interface QueueMachine {
  name: string;
  status: string;
  headroom: { heavy?: boolean; small?: boolean; why?: string } | null;
}

export interface Place {
  /** 1 for the next to start there (or the one running), 2 behind it… */
  position: number;
  machine: string;
  /** The short id of the task just ahead of it there. */
  after: string | null;
  /** Seconds until it should start (0 running), null when nothing's measured. */
  startsIn: number | null;
  /** Seconds until it should be done, null when nothing's measured. */
  doneIn: number | null;
  /** What the machine waits on before it takes it (someone at it, memory, disk), when it does. */
  waits: string | null;
}

const RENDERS = new Set(["export", "review", "export-chunk", "clean", "frames", "clip"]);
const heavy = (kind: string) => kind === "export" || kind === "review" || kind === "clean" || kind === "clip";

/** Seconds a task of `kind` has taken lately (the mean of the last few done), null when none has. */
export function typical(tasks: readonly QueueTask[], kind: string): number | null {
  const took = tasks
    .filter((t) => t.kind === kind && t.state === "done" && t.startedAt !== null && t.endedAt !== null && t.endedAt > t.startedAt)
    .sort((a, b) => b.endedAt! - a.endedAt!)
    .slice(0, 5)
    .map((t) => (t.endedAt! - t.startedAt!) / 1000);
  return took.length === 0 ? null : took.reduce((sum, s) => sum + s, 0) / took.length;
}

/** Seconds left of a running task, from how far it is and how long it's run; null too early to tell. */
export function left(t: QueueTask, now: number): number | null {
  if (t.state !== "running" || t.startedAt === null) return null;
  const ran = (now - t.startedAt) / 1000;
  if (t.progress < 0.02 || ran < 5) return null;
  return (ran * (1 - t.progress)) / t.progress;
}

/** Each running or placed task's place in its machine's line (keyed by short id). */
export function places(tasks: readonly QueueTask[], machines: readonly QueueMachine[], now = Date.now()): Map<string, Place> {
  const out = new Map<string, Place>();
  const byMachine = new Map<string, QueueTask[]>();
  for (const t of tasks) {
    if (t.machine === null || (t.state !== "running" && t.state !== "placed")) continue;
    const line = byMachine.get(t.machine) ?? [];
    line.push(t);
    byMachine.set(t.machine, line);
  }
  for (const [name, line] of byMachine) {
    const machine = machines.find((m) => m.name === name) ?? null;
    // Renders go one at a time, running first then the placed oldest first; agent turns each start as they're placed.
    const renders = line.filter((t) => RENDERS.has(t.kind)).sort((a, b) => Number(b.state === "running") - Number(a.state === "running") || a.createdAt - b.createdAt);
    let at: number | null = 0;
    renders.forEach((t, i) => {
      const own = t.state === "running" ? left(t, now) : typical(tasks, t.kind);
      const startsIn = t.state === "running" ? 0 : at;
      const doneIn = startsIn === null || own === null ? null : startsIn + own;
      out.set(t.shortId, { position: i + 1, machine: name, after: i === 0 ? null : renders[i - 1]!.shortId, startsIn, doneIn, waits: t.state === "placed" ? waitsOn(machine, t.kind) : null });
      at = doneIn;
    });
    // An agent turn has no measure of how far it is (#44: its 10% gave "done ~4 h 32 min" for a 34-minute turn): no end
    // is guessed for it; its step says how long it has run and what the agent last said (turn_status.ts).
    for (const t of line.filter((one) => !RENDERS.has(one.kind))) {
      const own = t.state === "running" && t.kind !== "agent" ? left(t, now) : null;
      out.set(t.shortId, { position: 1, machine: name, after: null, startsIn: t.state === "running" ? 0 : null, doneIn: own, waits: t.state === "placed" ? waitsOn(machine, t.kind) : null });
    }
  }
  return out;
}

/** What `machine` waits on before it takes a task of `kind`: its heartbeat's no, with why; null when it would now. */
function waitsOn(machine: QueueMachine | null, kind: string): string | null {
  if (machine === null) return null;
  if (machine.status === "down") return `${machine.name} is down`;
  const room = machine.headroom;
  if (room === null) return null;
  const may = heavy(kind) ? room.heavy : room.small;
  return may === false ? (room.why ?? "it's busy") : null;
}

/** 1st, 2nd, 3rd, 4th… */
export function ordinal(n: number): string {
  const teen = n % 100 >= 11 && n % 100 <= 13;
  const suffix = teen ? "th" : (["th", "st", "nd", "rd"][n % 10] ?? "th");
  return `${n}${suffix}`;
}

/** "~12 min", "~1 h 5 min", "<1 min". */
export function about(seconds: number): string {
  if (seconds < 60) return "<1 min";
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `~${minutes} min`;
  return `~${Math.floor(minutes / 60)} h${minutes % 60 === 0 ? "" : ` ${minutes % 60} min`}`;
}

/** A task's place in words: "2nd on kenobi, after l6ihm · starts ~12 min · done ~40 min · waits: in use (idle 3 of 15 minutes)". */
export function placeLine(t: { state: string }, place: Place): string {
  const head = t.state === "running" ? `on ${place.machine}` : `${ordinal(place.position)} on ${place.machine}${place.after === null ? "" : `, after ${place.after}`}`;
  const when = [
    ...(t.state !== "running" && place.startsIn !== null && place.startsIn > 0 ? [`starts ${about(place.startsIn)}`] : []),
    ...(place.doneIn !== null ? [`done ${about(place.doneIn)}`] : []),
  ];
  return [head, ...when, ...(place.waits === null ? [] : [`waits: ${place.waits}`])].join(" · ");
}
