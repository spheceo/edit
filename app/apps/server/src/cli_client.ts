// The `edit` command's side of this machine's one Edit server (cli.ts, and every `cli_*.ts` command file).
//
// One server per machine (prod: port 7700): the command never serves anything itself. `server()` finds the one
// running. Running means its process is alive, not that it answers quickly: a server whose one thread is held (an
// effect's render, a cleaning pass) answers `/api/health` in 2–14 s, and a 2 s look once read as "not running", so
// every command started a second server that died on the taken port, and `edit stop` left the real one serving
// (Dec 1, #20). So the port taking connections (the kernel takes them while the thread is held) and the server's own
// mark (`<home>/logs/running.json`, last_run.ts: its pid and port) say it runs; a call then waits its turn.
// Only commands that ask Edit to do something start one when none runs (`target.start`, set by cli.ts per command:
// #21, `edit whoami` started a signed-out server); a start says so on its own line, with the pid and the sign-in.
// It starts headless: through the login service when host mode is on (host.ts), else owned by the system's service
// manager (host.ts `startOnce`: a one-off launchd job, a transient systemd unit), else `edit serve` in the background,
// its output in `<home>/logs/serve.log`. The window attaches to the same server. `stopServer()` stops it even while
// it's too busy to answer: asked, then signalled after a grace. `api()` calls it with JSON; its errors come back as
// thrown Errors in the server's words. Output is a plain aligned table by default (`table`), JSON with `--json`.

import { spawn } from "node:child_process";
import * as fs from "node:fs";
import * as net from "node:net";
import * as os from "node:os";
import * as path from "node:path";

import { DEFAULT_PORT, defaultHome, endOnce, hostOn, startOnce, startService, stopService } from "./host.ts";
import { API_TOKEN_HEADER } from "./http/host.ts";
import { name as machineName } from "./machine.ts";
import { join } from "./paths.ts";
import { matchProjects, shortId } from "./short_id.ts";
import { compiled } from "./update.ts";

/**
 * The server the command talks to: `--port` and `--home` as given (cli.ts sets them), else the default. `start`:
 * whether this command starts one when none runs (null: a call that changes something does, a GET doesn't).
 */
export const target: { port: number; home: string; start: boolean | null } = { port: DEFAULT_PORT, home: defaultHome(), start: null };

/** How long a server started here has to take connections: a first start may wait for macOS to answer about a folder. */
const START_MS = 90_000;

/** What `/api/health` says. */
export interface Health {
  machine: string;
  version: string;
  busy: string[];
}

/**
 * What `/api/health` says, or null when nothing (or not Edit) answers on the port within `waitMs`. A refused or
 * dropped connection is asked again until then; a slow answer is waited for, not asked again (each ask queues).
 */
export async function health(port = target.port, waitMs = 5_000): Promise<Health | null> {
  const until = Date.now() + waitMs;
  for (;;) {
    const left = until - Date.now();
    if (left <= 0) return null;
    try {
      const response = await fetch(`http://127.0.0.1:${port}/api/health`, { signal: AbortSignal.timeout(left) });
      if (!response.ok) return null;
      const value = (await response.json()) as { name?: unknown; machine?: string; version?: string; busy?: unknown };
      if (value.name !== "edit") return null;
      return { machine: value.machine ?? "", version: value.version ?? "", busy: Array.isArray(value.busy) ? (value.busy as string[]) : [] };
    } catch (error) {
      if ((error as { name?: string }).name === "TimeoutError") return null;
      await Bun.sleep(Math.min(300, Math.max(0, until - Date.now())));
    }
  }
}

/** Whether something takes connections on 127.0.0.1:`port`: the kernel does for a server whose thread is held. */
export function listening(port = target.port, waitMs = 2_000): Promise<boolean> {
  return new Promise((resolve) => {
    const socket = net.createConnection({ host: "127.0.0.1", port });
    const done = (yes: boolean) => {
      socket.destroy();
      resolve(yes);
    };
    socket.setTimeout(waitMs, () => done(false));
    socket.once("connect", () => done(true));
    socket.once("error", () => done(false));
  });
}

