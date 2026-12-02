// Reading the timings trace.ts writes (`<home>/logs/timings.jsonl` and its set-aside copies, or another Mac's as
// log_ship.ts sent them): one job as a waterfall (`edit timeline`, GET /api/trace/timeline), each kind of stage's
// count, median, p90, worst, total and how much of it was waiting (`edit timings`, GET /api/trace/timings), and the
// text both commands print. Shared by the CLI (from the files, with no server) and the server's routes (the app's
// "Report a problem" and remote diagnosis), so both say the same.

import * as fs from "node:fs";

import type { SpanRecord } from "./trace.ts";
import { FILE, rotation } from "./trace.ts";
import { join } from "./paths.ts";
import { shortId } from "./short_id.ts";

/** The timings files in `dir` (a home's logs folder), oldest first. */
export function files(dir: string, kept = rotation.kept): string[] {
  const out: string[] = [];
  for (let n = kept; n >= 1; n--) out.push(join(dir, `${FILE}.${n}`));
  out.push(join(dir, FILE));
  return out.filter((path) => fs.existsSync(path));
}

/** The spans in a timings file's text: one JSON line each; `#` notes (a sent chunk's head) and torn lines skipped. */
export function parse(text: string): SpanRecord[] {
  const out: SpanRecord[] = [];
  for (const line of text.split("\n")) {
    if (line === "" || line.startsWith("#")) continue;
    try {
      const value = JSON.parse(line) as SpanRecord;
      if (typeof value.id === "string" && typeof value.job === "string" && typeof value.start === "number" && typeof value.ms === "number") out.push(value);
    } catch {
      // A line cut short (written as the process ended): left out.
    }
  }
  return out;
}

/**
 * The spans of `dir`'s timings files that ended at or after `since` (ms; files last written before it aren't read),
 * off the thread a file at a time, with the server's thread given its turn between them (`breathe`).
 */
export async function read(dir: string, since = 0, breathe: () => Promise<void> = async () => {}): Promise<SpanRecord[]> {
  const out: SpanRecord[] = [];
  for (const path of files(dir)) {
    const stat = await fs.promises.stat(path).catch(() => null);
    if (stat === null || stat.mtimeMs < since) continue;
    const text = await fs.promises.readFile(path, "utf8").catch(() => "");
    for (const span of await parseAsync(text, breathe)) if (span.start + span.ms >= since) out.push(span);
  }
  return out;
}

/** `parse`, a few thousand lines at a time with the thread given its turn between (a full file is 16 MB). */
export async function parseAsync(text: string, breathe: () => Promise<void>): Promise<SpanRecord[]> {
  const out: SpanRecord[] = [];
  let from = 0;
  while (from < text.length) {
    let to = from;
    for (let lines = 0; lines < STEP && to >= 0 && to < text.length; lines++) to = text.indexOf("\n", to + 1);
    if (to < 0) to = text.length;
    out.push(...parse(text.slice(from, to)));
    from = to + 1;
    await breathe();
  }
  return out;
}

// ---------------------------------------------------------------- run on the server's thread, a step at a time

/**
 * Work over many spans is written as steps (a generator that yields every `STEP` spans or so): the CLI runs it straight
 * through (`done`), the server's routes and report with the thread given its turn at each yield (`doneAsync`), so up
 * to 96 MB of timings never holds the server (AGENTS.md).
 */
const STEP = 4000;
type Steps<T> = Generator<void, T, void>;

function done<T>(steps: Steps<T>): T {
  for (;;) {
    const next = steps.next();
    if (next.done === true) return next.value;
  }
}

async function doneAsync<T>(steps: Steps<T>, breathe: () => Promise<void>): Promise<T> {
  for (;;) {
    const next = steps.next();
    if (next.done === true) return next.value;
    await breathe();
  }
}

/** `spans` with the open ones added (running), the finished record of one kept over its open one. */
export function withOpen(spans: SpanRecord[], open: SpanRecord[]): SpanRecord[] {
  const ended = new Set(spans.map((span) => span.id));
  return [...spans, ...open.filter((span) => !ended.has(span.id))];
}

