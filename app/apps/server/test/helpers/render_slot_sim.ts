// A moved-clock simulation of effect renders taking turns with the render slot (#73): the real `Turns`
// (render_turns.ts) driven the way effects.ts `renderNow` and `drawAndJoin` drive it. A render asks for the slot, pays
// `loadMs` when its turn begins (its pages opened and loaded again), draws a chunk at a time, asks `shouldYield` at each
// chunk's end once it has drawn one, and when it gives way asks again (keeping its chunks: no frame is drawn twice, as
// `drawAndJoin` goes on from them). Events at set times change who's waited on or worked on. Nothing real is drawn.

import { Turns, type Turn } from "../../src/render_turns.ts";

export interface SimRender {
  name: string;
  project: string;
  frames: number;
  /** When it first asks for the slot (ms on the sim's clock; before 0 for a backlog already waiting). */
  askedAt?: number;
  urgent?: boolean;
  active?: boolean;
}

interface Live extends Required<SimRender> {
  drawn: number;
  seen: { turn: Turn | null };
  asked: boolean;
  done: boolean;
  finishedAt: number | null;
  turns: number;
}

export interface SimEvent {
  at: number;
  run: (renders: Map<string, Live>, now: number) => void;
}

export interface SimOptions {
  /** Frames a second a render draws while it holds the slot (kenobi's court screens: 7-9, #48). */
  fps?: number;
  /** Frames in a chunk (`chunkFrames`: 60 at 1080p30). */
  chunk?: number;
  /** A turn's cost before its first frame: its pages opened and loaded again. */
  loadMs?: number;
  sliceMs?: number;
  ageMs?: number;
  untilMs?: number;
}

export interface SimResult {
  now: number;
  /** Turns that ended with the render not done (it gave way). */
  handoffs: number;
  /** Turns begun (each one loads its pages). */
  turns: number;
  /** Time spent loading pages beyond each render's first turn: the handoffs' cost. */
  reloadMs: number;
  /** Turns, in order: who held the slot and from when. */
  order: { name: string; project: string; at: number }[];
  /** Times a project's slot went from one of its renders to another of its own before the first was done. */
  alternations: Record<string, number>;
  finishedAt: Record<string, number | null>;
  drawn: Record<string, number>;
}

const settle = async () => {
  for (let i = 0; i < 4; i++) await Promise.resolve();
};

export async function simulate(list: SimRender[], events: SimEvent[] = [], options: SimOptions = {}): Promise<SimResult> {
  const fps = options.fps ?? 8;
  const chunk = options.chunk ?? 60;
  const loadMs = options.loadMs ?? 15_000;
  const until = options.untilMs ?? 24 * 3600_000;
  const renders = new Map<string, Live>();
  for (const one of list) renders.set(one.name, { askedAt: 0, urgent: false, active: false, ...one, drawn: 0, seen: { turn: null }, asked: false, done: false, finishedAt: null, turns: 0 });
  let now = Math.min(0, ...[...renders.values()].map((one) => one.askedAt));
  const turns = new Turns({ sliceMs: options.sliceMs ?? 5 * 60_000, ageMs: options.ageMs ?? 5 * 60_000, now: () => now }, () => new Error("dropped"));
  const ask = (render: Live, first: number) => {
    const seen = { turn: null as Turn | null };
    render.seen = seen;
    void turns.take({ project: render.project, urgent: () => render.urgent, stale: () => false, active: () => render.active, order: first }).then((turn) => (seen.turn = turn));
  };
  // Each render's first ask numbered, as renderNow numbers them (`order`), kept across its turns.
  let asks = 0;
  const firstOf = new Map<Live, number>();
  const pending = [...events, ...[...renders.values()].map((render) => ({ at: render.askedAt, run: () => ((render.asked = true), firstOf.set(render, ++asks), ask(render, asks)) }))].sort((a, b) => a.at - b.at);
  const fire = () => {
    while (pending.length > 0 && pending[0]!.at <= now) pending.shift()!.run(renders, now);
  };
  const order: SimResult["order"] = [];
  const alternations: Record<string, number> = {};
  const lastOf = new Map<string, Live>();
  let handoffs = 0;
  let count = 0;
  let reloadMs = 0;
  fire();
  await settle();
  while (now < until) {
    fire();
    await settle();
    const holder = [...renders.values()].find((one) => !one.done && one.seen.turn !== null);
    if (holder === undefined) {
      if ([...renders.values()].every((one) => one.done)) break;
      if (pending.length === 0) break;
      now = pending[0]!.at;
      continue;
    }
    const turn = holder.seen.turn!;
    const last = lastOf.get(holder.project);
    if (last !== undefined && last !== holder && !last.done) alternations[holder.project] = (alternations[holder.project] ?? 0) + 1;
    lastOf.set(holder.project, holder);
    if (holder.turns > 0) reloadMs += loadMs;
    holder.turns += 1;
    count += 1;
    order.push({ name: holder.name, project: holder.project, at: now });
    now += loadMs;
    let drawnThisTurn = 0;
    for (;;) {
      fire();
      if (holder.drawn >= holder.frames) break;
      if (drawnThisTurn > 0 && turn.shouldYield()) break;
      const n = Math.min(chunk, holder.frames - holder.drawn);
      now += (n / fps) * 1000;
      holder.drawn += n;
      drawnThisTurn += 1;
    }
    holder.seen = { turn: null };
    if (holder.drawn >= holder.frames) {
      holder.done = true;
      holder.finishedAt = now;
      turn.release();
    } else {
      handoffs += 1;
      // As renderNow does: the slot let go, then asked again (the same render, so the same first ask).
      turn.release();
      ask(holder, firstOf.get(holder)!);
    }
  }
  const finishedAt: Record<string, number | null> = {};
  const drawn: Record<string, number> = {};
  for (const render of renders.values()) {
    finishedAt[render.name] = render.finishedAt;
    drawn[render.name] = render.drawn;
  }
  return { now, handoffs, turns: count, reloadMs, order, alternations, finishedAt, drawn };
}
