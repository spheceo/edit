// What an admin can ask a teammate's Edit to do besides updating
// (remote_support.ts), so that whatever goes wrong on their Mac can be found,
// fixed in code and shipped (update), and unblocked from here (the user,
// Oct 29: "if anything goes wrong … we're able to do things on our end, and
// they reflect on someone else's computer"; Oct 30: "so that they come back
// to something that works"):
//   - diagnostics: a report that leads with what needs attention (the disk,
//     the sign-in, setup, imports and syncs that stopped, turns gone quiet,
//     fixes waiting), then the machine, the work under way, every recurring
//     error grouped with its count and latest example, timings and the log;
//   - resume <project|script>: one stopped import picked up;
//   - unstick: everything that's stuck, unstuck at once (syncs waiting out a
//     failure tried again, stopped imports started again, agent turns quiet
//     for 15 minutes stopped, jobs given up after restarts started again, the cache cleaned when the disk is nearly full);
//   - restart: Edit started again in place, only when nothing's running;
//   - update-when-idle: the update installs itself once nobody has used the
//     window for 20 minutes and nothing's running (Sphe, Nov 1: "dont
//     restart the app while mathias is using it, wait for idle");
//   - ask-<question>: anything read-only an admin wants to know (remote_ask.ts);
//   - probe-<project or script>: a report of one import's whole error, its
//     source files' streams and a decode of their sound, so a damaged file
//     is seen from here without fetching it (Nov 1: Mom Secretly's 5.3 GB).
// None of these runs an agent turn, so nothing spends beyond what an import
// itself would.

import * as fs from "node:fs";
import * as os from "node:os";

import * as accounts from "./accounts.ts";
import * as busy from "./busy.ts";
import type { App } from "./app.ts";
import { cleanCacheGently, cleanCloudPreviews } from "./cache_cleanup.ts";
import * as cloudProjects from "./cloud_projects.ts";
import * as diag from "./diag.ts";
import * as gpuCard from "./gpu.ts";
import { API_TOKEN_HEADER } from "./http/host.ts";
import * as speeds from "./export_speeds.ts";
import { memorySummary } from "./export_capacity.ts";
import { useNow as memoryUse } from "./memory.ts";
import * as jobs from "./jobs.ts";
import * as planUse from "./plan_use.ts";
import * as editTime from "./edit_time.ts";
import * as logShip from "./log_ship.ts";
import * as logRead from "./log_read.ts";
import * as machinesLine from "./machines_line.ts";
import * as outages from "./outages.ts";
import { join } from "./paths.ts";
import * as storage from "./storage.ts";
import * as thread from "./thread.ts";
import * as presence from "./presence.ts";
import * as problemReports from "./problem_reports.ts";
import * as relay from "./relay.ts";
import * as script from "./script.ts";
import { restartSelf } from "./update.ts";
import { BUILD } from "./version.ts";
import * as writerCloud from "./writer/cloud.ts";
import * as writerImports from "./writer/imports.ts";
import * as writerJobs from "./writer/jobs.ts";
import * as writerStore from "./writer/store.ts";
import { THIS_MACHINE } from "./machine.ts";

/** The kinds this build carries out (Convex sends an older build only updates); `run` is remote_control.ts's. */
export const KINDS = ["update", "diagnostics", "resume", "run"] as const;
export type Kind = (typeof KINDS)[number];

/**
 * Actions that ride on a resume's target: the database knows update,
 * diagnostics and resume, and these words are never a project's (`p<ms>-<n>`)
 * or a script's (a UUID) id, so they needed no deploy of the database. A
 * build from before them answers "There's no project unstick" and changes
 * nothing.
 */
export const UNSTICK = "unstick";
export const RESTART = "restart";
export const IDLE_UPDATE = "update-when-idle";
export const PROBE = "probe-";

/** Idle: nobody has used the window this long (presence.ts); every kind of work carries on after an update. */
export const IDLE_MS = 20 * 60_000;

/** An agent turn whose chat hasn't changed this long is stuck, not thinking. */
const QUIET_MS = 15 * 60_000;
/** Under this much free disk, Edit can't import or export. */
const LOW_DISK = 5e9;

const gb = (bytes: number) => `${(bytes / 1e9).toFixed(1)} GB`;

/** The disk's free bytes where Edit keeps its data (tests stand in for it: the Mac running them may be short). */
export const disk = { free: (app: App): number | null => diskFree(app) };

function diskFree(app: App): number | null {
  try {
    const stat = fs.statfsSync(app.store.home);
    return stat.bavail * stat.bsize;
  } catch {
    return null;
  }
}

/** The disk's size where Edit keeps its data, or null. */
function diskTotal(app: App): number | null {
  try {
    const stat = fs.statfsSync(app.store.home);
    return stat.blocks * stat.bsize;
  } catch {
    return null;
  }
}