// ---------------------------------------------------------------- one job

/** A job's own span. */
const isJob = (span: SpanRecord) => span.id === span.job;

/**
 * The jobs `query` names, newest first: by its id (or the id's last part, `exp-3kf9qa` as `3kf9qa`), its key (a
 * jobs.json key, a task's short id), a task id in its attrs, or a unique start of those (4+ letters); else the jobs on
 * that project (its id or name).
 */
export function jobsNamed(spans: SpanRecord[], query: string): SpanRecord[] {
  const q = query.trim();
  const jobs = spans.filter(isJob).sort((a, b) => b.start - a.start);
  const ids = (span: SpanRecord) => [span.id, span.key, attr(span, "task"), attr(span, "short")].filter((one): one is string => typeof one === "string");
  const exact = jobs.filter((span) => ids(span).some((id) => id === q || id.endsWith(`-${q}`)));
  if (exact.length > 0) return exact;
  if (q.length >= 4) {
    const started = jobs.filter((span) => ids(span).some((id) => id.startsWith(q)));
    if (started.length > 0) return started;
  }
  const lower = q.toLowerCase();
  const onIt = jobs.filter((span) => span.subject !== undefined && (span.subject === q || span.title?.toLowerCase() === lower || (/^[a-z2-7]{5}$/u.test(lower) && shortId(span.subject) === lower)));
  // A project's jobs, the outermost: one another of them started (a task's export) is in that one's timeline.
  const jobOf = new Map(spans.map((span) => [span.id, span.job]));
  const named = new Set(onIt.map((span) => span.id));
  return onIt.filter((span) => span.parent === null || !named.has(jobOf.get(span.parent) ?? ""));
}

function attr(span: SpanRecord, name: string): unknown {
  return span.attrs?.[name];
}

export interface Timeline {
  /** The job's own span. */
  job: SpanRecord;
  /** Its spans and those of the jobs it started, any depth (the job's own first). */
  spans: SpanRecord[];
  /** Other jobs the query named, newest first (a project's earlier ones). */
  others: SpanRecord[];
}

/** The job `query` names (the newest of several), with every span under it, or null. */
export function timeline(spans: SpanRecord[], query: string): Timeline | null {
  return done(timelineSteps(spans, query));
}

/** `timeline` with the thread given its turn as it goes (the server's routes). */
export function timelineAsync(spans: SpanRecord[], query: string, breathe: () => Promise<void>): Promise<Timeline | null> {
  return doneAsync(timelineSteps(spans, query), breathe);
}

function* timelineSteps(spans: SpanRecord[], query: string): Steps<Timeline | null> {
  const named = jobsNamed(spans, query);
  yield;
  const job = named[0];
  if (job === undefined) return null;
  const byJob = new Map<string, SpanRecord[]>();
  const jobs: SpanRecord[] = [];
  for (const [at, span] of spans.entries()) {
    if (at % STEP === STEP - 1) yield;
    const list = byJob.get(span.job);
    if (list === undefined) byJob.set(span.job, [span]);
    else list.push(span);
    if (isJob(span) && span.parent !== null) jobs.push(span);
  }
  const taken = new Set<string>([job.job]);
  const out = [...(byJob.get(job.job) ?? [])];
  const ids = new Set(out.map((span) => span.id));
  // Jobs it started: their own span's parent is one of its spans.
  for (let grew = true; grew; ) {
    grew = false;
    for (const [at, other] of jobs.entries()) {
      if (at % STEP === STEP - 1) yield;
      if (taken.has(other.job) || other.parent === null || !ids.has(other.parent)) continue;
      taken.add(other.job);
      for (const span of byJob.get(other.job) ?? []) {
        out.push(span);
        ids.add(span.id);
      }
      grew = true;
    }
  }
  yield;
  return { job, spans: nestTold([job, ...out.filter((span) => span !== job).sort((a, b) => a.start - b.start)]), others: named.slice(1) };
}

