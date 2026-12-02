// How long each stage of Edit's work took, exactly (Sphe, Dec 2: "are we able to … track exactly how long each little
// stage took … choose categories of things to pull so we know EXACTLY how long things take, EXACTLY what steps are
// taking"). A piece of work is a JOB (an export, an agent turn, a farm task); its stages are SPANS nested under it.
// Every span is written when it ends, fast ones too, as one JSON line in `<home>/logs/timings.jsonl` (rotated 16 MB ×
// 5, sent to the team's cloud with the log by log_ship.ts), and read back by `edit timeline <job>` (a waterfall),
// `edit timings` (per stage: count, median, p90, worst, waiting vs working) and `edit logs --job` (trace_read.ts).
// The human log keeps one line per job as it ends (its id, outcome, time, what it waited on, where the time went),
// and a line for a stage that failed or took 2 s or more, as before.
//
// Adopting it (the second wave: renders, imports, uploads, cloud):
//
//   import * as trace from "./trace.ts";
//
//   // A job: its kind is the category `edit timings --category` picks, its id the one `edit timeline` takes.
//   // Reuse an id the work already has (a jobs.json key, a farm task's short id); `subject` is the project (or file).
//   const job = trace.job("render", "effect render", { id: `render-${key}`, key: `effect:${key}`, subject: projectId, title: name });
//   try {
//     await trace.within(job, async () => {
//       await trace.wait("the render slot", () => slot.take());       // waiting, said as what for
//       const frames = await trace.step("draw", () => draw(), { attrs: { frames: 300 } });
//       trace.attrs({ bytes: size });                                    // onto the current span
//     });
//     job.end();
//   } catch (error) {
//     job.fail(error);                                                  // cancelled when it was a cancel
//     throw error;
//   }
//
// - `trace.step(name, fn)` / `trace.wait(what, fn)` time `fn` under the CURRENT span (AsyncLocalStorage: it follows
//   awaits, timers and promise callbacks); with no current span they just run `fn`, so a shared helper can always call
//   them. Its outcome is fn's: thrown is failed (or cancelled, for a cancel or Stop), returned is ok.
// - Work that hops somewhere the context doesn't follow (a queue's callback run later from another caller, a native
//   callback, an HTTP call to our own routes) carries the span explicitly: `trace.within(span, fn)`, or for a request
//   to this server the `x-edit-span` header (`trace.headers()`): http/server.ts runs the route inside that span.
// - A span marked waiting for part of its life: `span.waiting("the encoder")` … `span.working()`. A wait is its own
//   span (`trace.wait`) where it's one call. Waiting rolls up: a job's wait is all its stages' waits (by what), and
//   work is its time less that.
// - A hot loop (a frame, a chunk's frames) is never a span each: `const t = span.tally("decode")`, `t.add(ms, waitMs)`,
//   written as one span with n, total and worst when its parent ends.
// - A job inside another (an export a farm task asked for) is a job of its own, with the other's span as its parent:
//   `edit timeline <its id>` shows it alone, the outer job's timeline shows it nested.
// - `trace.find(kind, subject)` is the job of that kind on that project open now (a tool call finds its turn by it);
//   `trace.latest(kind, subject)` the latest, ended too (the end-of-turn check is under the turn it checks).
// - Work timed somewhere else (a child process, the engine) is told after it ends: `span.record(name, ms, outcome,
//   reason, attrs)`. The engine's own timings of a project (Rust `log::span`/`time_on` with the project's id) land
//   under that project's open job of the same kind as their area, or where `trace.engineInto(subject, span)` points.
// - `quiet`: a job said in the log only when it fails or is slow; `silent`: never (its caller logs it already).
// - A `diag.timeOnAsync` call site becomes a stage with `trace.timed(area, table, name, subject, fn)`: under a span its
//   time is in the timings and its job's line (no "took" line of its own), with none it's said as before.
// - Attrs are small numbers and words (frames, bytes, model, tokens, usd), never text a person wrote.