/** The line's measured speeds, down and up (export_speeds.ts), or that none was measured yet. */
function lineSaid(app: App): string {
  const kept = speeds.read(app.store.home);
  const said = (bps: number | undefined) => (bps === undefined || !(bps > 0) ? "?" : `${((bps * 8) / 1e6).toFixed(1)} Mbit/s`);
  return `${said(kept.download_bps)} down · ${said(kept.upload_bps)} up (as Edit last measured)`;
}

/** A big file of the team's this week (JJ's Midland recording): what "footage is kept here" is checked against. */
const TYPICAL_FILE_BYTES = 5.5e9;

/**
 * This Mac checked against Edit's own rules, as its report says them (honest council, Fable's check 3, Nov 19: the
 * free-space floor counted JJ's Mac as full and his report said nothing, its warning only under 5 GB): what Edit keeps
 * free here against what is, so whether footage is kept or streams, and how fast footage comes down. Plain lines.
 */
export function selfCheck(app: App): string[] {
  const out: string[] = [];
  // The graphics card stopped answering (gpu.ts): nothing on it ends until the computer restarts.
  const gpuDown = gpuCard.downWords();
  if (gpuDown !== null) out.push(`${gpuDown}: work on it is stuck, new work runs on the CPU.`);
  // The server's one thread kept for seconds: every page, play and progress line waited (thread.ts).
  const holds = thread.report();
  if (holds !== null) out.push(holds);
  const free = diskFree(app);
  if (free !== null) {
    const keep = storage.keepFreeBytes(app.store.home);
    const room = free - keep;
    if (room < 2e9) out.push(`Edit keeps ${gb(keep)} free here and ${gb(free)} are free: nothing new is kept on this Mac, footage streams.`);
    else if (room < TYPICAL_FILE_BYTES) out.push(`Edit keeps ${gb(keep)} free here and ${gb(free)} are free: footage over ${gb(room)} streams instead of being kept.`);
  }
  const down = speeds.read(app.store.home).download_bps;
  if (down !== undefined && down > 0 && down < 1e6) out.push(`Footage came down at ${(down / 1e6).toFixed(2)} MB/s lately: a ${gb(TYPICAL_FILE_BYTES)} file takes ${Math.round(TYPICAL_FILE_BYTES / down / 60)} min.`);
  // Waits that aren't moving (Fable's check 4): the same failure three times in a row on a piece of work.
  for (const job of jobs.list(app.store.home)) {
    if (job.state !== "waiting" || typeof job.args.same_count !== "number" || job.args.same_count < 3) continue;
    out.push(`Job ${job.key}: the same failure ${job.args.same_count} times in a row (${String(job.args.same_why ?? job.why ?? "").slice(0, 160)}).`);
  }
  // Running and nothing noted for 15 minutes (Nov 20): said here and once in the log as it crosses the line; it stops nothing.
  for (const job of jobs.still(app.store.home)) out.push(`${jobs.stillLine(job)}.`);
  // The farm's and remote support's live line down for minutes: what it watches is read meanwhile (machines_line.ts).
  out.push(...machinesLine.report());
  return out;
}

/** The projects whose agent turn is running, with how long each chat has been quiet. */
function turns(app: App): [project: string, quietMs: number][] {
  const running = (app.agents as { runningProjects?: () => string[] }).runningProjects?.() ?? [];
  return running.map((project) => {
    let quiet = 0;
    try {
      quiet = Date.now() - fs.statSync(join(app.store.home, "projects", `${project}.chat.json`)).mtimeMs;
    } catch {
      quiet = 0;
    }
    return [project, quiet];
  });
}