/**
 * Stages told after they ended (the engine's, `after`) under the one of them that holds them: the engine tells each
 * chunk as it's made and the picture that made them at its end, all under the export's render; read, the chunks are
 * the picture's. Only units told again and again (two or more of a name) move; a one-off beside them (the sound, mixed
 * alongside) stays where it was. Within 50 ms (the native log's hop), the smallest that holds it.
 */
function nestTold(spans: SpanRecord[]): SpanRecord[] {
  const told = spans.filter((span) => span.after === true);
  if (told.length < 2) return spans;
  const units = new Map<string, number>();
  for (const one of told) units.set(`${one.parent}\u0000${one.name}`, (units.get(`${one.parent}\u0000${one.name}`) ?? 0) + 1);
  const moved = new Map<string, string>();
  for (const one of told) {
    if ((units.get(`${one.parent}\u0000${one.name}`) ?? 0) < 2) continue;
    let best: SpanRecord | null = null;
    for (const other of told) {
      if (other === one || other.parent !== one.parent || other.name === one.name || other.ms <= one.ms) continue;
      if (one.start < other.start - 50 || one.start + one.ms > other.start + other.ms + 50) continue;
      if (best === null || other.ms < best.ms) best = other;
    }
    if (best !== null) moved.set(one.id, best.id);
  }
  return moved.size === 0 ? spans : spans.map((span) => (moved.has(span.id) ? { ...span, parent: moved.get(span.id)! } : span));
}

/** One row of a waterfall: a span or several of one name folded into one. */
export interface Row {
  depth: number;
  /** ms after the job began. */
  offset: number;
  ms: number;
  wait_ms: number;
  name: string;
  outcome: SpanRecord["outcome"];
  reason?: string;
  /** Spans this row stands for (folded ones, a tally's count). */
  n: number;
  max_ms?: number;
  wait?: boolean;
  /** Another job's own span (started by this one). */
  job?: string;
  attrs?: SpanRecord["attrs"];
}

/** Siblings of one name past this many are folded into one row (a 700-chunk export reads in a screen). */
const FOLD_AFTER = 3;

/** The waterfall's rows: each span under its parent, in the order they began; many of one name folded. */
export function rows(line: Timeline): Row[] {
  const children = new Map<string, SpanRecord[]>();
  for (const span of line.spans) {
    if (span === line.job || span.parent === null) continue;
    const list = children.get(span.parent);
    if (list === undefined) children.set(span.parent, [span]);
    else list.push(span);
  }
  const origin = line.job.start;
  const out: Row[] = [];
  const row = (span: SpanRecord, depth: number): Row => ({
    depth,
    offset: span.start - origin,
    ms: span.ms,
    wait_ms: span.wait_ms,
    name: span.wait === true ? `waiting for ${span.name}` : isJob(span) && span !== line.job ? `${span.name} ${span.id}` : span.name,
    outcome: span.outcome,
    ...(span.reason === undefined ? {} : { reason: span.reason }),
    n: span.n ?? 1,
    ...(span.max_ms === undefined ? {} : { max_ms: span.max_ms }),
    ...(span.wait === true ? { wait: true } : {}),
    ...(isJob(span) && span !== line.job ? { job: span.id } : {}),
    ...(span.attrs === undefined ? {} : { attrs: span.attrs }),
  });
  const visit = (span: SpanRecord, depth: number) => {
    out.push(row(span, depth));
    const under = (children.get(span.id) ?? []).sort((a, b) => a.start - b.start);
    const nameOf = (one: SpanRecord) => (one.wait === true ? `waiting for ${one.name}` : one.name);
    const counts = new Map<string, number>();
    for (const child of under) counts.set(nameOf(child), (counts.get(nameOf(child)) ?? 0) + 1);
    const seen = new Map<string, number>();
    const folded = new Map<string, Row>();
    for (const child of under) {
      const name = nameOf(child);
      const count = (seen.get(name) ?? 0) + 1;
      seen.set(name, count);
      const many = counts.get(name) ?? 1;
      // The first few as they are, the rest (and what's under them) as one row.
      if (many > FOLD_AFTER + 1 && count > FOLD_AFTER) {
        let fold = folded.get(name);
        if (fold === undefined) {
          fold = { ...row(child, depth + 1), name: `${name} (${many - FOLD_AFTER} more)`, n: 0, ms: 0, wait_ms: 0, max_ms: 0, outcome: "ok" };
          delete fold.attrs;
          folded.set(name, fold);
          out.push(fold);
        }
        fold.n += child.n ?? 1;
        fold.ms += child.ms;
        fold.wait_ms += child.wait_ms;
        fold.max_ms = Math.max(fold.max_ms ?? 0, child.max_ms ?? child.ms);
        if (child.outcome !== "ok" && fold.outcome === "ok") {
          fold.outcome = child.outcome;
          if (child.reason !== undefined) fold.reason = child.reason;
        }
        continue;
      }
      visit(child, depth + 1);
    }
  };
  visit(line.job, 0);
  return out;
}