import { AsyncLocalStorage } from "node:async_hooks";
import * as fs from "node:fs";

import * as diag from "./diag.ts";
import { join } from "./paths.ts";

/** The timings file in `<home>/logs/`, and how it's set aside: as edit.log is (diag.ts), larger. */
export const FILE = "timings.jsonl";
export const rotation = { bytes: 16 << 20, kept: 5 };
/** A request to this server carrying a span (farm/run.ts `local`) runs its route inside it (http/server.ts). */
export const HEADER = "x-edit-span";
/** A stage this long or longer is said in the human log (diag.ts `SLOW_MS`). */
const SLOW_MS = 2000;
/** How far a stage told after it ended may stray from the one holding it (the native log's hop to this thread). */
const TOLD_SLACK_MS = 50;
/** Spans written at most this often; more than this many waiting and they're written at once. */
const FLUSH_MS = 1000;
const FLUSH_MOST = 2000;

export type Outcome = "ok" | "failed" | "cancelled";
export type Attr = string | number | boolean;
export type Attrs = Record<string, Attr>;

/** One finished span: a line of timings.jsonl. */
export interface SpanRecord {
  id: string;
  /** Its job's id (the job's own span has id === job). */
  job: string;
  /** The span it's under: in its job, or for a job's own span the span of the job that started it. */
  parent: string | null;
  /** The category: "export", "turn", "task", "render", "import"… (its job's). */
  kind: string;
  name: string;
  /** What it worked on: a project id, a file. */
  subject?: string;
  /** The id the work has elsewhere (a jobs.json key, a farm task's id). Job spans only. */
  key?: string;
  /** A name for people (the project's name). Job spans only. */
  title?: string;
  /** When it began (ms since the epoch) and how long it took (ms). */
  start: number;
  ms: number;
  /** Of `ms`, how long it (with what's under it) waited, and on what. */
  wait_ms: number;
  waits?: Record<string, number>;
  /** The whole span is a wait (`trace.wait`). */
  wait?: true;
  outcome: Outcome | "running";
  reason?: string;
  attrs?: Attrs;
  /** A tally (`span.tally`): how many it counts, and the longest one. */
  n?: number;
  max_ms?: number;
  /** Timed elsewhere and told after it ended (the engine's): its start is when it was told less its time. */
  after?: true;
}

/** What a job or stage is started with. */
export interface Options {
  /** A job's id; by default `<kind>-<6 letters>`. */
  id?: string;
  key?: string;
  subject?: string;
  title?: string;
  attrs?: Attrs;
  /** Its area in the human log (the job's kind by default). */
  area?: string;
  /** Said in the human log only when it fails (a stage), or fails or is slow (a job). */
  quiet?: boolean;
  /** Never said in the human log (its caller logs it already: a tool call's own timing). */
  silent?: boolean;
  /**
   * A job's start (ms since the epoch) when it was known to be one only after it began (a run that's one only once
   * its plan queues something begins with that plan). Never later than now.
   */
  startedAt?: number;
}

const context = new AsyncLocalStorage<Span | null>();
/** Jobs open now, by id. */
const open = new Map<string, Span>();
/** Every span open now (for `x-edit-span`), by id. */
const live = new Map<string, Span>();
/** The latest job of each kind on each subject, open or ended (`latest`). */
const recent = new Map<string, Span>();

let counter = 0;
const prefix = randomLetters(3);
function spanId(): string {
  counter += 1;
  return `${prefix}${counter.toString(36)}`;
}

function randomLetters(count: number): string {
  const alphabet = "abcdefghijkmnpqrstuvwxyz23456789";
  const bytes = crypto.getRandomValues(new Uint8Array(count));
  return [...bytes].map((byte) => alphabet[byte % alphabet.length]).join("");
}

/** Whether `error` is a cancel or a stop, not a failure. */
export function cancelled(error: unknown): boolean {
  if (error instanceof Error && error.name === "AbortError") return true;
  return /^(cancel(l)?ed|stopped\.?|the export was cancelled|aborted)/iu.test(diag.messageOf(error).trim());
}

