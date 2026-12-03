// `edit logs`, `edit timeline` and `edit timings` (Sphe, Dec 2: pull logs "and choose categories of things to pull so
// we know EXACTLY how long things take, EXACTLY what steps are taking"). They only read: from this machine's files
// with no Edit running (what's still running comes from the Edit running, when there is one), or with `--mac <name>`
// another Mac's as it sent them to the team's cloud (an admin's sign-in; through the running Edit's, else this data
// folder's). The reading itself is log_read.ts and trace_read.ts, which the server's routes use too.
//
//   edit logs [-f] [-n N] [--area a,b] [--since 2h] [--grep re] [--level warn|error] [--job <id>] [--mac <name>] [--json]
//   edit timeline <export|turn|task id, job key or project> [--since 7d] [--mac <name>] [--json]
//   edit timings [--category export,turn] [--since 1d] [--name pattern] [--mac <name>] [--json]

import fs from "node:fs";

import * as accounts from "./accounts.ts";
import { api, checkFlags, flags, health, listening, target, wantHelp, width } from "./cli_client.ts";
import * as logRead from "./log_read.ts";
import { join } from "./paths.ts";
import type { SpanRecord } from "./trace.ts";
import * as traceRead from "./trace_read.ts";

type Flags = ReturnType<typeof flags>;

const TRACE_USAGE: Record<string, string> = {
  logs: "usage: edit logs [-f|--follow] [-n N|--lines N] [--area a,b] [--since 2h] [--grep re] [--level warn|error] [--job <id>] [--mac <name>] [--json]",
  timeline: "usage: edit timeline <export|turn|task id, job key or project> [--since 7d] [--mac <name>] [--json]",
  timings: "usage: edit timings [--category export,turn] [--since 1d] [--name pattern] [--mac <name>] [--json]",
};

/** Runs `edit logs|timeline|timings …` (`args` with the command first). */
export async function run(args: string[]): Promise<void> {
  const [command, ...rest] = args;
  const given = flags(rest.flatMap((arg) => (arg === "-f" ? ["--follow"] : [arg])));
  try {
    const usage = TRACE_USAGE[command ?? "logs"] ?? TRACE_USAGE.logs!;
    if (wantHelp(given)) {
      console.log(usage);
      return;
    }
    if (command === "timeline") {
      checkFlags(given, ["since", "mac"], usage);
      return await timelineCommand(given);
    }
    if (command === "timings") {
      checkFlags(given, ["category", "since", "name", "mac"], usage);
      return await timingsCommand(given);
    }
    checkFlags(given, ["follow", "n", "lines", "area", "since", "grep", "level", "job", "mac"], usage);
    return await logsCommand(given);
  } catch (error) {
    console.error(`edit: ${error instanceof Error ? error.message : String(error)}`);
    process.exit(1);
  }
}

function sinceOf(given: Flags, fallback: number | null): number {
  const text = given.get("since");
  if (text === undefined) return fallback === null ? 0 : Date.now() - fallback;
  const back = logRead.duration(text);
  if (back === null) throw new Error(`--since ${text}: say it as 30m, 2h, 1d or 1w`);
  return Date.now() - back;
}

/** The Edit running here answers (within a second), so what's open in it can be asked; else null. */
async function running(): Promise<boolean> {
  return (await listening(target.port, 500)) && (await health(target.port, 1_500)) !== null;
}

/** Signed in here as an admin, from this data folder's kept sign-in (no Edit running to ask through). */
async function adminHere(): Promise<void> {
  await accounts.renew(target.home);
  const refused = logRead.notAdmin();
  if (refused !== null) throw new Error(refused);
}

const columns = () => {
  const room = width();
  return Number.isFinite(room) ? room : 120;
};

/** The query string of the flags given. */
function query(pairs: Record<string, string | undefined>): string {
  const out = new URLSearchParams();
  for (const [name, value] of Object.entries(pairs)) if (value !== undefined) out.set(name, value);
  return out.toString();
}