/**
 * Where a job's time went, the shares adding up to its time: each moment of it counted once, for the deepest stage
 * running then (the latest begun of two as deep), a moment nothing under it ran being the job's own. A stage counts only
 * within the one it's under (a long job a short task started counts as far as it overlaps the task: `edit timeline
 * <project>` once read 400%), so a stage is never more than its share of the job.
 */
export function where(line: Timeline): { name: string; ms: number; share: number }[] {
  return done(whereSteps(line));
}

/** `where` with the thread given its turn as it goes. */
export function whereAsync(line: Timeline, breathe: () => Promise<void>): Promise<{ name: string; ms: number; share: number }[]> {
  return doneAsync(whereSteps(line), breathe);
}

function* whereSteps(line: Timeline): Steps<{ name: string; ms: number; share: number }[]> {
  const root = line.job;
  const children = new Map<string, SpanRecord[]>();
  for (const span of line.spans) {
    if (span === root || span.parent === null) continue;
    const list = children.get(span.parent);
    if (list === undefined) children.set(span.parent, [span]);
    else list.push(span);
  }
  // Each span as far as it lies within what it's under, and how deep.
  const kept: { name: string; from: number; to: number; depth: number; start: number }[] = [];
  const nameOf = (span: SpanRecord) => (span.wait === true ? `waiting for ${span.name}` : span.name);
  const visit = (span: SpanRecord, from: number, to: number, depth: number, seen: Set<string>) => {
    if (seen.has(span.id)) return;
    seen.add(span.id);
    kept.push({ name: nameOf(span), from, to, depth, start: span.start });
    for (const child of children.get(span.id) ?? []) {
      const a = Math.max(from, child.start);
      const b = Math.min(to, child.start + child.ms);
      if (b > a) visit(child, a, b, depth + 1, seen);
    }
  };
  visit(root, root.start, root.start + root.ms, 0, new Set());
  // The moments between every start and end; each the deepest span's that covers it.
  const edges = [...new Set(kept.flatMap((one) => [one.from, one.to]))].sort((a, b) => a - b);
  const owner: (number | null)[] = Array.from({ length: Math.max(0, edges.length - 1) }, () => null);
  // A moment taken is skipped over after (`next`), so each is looked at about once however many spans cover it.
  const next = Array.from({ length: owner.length + 1 }, (_, at) => at);
  const free = (at: number): number => {
    let found = at;
    while (next[found] !== found) found = next[found]!;
    for (let step = at; next[step] !== found; ) {
      const after = next[step]!;
      next[step] = found;
      step = after;
    }
    return found;
  };
  const index = (time: number) => {
    let low = 0;
    let high = edges.length - 1;
    while (low < high) {
      const mid = (low + high) >> 1;
      if (edges[mid]! < time) low = mid + 1;
      else high = mid;
    }
    return low;
  };
  const order = kept.map((_, at) => at).sort((a, b) => kept[b]!.depth - kept[a]!.depth || kept[b]!.start - kept[a]!.start);
  yield;
  for (const [step, at] of order.entries()) {
    if (step % STEP === STEP - 1) yield;
    const one = kept[at]!;
    const last = index(one.to);
    for (let piece = free(index(one.from)); piece < last; piece = free(piece + 1)) {
      owner[piece] = at;
      next[piece] = piece + 1;
    }
  }
  const by = new Map<string, number>();
  for (let piece = 0; piece < owner.length; piece++) {
    const at = owner[piece];
    if (at === null || at === undefined) continue;
    const name = kept[at]!.name;
    by.set(name, (by.get(name) ?? 0) + (edges[piece + 1]! - edges[piece]!));
  }
  const total = Math.max(root.ms, 1);
  return [...by].filter(([, ms]) => ms >= 1).sort((a, b) => b[1] - a[1]).map(([name, ms]) => ({ name, ms, share: ms / total }));
}