/** Whether process `pid` is alive (one of another user's answers EPERM: alive too). */
export function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return (error as { code?: string }).code === "EPERM";
  }
}

/** When process `pid` started (ms), from `ps`'s elapsed time ("[[dd-]hh:]mm:ss" on a Mac and Linux alike), or null. */
function startedAt(pid: number): number | null {
  try {
    const shown = Bun.spawnSync(["ps", "-o", "etime=", "-p", String(pid)], { stdin: "ignore", stdout: "pipe", stderr: "ignore" }).stdout.toString().trim();
    const match = /^(?:(\d+)-)?(?:(\d+):)?(\d+):(\d+)$/u.exec(shown);
    if (match === null) return null;
    const [, days, hours, minutes, seconds] = match;
    return Date.now() - (((Number(days ?? 0) * 24 + Number(hours ?? 0)) * 60 + Number(minutes)) * 60 + Number(seconds)) * 1000;
  } catch {
    return null;
  }
}

/** A running server's mark: last_run.ts writes it as the server starts, and clears it as it quits. */
export interface Mark {
  pid: number;
  started: number;
  build: string;
  port: number | null;
  token?: string;
}

/**
 * The server of `home` on `port`, as its mark says, when that process still runs; null when there's none. A mark
 * left by a server that crashed names a pid the system may have given to another program since: one that started
 * after the mark was written isn't Edit's.
 */
export function runningMark(home = target.home, port = target.port): Mark | null {
  let mark: Mark;
  try {
    const value = JSON.parse(fs.readFileSync(join(home, "logs", "running.json"), "utf8")) as Partial<Mark>;
    if (typeof value.pid !== "number" || typeof value.started !== "number") return null;
    mark = {
      pid: value.pid,
      started: value.started,
      build: String(value.build ?? ""),
      port: typeof value.port === "number" ? value.port : null,
      ...(typeof value.token === "string" && value.token !== "" ? { token: value.token } : {}),
    };
  } catch {
    return null;
  }
  if (mark.port !== null && mark.port !== port) return null;
  if (mark.pid === process.pid || !alive(mark.pid)) return null;
  const since = startedAt(mark.pid);
  if (since !== null && since > mark.started + 5_000) return null;
  return mark;
}

/** Per-run API token headers for the running server, merged with any extra headers. */
export function apiHeaders(extra: Record<string, string> = {}, home = target.home, port = target.port): Record<string, string> {
  const token = runningMark(home, port)?.token;
  return token === undefined ? { ...extra } : { [API_TOKEN_HEADER]: token, ...extra };
}

/** What runs on the target's port, as the command tells it apart. */
export type Found =
  /** Edit answered its health within the wait. */
  | { state: "answering"; pid: number | null; health: Health }
  /** Edit's own process holds the port, but didn't answer within the wait: its thread is held. */
  | { state: "busy"; pid: number }
  /** Edit's process is starting: marked running, not taking connections yet. */
  | { state: "starting"; pid: number }
  /** Something takes connections on the port, but isn't (or doesn't answer as) Edit. */
  | { state: "other" }
  | { state: "stopped" };

/** What runs on the target's port, waiting up to `waitMs` for an answer from a server that's busy. */
export async function find(waitMs = 10_000): Promise<Found> {
  const { port } = target;
  const mark = runningMark();
  if (!(await listening(port))) return mark === null ? { state: "stopped" } : { state: "starting", pid: mark.pid };
  const answer = await health(port, waitMs);
  if (answer !== null) return { state: "answering", pid: mark?.pid ?? null, health: answer };
  return mark === null ? { state: "other" } : { state: "busy", pid: mark.pid };
}

