// The farm's worker, on every prod Edit (serve.ts starts it; a dev or trial
// server never takes farm work). Every BEAT_MS it heartbeats this machine to
// Convex (editFarm:heartbeat): its headroom (headroom.ts), the footage it
// holds (footage_map.ts), build, encoders, speeds, and whether its Claude is
// signed in. It watches what's placed on it (editFarm:mine, live) and claims
// it in one Convex mutation when headroom allows: heavy work only when
// mayRun("heavy"), small work when mayRun("small"); battery takes nothing.
// While a task runs its lease is renewed every RENEW_MS with how far it is;
// a renewal refused (cancelled, moved, its lease gone) or the task gone from
// `mine` stops it at once. When the person comes back (onHeadroomChange and
// mayRun says no), what they'd feel is given back to the queue without
// counting an attempt (`Yield`). A failure is reported and Convex tries it on
// another machine, unless it's `Final` (the project's gone). Lines a task
// logs go up in batches every LOG_MS. A kicked machine stops for good. Signed
// out (or the sign-in ended: a kick ends it too), what runs here stops, the
// watch goes, and it does nothing (no beat, no claim, no line in the log)
// until someone signs in again.

import * as diag from "../diag.ts";
import type { Backend } from "./backend.ts";

/** How often this machine says it's up, with its headroom. */
export const BEAT_MS = 15_000;
/** How often a running task's lease is renewed (Convex lets it run out after 90 s). */
export const RENEW_MS = 30_000;
/** How often a task's log lines go up. */
const LOG_MS = 5_000;
/** The most lines one task sends. */
const LOG_MAX = 2_000;
/** A run this young isn't stopped for missing from `mine` (that answer may be from before its claim). */
const FRESH_MS = 2_000;
/** After the watch for work ends with an error, it's made again after this. */
const REWATCH_MS = 60_000;

/** A task as `claim` hands it over. */
export interface Claimed {
  taskId: string;
  shortId: string;
  owner: string;
  ownerName?: string;
  kind: "agent" | "export" | "export-chunk" | "review" | "clean" | "frames" | "clip" | "thumb" | "command";
  projectId?: string;
  projectName?: string;
  what: string;
  args: string;
  parent?: string;
  chunkKey?: string;
  build?: string;
  encoder?: string;
  split?: boolean;
  needs: "small" | "heavy";
  estimates: { seconds: number; memoryBytes: number; footageBytes: number };
  /** Failed attempts before this one. */
  attempts?: number;
}

/** What a running task is given: its stop, and ways to say how it's going. */
export interface TaskIo {
  signal: AbortSignal;
  progress(fraction: number, step?: string): void;
  log(line: string): void;
  /** It only waits now (an export on its chunks): the person coming back doesn't give it up. */
  waiting(on: boolean): void;
}

/** Given back to the queue without counting an attempt: the person came back, the project's lock is held. */
export class Yield extends Error {}
/** Not tried again anywhere: it can't work (the project is gone). */
export class Final extends Error {}

export interface Deps {
  backend: Backend;
  machineId: string;
  /** The heartbeat's arguments now. */
  beat(): Promise<Record<string, unknown>>;
  mayRun(size: "small" | "heavy", memoryBytes?: number): { ok: true } | { ok: false; why: string };
  onHeadroomChange(fn: () => void): () => void;
  execute(task: Claimed, io: TaskIo): Promise<unknown>;
  /** Removed from the farm (kicked): what this machine runs beside the worker ends too (a boat cluster, boat.ts). */
  onRemoved?(): void;
  /** Each beat, after the heartbeat (the demand's refresh, demand.ts). */
  afterBeat?(): Promise<void>;
  /** Whether someone is signed in here (none: no beat, no claim). */
  signedIn?(): boolean;
  /** Tests make these short. */
  every?: { beatMs?: number; renewMs?: number; logMs?: number };
}

interface Run {
  task: Claimed;
  began: number;
  stop: AbortController;
  /** Why it was stopped from here: "gone" (cancelled or moved: Convex has it already), or "yield" with the reason. */
  why: { kind: "gone" } | { kind: "yield"; said: string } | null;
  progress: number;
  step: string | undefined;
  waiting: boolean;
  lines: { at: number; line: string }[];
  sent: number;
}

export class Worker {
  readonly running = new Map<string, Run>();
  private claiming = false;
  private again = false;
  private stopped = false;
  private watching: (() => void) | null = null;
  private timers: ReturnType<typeof setInterval>[] = [];
  private unhear: (() => void) | null = null;
  private lastWarn = 0;
  private beating: Promise<void> | null = null;

  constructor(private readonly deps: Deps) {}