// ---------------------------------------------------------------- per stage

export interface Stat {
  kind: string;
  name: string;
  count: number;
  failed: number;
  cancelled: number;
  median_ms: number;
  p90_ms: number;
  max_ms: number;
  total_ms: number;
  wait_ms: number;
  /** Of its time, the share spent waiting (0–1). */
  wait_share: number;
  /** Its waits' main cause, when it waited. */
  waits_on?: string;
}

export interface Filter {
  /** Only spans of this kind (a job's category). */
  category?: string;
  /** Spans that ended at or after this (ms). */
  since?: number;
  /** A stage name pattern (a regular expression, case-blind; plain words as words). */
  name?: string;
}

function matcher(pattern: string | undefined): (text: string) => boolean {
  if (pattern === undefined || pattern === "") return () => true;
  try {
    const re = new RegExp(pattern, "iu");
    return (text) => re.test(text);
  } catch {
    const lower = pattern.toLowerCase();
    return (text) => text.toLowerCase().includes(lower);
  }
}

/** Jobs by kind and name, and stages by kind and name: count, failed, median, p90, worst, total, waiting's share. */
export function stats(spans: SpanRecord[], filter: Filter = {}): { jobs: Stat[]; stages: Stat[] } {
  return done(statsSteps(spans, filter));
}

/** `stats` with the thread given its turn as it goes (the server's routes and report). */
export function statsAsync(spans: SpanRecord[], filter: Filter, breathe: () => Promise<void>): Promise<{ jobs: Stat[]; stages: Stat[] }> {
  return doneAsync(statsSteps(spans, filter), breathe);
}