/** One tally of a hot loop's steps (`span.tally`). */
export interface Tally {
  add(ms: number, waitMs?: number): void;
}

export class Span {
  readonly id: string;
  readonly job: string;
  readonly parent: string | null;
  readonly kind: string;
  readonly name: string;
  readonly subject: string | undefined;
  readonly key: string | undefined;
  readonly title: string | undefined;
  readonly start: number;
  readonly isWait: boolean;
  readonly area: string;
  readonly quiet: boolean;
  readonly silent: boolean;
  private readonly began: number;
  private readonly root: Span;
  private readonly up: Span | null;
  private attrsHeld: Attrs | undefined;
  /** Waits rolled up from what's under it, and its own marked ones, by what. */
  private waitsBy = new Map<string, number>();
  private waitingFor: { what: string; since: number } | null = null;
  private tallies: Map<string, { n: number; ms: number; max: number; wait: number; start: number }> | null = null;
  /** A job's: time by stage name (each stage's own, less what's under it; any depth), for its line. */
  private stages: Map<string, number> | null = null;
  /** The time of the stages under it, so its own is told from theirs. */
  private childMs = 0;
  /** Stages told after they ended (`record`), so one that holds earlier ones (the engine's picture, its chunks) counts only its own time. */
  private told: { name: string; start: number; end: number }[] = [];
  private done = false;

  /** `up`: the span it's a stage of (null for a job, whose `parent` is the span of the job that started it, if any). */
  constructor(kind: string, name: string, up: Span | null, options: Options, isWait = false, startedBy: Span | null = null) {
    const ownJob = up === null;
    this.id = ownJob ? (options.id ?? `${kind}-${randomLetters(6)}`) : spanId();
    this.root = up === null ? this : up.root;
    this.job = this.root.id;
    this.parent = up?.id ?? startedBy?.id ?? null;
    this.up = up;
    this.kind = kind;
    this.name = name;
    this.subject = options.subject;
    this.key = ownJob ? options.key : undefined;
    this.title = ownJob ? options.title : undefined;
    this.attrsHeld = options.attrs === undefined ? undefined : { ...options.attrs };
    this.isWait = isWait;
    const now = Date.now();
    this.start = up === null && options.startedAt !== undefined ? Math.min(now, options.startedAt) : now;
    this.began = performance.now() - (now - this.start);
    this.area = options.area ?? up?.area ?? kind;
    this.quiet = options.quiet === true;
    this.silent = options.silent === true;
    if (ownJob) {
      this.stages = new Map();
      open.set(this.id, this);
      if (this.subject !== undefined) {
        const key = `${kind}\u0000${this.subject}`;
        recent.delete(key);
        recent.set(key, this);
        // The latest of a few hundred subjects is plenty (the oldest let go).
        if (recent.size > 500) recent.delete(recent.keys().next().value!);
      }
    }
    live.set(this.id, this);
  }

  /** Whether it has ended. */
  get ended(): boolean {
    return this.done;
  }

  /** How long it has run, in ms. */
  elapsed(): number {
    return performance.now() - this.began;
  }

  /** A stage under it, open until its `end`. */
  child(name: string, options: Options = {}): Span {
    return new Span(this.kind, name, this, { ...options, subject: options.subject ?? this.subject });
  }

  /** A wait under it, for `what` ("the export slot", "renders"), open until its `end`. */
  waitSpan(what: string, options: Options = {}): Span {
    return new Span(this.kind, what, this, { ...options, subject: options.subject ?? this.subject }, true);
  }

  /** Runs `work` as a stage under it; ends as `work` does. */
  step<T>(name: string, work: () => T, options: Options = {}): T {
    return run(this.child(name, options), work);
  }

  /** Runs `work` as a wait under it for `what`; ends as `work` does. */
  wait<T>(what: string, work: () => T, options: Options = {}): T {
    return run(this.waitSpan(what, options), work);
  }