  start(): void {
    this.timers.push(setInterval(() => void this.beat(), this.deps.every?.beatMs ?? BEAT_MS));
    for (const timer of this.timers) timer.unref?.();
    this.unhear = this.deps.onHeadroomChange(() => {
      this.yieldIfBusy();
      void this.claim();
    });
    void this.beat();
  }

  stop(): void {
    this.stopped = true;
    for (const timer of this.timers) clearInterval(timer);
    this.timers = [];
    this.watching?.();
    this.watching = null;
    this.unhear?.();
    for (const run of this.running.values()) this.end(run, { kind: "gone" });
  }

  /** Edit quitting or restarting: what runs here goes back to the queue now, no attempt counted (else its lease runs out and counts one). */
  async releaseAll(why: string): Promise<void> {
    const runs = [...this.running.values()];
    this.stop();
    await Promise.all(
      runs.map((run) =>
        this.deps.backend.mutation("release", { machineId: this.deps.machineId, taskId: run.task.taskId, why, small: false, heavy: false }).catch((error: unknown) => diag.warn("farm", `giving ${run.task.shortId} back: ${diag.messageOf(error)}`)),
      ),
    );
  }

  /** Nobody signed in here: nothing to say or take as nobody. */
  private away(): boolean {
    return this.deps.signedIn?.() === false;
  }

  /** The sign-in ended (signed out, or kicked: accounts.ts): what runs here stops and the watch goes; the beats wait, quietly, for a sign-in. */
  signedOut(): void {
    if (this.stopped) return;
    this.watching?.();
    this.watching = null;
    for (const run of this.running.values()) this.end(run, { kind: "gone" });
    diag.info("farm", "signed out: this machine takes no farm work until someone signs in");
  }

  /** One heartbeat (one at a time); the watch for work starts after the first that lands. */
  beat(): Promise<void> {
    this.beating ??= (async () => {
      if (this.stopped || this.away()) return;
      try {
        await this.deps.backend.mutation("heartbeat", await this.deps.beat());
        if (this.watching === null) this.watch();
        await this.deps.afterBeat?.();
        void this.claim();
      } catch (error) {
        this.failed(error);
      }
    })().finally(() => (this.beating = null));
    return this.beating;
  }

  private failed(error: unknown): void {
    const said = diag.messageOf(error);
    if (/removed this machine/i.test(said)) {
      diag.warn("farm", `${said} It takes no more work.`);
      this.stop();
      this.deps.onRemoved?.();
      return;
    }
    // Offline or signed out: said once a few minutes, not every beat.
    if (Date.now() - this.lastWarn > 5 * 60_000) {
      this.lastWarn = Date.now();
      diag.warn("farm", said);
    }
  }

  private watch(): void {
    this.watching = this.deps.backend.watch<(Claimed & { state: string; machine?: string })[]>(
      "mine",
      { machineId: this.deps.machineId },
      (tasks) => this.onMine(tasks),
      (error) => {
        this.watching = null;
        this.failed(error);
        if (this.stopped) return;
        // Made again after REWATCH_MS (or at the next beat that lands, whichever is later).
        const timer = setTimeout(() => {
          if (!this.stopped && !this.away() && this.watching === null) this.watch();
        }, REWATCH_MS);
        timer.unref?.();
      },
    );
  }

  /** What's placed on and running here, as Convex has it now. */
  onMine(tasks: (Claimed & { state: string; machine?: string })[]): void {
    const mine = new Set(tasks.filter((t) => t.state === "running" && t.machine === this.deps.machineId).map((t) => t.taskId));
    // A run just claimed may meet an answer from before its claim: its renewal settles it instead.
    for (const run of this.running.values()) if (!mine.has(run.task.taskId) && Date.now() - run.began > FRESH_MS) this.end(run, { kind: "gone" });
    if (tasks.some((t) => t.state === "placed")) void this.claim();
  }

  /** Claims what it may start now, one at a time, until Convex has nothing for it. */
  async claim(): Promise<void> {
    if (this.stopped || this.away()) return;
    if (this.claiming) {
      this.again = true;
      return;
    }
    this.claiming = true;
    try {
      do {
        this.again = false;
        // Ends when Convex answers null (nothing placed here it may start) or this machine is busy.
        for (;;) {
          const small = this.deps.mayRun("small").ok;
          const heavy = this.deps.mayRun("heavy").ok;
          if (!small && !heavy) break;
          const task = await this.deps.backend.mutation<Claimed | null>("claim", { machineId: this.deps.machineId, small, heavy });
          if (task === null || this.stopped) break;
          this.run(task);
        }
      } while (this.again && !this.stopped);
    } catch (error) {
      this.failed(error);
    } finally {
      this.claiming = false;
    }
  }