function* statsSteps(spans: SpanRecord[], filter: Filter): Steps<{ jobs: Stat[]; stages: Stat[] }> {
  const named = matcher(filter.name);
  const kinds = (filter.category ?? "").split(",").map((one) => one.trim().toLowerCase()).filter(Boolean);
  const groups = { jobs: new Map<string, SpanRecord[]>(), stages: new Map<string, SpanRecord[]>() };
  for (const [at, span] of spans.entries()) {
    if (at % STEP === STEP - 1) yield;
    if (span.outcome === "running") continue;
    if (filter.since !== undefined && span.start + span.ms < filter.since) continue;
    if (kinds.length > 0 && !kinds.includes(span.kind.toLowerCase())) continue;
    const name = span.wait === true ? `waiting for ${span.name}` : span.name;
    if (!named(name)) continue;
    const into = isJob(span) ? groups.jobs : groups.stages;
    const key = `${span.kind}\u0000${name}`;
    const list = into.get(key);
    if (list === undefined) into.set(key, [span]);
    else list.push(span);
  }
  const stat = (key: string, list: SpanRecord[]): Stat => {
    const [kind, name] = key.split("\u0000") as [string, string];
    // A tally stands for its n steps, each its average: one value weighed n times.
    const each: [number, number][] = [];
    let count = 0;
    let max = 0;
    for (const span of list) {
      const n = span.n ?? 1;
      count += n;
      max = Math.max(max, span.max_ms ?? span.ms);
      each.push([span.ms / n, n]);
    }
    each.sort((a, b) => a[0] - b[0]);
    const total = list.reduce((sum, span) => sum + span.ms, 0);
    const wait = list.reduce((sum, span) => sum + span.wait_ms, 0);
    const on = new Map<string, number>();
    for (const span of list) for (const [what, ms] of Object.entries(span.waits ?? {})) on.set(what, (on.get(what) ?? 0) + ms);
    const main = [...on].sort((a, b) => b[1] - a[1])[0]?.[0];
    return {
      kind,
      name,
      count,
      failed: list.filter((span) => span.outcome === "failed").length,
      cancelled: list.filter((span) => span.outcome === "cancelled").length,
      median_ms: quantile(each, count, 0.5),
      p90_ms: quantile(each, count, 0.9),
      max_ms: max,
      total_ms: total,
      wait_ms: wait,
      wait_share: total > 0 ? Math.min(1, wait / total) : 0,
      ...(main === undefined || wait < 1 ? {} : { waits_on: main }),
    };
  };
  const out: { jobs: Stat[]; stages: Stat[] } = { jobs: [], stages: [] };
  for (const which of ["jobs", "stages"] as const) {
    let weight = 0;
    for (const [key, list] of groups[which]) {
      out[which].push(stat(key, list));
      weight += list.length;
      if (weight >= STEP) {
        weight = 0;
        yield;
      }
    }
    out[which].sort((a, b) => b.total_ms - a.total_ms);
  }
  return out;
}

/** The `q` quantile of `sorted` values each weighed (their count): the value at the `floor(q × count)`th of them. */
function quantile(sorted: [number, number][], count: number, q: number): number {
  if (sorted.length === 0) return 0;
  const wanted = Math.min(count - 1, Math.floor(q * count));
  let seen = 0;
  for (const [value, weight] of sorted) {
    seen += weight;
    if (seen > wanted) return value;
  }
  return sorted.at(-1)![0];
}

// ---------------------------------------------------------------- as text

/** A time short enough for a column: 850ms, 12.4s, 3m05s, 2h04m. */
export function short(ms: number): string {
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const seconds = ms / 1000;
  if (seconds < 60) return `${seconds.toFixed(1)}s`;
  const whole = Math.round(seconds);
  if (whole < 3600) return `${Math.floor(whole / 60)}m${String(whole % 60).padStart(2, "0")}s`;
  return `${Math.floor(whole / 3600)}h${String(Math.floor((whole % 3600) / 60)).padStart(2, "0")}m`;
}

/** As people say it: 850 ms, 12.4 s, 3 min 05 s, 2 h 04 min. */
export function said(ms: number): string {
  if (ms < 1000) return `${Math.round(ms)} ms`;
  const seconds = ms / 1000;
  if (seconds < 60) return `${seconds.toFixed(1)} s`;
  const whole = Math.round(seconds);
  if (whole < 3600) return `${Math.floor(whole / 60)} min ${String(whole % 60).padStart(2, "0")} s`;
  return `${Math.floor(whole / 3600)} h ${String(Math.floor((whole % 3600) / 60)).padStart(2, "0")} min`;
}