/** What needs someone's attention on this Mac, most likely to block work first. */
export async function attention(app: App, setup: { id: string; ok: boolean; title: string; fix: string }[], relayOk: boolean): Promise<string[]> {
  const out: string[] = [];
  const free = diskFree(app);
  if (free !== null && free < LOW_DISK) out.push(`The disk has ${gb(free)} free: imports and exports fail under a few GB (unstick cleans the cache).`);
  out.push(...selfCheck(app));
  const account = accounts.status() as { person?: { email?: string } | null };
  if (!account.person) out.push("Nobody is signed in: the cloud, transcription and voices are off.");
  if (!relayOk) out.push(`Edit's relay (${relay.url()}) doesn't answer: transcription, voices and the cloud are off.`);
  for (const check of setup) if (!check.ok) out.push(`${check.title} isn't ready: ${check.fix}`);
  const cloud = cloudProjects.cloudOf(app);
  for (const summary of app.store.list()) {
    const job = app.scripts.get(summary.id);
    if (job?.state === "failed") out.push(`Project ${summary.id} "${summary.name}": its import stopped${job.error ? ` (${job.error})` : ""} (resume or unstick starts it again).`);
    const status = (cloud?.status(summary.id) ?? {}) as { sync?: string; message?: string | null };
    if (status.message && status.sync !== "synced") out.push(`Project ${summary.id} "${summary.name}": cloud ${status.sync ?? "?"}: ${status.message}`);
  }
  const data = writerStore.dataDir(app.store.home);
  for (const row of await writerStore.listAsync(data)) {
    const refused = writerCloud.refused(row.id);
    if (refused !== null) out.push(`Script ${row.id} "${row.title}": NOT IN THE CLOUD: ${refused}`);
    if (row.status === "error" && !writerImports.importing(row.id)) out.push(`Script ${row.id} "${row.title}": its import stopped${row.error ? ` (${row.error})` : ""}${row.retryHelps === false ? "; this build stops there again however often it's retried: it needs a fix in Edit, then an update" : ""}.`);
    if (row.status === "needs_choice") out.push(`Script ${row.id} "${row.title}": its import waits on their choice: ${row.decision?.summary ?? ""}`);
  }
  for (const [project, quiet] of turns(app)) if (quiet > QUIET_MS) out.push(`Project ${project}: its agent turn has said nothing for ${Math.round(quiet / 60_000)} min (unstick stops it).`);
  for (const job of jobs.givenUp(app.store.home)) out.push(`Job ${job.key}: not started again (${job.given_up}) (unstick starts it again).`);
  for (const job of jobs.putOffNow(app.store.home)) out.push(`Job ${job.key}: put off ${job.put_off} time${job.put_off === 1 ? "" : "s"} (${job.why ?? "stopped"}); tried again by itself${job.retry_at === undefined ? "" : ` at ${new Date(job.retry_at).toISOString().slice(0, 16).replace("T", " ")} UTC`} (unstick starts it now).`);
  out.push(...waitingByItself(app.store.home));
  // An idea's or thumbnail's ending that never reached the cloud: its page still says Claude is working.
  for (const job of jobs.list(app.store.home)) if ((job.kind === "idea" || job.kind === "thumbnail") && job.state === "failed") out.push(`Job ${job.key}: ${job.error ?? "how it ended never reached the cloud"}.`);
  return out;
}

/**
 * Imports waiting by themselves on something the team shares, said once for
 * all of them (Nov 8: the transcription plan ran out and four imports on two
 * Macs stopped as errors; nobody heard until a teammate's screenshot). From
 * the job table: an edit's import (`case`) or a script's (`script`) waiting on
 * the plan's credit or the encoder.
 */
export function waitingByItself(home: string | null): string[] {
  const waiting = jobs.list(home).filter((job) => job.state === "waiting" && (job.kind === "case" || job.kind === "script"));
  const on = (what: string) => waiting.filter((job) => job.args.waiting_on === what);
  const out: string[] = [];
  const credit = on("quota");
  if (credit.length > 0) {
    const next = Math.min(...credit.map((job) => job.retry_at ?? Number.POSITIVE_INFINITY));
    out.push(`The transcription plan is out of credit: ${credit.length} import${credit.length === 1 ? "" : "s"} waiting (top it up for the team; Edit tries again by itself${Number.isFinite(next) ? `, next at ${new Date(next).toISOString().slice(11, 16)} UTC` : ""}).`);
  }
  const voice = on("voice");
  if (voice.length > 0) out.push(`ElevenLabs is out of voice credit: ${voice.length} voice-over${voice.length === 1 ? "" : "s"} waiting (top it up for the team; Edit tries again by itself).`);
  const drive = on("drive");
  if (drive.length > 0) out.push(`Google Drive's download limit: ${drive.length} import${drive.length === 1 ? "" : "s"} waiting (Edit tries again by itself, or replace the file with a copy's link).`);
  const encoder = on("encoder");
  if (encoder.length > 0) out.push(`${encoder.length} import${encoder.length === 1 ? "" : "s"} waiting for the hardware encoder (an export holds it): they carry on when it's free.`);
  return out;
}

/** Every recurring warning and error of the last two days: grouped by what it says (numbers, ids and quotes aside), each with its count, latest time and latest example. */
/** "last used: 3 min ago (…)": when someone last used the window (presence.ts). */
export function lastUsed(at: number | null, now = Date.now()): string {
  return at === null ? "last used: not since Edit started (no key, click or scroll in its window)" : `last used: ${diag.human(Math.max(0, now - at))} ago (a key, click or scroll in its window)`;
}

/**
 * The warnings and errors of the last two days, each kind once with its count,
 * and how many came since Edit last started (`started`): a kind with none since
 * is history, listed after those still happening (Nov 1: two days of a warning
 * already fixed on the running build read as a live flood).
 */