/** Waits up to `ms` for Edit to answer on `port` (true) or for nothing to answer any more (`gone`). */
export async function waitFor(port: number, gone: boolean, ms: number): Promise<boolean> {
  const until = Date.now() + ms;
  for (;;) {
    const up = gone ? await listening(port) : (await health(port, Math.max(1_000, until - Date.now()))) !== null;
    if (up !== gone) return true;
    if (Date.now() > until) return false;
    await Bun.sleep(300);
  }
}

/** This `edit`, as a command to run again (a dev run: Bun and its script). */
export function program(): string[] {
  return [fs.realpathSync(process.execPath), ...(compiled() ? [] : [Bun.main])];
}

/** Starts the server headless, as host mode has it, else owned by the service manager, else in the background. */
function startHeadless(): void {
  const { port, home } = target;
  if (hostOn(home) && startService(home)) return;
  const log = join(home, "logs", "serve.log");
  fs.mkdirSync(join(home, "logs"), { recursive: true, mode: 0o700 });
  if (startOnce(home, port, log)) return;
  const out = fs.openSync(log, "a", 0o600);
  const args = [...program().slice(1), "serve", ...(home === defaultHome() ? [] : ["--home", home]), ...(port === DEFAULT_PORT ? [] : ["--port", String(port)])];
  // Its own session: it outlives this command and the terminal it ran in.
  spawn(program()[0]!, args, { detached: true, stdio: ["ignore", out, out] }).unref();
  fs.closeSync(out);
}

/** Waits for a server starting on `port` to take connections, and answers its pid when it marked itself. */
async function started(port: number, quiet: boolean): Promise<number | null> {
  if (!quiet) process.stderr.write(`edit: starting Edit on :${port}…\n`);
  const until = Date.now() + START_MS;
  while (!(await listening(port))) {
    if (Date.now() > until) throw new Error(`Edit didn't start on :${port} within ${START_MS / 1000} s (edit logs says why)`);
    await Bun.sleep(300);
  }
  return runningMark()?.pid ?? null;
}

/** Who the running server is signed in as (null: signed out), asked with the patience of a busy server; undefined: no answer. */
export async function signedIn(waitMs = 60_000): Promise<{ person: string | null; pid: number } | null | undefined> {
  try {
    const response = await fetch(`http://127.0.0.1:${target.port}/api/host/status`, { headers: apiHeaders(), signal: AbortSignal.timeout(waitMs) });
    if (!response.ok) return undefined;
    const now = (await response.json()) as { signed_in?: boolean; sign_in_restoring?: boolean; person?: string | null; pid?: number };
    if (now.sign_in_restoring === true) return undefined;
    return now.signed_in === true ? { person: now.person ?? null, pid: now.pid ?? 0 } : null;
  } catch {
    return undefined;
  }
}

/** The line that says how a server is signed in: loud when it isn't, as its cloud work waits for a sign-in (#23). */
export function signInLine(account: { person: string | null } | null | undefined): string {
  if (account === undefined) return "sign-in not known yet (edit status says)";
  if (account === null) return "NOT SIGNED IN: its cloud work (footage, cleaning, renders, exports) waits until edit login";
  return `signed in as ${account.person ?? "?"}`;
}

/** The server found ready to call, once per command. */
let ready: { port: number; base: string } | null = null;

/**
 * The running server, started headless first when `start` and none runs (a start says so on stderr: its pid and
 * sign-in; `quiet` leaves that to the caller). A server busy or still starting is the one running: never a second.
 */