  /** From now it waits for `what` (until `working`, another `waiting`, or its end). */
  waiting(what: string): void {
    if (this.waitingFor?.what === what) return;
    this.working();
    this.waitingFor = { what, since: performance.now() };
  }

  /** It works again (a `waiting` ends). */
  working(): void {
    const was = this.waitingFor;
    if (was === null) return;
    this.waitingFor = null;
    this.addWait(was.what, performance.now() - was.since);
  }

  /** Small facts about it: frames, bytes, model, tokens, usd. */
  set(attrs: Attrs): this {
    this.attrsHeld = { ...this.attrsHeld, ...attrs };
    return this;
  }

  /** Adds `by` to a number fact (calls made, tokens read). */
  add(name: string, by: number): this {
    const was = this.attrsHeld?.[name];
    return this.set({ [name]: (typeof was === "number" ? was : 0) + by });
  }

  /** A hot loop's steps, counted under it and written as one span when it ends. */
  tally(name: string): Tally {
    this.tallies ??= new Map();
    const tallies = this.tallies;
    return {
      add: (ms, waitMs = 0) => {
        let one = tallies.get(name);
        if (one === undefined) {
          one = { n: 0, ms: 0, max: 0, wait: 0, start: Date.now() - ms };
          tallies.set(name, one);
        }
        one.n += 1;
        one.ms += ms;
        one.wait += waitMs;
        one.max = Math.max(one.max, ms);
      },
    };
  }

  /** A stage that ran elsewhere and has ended (the engine's, timed there): `ms` long, ending now. */
  record(name: string, ms: number, outcome: Outcome = "ok", reason?: string, attrs?: Attrs, waitMs = 0): void {
    const end = Date.now();
    const start = end - ms;
    // Those told before it that it holds: units of a kind told again and again (the engine tells each chunk as it's
    // made, the picture that made them at its end). A one-off beside it (the sound mixed alongside) is its own.
    let held = 0;
    const units = new Map<string, number>();
    for (const one of this.told) units.set(one.name, (units.get(one.name) ?? 0) + 1);
    for (const one of this.told) {
      if (one.name !== name && (units.get(one.name) ?? 0) >= 2 && one.start >= start - TOLD_SLACK_MS && one.end <= end + TOLD_SLACK_MS) held += one.end - one.start;
    }
    this.told.push({ name, start, end });
    if (this.told.length > 2000) this.told.shift();
    const record: SpanRecord = {
      id: spanId(),
      job: this.job,
      parent: this.id,
      kind: this.kind,
      name,
      ...(this.subject === undefined ? {} : { subject: this.subject }),
      start: Math.round(start),
      ms: round(ms),
      wait_ms: round(Math.min(waitMs, ms)),
      outcome,
      ...(reason === undefined ? {} : { reason: clip(reason) }),
      ...(attrs === undefined || Object.keys(attrs).length === 0 ? {} : { attrs }),
      after: true,
    };
    write(record);
    this.root.noteStage(name, Math.max(0, ms - held));
    this.childMs += Math.max(0, ms - held);
    if (waitMs > 0) this.addWait(name, waitMs);
    this.said(record);
  }