export function problems(lines: string[], now = Date.now(), started = 0): string[] {
  const since = now - 48 * 3600_000;
  const groups = new Map<string, { count: number; recent: number; last: string; example: string }>();
  for (const line of lines) {
    const found = /^(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d)\.\d+ (ERROR|WARN) \[([\w-]+)\] (.*)$/.exec(line);
    if (found === null || Date.parse(found[1]!.replace(" ", "T")) < since) continue;
    const shape = `${found[2]} [${found[3]}] ${found[4]!
      .replace(/"[^"]*"/g, '"…"')
      .replace(/\bp\d{10,}-\d+\b/g, "<project>")
      .replace(/\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/gi, "<script>")
      .replace(/\b[0-9a-f]{12,}\b/gi, "<id>")
      .replace(/\d+(\.\d+)?/g, "#")
      .slice(0, 160)}`;
    const group = groups.get(shape) ?? { count: 0, recent: 0, last: "", example: "" };
    group.count++;
    if (Date.parse(found[1]!.replace(" ", "T")) >= started) group.recent++;
    group.last = found[1]!;
    group.example = `${found[2]} [${found[3]}] ${found[4]!.slice(0, 300)}`;
    groups.set(shape, group);
  }
  return [...groups.values()]
    .sort((a, b) => Number(b.recent > 0) - Number(a.recent > 0) || b.count - a.count || b.last.localeCompare(a.last))
    .slice(0, 40)
    .map((group) => `${String(group.count).padStart(5)}× (${group.recent > 0 ? `${group.recent} since Edit started` : "none since Edit started"}) last ${group.last} · ${group.example}`);
}

/** The work under way: exports, imports, agent turns, Claude on scripts, the scripts' cloud. */
export function work(app: App): string[] {
  const out: string[] = [];
  out.push(`exports running: ${app.exports.running() ? "yes" : "no"}`);
  for (const summary of app.store.list()) {
    const job = app.scripts.get(summary.id);
    if (job !== null && job.state !== "done") out.push(`import ${summary.id} "${summary.name}": ${job.state}${job.error ? ` (${job.error})` : ""}`);
  }
  for (const [project, quiet] of turns(app)) out.push(`agent turn on ${project}: last said something ${Math.round(quiet / 1000)} s ago`);
  for (const [id, title, job] of writerJobs.runningList()) out.push(`Claude on script ${id} "${title}": ${(job as { stage?: string }).stage ?? "working"}`);
  out.push(`scripts' cloud: ${JSON.stringify(writerCloud.statusNow())}`);
  for (const job of jobs.list(app.store.home)) {
    // A finished import is kept only to show its lines on the page: not work under way.
    if (job.kind === "case" && job.state === "done") continue;
    out.push(`background job: ${job.kind}${job.project ? ` on ${job.project}` : ""}: ${job.state}${job.step ? `, ${job.step}` : ""}${job.error ? ` (${job.error})` : ""}${job.given_up ? ` (given up: ${job.given_up})` : ""}`);
  }
  return out;
}

/** Each project here: its name, cloud state and import, one line each. */
function projectLines(app: App): string[] {
  const cloud = cloudProjects.cloudOf(app);
  return app.store.list().map((summary) => {
    const id = summary.id;
    const status = (cloud?.status(id) ?? { cloud: false }) as { cloud?: boolean; sync?: string; message?: string | null };
    const job = app.scripts.get(id);
    const where = status.cloud ? `cloud ${status.sync ?? "?"}${status.message ? ` (${status.message})` : ""}` : `only on ${THIS_MACHINE}`;
    const importing = job ? ` · import ${job.state}${job.error ? `: ${job.error}` : ""}` : "";
    return `${id} "${summary.name}" · ${where}${importing}`;
  });
}

/** Each script here: its title, cloud state, import and whether Claude is writing it, one line each. */
function scriptLines(app: App): string[] {
  const data = writerStore.dataDir(app.store.home);
  return writerStore.list(data).map((row) => {
    const refused = writerCloud.refused(row.id);
    const rev = writerCloud.revOf(data, row.id);
    const where = refused !== null ? `NOT IN THE CLOUD (${refused})` : rev === null ? `only on ${THIS_MACHINE}` : `cloud rev ${rev}`;
    const imported = row.status === "ready" ? "" : ` · import ${row.status}${row.error ? `: ${row.error}` : ""}`;
    const choice = row.decision ? ` · waits on a choice: ${row.decision.summary}` : "";
    const writing = writerJobs.running(row.id) ? " · Claude is writing" : "";
    return `${row.id} "${row.title}" · ${where}${imported}${choice}${writing}`;
  });
}

/** The log's last `count` lines: the file's (from before a restart too), else what's in memory. */
function logTail(app: App, count: number): string[] {
  try {
    const text = fs.readFileSync(join(app.store.home, "logs", "edit.log"), "utf8");
    return text.split("\n").filter((line) => line !== "").slice(-count);
  } catch {
    return diag.lines(count).map((line) => `${diag.stamp(line.at)} ${line.level.toUpperCase()} [${line.area}] ${line.message}`);
  }
}

/** Sends this Mac's report to the team's reports; where it went. */
export async function diagnostics(app: App): Promise<string> {
  const { key } = await problemReports.send(app.store.home, app.machine, diag.scrub(await report(app)));
  return key;
}

/**
 * How often this Mac looks whether its latest report has changed (and sends
 * its log, log_ship.ts), and the longest it goes without sending one: every
 * other look, so it's at most ten minutes old (Sphe, Nov 15; it was an hour).
 */
const LATEST_EVERY_MS = 5 * 60_000;
const LATEST_AT_LEAST_MS = 9 * 60_000;
const keeping = new WeakSet<App>();