export async function server(opts: { start?: boolean; quiet?: boolean } = {}): Promise<{ port: number; base: string; started: boolean }> {
  const { port } = target;
  const base = `http://127.0.0.1:${port}`;
  if (ready !== null && ready.port === port) return { ...ready, started: false };
  if (await listening(port)) {
    // Edit's own mark: it runs, however long it takes to answer. Without one, an Edit of another data folder (a
    // dev server on the same port) answers its health; anything else isn't Edit.
    if (runningMark() === null && (await health(port, 15_000)) === null) throw new Error(`something on :${port} takes connections but doesn't answer as Edit within 15 s`);
    ready = { port, base };
    return { ...ready, started: false };
  }
  const starting = runningMark();
  if (starting === null) {
    if (opts.start !== true) throw new Error(`Edit isn't running on :${port} (edit start starts it)`);
    startHeadless();
  }
  const pid = await started(port, opts.quiet === true || starting !== null);
  ready = { port, base };
  if (starting === null && opts.quiet !== true) process.stderr.write(`edit: started Edit on :${port}${pid === null ? "" : ` (pid ${pid})`}, ${signInLine(await signedIn())}\n`);
  return { ...ready, started: starting === null };
}

/**
 * Stops the server on the target's port, even one too busy to answer: asked first (it quits cleanly, its work picked
 * up again at the next start), then, after `graceMs`, through host mode's manager (a signal would read as a crash and
 * start it again), else SIGTERM (Edit quits on it as when asked), and SIGKILL once that's had `graceMs` too.
 */
export async function stopServer(graceMs = 20_000): Promise<{ stopped: boolean; pid: number | null; forced: boolean }> {
  const { port, home } = target;
  const found = await find(5_000);
  if (found.state === "stopped") return { stopped: false, pid: null, forced: false };
  if (found.state === "other") throw new Error(`something on :${port} takes connections but isn't Edit (or doesn't answer as Edit): not stopped`);
  let pid = found.pid;
  // Asked even when busy: the ask waits its turn on the server's thread, and it quits cleanly once it gets there.
  if (found.state !== "starting") {
    void fetch(`http://127.0.0.1:${port}/api/host/stop`, { method: "POST", headers: apiHeaders(), signal: AbortSignal.timeout(graceMs) })
      .then(async (response) => {
        const said = (await response.json()) as { pid?: unknown };
        if (typeof said.pid === "number") pid ??= said.pid;
      })
      .catch(() => undefined);
  }
  const gone = async (ms: number) => {
    const until = Date.now() + ms;
    for (;;) {
      if ((pid === null || !alive(pid)) && !(await listening(port))) return true;
      if (Date.now() > until) return false;
      await Bun.sleep(300);
    }
  };
  let forced = false;
  if (!(await gone(found.state === "starting" ? 0 : graceMs))) {
    forced = true;
    if (!(hostOn(home) && stopService(home) && (await gone(graceMs)))) {
      if (pid === null) throw new Error(`Edit on :${port} is still serving ${graceMs / 1000} s after being asked to stop, and didn't say its pid`);
      signal(pid, "SIGTERM");
      if (!(await gone(graceMs))) {
        signal(pid, "SIGKILL");
        if (!(await gone(5_000))) throw new Error(`Edit (pid ${pid}) on :${port} is still running after SIGKILL`);
      }
    }
  }
  // The one-off job it ran as, if it was one: unloaded (a Mac's stays loaded after it ends).
  endOnce(home);
  ready = null;
  return { stopped: true, pid, forced };
}

function signal(pid: number, name: NodeJS.Signals): void {
  try {
    process.kill(pid, name);
  } catch {
    // Gone already.
  }
}

/** The words of a server's refusal: its `error` (or `message`), else the text it answered. */
function said(value: unknown, fallback: string): string {
  if (typeof value === "string" && value.trim() !== "") return value.trim();
  if (typeof value === "object" && value !== null) {
    const { error, message } = value as { error?: unknown; message?: unknown };
    if (typeof error === "string") return error;
    if (typeof message === "string") return message;
  }
  return fallback;
}

/**
 * A JSON call to the running server, waiting its turn on a busy one (up to `waitMs`). Started headless first when none
 * runs and the command starts one (`target.start`; unset, a call that changes something does).
 */