/**
 * This machine's spans since `from`: with Edit running, it's asked first for what's open (which writes what it holds:
 * a span that ended in the last second is in the file once that answers), then the file is read.
 */
async function localSpans(from: number): Promise<SpanRecord[]> {
  const open = (await running()) ? (await api<{ spans: SpanRecord[] }>("GET", "/api/trace/open")).spans : [];
  return traceRead.withOpen(await traceRead.read(join(target.home, "logs"), from), open);
}

// ---------------------------------------------------------------- edit timeline

async function timelineCommand(given: Flags): Promise<void> {
  const id = given.rest[0];
  if (id === undefined) throw new Error("usage: edit timeline <export|turn|task id, job key or project> [--since 7d] [--mac <name>] [--json]");
  const mac = given.get("mac");
  // Another Mac's: a week back unless said (each day is a cloud list).
  const from = sinceOf(given, mac === undefined ? null : logRead.MAC_BACK_MS);
  let line: traceRead.Timeline | null;
  if (mac !== undefined && (await running())) {
    const answer = await api<{ job: SpanRecord | null; spans?: SpanRecord[]; others?: SpanRecord[] }>("GET", `/api/trace/timeline?${query({ id, mac, since: given.get("since") })}`);
    line = answer.job === null ? null : traceRead.timeline(answer.spans ?? [], answer.job.id);
  } else {
    let spans: SpanRecord[];
    if (mac !== undefined) {
      await adminHere();
      spans = await logRead.remoteSpans(await logRead.macNamed(mac), from);
    } else spans = await localSpans(from);
    line = traceRead.timeline(spans, id);
  }
  if (line === null) throw new Error(`no job ${id} in the timings${mac === undefined ? " here" : ` ${mac} sent`}: an export's or turn's id, a task id (edit tasks), a job key (edit jobs) or a project; edit timings lists what was timed`);
  if (given.json) console.log(JSON.stringify(await logRead.timelineAnswer(line, columns()), null, 2));
  else console.log(traceRead.timelineText(line, columns()));
}

// ---------------------------------------------------------------- edit timings

async function timingsCommand(given: Flags): Promise<void> {
  const mac = given.get("mac");
  const from = sinceOf(given, 86_400_000);
  const filter: traceRead.Filter = { since: from, ...(given.get("category") === undefined ? {} : { category: given.get("category")! }), ...(given.get("name") === undefined ? {} : { name: given.get("name")! }) };
  let found: ReturnType<typeof traceRead.stats>;
  if (mac !== undefined && (await running())) {
    found = await api("GET", `/api/trace/timings?${query({ mac, since: given.get("since") ?? "1d", category: filter.category, name: filter.name })}`);
  } else {
    let spans: SpanRecord[];
    if (mac !== undefined) {
      await adminHere();
      spans = await logRead.remoteSpans(await logRead.macNamed(mac), from);
    } else spans = await localSpans(from);
    found = traceRead.stats(spans, filter);
  }
  if (given.json) console.log(JSON.stringify(found, null, 2));
  else console.log(traceRead.statsText(found, columns()));
}

// ---------------------------------------------------------------- edit logs