/**
 * Keeps this Mac's latest report in the cloud while Edit runs
 * (problem_reports.publishLatest): sent when what needs attention changes
 * (looked at every five minutes), else every ten minutes, so an admin sees what
 * failed on a Mac that has since been closed. Its log goes up on the same
 * beat (log_ship.ts), and at once what the last run left.
 */
export function keepLatest(app: App): void {
  if (keeping.has(app)) return;
  keeping.add(app);
  let sent = "";
  let sentAt = 0;
  const look = async () => {
    try {
      const text = diag.scrub(await report(app, `Kept up to date by Edit itself (the latest from ${THIS_MACHINE}).`));
      const needs = text.slice(text.indexOf("Needs attention:"), text.indexOf("Machine:"));
      if (needs === sent && Date.now() - sentAt < LATEST_AT_LEAST_MS) return;
      await problemReports.publishLatest(app.store.home, app.machine, text);
      sent = needs;
      sentAt = Date.now();
    } catch (error) {
      // The cloud gone: said once, by outages.ts.
      if (!outages.quiet(error)) diag.warn("reports", `keeping ${THIS_MACHINE}'s latest report: ${diag.messageOf(error)}`);
    }
  };
  logShip.start(app);
  // Background rounds: skipped while the relay or R2 is down, but for one probe at a time (outages.ts); the log
  // written meanwhile goes up with the first round after (log_ship.ts keeps its mark).
  const latest = () => void outages.background(["relay", "r2"], look);
  setTimeout(latest, 60_000).unref?.();
  setInterval(() => {
    void outages.background(["relay", "r2"], () => logShip.ship());
    latest();
  }, LATEST_EVERY_MS).unref?.();
}

/** This Mac's report: what needs attention, the machine, the work under way, the problems, projects, scripts, timings and log. */
export async function report(app: App, why = "Diagnostics asked for by an admin (edit remote diagnostics)."): Promise<string> {
  const log = logTail(app, 3000);
  const slow = diag.timings().slice(0, 30).map((timing) => JSON.stringify(timing));
  const setup = await fetch(`http://127.0.0.1:${app.port}/api/setup`, {
    headers: app.apiToken ? { [API_TOKEN_HEADER]: app.apiToken } : {},
    signal: AbortSignal.timeout(15_000),
  })
    .then(async (answer) => ((await answer.json()) as { checks: { id: string; ok: boolean; title: string; fix: string }[] }).checks)
    .catch(() => [] as { id: string; ok: boolean; title: string; fix: string }[]);
  const began = Date.now();
  const relayOk = await fetch(`${relay.url()}/health`, { signal: AbortSignal.timeout(10_000) }).then((answer) => answer.ok, () => false);
  const relayMs = Date.now() - began;
  const account = accounts.status() as { person?: { email?: string } | null; admin?: boolean; perms?: string[] };
  const free = diskFree(app);
  const needs = await attention(app, setup, relayOk);
  const use = await memoryUse();
  let errors: string[] = [];
  try {
    errors = problems(fs.readFileSync(join(app.store.home, "logs", "edit.log"), "utf8").split("\n").slice(-200_000), Date.now(), Date.now() - diag.uptime());
  } catch {
    errors = [];
  }
  return [
    why,
    `Edit ${BUILD} · ${diag.osName()} ${diag.archName()} · up ${diag.human(diag.uptime())}`,
    lastUsed(presence.lastUsedAt()),
    "",
    "Needs attention:",
    ...(needs.length > 0 ? needs : ["nothing found"]),
    "",
    "Machine:",
    `disk: ${free === null ? "?" : gb(free)} free of ${diskTotal(app) === null ? "?" : gb(diskTotal(app)!)} · memory: ${memorySummary()} · load ${os.loadavg()[0]!.toFixed(2)} on ${os.availableParallelism()} cores`,
    `line: ${lineSaid(app)}`,
    ...(use === null ? [] : [`memory use: ${use}`]),
    `signed in: ${account.person?.email ?? "nobody"}${account.admin ? " (admin)" : ""} · capabilities: ${(account.perms ?? []).join(", ") || "none"}`,
    `relay: ${relayOk ? `answers in ${relayMs} ms` : "doesn't answer"} (${relay.url()})`,
    ...setup.map((check) => `${check.ok ? "ok" : "NOT READY"}: ${check.title}`),
    "",
    "Work under way:",
    ...work(app),
    "",
    "Problems in the last two days (each kind once, with its count):",
    ...(errors.length > 0 ? errors : ["none"]),
    "",
    "Projects:",
    ...projectLines(app),
    "",
    "Scripts:",
    ...scriptLines(app),
    "",
    // How long each edit took the agent (JJ, Nov 3: "a tracker on how long each edit takes").
    "Agent time (the last week's edits, every turn added up):",
    ...(() => {
      const lines = editTime.reportLines(app);
      return lines.length > 0 ? lines : ["none"];
    })(),
    "",
    // What the person's Claude plan paid for (Nov 4: Max plans used up in hours), and whether it was Edit (Nov 5).
    "Claude plan (Anthropic's meter; Edit's calls and other Claude Code on this Mac, at API prices; `ask usage` for every stretch):",
    ...(await planUse.reportLines()),
    "",
    // Each kind of job and stage, and the latest failed jobs stage by stage (trace.ts; edit timings, edit timeline).
    "Jobs (the last two days: edit timings, edit timeline <id>):",
    ...(await logRead.reportLines(app.store.home).catch((error: unknown) => [`the timings couldn't be read: ${diag.messageOf(error)}`])),
    "",
    "Timings:",
    ...slow,
    "",
    "Log:",
    ...log,
  ].join("\n");
}