export async function api<T>(method: string, path: string, body?: unknown, waitMs = 10 * 60_000): Promise<T> {
  const { base } = await server({ start: target.start ?? method !== "GET" });
  const response = await fetch(`${base}${path}`, {
    method,
    headers: apiHeaders(body === undefined ? {} : { "content-type": "application/json" }),
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    signal: AbortSignal.timeout(waitMs),
  });
  const text = await response.text();
  let value: unknown = text;
  try {
    value = JSON.parse(text);
  } catch {
    value = text;
  }
  if (!response.ok) throw new Answered(said(value, `${method} ${path}: ${response.status}`), response.status);
  return value as T;
}

/** The server answered a call (`api`) with an error, `status` its HTTP status: unlike a connection that failed, an answer. */
export class Answered extends Error {
  constructor(
    message: string,
    readonly status: number,
  ) {
    super(message);
  }
}

/** A call to the running server whose body (sent or answered) is a file's bytes, not JSON: its answer's bytes, type and headers. */
export async function apiBytes(method: string, path: string, body?: { bytes: Uint8Array; type: string }, waitMs = 10 * 60_000): Promise<{ bytes: Uint8Array; type: string; headers: Headers }> {
  const { base } = await server({ start: target.start ?? method !== "GET" });
  const response = await fetch(`${base}${path}`, {
    method,
    headers: apiHeaders(body === undefined ? {} : { "content-type": body.type }),
    ...(body === undefined ? {} : { body: body.bytes }),
    signal: AbortSignal.timeout(waitMs),
  });
  const bytes = new Uint8Array(await response.arrayBuffer());
  if (!response.ok) {
    const text = new TextDecoder().decode(bytes);
    let value: unknown = text;
    try {
      value = JSON.parse(text);
    } catch {
      // Plain words.
    }
    throw new Error(said(value, `${method} ${path}: ${response.status}`));
  }
  return { bytes, type: (response.headers.get("content-type") ?? "").split(";")[0]!.trim(), headers: response.headers };
}

/** The terminal's width when the output goes to one; none for a pipe or a file (a script reads whole lines). */
export function width(): number {
  return process.stdout.isTTY === true && (process.stdout.columns ?? 0) > 0 ? process.stdout.columns : Number.POSITIVE_INFINITY;
}

/** `text` in at most `most` characters, cut in the middle with "…" (its start and end kept). */
export const clipMiddle = (text: string, most: number): string => {
  if (text.length <= most || most <= 1) return clip(text, most);
  const end = Math.floor((most - 1) / 2);
  return `${text.slice(0, most - 1 - end)}…${text.slice(text.length - end)}`;
};

/** `text` in at most `most` characters, cut with "…". */
export const clip = (text: string, most: number): string => (text.length <= most ? text : most <= 1 ? text.slice(0, Math.max(0, most)) : `${text.slice(0, most - 1)}…`);

/** How narrow a column `fit` may cut is cut only once every column `drop` names is gone: a name still reads at this width. */
const READABLE = 16;

/**
 * `rows` as an aligned plain table of `columns` (each row's value under that key), headed by the columns' names, each
 * row one line of the terminal (`room`, `width()`; none in a pipe: whole lines). `fit`: the columns that may be cut
 * (with "…"), the widest first, so they end up alike: first to READABLE, then, once the columns `drop` names (the
 * least worth keeping first) are gone, to their name's width or 8. A column `drop` names is left out when it's empty
 * in every row, at any width. `middle`: the columns cut in the middle, not at the end, where names differ at their
 * ends ("Siphesihle’s MacBook Air" and "… Air M4"). A cell's line breaks become spaces.
 */