  /** Ends it, ok unless said. Once: a second end does nothing. */
  end(outcome: Outcome = "ok", reason?: string): void {
    if (this.done) return;
    this.done = true;
    this.working();
    live.delete(this.id);
    const ms = this.elapsed();
    if (this.tallies !== null) {
      for (const [name, one] of this.tallies) {
        write({ id: spanId(), job: this.job, parent: this.id, kind: this.kind, name, ...(this.subject === undefined ? {} : { subject: this.subject }), start: Math.round(one.start), ms: round(one.ms), wait_ms: round(one.wait), outcome: "ok", n: one.n, max_ms: round(one.max) });
        this.root.noteStage(name, one.ms);
        this.childMs += one.ms;
        if (one.wait > 0) this.addWait(name, one.wait);
      }
    }
    if (this.isWait) this.waitsBy.set(this.name, ms);
    const waitMs = Math.min(ms, sum(this.waitsBy));
    const record: SpanRecord = {
      id: this.id,
      job: this.job,
      parent: this.parent,
      kind: this.kind,
      name: this.name,
      ...(this.subject === undefined ? {} : { subject: this.subject }),
      ...(this.key === undefined ? {} : { key: this.key }),
      ...(this.title === undefined ? {} : { title: this.title }),
      start: this.start,
      ms: round(ms),
      wait_ms: round(waitMs),
      ...(this.waitsBy.size === 0 || (this.isWait && this.waitsBy.size === 1) ? {} : { waits: rounded(this.waitsBy) }),
      ...(this.isWait ? { wait: true as const } : {}),
      outcome,
      ...(reason === undefined ? {} : { reason: clip(reason) }),
      ...(this.attrsHeld === undefined ? {} : { attrs: this.attrsHeld }),
    };
    write(record);
    if (this.root === this) {
      open.delete(this.id);
      this.summary(record);
    } else {
      this.root.noteStage(this.isWait ? `waiting for ${this.name}` : this.name, this.isWait ? ms : Math.max(0, ms - this.childMs));
      if (this.up !== null) this.up.childMs += ms;
      // Its waits count in what it's under (capped there at that one's own time).
      if (this.up !== null && !this.up.done) for (const [what, took] of this.waitsBy) this.up.addWait(what, took);
      this.said(record);
    }
  }

  /** Ends it as `error` says: cancelled for a cancel or stop, else failed with its words. */
  fail(error: unknown): void {
    this.end(cancelled(error) ? "cancelled" : "failed", diag.messageOf(error));
  }

  /** The span as it stands, written as a running one (`openRecords`). */
  snapshot(): SpanRecord {
    const ms = this.elapsed();
    const waits = new Map(this.waitsBy);
    if (this.waitingFor !== null) waits.set(this.waitingFor.what, (waits.get(this.waitingFor.what) ?? 0) + performance.now() - this.waitingFor.since);
    if (this.isWait) waits.set(this.name, ms);
    return {
      id: this.id,
      job: this.job,
      parent: this.parent,
      kind: this.kind,
      name: this.name,
      ...(this.subject === undefined ? {} : { subject: this.subject }),
      ...(this.key === undefined ? {} : { key: this.key }),
      ...(this.title === undefined ? {} : { title: this.title }),
      start: this.start,
      ms: round(ms),
      wait_ms: round(Math.min(ms, sum(waits))),
      ...(this.isWait ? { wait: true as const } : {}),
      outcome: "running",
      ...(this.attrsHeld === undefined ? {} : { attrs: this.attrsHeld }),
    };
  }

  private addWait(what: string, ms: number): void {
    if (ms <= 0) return;
    this.waitsBy.set(what, (this.waitsBy.get(what) ?? 0) + ms);
  }

  private noteStage(name: string, ms: number): void {
    this.stages?.set(name, (this.stages.get(name) ?? 0) + ms);
  }

  /** A stage's line in the human log: failed, or slow. */
  private said(record: SpanRecord): void {
    if (this.silent) return;
    const head = `${this.root.id}${this.root.title === undefined ? "" : ` (${this.root.title})`}`;
    if (record.outcome === "failed") diag.warn(this.area, `${head} · ${record.name} failed after ${diag.human(record.ms)}: ${record.reason ?? "?"}`);
    // One told after it ended (the engine's: a chunk, the picture) is in its job's line, not one of its own.
    else if (!this.quiet && record.outcome === "ok" && record.ms >= SLOW_MS && record.n === undefined && record.after !== true) {
      diag.info(this.area, `${head} · ${record.wait === true ? `waited ${diag.human(record.ms)} for ${record.name}` : `${record.name} took ${diag.human(record.ms)}${record.wait_ms >= 1000 ? ` (${diag.human(record.wait_ms)} of it waiting)` : ""}`}`);
    }
  }