function offset(ms: number): string {
  const whole = Math.max(0, ms) / 1000;
  if (whole < 60) return `+${whole.toFixed(1)}s`;
  const seconds = Math.floor(whole);
  if (seconds < 3600) return `+${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
  return `+${Math.floor(seconds / 3600)}:${String(Math.floor((seconds % 3600) / 60)).padStart(2, "0")}:${String(seconds % 60).padStart(2, "0")}`;
}

function clip(text: string, most: number): string {
  return text.length <= most ? text : most <= 1 ? text.slice(0, Math.max(0, most)) : `${text.slice(0, most - 1)}…`;
}

/** `head` then `items`, comma-separated, over as many lines as `width` needs (later lines indented). */
function wrap(head: string, items: string[], width: number): string[] {
  const room = Math.max(width, 40);
  const out: string[] = [];
  let line = head;
  for (const [at, item] of items.entries()) {
    const piece = `${item}${at < items.length - 1 ? "," : ""}`;
    if (line.trim() !== "" && line !== head && line.length + 1 + piece.length > room) {
      out.push(line);
      line = `  ${piece}`;
    } else line = line === head ? `${head}${piece}` : `${line} ${piece}`;
  }
  out.push(line);
  return out.map((one) => clip(one, room));
}

function stamp(at: number): string {
  const date = new Date(at);
  const two = (n: number) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${two(date.getMonth() + 1)}-${two(date.getDate())} ${two(date.getHours())}:${two(date.getMinutes())}:${two(date.getSeconds())}`;
}

const outcomeWord = (outcome: SpanRecord["outcome"]) => (outcome === "ok" ? "done" : outcome === "running" ? "running" : outcome);

/** Small facts worth a glance in a row: frames first, sizes in MB, times as times, dollars as dollars. */
function facts(attrs: SpanRecord["attrs"]): string {
  if (attrs === undefined) return "";
  const out: string[] = [];
  const entries = Object.entries(attrs).sort(([a], [b]) => (a === "frames" ? -1 : b === "frames" ? 1 : 0));
  for (const [name, value] of entries) {
    if (["task", "short", "project"].includes(name)) continue;
    const words = name.replace(/_(ms|usd)$/u, "").split("_").join(" ");
    if (typeof value !== "number") out.push(`${words} ${String(value)}`);
    else if (name === "frames") out.push(`${value} frames`);
    else if (name.includes("bytes")) out.push(`${words === "bytes" ? "" : `${words} `}${(value / 1e6).toFixed(value >= 1e8 ? 0 : 1)} MB`);
    else if (name.endsWith("_ms")) out.push(`${words} ${short(value)}`);
    else if (name === "usd" || name.endsWith("_usd")) out.push(`${words === "usd" ? "" : `${words} `}$${value.toFixed(2)}`);
    else out.push(`${words} ${Number.isInteger(value) ? value : value.toFixed(1)}`);
  }
  return out.join(", ");
}

/** A job as a waterfall in `width` columns: each stage under its parent with its start, time, wait and work. */
export function timelineText(line: Timeline, width = 100): string {
  const job = line.job;
  const total = Math.max(job.ms, 1);
  const waited = job.wait_ms >= 1 ? ` · waited ${said(job.wait_ms)} (${Math.round((job.wait_ms / total) * 100)}%)` : "";
  const head = [
    `${job.name} ${job.id}${job.title === undefined ? "" : ` · ${job.title}`}${job.subject === undefined ? "" : ` (${job.subject})`}`,
    `${outcomeWord(job.outcome)}${job.outcome === "running" ? " for" : job.outcome === "ok" ? " in" : " after"} ${said(job.ms)}${waited} · began ${stamp(job.start)}${job.key === undefined ? "" : ` · ${job.key}`}`,
    ...(job.reason === undefined ? [] : [`why: ${job.reason}`]),
  ].map((one) => clip(one, Math.max(width, 40)));
  head.push("");
  const columns = ["start", "took", "wait", "work"];
  // A wait that took no time is kept (--json has it) but not shown.
  const cells = rows(line).filter((row) => !(row.wait === true && row.ms < 1 && row.outcome === "ok")).map((row) => {
    const label = `${"  ".repeat(row.depth)}${row.name}${row.n > 1 ? ` ×${row.n}${row.max_ms === undefined ? "" : `, worst ${short(row.max_ms)}`}` : ""}`;
    const note = [row.outcome === "ok" ? "" : row.outcome === "running" ? "running" : `${row.outcome.toUpperCase()}${row.reason === undefined ? "" : `: ${row.reason}`}`, facts(row.attrs)].filter(Boolean).join(" · ");
    return {
      start: offset(row.offset),
      took: short(row.ms),
      wait: row.wait_ms >= 1 ? short(row.wait_ms) : "",
      work: row.wait === true ? "" : short(Math.max(0, row.ms - row.wait_ms)),
      label: note === "" ? label : `${label}  ${note}`,
    };
  });
  const widths = columns.map((column) => Math.max(column.length, ...cells.map((cell) => cell[column as "start"].length)));
  const left = widths.reduce((sum, one) => sum + one + 2, 0);
  const room = Math.max(20, width - left);
  const lines = [
    `${columns.map((column, at) => column.padStart(widths[at]!)).join("  ")}  stage`,
    ...cells.map((cell) => `${columns.map((column, at) => cell[column as "start"].padStart(widths[at]!)).join("  ")}  ${clip(cell.label, room)}`),
  ];
  const went = where(line).slice(0, 5).map((one) => `${one.name} ${said(one.ms)} (${Math.round(one.share * 100)}%)`);
  const tail = [
    "",
    ...(went.length === 0 ? [] : wrap("Where the time went: ", went, width)),
    ...(line.others.length === 0 ? [] : wrap("Earlier: ", line.others.slice(0, 5).map((one) => `${one.id} (${stamp(one.start)}, ${outcomeWord(one.outcome)})`), width)),
  ];
  return [...head, ...lines, ...tail].join("\n").trimEnd();
}