/**
 * Picks up `projectId`'s import: a project only on this Mac goes to the
 * cloud first (so the team can open it), then an unfinished import starts
 * again. What happened, in a line.
 */
export async function resume(app: App, projectId: string): Promise<string> {
  if (projectId === UNSTICK) return unstick(app);
  if (projectId === RESTART) return restart(app);
  if (projectId === IDLE_UPDATE) return updateWhenIdle(app);
  if (projectId.startsWith(PROBE)) return probe(app, projectId.slice(PROBE.length));
  // An admin's question (remote_ask.ts): answered and sent up, nothing changed.
  if (projectId.startsWith("ask-")) return (await import("./remote_ask.ts")).answer(app, projectId);
  const live = app.store.get(projectId);
  if (live === null && writerStore.idOk(projectId) && writerStore.ids(writerStore.dataDir(app.store.home)).includes(projectId)) return resumeScript(app, projectId);
  if (live === null) throw new Error(`There's no project or script ${projectId} on ${THIS_MACHINE}.`);
  const done: string[] = [];
  const cloud = cloudProjects.cloudOf(app);
  if (cloud?.on() && (cloud.status(projectId) as { cloud?: boolean }).cloud !== true) {
    await cloudProjects.moveToCloud(app, projectId, true);
    done.push("moved to the cloud");
  }
  // The one way an import carries on (script.carryOn), as the job table's resumer does.
  const did = script.carryOn(app, projectId);
  if (did === "working") done.push(`import already ${app.scripts.get(projectId)?.state ?? "working"}`);
  else if (did === "started") done.push("import started again");
  else if (did === "finished") done.push("its import had finished (laid out): open it and Resume edit to finish the rest");
  const status = (cloud?.status(projectId) ?? {}) as { sync?: string; message?: string | null };
  if (status.message) done.push(`cloud: ${status.message}`);
  diag.info("remote", `resume ${projectId}: ${done.join("; ")}`);
  return `"${live.project.name}": ${done.join("; ")}`;
}

/**
 * Picks up a script: one the cloud refused or never got is tried again at
 * once, and an import that stopped (failed, interrupted when Edit closed, or
 * ready without its words) starts again from what it kept.
 */
function resumeScript(app: App, id: string): string {
  const data = writerStore.dataDir(app.store.home);
  const found = writerStore.read(writerStore.scriptDir(data, id));
  const done: string[] = [];
  const refused = writerCloud.refused(id);
  if (refused !== null || writerCloud.revOf(data, id) === null) {
    writerCloud.tryAgain(id);
    done.push(refused !== null ? `its cloud save tried again (it said: ${refused})` : "sent to the cloud");
  }
  const stopped = found.status === "error" || (found.status === "ready" && found.words.length === 0 && !found.noSpeech);
  if (writerImports.importing(id)) done.push("its import is already running");
  else if (stopped) {
    void writerImports.resume(app, data, id, { kind: "retry" }).catch((error: unknown) => diag.warn("remote", `resume ${id}: ${diag.messageOf(error)}`));
    done.push("import started again");
  } else if (found.status === "needs_choice") done.push(`its import waits on a choice they make: ${found.decision?.summary ?? ""}`);
  else done.push("its import had finished");
  diag.info("remote", `resume ${id}: ${done.join("; ")}`);
  return `"${found.title}": ${done.join("; ")}`;
}