  /** The job's line as it ends: its outcome, time, what it waited on and where the time went. */
  private summary(record: SpanRecord): void {
    if (this.silent || (this.quiet && record.outcome === "ok" && record.ms < SLOW_MS)) return;
    const what = `${this.name} ${this.id}${this.title === undefined ? (this.subject === undefined ? "" : ` (${this.subject})`) : ` (${this.title})`}`;
    const head =
      record.outcome === "ok" ? `${what} done in ${diag.human(record.ms)}` : record.outcome === "cancelled" ? `${what} cancelled after ${diag.human(record.ms)}` : `${what} failed after ${diag.human(record.ms)}: ${record.reason ?? "?"}`;
    const waits = [...this.waitsBy].sort((a, b) => b[1] - a[1]).slice(0, 3).map(([on, ms]) => `${on} ${diag.human(ms)}`);
    const waited = record.wait_ms >= 1000 ? `; waited ${diag.human(record.wait_ms)}${waits.length === 0 ? "" : ` (${waits.join(", ")})`}` : "";
    const top = [...(this.stages ?? [])].filter(([, ms]) => ms >= 1).sort((a, b) => b[1] - a[1]).slice(0, 3).map(([name, ms]) => `${name} ${diag.human(ms)}`);
    const line = `${head}${waited}${top.length === 0 ? "" : `; most time: ${top.join(", ")}`}`;
    if (record.outcome === "failed") diag.warn(this.area, line);
    else diag.info(this.area, line);
  }
}

function run<T>(span: Span, work: () => T): T {
  let result: T;
  try {
    result = context.run(span, work);
  } catch (error) {
    span.fail(error);
    throw error;
  }
  if (result instanceof Promise) {
    return result.then(
      (value) => {
        span.end();
        return value;
      },
      (error: unknown) => {
        span.fail(error);
        throw error;
      },
    ) as T;
  }
  span.end();
  return result;
}

function sum(map: Map<string, number>): number {
  let total = 0;
  for (const value of map.values()) total += value;
  return total;
}

function round(ms: number): number {
  return Math.round(ms * 10) / 10;
}

function rounded(map: Map<string, number>): Record<string, number> {
  return Object.fromEntries([...map].map(([what, ms]) => [what, round(ms)]));
}

function clip(text: string): string {
  const scrubbed = diag.scrub(text);
  return scrubbed.length <= 300 ? scrubbed : `${scrubbed.slice(0, 299)}…`;
}

// ---------------------------------------------------------------- the module's calls

/**
 * Starts a job: work with an id of its own (`edit timeline <id>`). Under the current span (or `parent`), that span is
 * its parent: the job that started it shows it nested.
 */
export function job(kind: string, name: string, options: Options & { parent?: Span | null } = {}): Span {
  return new Span(kind, name, null, options, false, options.parent === undefined ? current() : options.parent);
}

/** The span work runs under now, or null. */
export function current(): Span | null {
  return context.getStore() ?? null;
}

/** Runs `work` with `span` as the current span (null: none). */
export function within<T>(span: Span | null, work: () => T): T {
  return context.run(span, work);
}

/** Runs `work` as a stage of the current span; with none, just runs it. */
export function step<T>(name: string, work: () => T, options: Options = {}): T {
  const under = current();
  return under === null ? work() : under.step(name, work, options);
}

/** Runs `work` as a wait of the current span for `what`; with none, just runs it. */
export function wait<T>(what: string, work: () => T, options: Options = {}): T {
  const under = current();
  return under === null ? work() : under.wait(what, work, options);
}

/**
 * `diag.timeOnAsync` as a stage: under a span, `work` is its stage `name` (in the timings, said by its job's line, a
 * failure said as before: "<table> failed after …: <subject>: why"); with none (or one ended), said as before, slow or
 * failed. Kept in the report's table under `table` either way (imports, Dec 2: their "script: download took 3 min").
 */
