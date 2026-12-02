// Reading the log and the timings, this machine's from its files or another Mac's as log_ship.ts sent them to the
// team's cloud (an admin's), filtered alike everywhere: by time (`since`), level, area, a pattern, or one job (`job`:
// the lines about it while it ran, by its id, project, name or task). One reader for `edit logs`, `edit timeline`,
// `edit timings` (cli_trace.ts), their routes here (the app, remote diagnosis) and scripts/remote.ts `logs`.

import * as fs from "node:fs";
import * as os from "node:os";

import * as accounts from "./accounts.ts";
import type { App } from "./app.ts";
import * as cloud from "./cloud.ts";
import * as diag from "./diag.ts";
import { bad, json } from "./http/errors.ts";
import type { Router } from "./http/router.ts";
import * as logShip from "./log_ship.ts";
import { join } from "./paths.ts";
import { slug } from "./problem_reports.ts";
import { breather } from "./thread.ts";
import * as trace from "./trace.ts";
import * as traceRead from "./trace_read.ts";

/** How far back another Mac's timings are looked for when no `since` says (each day is a cloud list; R2 keeps 30). */
export const MAC_BACK_MS = 7 * 86_400_000;

/** A breath that never waits (the CLI's: no one else waits on its thread). */
const straight = async (): Promise<void> => {};

/** Where another Mac's chunks are kept once fetched (a chunk never changes, so each is fetched once). */
export const PULLED = join(os.tmpdir(), "edit-remote");

/** `30m`, `2h`, `1d`, `45s` (or seconds) in ms; null when it isn't one. */
export function duration(text: string | undefined): number | null {
  if (text === undefined) return null;
  const match = /^(\d+(?:\.\d+)?)(s|m|h|d|w)?$/u.exec(text.trim());
  if (match === null) return null;
  return Number(match[1]) * { s: 1000, m: 60_000, h: 3_600_000, d: 86_400_000, w: 604_800_000 }[(match[2] ?? "s") as "s"];
}

// ---------------------------------------------------------------- whose

/** The Mac `name` names as its log is kept (its report's name, or a part of it): one, or an error naming the matches. */
export async function macNamed(name: string): Promise<string> {
  const macs = (await cloud.list("edit/reports/latest/")).map((one) => one.key.slice("edit/reports/latest/".length).replace(/\.txt$/u, ""));
  const wanted = slug(name);
  const found = macs.includes(wanted) ? [wanted] : macs.filter((mac) => mac.includes(wanted));
  if (found.length > 1) throw new Error(`${name} could be ${found.join(" or ")}`);
  if (found.length === 0) throw new Error(`no Mac called ${name} has sent a report: ${macs.join(", ") || "none have"}`);
  return found[0]!;
}

/** Reading another Mac's needs an admin's sign-in: why not, or null. */
export function notAdmin(): string | null {
  const status = accounts.status() as { signed_in?: boolean; admin?: boolean; person?: { email?: string } | null };
  if (status.signed_in !== true) return "reading another Mac's log needs Edit signed in (edit login)";
  if (status.admin !== true) return `${status.person?.email ?? "this sign-in"} isn't an admin: only an admin reads another Mac's log`;
  return null;
}

// ---------------------------------------------------------------- the log

/** A log's lines and their time zone (minutes east of UTC), as `logShip.pick` takes them. */
export interface Chunk {
  tz: number | null;
  lines: string[];
  notes?: string[];
}

/** This machine's log files (edit.log and those set aside) last written at or after `from`, oldest first. */
export async function localLog(dir: string, from: number, kept = diag.rotation.kept): Promise<Chunk[]> {
  const out: Chunk[] = [];
  const tz = -new Date().getTimezoneOffset();
  for (let n = kept; n >= 0; n--) {
    const path = join(dir, n === 0 ? "edit.log" : `edit.log.${n}`);
    const stat = await fs.promises.stat(path).catch(() => null);
    if (stat === null || stat.mtimeMs < from) continue;
    const text = await fs.promises.readFile(path, "utf8").catch(() => "");
    const lines = text.split("\n");
    if (lines.at(-1) === "") lines.pop();
    out.push({ tz, lines });
  }
  return out;
}

/** `mac`'s log chunks sent since `from` (fetched once each), oldest first, and the time the latest was sent. */
export async function remoteLog(mac: string, from: number, breathe: () => Promise<void> = straight): Promise<{ chunks: Chunk[]; latest: number | null }> {
  const paths = await logShip.pullLogs(mac, from, join(PULLED, "logs", mac));
  const chunks: Chunk[] = [];
  // Read and unzipped off the thread, a chunk at a time.
  for (const path of paths) {
    chunks.push(await logShip.readSentAsync(path));
    await breathe();
  }
  return { chunks, latest: paths.length === 0 ? null : logShip.keyTime(paths.at(-1)!) };
}