async function logsCommand(given: Flags): Promise<void> {
  const follow = given.has("follow");
  const area = given.get("area") ?? given.get("category");
  const picks = { level: given.get("level"), area, grep: given.get("grep"), job: given.get("job") };
  const mac = given.get("mac");
  const filtered = mac !== undefined || given.json || given.has("since") || Object.values(picks).some((one) => one !== undefined);
  const count = Number(given.get("n") ?? given.get("lines") ?? (filtered ? 200 : 50)) || 50;
  const path = join(target.home, "logs", "edit.log");
  // As it always was: the last lines, then (-f) what's written after.
  if (!filtered) return tail(path, count, follow, null);
  if (follow && (mac !== undefined || picks.job !== undefined)) throw new Error("-f follows this machine's log as it's written: not with --mac or --job");
  // A job's lines from its start (another Mac's: its timings a week back unless said); else the last two hours.
  const from = sinceOf(given, picks.job === undefined ? 2 * 3_600_000 : mac === undefined ? null : logRead.MAC_BACK_MS);
  let picked: logRead.Picked;
  // Another Mac's through the running Edit's sign-in; a job here through the running Edit, which has it if it's running.
  if ((mac !== undefined || picks.job !== undefined) && (await running())) {
    picked = await api("GET", `/api/host/logs?${query({ mac, since: given.get("since"), lines: String(count), ...picks })}`);
  } else {
    if (mac !== undefined) await adminHere();
    picked = await logRead.logs(target.home, { from, limit: count, ...(mac === undefined ? {} : { mac: await logRead.macNamed(mac) }), ...Object.fromEntries(Object.entries(picks).filter(([, value]) => value !== undefined)) });
  }
  for (const note of picked.notes) console.error(`edit: ${note}`);
  if (given.json) for (const entry of logRead.entries(picked.lines)) console.log(JSON.stringify(entry));
  else if (picked.lines.length > 0) console.log(picked.lines.join("\n"));
  if (!given.json) console.error(`edit: ${picked.matched} line${picked.matched === 1 ? "" : "s"} matched${picked.matched > picked.lines.length ? ` (the last ${picked.lines.length} shown; -n more)` : ""}${picked.job === null ? "" : ` · job ${picked.job.id}, ${traceRead.said(picked.job.ms)}`}`);
  if (follow) await tail(path, 0, true, matcher(picks), true);
}

/** A line passes the level, area and pattern asked for. */
function matcher(picks: { level?: string | undefined; area?: string | undefined; grep?: string | undefined }): (line: string) => boolean {
  const grep = picks.grep === undefined ? null : new RegExp(picks.grep, "iu");
  const levels = picks.level === "error" ? ["ERROR"] : picks.level === "warn" ? ["WARN", "ERROR"] : null;
  const areas = picks.area?.split(",").map((one) => one.trim()).filter(Boolean) ?? null;
  return (line) => (levels === null || levels.some((one) => line.includes(` ${one} [`))) && (areas === null || areas.some((one) => line.includes(` [${one}] `))) && (grep === null || grep.test(line));
}

/** `<log>`'s last `count` lines (those `keep` passes), and with `follow` what's written after, as it's written (a new file once it rotates). */
async function tail(path: string, count: number, follow: boolean, keep: ((line: string) => boolean) | null, fromEnd = false): Promise<void> {
  let at = 0;
  try {
    const text = fs.readFileSync(path, "utf8");
    if (!fromEnd) {
      const lines = text.split("\n");
      const shown = keep === null ? lines.slice(-count - 1) : [...lines.filter(keep).slice(-count), ""];
      process.stdout.write(shown.join("\n"));
    }
    at = Buffer.byteLength(text);
  } catch {
    if (!follow) throw new Error(`no log at ${path} yet`);
  }
  let partial = "";
  while (follow) {
    await Bun.sleep(500);
    let bytes = 0;
    try {
      bytes = fs.statSync(path).size;
    } catch {
      continue;
    }
    // Rotated (edit.log set aside as edit.log.1): the new file from its start.
    if (bytes < at) at = 0;
    if (bytes === at) continue;
    const fd = fs.openSync(path, "r");
    const chunk = Buffer.alloc(bytes - at);
    fs.readSync(fd, chunk, 0, chunk.length, at);
    fs.closeSync(fd);
    at = bytes;
    if (keep === null) {
      process.stdout.write(chunk);
      continue;
    }
    const lines = (partial + chunk.toString("utf8")).split("\n");
    partial = lines.pop() ?? "";
    for (const line of lines) if (keep(line)) process.stdout.write(`${line}\n`);
  }
}