export async function timed<T>(area: string, table: string, name: string, subject: string, work: () => Promise<T>, options: Options = {}): Promise<T> {
  const under = current();
  if (under === null || under.ended) return diag.timeOnAsync(area, table, subject, work);
  const began = performance.now();
  try {
    const value = await under.step(name, work, { ...options, silent: true });
    diag.keep(table, performance.now() - began);
    return value;
  } catch (error) {
    diag.record(area, table, performance.now() - began, `${subject}: ${diag.messageOf(error)}`);
    throw error;
  }
}

/** Facts onto the current span, if any. */
export function attrs(given: Attrs): void {
  current()?.set(given);
}

/** The job of `kind` on `subject` open now (the latest started), or null. */
export function find(kind: string, subject: string): Span | null {
  let found: Span | null = null;
  for (const span of open.values()) if (span.kind === kind && span.subject === subject && (found === null || span.start >= found.start)) found = span;
  return found;
}

/** The latest job of `kind` on `subject`, open or ended (an end-of-turn check's turn), or null. */
export function latest(kind: string, subject: string): Span | null {
  return recent.get(`${kind}\u0000${subject}`) ?? null;
}

/** An open span by its id (`x-edit-span`), or null. */
export function get(id: string | null | undefined): Span | null {
  return id === null || id === undefined ? null : (live.get(id) ?? null);
}

/** Headers carrying the current span to one of this server's own routes. */
export function headers(span: Span | null = current()): Record<string, string> {
  return span === null ? {} : { [HEADER]: span.id };
}

/** Every span open now, as it stands (running), for a timeline of work under way. */
export function openRecords(): SpanRecord[] {
  return [...live.values()].map((span) => span.snapshot());
}

/** The spans that claim the engine's timings of a subject now (`engineInto`): an export's render, a beneath render. */
const engineTargets = new Map<string, Span[]>();
/** A claim is kept this long after its render ends: the engine's last timings (the join) may come after its wait does. */
export const ENGINE_GRACE_MS = { value: 1000 };

/**
 * The engine's timings of `subject` (a project's id) go under `span` until the returned call (and `ENGINE_GRACE_MS`
 * after). Two renders of the same project at once (an export and a beneath render) can't be told apart by the engine's
 * timings, so while both claim it, its timings go to neither; one nothing claims (smooth playback's) goes nowhere.
 */
export function engineInto(subject: string, span: Span): () => void {
  const claims = engineTargets.get(subject) ?? [];
  claims.push(span);
  engineTargets.set(subject, claims);
  let released = false;
  return () => {
    if (released) return;
    released = true;
    const drop = () => {
      const now = (engineTargets.get(subject) ?? []).filter((one) => one !== span);
      if (now.length === 0) engineTargets.delete(subject);
      else engineTargets.set(subject, now);
    };
    if (ENGINE_GRACE_MS.value <= 0) return drop();
    setTimeout(drop, ENGINE_GRACE_MS.value).unref?.();
  };
}

/**
 * A stage the engine timed (native log's timings, `subject` its project): put under the one span that claims that
 * project's now (`engineInto`), as one that ended now; whether it was. Nothing when none or two claim it.
 */
export function fromEngine(area: string, name: string, ms: number, failure: string | undefined, subject: string | undefined, attrs?: Attrs): boolean {
  return fromEngineWaiting(area, name, ms, failure, subject, attrs, 0);
}

function fromEngineWaiting(area: string, name: string, ms: number, failure: string | undefined, subject: string | undefined, attrs: Attrs | undefined, waitMs: number): boolean {
  if (subject === undefined || subject === "") return false;
  // Only what claimed it: an open export job of the project (even a queued one) isn't every render of it.
  const claims = engineTargets.get(subject) ?? [];
  if (claims.length !== 1) return false;
  const under = claims[0]!;
  const stage = name.startsWith(`${area}: `) ? name.slice(area.length + 2) : name;
  // The engine says a failure as "<subject>: <why>" (log.rs `time_on`).
  const why = failure?.startsWith(`${subject}: `) === true ? failure.slice(subject.length + 2) : failure;
  under.record(stage, ms, why === undefined ? "ok" : cancelled(why) ? "cancelled" : "failed", why, attrs, waitMs);
  return true;
}