/** `mac`'s timings sent since `from`. */
export async function remoteSpans(mac: string, from: number, breathe: () => Promise<void> = straight): Promise<trace.SpanRecord[]> {
  const paths = await logShip.pullTimings(mac, from, join(PULLED, "logs", mac));
  const out: trace.SpanRecord[] = [];
  for (const path of paths) out.push(...(await traceRead.parseAsync((await logShip.readSentAsync(path)).lines.join("\n"), breathe)));
  return out;
}

export interface LogQuery {
  /** ms since the epoch: lines from then on. */
  from: number;
  level?: string;
  /** One area or several, comma-separated. */
  area?: string;
  grep?: string;
  /** Only the lines about this job while it ran (its id, task, key, project or name). */
  job?: string;
  /** The last this many entries. */
  limit: number;
  /** Another Mac's (an admin's): its name as `macNamed` takes it. */
  mac?: string;
}

/** One log entry (a line and its continuation lines). */
export interface Entry {
  at: string;
  level: string;
  area: string;
  message: string;
}

export interface Picked {
  /** Entries matched (more than `lines` holds when cut to the limit). */
  matched: number;
  lines: string[];
  /** The job asked for, when there was one. */
  job: trace.SpanRecord | null;
  /** Said about what was read: chunks cut short, how fresh another Mac's is. */
  notes: string[];
}

/** The ids and names a job's lines say, and when it ran: from its timeline (the jobs it started too). */
export function jobLines(line: traceRead.Timeline): { from: number; to: number; test: (entry: string[], at: number) => boolean } {
  const words = new Set<string>();
  for (const span of line.spans) {
    if (span.id !== span.job) continue;
    for (const one of [span.id, span.key, span.subject, span.title, span.attrs?.task, span.attrs?.short]) if (typeof one === "string" && one.length >= 4) words.add(one);
  }
  const from = line.job.start - 2000;
  const to = line.job.start + line.job.ms + 2000;
  return { from, to, test: (entry, at) => at >= from && at <= to && [...words].some((word) => entry[0]!.includes(word)) };
}

/** The log lines `query` picks, here or on another Mac. */
export async function logs(home: string, query: LogQuery, breathe: () => Promise<void> = straight): Promise<Picked> {
  const notes: string[] = [];
  let from = query.from;
  let test: ((entry: string[], at: number) => boolean) | undefined;
  let to: number | undefined;
  let job: trace.SpanRecord | null = null;
  if (query.job !== undefined) {
    // Here: what's held written first, and what's running now (in the server; the CLI asks it, cli_trace.ts).
    const all = await spans(home, query.mac === undefined ? 0 : query.from, query.mac, breathe);
    const line = await traceRead.timelineAsync(all, query.job, breathe);
    if (line === null) throw new Error(`no job ${query.job} in the timings${query.mac === undefined ? "" : ` ${query.mac} sent`} (edit timings lists the kinds; edit timeline <project> finds a project's)`);
    job = line.job;
    const picked = jobLines(line);
    from = picked.from;
    to = picked.to;
    test = picked.test;
  }
  let chunks: Chunk[];
  if (query.mac === undefined) chunks = await localLog(join(home, "logs"), from);
  else {
    const got = await remoteLog(query.mac, from, breathe);
    if (got.chunks.length === 0) throw new Error(`${query.mac} sent no log since ${new Date(from).toISOString()}: Edit wasn't open there`);
    for (const note of got.chunks.flatMap((chunk) => (chunk.notes ?? []).slice(1))) notes.push(note);
    if (got.latest !== null) notes.push(`the latest of ${got.chunks.length} chunk(s) was sent ${diag.human(Date.now() - got.latest)} ago`);
    chunks = got.chunks;
  }
  const picked = await logShip.pickAsync(chunks, {
    from,
    ...(to === undefined ? {} : { to }),
    ...(query.level === undefined ? {} : { level: query.level.toLowerCase() }),
    ...(query.area === undefined ? {} : { area: query.area }),
    ...(query.grep === undefined ? {} : { grep: query.grep }),
    ...(test === undefined ? {} : { test }),
    limit: Math.max(1, query.limit),
  }, breathe);
  return { matched: picked.matched, lines: picked.lines, job, notes };
}

/** Lines as entries (time, level, area, words; a continuation joined to its line), for --json. */
export function entries(lines: string[]): Entry[] {
  const out: Entry[] = [];
  for (const line of lines) {
    const found = /^(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.\d{3}) (INFO|WARN|ERROR) \[([^\]]*)\] (.*)$/u.exec(line);
    if (found !== null) out.push({ at: found[1]!, level: found[2]!.toLowerCase(), area: found[3]!, message: found[4]! });
    else if (out.length > 0) out.at(-1)!.message += `\n${line}`;
  }
  return out;
}

// ---------------------------------------------------------------- the timings

/** The spans since `from`, here (the files and what's open now) or another Mac's. */
export async function spans(home: string, from: number, mac?: string, breathe: () => Promise<void> = straight): Promise<trace.SpanRecord[]> {
  if (mac !== undefined) return remoteSpans(mac, from, breathe);
  await trace.flush();
  return traceRead.withOpen(await traceRead.read(join(home, "logs"), from, breathe), trace.openRecords());
}