export function table(rows: Record<string, unknown>[], columns: string[], fit: string[] = [], room = width(), drop: string[] = [], middle: string[] = []): string {
  const cell = (value: unknown) => (value === null || value === undefined ? "" : typeof value === "string" ? value : JSON.stringify(value));
  const flat = (value: unknown) => (fit.length === 0 && drop.length === 0 ? cell(value) : cell(value).replace(/\s*\n\s*/gu, " "));
  let shown = columns.filter((column) => !drop.includes(column) || rows.some((row) => flat(row[column]) !== ""));
  const cutTo = (names: string[], floor: (name: string) => number) => {
    const lines = [names, ...rows.map((row) => names.map((name) => flat(row[name])))];
    const widths = names.map((_, at) => Math.max(...lines.map((line) => line[at]!.length)));
    const cut = fit.map((name) => names.indexOf(name)).filter((at) => at >= 0);
    let over = widths.reduce((sum, one) => sum + one, 0) + 2 * (names.length - 1) - room;
    for (; over > 0; over--) {
      const widest = cut.filter((at) => widths[at]! > floor(names[at]!)).sort((a, b) => widths[b]! - widths[a]!)[0];
      if (widest === undefined) break;
      widths[widest]! -= 1;
    }
    return { lines, widths, over };
  };
  const least = (name: string) => Math.max(8, name.length);
  for (const name of drop) {
    if (cutTo(shown, (one) => Math.max(READABLE, least(one))).over <= 0) break;
    shown = shown.filter((one) => one !== name);
  }
  const { lines, widths } = cutTo(shown, least);
  return lines.map((line) => line.map((value, at) => (middle.includes(shown[at]!) ? clipMiddle : clip)(value, widths[at]!).padEnd(widths[at]!)).join("  ").trimEnd()).join("\n");
}

/** Flags that take a value (`--on mac`); any other takes one only as `--name=value`. */
const VALUED = new Set(["--port", "--home", "--on", "--project", "--older-than", "-n", "--n", "--lines", "-o", "--out", "--to", "--channel", "--name", "--title", "--move", "--budget", "--model", "--effort", "--kinds", "--since", "--category", "--area", "--grep", "--level", "--job", "--mac", "--effect", "--timeout", "--then", "--idle", "--poll", "--every", "--reason", "--note", "--for", "--settled", "--old", "--new", "--opacity", "--size", "--speed", "--file", "--at", "--range", "--type", "--max-size", "--drop", "--need", "--media", "--into"]);

/** Global flags accepted by every `edit` command. */
const GLOBAL_FLAGS = new Set(["--port", "--home", "--json"]);

/** Normalizes a flag name ("channel" → "--channel", "h" → "-h", "--foo" → "--foo"). */
const namedFlag = (name: string) => (name.startsWith("-") ? name : name.length === 1 ? `-${name}` : `--${name}`);

export type ParsedFlags = {
  json: boolean;
  rest: string[];
  /** Every flag name passed on the command line (e.g. `--channel`, `-h`), in order. */
  names: string[];
  get(name: string): string | undefined;
  has(name: string): boolean;
};

/**
 * A command's arguments: `--json`, the flags (`--name value` for the valued ones above, `--name=value` for any) and
 * the rest, in order.
 */
export function flags(args: string[]): ParsedFlags {
  const rest: string[] = [];
  const given = new Map<string, string | true>();
  for (let at = 0; at < args.length; at++) {
    const arg = args[at]!;
    if (!arg.startsWith("-") || arg === "-") {
      rest.push(arg);
      continue;
    }
    const equals = arg.indexOf("=");
    if (equals > 0) given.set(arg.slice(0, equals), arg.slice(equals + 1));
    else if (VALUED.has(arg) && at + 1 < args.length) given.set(arg, args[++at]!);
    else given.set(arg, true);
  }
  return {
    json: given.has("--json"),
    rest,
    names: [...given.keys()],
    get: (name) => {
      const value = given.get(namedFlag(name));
      return typeof value === "string" ? value : undefined;
    },
    has: (name) => given.has(namedFlag(name)),
  };
}

/** Whether `--help` or `-h` was passed. */
export function wantHelp(given: Pick<ParsedFlags, "has">): boolean {
  return given.has("help") || given.has("h");
}

/**
 * Refuses any flag not in `allowed` (or the global `--port`, `--home`, `--json`), so an unknown flag is never silently
 * treated as "go" (#49). Call after handling `wantHelp(given)`.
 */