/** Everything stuck on this Mac, unstuck at once, as the module notes say: what it did. */
export async function unstick(app: App): Promise<string> {
  const done: string[] = [];
  const cloud = cloudProjects.cloudOf(app);
  const projects = cloud?.retryNow() ?? 0;
  if (projects > 0) done.push(`${projects} project sync${projects === 1 ? "" : "s"} waiting out a failure tried again`);
  const scripts = writerCloud.tryAllAgain();
  if (scripts > 0) done.push(`${scripts} script${scripts === 1 ? "" : "s"} the cloud refused tried again`);
  for (const summary of app.store.list()) {
    // Stopped, or waiting by itself (credit, the encoder): tried now. One waiting on the person's answer stays.
    const job = app.scripts.get(summary.id);
    if (job === null || !(job.state === "failed" || (job.state === "waiting" && job.files.every((file) => file.state !== "failed")))) continue;
    if (script.carryOn(app, summary.id) === "started") done.push(`project "${summary.name}": import started again`);
  }
  const data = writerStore.dataDir(app.store.home);
  for (const row of writerStore.list(data)) {
    if (row.status !== "error" || writerImports.importing(row.id)) continue;
    // Stopped on a failure this build meets again (a 413): started again it would only stop there again, after its download (Nov 1).
    if (row.retryHelps === false) {
      done.push(`script "${row.title}": left stopped, as this build stops there again (${row.error ?? ""}); update ${THIS_MACHINE}, then resume it`);
      continue;
    }
    void writerImports.resume(app, data, row.id, { kind: "retry" }).catch((error: unknown) => diag.warn("remote", `unstick: script ${row.id}: ${diag.messageOf(error)}`));
    done.push(`script "${row.title}": import started again`);
  }
  for (const [project, quiet] of turns(app)) {
    if (quiet <= QUIET_MS) continue;
    await (app.agents as { stop?: (project: string) => Promise<void> }).stop?.(project);
    done.push(`project ${project}: its agent turn, quiet ${Math.round(quiet / 60_000)} min, stopped`);
  }
  const revived = jobs.startGivenUp(app.store.home);
  void revived.started.catch((error: unknown) => diag.warn("remote", `unstick: jobs: ${diag.messageOf(error)}`));
  for (const key of revived.keys) done.push(`job ${key}: started again`);
  const free = disk.free(app);
  if (free !== null && free < LOW_DISK) {
    const cleaned = (await cleanCloudPreviews(app, false)).bytes + (await cleanCacheGently(app, false)).bytes;
    done.push(`the disk had ${gb(free)} free: ${gb(cleaned)} of cache cleaned`);
  }
  const said = done.length > 0 ? done.join("; ") : "nothing was stuck";
  diag.info("remote", `unstick: ${said}`);
  return said;
}

/** What a restart would cut off now (busy.ts, the one answer). */
export const busyWith = busy.busyWith;

/** Starts Edit again in place once the answer has gone back, unless something's running (it would be cut off). */
export function restart(app: App): string {
  const running = busyWith(app);
  if (running.length > 0) throw new Error(`Not restarted: ${running.join(", ")} would be cut off. Try again when it's done, or unstick first.`);
  diag.info("remote", "restarting, as an admin asked");
  // Looked at again as it goes: work that started in the 3 s isn't cut off either.
  setTimeout(() => {
    const started = busyWith(app);
    if (started.length > 0) diag.warn("remote", `not restarted after all: ${started.join(", ")} started meanwhile`);
    else void restartSelf();
  }, 3_000).unref?.();
  return "restarting in 3 s";
}

// ---------------------------------------------------------------------------
// Update when idle

const idleIntent = (app: App) => join(app.store.home, "update-when-idle.json");
const restartIntent = (app: App) => join(app.store.home, "restart-when-idle.json");
const watchingIdle = new WeakSet<App>();

/** `edit update --restart-when-idle`'s marker: the running server itself sees it and starts again once idle (#188). */
export const restartWhenIdleFile = (home: string) => join(home, "restart-when-idle.json");

/** Whether this Mac is idle now: nobody used the window for IDLE_MS (or since Edit started, that long ago); work carries on after an update. */
export function idleNow(_app: App, now = Date.now(), started = now - process.uptime() * 1000): { idle: boolean; why: string } {
  const used = presence.lastUsedAt() ?? started;
  if (now - used < IDLE_MS) return { idle: false, why: `the window was used ${Math.round((now - used) / 60_000)} min ago` };
  return { idle: true, why: "idle" };
}

/** Asked from afar: the update waits for idle, kept across restarts, looked at every minute. */
export function updateWhenIdle(app: App): string {
  fs.writeFileSync(idleIntent(app), JSON.stringify({ at: Date.now() }));
  watchIdle(app);
  const now = idleNow(app);
  diag.info("remote", `update when idle asked (${now.why})`);
  return `will update once idle (nobody using the window for ${IDLE_MS / 60_000} min and nothing running that an update would lose); now: ${now.why}`;
}