/** A timeline's answer: the job, its rows, where the time went, and its text at `width`. */
export async function timelineAnswer(line: traceRead.Timeline, width = 100, breathe: () => Promise<void> = straight): Promise<Record<string, unknown>> {
  const where = await traceRead.whereAsync(line, breathe);
  return { job: line.job, rows: traceRead.rows(line), where, others: line.others.map((one) => ({ id: one.id, start: one.start, outcome: one.outcome, ms: one.ms })), spans: line.spans, text: traceRead.timelineText(line, width) };
}

/**
 * For this Mac's report: its jobs of the last `days` as `edit timings` says them, and the timelines of the latest
 * failed ones (`most`), so whoever reads the report sees which stage went wrong and how long each took.
 */
export async function reportLines(home: string, days = 2, most = 3): Promise<string[]> {
  const breathe = breather();
  const all = await spans(home, Date.now() - days * 86_400_000, undefined, breathe);
  const found = await traceRead.statsAsync(all, {}, breathe);
  if (found.jobs.length === 0) return ["none timed"];
  const failed = all.filter((span) => span.id === span.job && span.outcome === "failed").sort((a, b) => b.start - a.start).slice(0, most);
  const lines = [traceRead.statsText({ jobs: found.jobs, stages: found.stages.slice(0, 25) }, 140, 25)];
  for (const one of failed) {
    const line = await traceRead.timelineAsync(all, one.id, breathe);
    if (line !== null) lines.push("", `Failed: ${traceRead.timelineText({ ...line, others: [] }, 140)}`);
  }
  return lines;
}

// ---------------------------------------------------------------- routes

function since(query: URLSearchParams, fallback: number | null): number {
  const given = query.get("since");
  if (given === null) return fallback === null ? 0 : Date.now() - fallback;
  const back = duration(given);
  if (back === null) throw bad(`since=${given} isn't a time: 30m, 2h, 1d, 1w`);
  return Date.now() - back;
}

/** `?mac=` asked: an admin's, by the Mac's name; else null (this machine's). */
async function macOf(query: URLSearchParams): Promise<string | undefined> {
  const name = query.get("mac");
  if (name === null || name === "") return undefined;
  const refused = notAdmin();
  if (refused !== null) throw bad(refused);
  return macNamed(name);
}

/**
 * GET /api/trace/timeline?id=<job|task|key|project>[&since=7d][&width=100][&mac=], GET /api/trace/timings?[category=]
 * [&since=1d][&name=][&mac=], GET /api/trace/open (the spans open now) and GET /api/host/logs?[since=][&level=][&area=]
 * [&grep=][&job=][&lines=][&mac=]: what `edit timeline`, `edit timings` and `edit logs` print, for the app and remote
 * diagnosis (remote_control's `call`).
 */
export function routes(router: Router<App>): void {
  router
    .get("/api/trace/open", async () => {
      await trace.flush();
      return json({ spans: trace.openRecords() });
    })
    .get("/api/trace/timeline", async ({ app, query }) => {
      const id = query.get("id");
      if (id === null || id.trim() === "") throw bad("id= names the job: an export's or turn's id, a task id, a job key or a project");
      const mac = await macOf(query);
      const breathe = breather();
      // Another Mac's: a week back unless said (each day is a cloud list).
      const all = await spans(app.store.home, since(query, mac === undefined ? null : MAC_BACK_MS), mac, breathe);
      const line = await traceRead.timelineAsync(all, id, breathe);
      const width = Number(query.get("width") ?? 100);
      return json(line === null ? { job: null } : await timelineAnswer(line, Number.isFinite(width) && width >= 40 ? width : 100, breathe));
    })
    .get("/api/trace/timings", async ({ app, query }) => {
      const mac = await macOf(query);
      const from = since(query, 86_400_000);
      const breathe = breather();
      const all = await spans(app.store.home, from, mac, breathe);
      return json(await traceRead.statsAsync(all, { since: from, ...(query.get("category") === null ? {} : { category: query.get("category")! }), ...(query.get("name") === null ? {} : { name: query.get("name")! }) }, breathe));
    })
    .get("/api/host/logs", async ({ app, query }) => {
      const mac = await macOf(query);
      const picked = await logs(
        app.store.home,
        {
          // A job's lines: from its start (another Mac's: its timings a week back unless said).
          from: since(query, query.get("job") === null ? 2 * 3_600_000 : mac === undefined ? null : MAC_BACK_MS),
          limit: Math.max(1, Number(query.get("lines") ?? 500) || 500),
          ...(mac === undefined ? {} : { mac }),
          ...Object.fromEntries((["level", "area", "grep", "job"] as const).flatMap((name) => (query.get(name) === null ? [] : [[name, query.get(name)!]]))),
        },
        breather(),
      );
      return json({ ...picked, entries: entries(picked.lines) });
    });
}