export function checkFlags(given: Pick<ParsedFlags, "names">, allowed: readonly string[], usage: string): void {
  const ok = new Set([...GLOBAL_FLAGS, ...allowed.map(namedFlag)]);
  const unknown = given.names.filter((name) => !ok.has(name));
  if (unknown.length > 0) throw new Error(`unknown flag ${unknown.join(", ")}\n${usage}`);
}

export interface WriterScriptRef {
  id: string;
  short: string;
  title: string;
  channel: string | null;
  trello?: string | null;
  /** Marked done on Home (`edit done`): Later's `script:<id>` row, added by `edit scripts`. */
  done?: boolean;
  status: string;
  stage: string | null;
  revision: number;
  reviewUrl: string | null;
  reviewToken: string | null;
  reviewVersion: number | null;
  proposalsCount: number;
  building: boolean;
  sharing: string | null;
  editProject: { id: string; short: string; name: string } | null;
  updatedAt: number;
  here?: boolean;
  holder?: string | null;
}

/** Resolves a Writer script by review link, full UUID, short id, unique prefix, or title (#50, #54). */
export async function resolveWriterScript(ref: string): Promise<WriterScriptRef> {
  return api<WriterScriptRef>("GET", `/api/host/writer-scripts/resolve?ref=${encodeURIComponent(ref.trim())}`);
}

/** A project by its full id, short id, a unique prefix (3+), a link to it, its review link, or a Writer script id/review link (#50). */
export async function resolveProject(idOrLink: string): Promise<{ id: string; shortId: string; name: string }> {
  // A review link (feedback…/r/…): the project it's of, by the server (project_state.ts `reviewProject`, including Writer scripts).
  if (/^https?:\/\/feedback\.[^/]+\/r\//iu.test(idOrLink.trim())) {
    const found = await api<{ id: string; name: string }>("GET", `/api/host/review-project?link=${encodeURIComponent(idOrLink.trim())}`);
    return { id: found.id, shortId: shortId(found.id), name: found.name };
  }
  const { projects } = await api<{ projects: { id: string; name: string }[] }>("GET", "/api/host/projects");
  const found = matchProjects(idOrLink, projects);
  if (found.length === 1) return { id: found[0]!.id, shortId: shortId(found[0]!.id), name: found[0]!.name };
  if (found.length === 0) {
    // Also accept a Writer script id (UUID, short id, prefix) and resolve to its Edit project (#50).
    const writer = await resolveWriterScript(idOrLink).catch(() => null);
    if (writer !== null) {
      if (writer.editProject !== null) return { id: writer.editProject.id, shortId: writer.editProject.short, name: writer.editProject.name };
      throw new Error(`a Writer script ("${writer.title}"), no edit yet: edit new ${idOrLink} starts one`);
    }
    throw new Error(`no project matches "${idOrLink}" (edit projects lists them)`);
  }
  const listed = table(
    found.map((one) => ({ id: shortId(one.id), name: one.name, full: one.id })),
    ["id", "name", "full"],
  );
  throw new Error(`"${idOrLink}" matches ${found.length} projects:\n${listed}`);
}

/** How long ago `ms` was, in a word ("3m", "2h", "5d"); "" for none. */
export function ago(ms: number | null | undefined, now = Date.now()): string {
  if (ms === null || ms === undefined || ms <= 0) return "";
  const seconds = Math.max(0, Math.round((now - ms) / 1000));
  if (seconds < 60) return `${seconds}s`;
  if (seconds < 3600) return `${Math.round(seconds / 60)}m`;
  if (seconds < 86_400) return `${Math.round(seconds / 3600)}h`;
  return `${Math.round(seconds / 86_400)}d`;
}

/** `bytes` as people read it ("1.2 GB"). */
export function size(bytes: number): string {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1000 && unit < units.length - 1) {
    value /= 1000;
    unit += 1;
  }
  return `${value >= 10 || unit === 0 ? Math.round(value) : value.toFixed(1)} ${units[unit]}`;
}