/** Looks every minute whether an update asked for "when idle" can go in; started at boot, so an intent survives restarts. */
export function watchIdle(app: App, install: () => Promise<unknown> = () => app.updater.install()): void {
  if (watchingIdle.has(app)) return;
  watchingIdle.add(app);
  const look = async () => {
    if (fs.existsSync(idleIntent(app))) {
      const status = (await app.updater.status().catch(() => null)) as { enabled?: boolean; latest?: string | null } | null;
      if (status?.enabled !== true || !status.latest || status.latest === BUILD) {
        fs.rmSync(idleIntent(app), { force: true });
        diag.info("remote", `update when idle: nothing newer than ${BUILD}; forgotten`);
      } else {
        const now = idleNow(app);
        if (now.idle) {
          fs.rmSync(idleIntent(app), { force: true });
          diag.info("remote", `update when idle: idle, installing ${status.latest}`);
          await install().catch((error: unknown) => {
            // Not this time (work began meanwhile): asked again at the next look.
            fs.writeFileSync(idleIntent(app), JSON.stringify({ at: Date.now() }));
            diag.warn("remote", `update when idle: ${diag.messageOf(error)}; trying again when idle`);
          });
        }
      }
    }
    // `edit update --restart-when-idle`: the update is already installed; only the server running the old build waits.
    if (!fs.existsSync(restartIntent(app))) return;
    const now = idleNow(app);
    if (!now.idle) return;
    const running = busyWith(app);
    if (running.length > 0) return;
    fs.rmSync(restartIntent(app), { force: true });
    diag.info("remote", "restart when idle: idle and nothing running; restarting onto the installed build");
    setTimeout(() => void restartSelf(), 3_000).unref?.();
  };
  // A look that throws is said, never left unhandled (a test's Mac with no updater threw into whatever ran a minute later).
  setInterval(() => void look().catch((error: unknown) => diag.warn("remote", `update when idle: ${diag.messageOf(error)}`)), 60_000).unref?.();
}

// ---------------------------------------------------------------------------
// Probe one import

/** One import's whole error, its source files' streams and a decode of their sound, sent as a report; the report's key. */
export async function probe(app: App, id: string, send: typeof problemReports.send = problemReports.send): Promise<string> {
  const lines: string[] = [`Probe of ${id}, asked for by an admin (edit remote probe), on ${app.machine}, Edit ${BUILD}.`, ""];
  const files: string[] = [];
  const data = writerStore.dataDir(app.store.home);
  if (writerStore.idOk(id) && writerStore.ids(data).includes(id)) {
    const dir = writerStore.scriptDir(data, id);
    const found = writerStore.read(dir);
    lines.push(`Script "${found.title}": ${found.status} at ${found.stage} (${found.progress}%), source ${found.sourceKind} ${found.sourceUrl.split("\n").join(" ")}`);
    lines.push(`Its error, whole: ${found.error ?? "none"}`, "");
    const walk = (folder: string) => {
      if (!fs.existsSync(folder)) return;
      for (const name of fs.readdirSync(folder)) {
        const path = join(folder, name);
        if (fs.statSync(path).isDirectory()) walk(path);
        else if (/\.(mp4|mov|m4v|mkv|m4a|mp3|wav|webm|ts)$/iu.test(name)) files.push(path);
      }
    };
    for (const sub of ["drive", "compilation", "pieces"]) walk(join(dir, sub));
    if (fs.existsSync(writerStore.proxyPath(dir))) files.push(writerStore.proxyPath(dir));
    if (found.originalPath && fs.existsSync(found.originalPath) && !files.includes(found.originalPath)) files.push(found.originalPath);
  } else {
    const live = app.store.get(id);
    if (live === null) throw new Error(`There's no project or script ${id} on ${THIS_MACHINE}.`);
    lines.push(`Project "${live.project.name}"`, "");
    for (const media of live.project.media) if (fs.existsSync(media.path)) files.push(media.path);
  }
  const ffmpeg = (await import("./tools.ts")).ffmpeg();
  const ffprobe = (await import("./tools.ts")).ffprobe();
  for (const file of files.slice(0, 20)) {
    const size = fs.statSync(file).size;
    lines.push(`== ${file} (${(size / 1e6).toFixed(1)} MB)`);
    const streams = await ran([ffprobe, "-v", "error", "-show_entries", "stream=index,codec_type,codec_name,profile,channels,sample_rate,duration,nb_frames:format=duration", "-of", "compact", file], 60_000);
    lines.push(streams.stdout.trim() || `ffprobe: ${streams.stderr.trim().slice(0, 400)}`);
    // The sound decoded through, as transcription reads it: how many errors, and the first of them.
    const decoded = await ran([ffmpeg, "-hide_banner", "-v", "error", "-nostdin", "-i", file, "-map", "0:a:0?", "-f", "null", "-"], 15 * 60_000);
    const errors = decoded.stderr.split("\n").filter((line) => line.trim() !== "");
    lines.push(`sound decoded: exit ${decoded.code}, ${errors.length} error lines${errors.length > 0 ? `; the first: ${errors.slice(0, 12).join(" | ")}` : ""}`, "");
  }
  if (files.length === 0) lines.push(`No footage of its own on ${THIS_MACHINE}.`);
  const { key } = await send(app.store.home, app.machine, diag.scrub(lines.join("\n")));
  diag.info("remote", `probe ${id}: sent ${key}`);
  return `Sent: ${key}`;
}

/** A program run without holding up the server, ended after `ms`. */
async function ran(cmd: string[], ms: number): Promise<{ code: number | null; stdout: string; stderr: string }> {
  const child = Bun.spawn(cmd, { stdout: "pipe", stderr: "pipe", stdin: "ignore" });
  const timer = setTimeout(() => child.kill(), ms);
  const [stdout, stderr] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text()]);
  const code = await child.exited;
  clearTimeout(timer);
  return { code, stdout, stderr };
}