/** `edit timings`: each kind of job in a line, then the stages as a table, in `width` columns. */
export function statsText(found: { jobs: Stat[]; stages: Stat[] }, width = 100, limit = 40): string {
  if (found.jobs.length === 0 && found.stages.length === 0) return "No timings in that range";
  const jobLines = found.jobs.map((one) => {
    const mostly = one.wait_share >= 0.5 ? `mostly waiting${one.waits_on === undefined ? "" : ` (on ${one.waits_on})`}` : one.wait_share >= 0.05 ? `${Math.round(one.wait_share * 100)}% waiting${one.waits_on === undefined ? "" : ` (mostly on ${one.waits_on})`}` : "working, hardly waiting";
    const bad = [one.failed > 0 ? `${one.failed} failed` : "", one.cancelled > 0 ? `${one.cancelled} cancelled` : ""].filter(Boolean).join(", ");
    return clip(`${one.kind === one.name ? one.kind : `${one.kind} · ${one.name}`}: ${one.count} · typical ${said(one.median_ms)} · worst ${said(one.max_ms)} · ${mostly}${bad === "" ? "" : ` · ${bad}`}`, width - 2);
  });
  const columns = ["count", "failed", "median", "p90", "worst", "total", "wait"];
  const cells = found.stages.slice(0, limit).map((one) => ({
    count: String(one.count),
    failed: one.failed > 0 ? String(one.failed) : "",
    median: short(one.median_ms),
    p90: short(one.p90_ms),
    worst: short(one.max_ms),
    total: short(one.total_ms),
    wait: one.wait_ms >= 1 ? `${Math.round(one.wait_share * 100)}%` : "",
    stage: `${one.kind}: ${one.name}`,
  }));
  const widths = columns.map((column) => Math.max(column.length, ...cells.map((cell) => cell[column as "count"].length)));
  const room = Math.max(20, width - widths.reduce((sum, one) => sum + one + 2, 0));
  const table = [
    `${columns.map((column, at) => column.padStart(widths[at]!)).join("  ")}  stage`,
    ...cells.map((cell) => `${columns.map((column, at) => cell[column as "count"].padStart(widths[at]!)).join("  ")}  ${clip(cell.stage, room)}`),
  ];
  const more = found.stages.length > limit ? [`(${found.stages.length - limit} more stages: --name or --category narrows it, --json has them all)`] : [];
  return [...(jobLines.length === 0 ? [] : ["Jobs:", ...jobLines.map((line) => `  ${line}`), ""]), ...(cells.length === 0 ? [] : ["Stages, the most time first:", ...table, ...more])].join("\n").trimEnd();
}