/** What a cancel or Stop kept and didn't, after its first words: ": 92 cleaned pieces kept; 15 pieces not done left as they were". */
export function cancelWords(done: { kept?: string; dropped?: string }): string {
  const said = [done.kept, done.dropped].filter((one): one is string => one !== undefined && one !== "");
  return said.length === 0 ? "" : `: ${said.join("; ")}`;
}

/** "opus · high · $0.84 of $5": a turn's model, effort and spend against its budget (agent_models.ts `TurnUse`), as `edit agents`, `edit tasks` and `edit task` show it. */
export function turnWords(turn: { model?: string | null; effort?: string | null; budget_usd?: number | null; spent_usd?: number | null }): string {
  const money = turn.spent_usd != null ? `$${turn.spent_usd.toFixed(2)}${turn.budget_usd != null ? ` of $${turn.budget_usd}` : ""}` : turn.budget_usd != null ? `budget $${turn.budget_usd}` : "";
  return [turn.model ?? "", turn.effort ?? "", money].filter((one) => one !== "").join(" · ");
}

/**
 * This machine as every command names it: its own name, as the farm and teammates know it (machine.ts), never "here"
 * in one place and its name in another. A server's "here" (a project's last change, its footage) is said so too.
 */
export const thisMachine = (): string => machineName();
export const machineWords = (said: string | null | undefined): string => (said === "here" ? thisMachine() : (said ?? ""));

/** The channels' names by key ("ch-6f892b77d1" → "Sam's Compilations"); none known when the cloud doesn't answer: the key is shown. */
/** A channel's title and id together, `Female Felons (ch-7e708cb98b)`, or the id alone when its title isn't known (#64). */
export function channelWords(key: string | null | undefined, names: Map<string, string>): string {
  if (key === null || key === undefined) return "none";
  const title = names.get(key);
  return title === undefined ? key : `${title} (${key})`;
}

export async function channelNames(): Promise<Map<string, string>> {
  const { channels } = await api<{ channels: { key: string; title: string }[] }>("GET", "/api/channels").catch(() => ({ channels: [] as { key: string; title: string }[] }));
  return new Map(channels.map((one) => [one.key, one.title]));
}

/** Where a command puts what it makes: `--out <dir>` (made), else a fresh folder in the temp directory named for it. */
export function outDir(given: Pick<ParsedFlags, "get">, what: string): string {
  const asked = given.get("out") ?? given.get("o");
  if (asked !== undefined) {
    fs.mkdirSync(asked, { recursive: true });
    return path.resolve(asked);
  }
  return fs.mkdtempSync(path.join(os.tmpdir(), `edit-${what}-`));
}

/**
 * Live progress of a command that makes something, on stderr (stdout keeps the paths it prints): on a terminal one
 * line redrawn, a bar, its share and what it's on; otherwise a JSON line each time that changes
 * (`{"progress":0.42,"on":"exporting"}`), for a script or an agent to read.
 */
export function progress(): { say(share: number | null, on: string): void; end(): void } {
  const tty = process.stderr.isTTY === true;
  let last = "";
  let drawn = false;
  return {
    say(share, on) {
      const part = share === null ? null : Math.max(0, Math.min(1, share));
      if (!tty) {
        const line = JSON.stringify({ progress: part === null ? null : Math.round(part * 1000) / 1000, on });
        if (line !== last) process.stderr.write(`${line}\n`);
        last = line;
        return;
      }
      const room = Math.max(20, (process.stderr.columns ?? 80) - 1);
      const bar = part === null ? "" : `[${"#".repeat(Math.round(part * 20)).padEnd(20, "-")}] ${String(Math.round(part * 100)).padStart(3)}%  `;
      process.stderr.write(`\r\x1b[2K${clip(`${bar}${on}`, room)}`);
      drawn = true;
    },
    end() {
      if (drawn) process.stderr.write("\r\x1b[2K");
      drawn = false;
    },
  };
}