  /** The person came back: what they'd feel goes back to the queue. */
  yieldIfBusy(): void {
    for (const run of this.running.values()) {
      if (run.waiting) continue;
      const may = this.deps.mayRun(run.task.needs, run.task.estimates.memoryBytes);
      if (!may.ok) this.end(run, { kind: "yield", said: may.why });
    }
  }

  private end(run: Run, why: NonNullable<Run["why"]>): void {
    if (run.why !== null) return;
    run.why = why;
    run.stop.abort(new Error(why.kind === "yield" ? why.said : "cancelled or moved"));
  }

  private run(task: Claimed): void {
    const run: Run = { task, began: Date.now(), stop: new AbortController(), why: null, progress: 0, step: undefined, waiting: false, lines: [], sent: 0 };
    this.running.set(task.taskId, run);
    const { backend, machineId } = this.deps;
    const io: TaskIo = {
      signal: run.stop.signal,
      progress: (fraction, step) => {
        run.progress = Math.min(1, Math.max(0, fraction));
        if (step !== undefined) run.step = step;
      },
      log: (line) => {
        if (run.sent + run.lines.length < LOG_MAX) run.lines.push({ at: Date.now(), line });
      },
      waiting: (on) => {
        run.waiting = on;
      },
    };
    const flush = async () => {
      const lines = run.lines.splice(0);
      if (lines.length === 0) return;
      run.sent += lines.length;
      await backend.mutation("log", { machineId, taskId: task.taskId, lines }).catch((error: unknown) => diag.warn("farm", `${task.shortId}'s log: ${diag.messageOf(error)}`));
    };
    const renew = setInterval(() => {
      void backend
        .mutation<{ ok: boolean }>("renew", { machineId, taskId: task.taskId, progress: run.progress, ...(run.step === undefined ? {} : { step: run.step }) })
        .then((answer) => {
          if (!answer.ok) this.end(run, { kind: "gone" });
        })
        .catch((error: unknown) => this.failed(error));
    }, this.deps.every?.renewMs ?? RENEW_MS);
    const logs = setInterval(() => void flush(), this.deps.every?.logMs ?? LOG_MS);
    renew.unref?.();
    logs.unref?.();
    io.log(`started on ${machineId.slice(0, 8)}: ${task.what}`);
    diag.info("farm", `${task.shortId} (${task.kind}${task.projectName ? ` of "${task.projectName}"` : ""}) started here`);
    void (async () => {
      let outcome: { ok: true; result: unknown } | { ok: false; error: unknown };
      try {
        outcome = { ok: true, result: await this.deps.execute(task, io) };
      } catch (error) {
        outcome = { ok: false, error };
      }
      clearInterval(renew);
      clearInterval(logs);
      try {
        if (run.why?.kind === "gone") {
          diag.info("farm", `${task.shortId} stopped here: cancelled or moved`);
          return;
        }
        if (run.why?.kind === "yield" || (!outcome.ok && outcome.error instanceof Yield)) {
          const said = run.why?.kind === "yield" ? run.why.said : diag.messageOf((outcome as { error: unknown }).error);
          io.log(`given back: ${said}`);
          await flush();
          await backend.mutation("release", { machineId, taskId: task.taskId, why: said, small: this.deps.mayRun("small").ok, heavy: this.deps.mayRun("heavy").ok });
          diag.info("farm", `${task.shortId} given back to the queue: ${said}`);
          return;
        }
        if (outcome.ok) {
          io.log("done");
          await flush();
          await backend.mutation("finish", { machineId, taskId: task.taskId, ok: true, result: JSON.stringify(outcome.result ?? null) });
          diag.info("farm", `${task.shortId} done here`);
        } else {
          const said = diag.messageOf(outcome.error);
          io.log(`failed: ${said}`);
          await flush();
          await backend.mutation("finish", { machineId, taskId: task.taskId, ok: false, error: said, retry: !(outcome.error instanceof Final) });
          diag.warn("farm", `${task.shortId} failed here: ${said}`);
        }
      } catch (error) {
        // Its lease runs out and Convex gives it to another machine.
        this.failed(error);
      } finally {
        this.running.delete(task.taskId);
        void this.claim();
      }
    })();
  }

  /** What this machine is doing, for awake.ts and `edit status`. */
  busy(): string | null {
    const runs = [...this.running.values()];
    if (runs.length === 0) return null;
    return `farm: ${runs.map((run) => `${run.task.kind} ${run.task.shortId}`).join(", ")}`;
  }
}