// The engine's timings of a project's stages come through diag.ts's native log (it can't import this module).
diag.engineTimings.heard = (area, name, ms, failure, subject, attrs) => {
  let given: Attrs | undefined;
  try {
    given = attrs === undefined ? undefined : (JSON.parse(attrs) as Attrs);
  } catch {
    given = undefined;
  }
  // Its wait among its attrs: a chunk's on its plan, decoding and the encoder (render.rs `chunk_span`: `plan_wait_ms`,
  // `decode_wait_ms`, `encode_wait_ms`, kept as they are for the timeline), or one `wait_ms` (taken out).
  const num = (key: string) => (typeof given?.[key] === "number" ? (given[key] as number) : 0);
  const waitMs = typeof given?.wait_ms === "number" ? given.wait_ms : num("plan_wait_ms") + num("decode_wait_ms") + num("encode_wait_ms");
  if (given !== undefined) delete given.wait_ms;
  return fromEngineWaiting(area, name, ms, failure, subject, given, waitMs);
};

// ---------------------------------------------------------------- the file

const writer = {
  path: null as string | null,
  size: 0,
  lines: [] as string[],
  timer: null as ReturnType<typeof setTimeout> | null,
  flushing: Promise.resolve(),
  exitHooked: false,
};

/** Starts writing spans to `<home>/logs/timings.jsonl` (after diag.open made the folder). */
export function openFile(home: string): void {
  const path = join(home, "logs", FILE);
  try {
    fs.mkdirSync(join(home, "logs"), { recursive: true, mode: 0o700 });
    writer.size = fs.statSync(path, { throwIfNoEntry: false })?.size ?? 0;
  } catch {
    writer.size = 0;
  }
  writer.path = path;
  if (!writer.exitHooked) {
    writer.exitHooked = true;
    // What's still held goes on the way out (sync: the process is ending, nothing waits on its thread).
    process.on("exit", flushSync);
  }
}

function write(record: SpanRecord): void {
  if (writer.path === null) return;
  writer.lines.push(JSON.stringify(record));
  if (writer.lines.length >= FLUSH_MOST) void flush();
  else if (writer.timer === null) {
    writer.timer = setTimeout(() => void flush(), FLUSH_MS);
    writer.timer.unref?.();
  }
}

/** Writes what's held, off the thread (one append at a time); resolves once it's on disk. Never throws. */
export function flush(): Promise<void> {
  if (writer.timer !== null) {
    clearTimeout(writer.timer);
    writer.timer = null;
  }
  writer.flushing = writer.flushing.then(async () => {
    const path = writer.path;
    if (path === null || writer.lines.length === 0) return;
    const text = `${writer.lines.join("\n")}\n`;
    writer.lines = [];
    try {
      await fs.promises.appendFile(path, text, { mode: 0o600 });
      writer.size += Buffer.byteLength(text);
      if (writer.size > rotation.bytes) await rotate(path);
    } catch {
      // A full disk mustn't take the server down with it (diag.ts).
    }
  });
  return writer.flushing;
}

async function rotate(path: string): Promise<void> {
  for (let n = rotation.kept - 1; n >= 1; n--) await fs.promises.rename(`${path}.${n}`, `${path}.${n + 1}`).catch(() => {});
  await fs.promises.rename(path, `${path}.1`).catch(() => {});
  writer.size = 0;
}

function flushSync(): void {
  if (writer.path === null || writer.lines.length === 0) return;
  try {
    fs.appendFileSync(writer.path, `${writer.lines.join("\n")}\n`, { mode: 0o600 });
  } catch {
    // Leaving anyway.
  }
  writer.lines = [];
}

/** Tests: nothing open, nothing written, no file. */
export function resetForTests(): void {
  open.clear();
  recent.clear();
  engineTargets.clear();
  live.clear();
  if (writer.timer !== null) clearTimeout(writer.timer);
  writer.timer = null;
  writer.lines = [];
  writer.path = null;
  writer.size = 0;
  writer.flushing = Promise.resolve();
}
