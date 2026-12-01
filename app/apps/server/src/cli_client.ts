// The `edit` command's side of this machine's one Edit server (cli.ts, and every `cli_*.ts` command file).
//
// One server per machine (prod: port 7700): the command never serves anything itself. `server()` finds the one
// running; asked to `start`, it starts one when there's none, headless: through the login service when host mode is
// on (host.ts), else `edit serve` in the background (its output in `<home>/logs/serve.log`): on a Mac a one-off launchd
// job (host.ts `startOnce`), so Force Quit of the terminal doesn't take it down. The window attaches to
// the same server. `api()` calls it with JSON; its errors come back as thrown Errors in the server's words.
// Output is a plain aligned table by default (`table`), JSON with `--json` (`flags`).

import { spawn } from "node:child_process";
import * as fs from "node:fs";

import { DEFAULT_PORT, defaultHome, hostOn, startOnce, startService } from "./host.ts";
import { join } from "./paths.ts";
import { matchProjects, shortId } from "./short_id.ts";
import { compiled } from "./update.ts";

/** The server the command talks to: `--port` and `--home` as given (cli.ts sets them), else the default. */
export const target = { port: DEFAULT_PORT, home: defaultHome() };

/** How long a server started here has to answer: a first start may wait for macOS to answer about a folder. */
const START_MS = 90_000;

/** What `/api/health` says, or null when nothing (or not Edit) answers on the port. */
export async function health(port = target.port, waitMs = 2_000): Promise<{ machine: string; version: string; busy: string[] } | null> {
  try {
    const response = await fetch(`http://127.0.0.1:${port}/api/health`, { signal: AbortSignal.timeout(waitMs) });
    if (!response.ok) return null;
    const value = (await response.json()) as { name?: unknown; machine?: string; version?: string; busy?: unknown };
    if (value.name !== "edit") return null;
    return { machine: value.machine ?? "", version: value.version ?? "", busy: Array.isArray(value.busy) ? (value.busy as string[]) : [] };
  } catch {
    return null;
  }
}

/** Waits up to `ms` for Edit to answer on `port` (true) or for nothing to answer any more (`gone`). */
export async function waitFor(port: number, gone: boolean, ms: number): Promise<boolean> {
  const until = Date.now() + ms;
  for (;;) {
    const up = (await health(port, 1_500)) !== null;
    if (up !== gone) return true;
    if (Date.now() > until) return false;
    await Bun.sleep(300);
  }
}

/** This `edit`, as a command to run again (a dev run: Bun and its script). */
export function program(): string[] {
  return [fs.realpathSync(process.execPath), ...(compiled() ? [] : [Bun.main])];
}

/** Starts the server headless, as host mode has it or in the background, and waits for it to answer. */
async function startHeadless(): Promise<void> {
  const { port, home } = target;
  if (!(hostOn(home) && startService(home))) {
    fs.mkdirSync(join(home, "logs"), { recursive: true, mode: 0o700 });
    if (startOnce(home, port, join(home, "logs", "serve.log"))) return started(port);
    const log = fs.openSync(join(home, "logs", "serve.log"), "a", 0o600);
    const args = [...program().slice(1), "serve", ...(home === defaultHome() ? [] : ["--home", home]), ...(port === DEFAULT_PORT ? [] : ["--port", String(port)])];
    // Its own session: it outlives this command and the terminal it ran in.
    spawn(program()[0]!, args, { detached: true, stdio: ["ignore", log, log] }).unref();
    fs.closeSync(log);
  }
  await started(port);
}

/** Waits for a server just asked to start on `port` to answer. */
async function started(port: number): Promise<void> {
  process.stderr.write(`edit: starting Edit on :${port}…\n`);
  if (!(await waitFor(port, false, START_MS))) throw new Error(`Edit didn't answer on :${port} within ${START_MS / 1000} s (edit logs says why)`);
}

/** The running server, started headless first when asked and none runs. */
export async function server(opts: { start?: boolean } = {}): Promise<{ port: number; base: string }> {
  const { port } = target;
  const base = `http://127.0.0.1:${port}`;
  if ((await health(port)) !== null) return { port, base };
  if (opts.start !== true) throw new Error(`Edit isn't running on :${port} (edit start starts it)`);
  await startHeadless();
  return { port, base };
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

/** A JSON call to the running server (started headless when none runs). */
export async function api<T>(method: string, path: string, body?: unknown): Promise<T> {
  const { base } = await server({ start: true });
  const response = await fetch(`${base}${path}`, {
    method,
    headers: body === undefined ? {} : { "content-type": "application/json" },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    signal: AbortSignal.timeout(10 * 60_000),
  });
  const text = await response.text();
  let value: unknown = text;
  try {
    value = JSON.parse(text);
  } catch {
    value = text;
  }
  if (!response.ok) throw new Error(said(value, `${method} ${path}: ${response.status}`));
  return value as T;
}

/** `rows` as an aligned plain table of `columns` (each row's value under that key), headed by the columns' names. */
export function table(rows: Record<string, unknown>[], columns: string[]): string {
  const cell = (value: unknown) => (value === null || value === undefined ? "" : typeof value === "string" ? value : JSON.stringify(value));
  const lines = [columns, ...rows.map((row) => columns.map((column) => cell(row[column])))];
  const widths = columns.map((_, at) => Math.max(...lines.map((line) => line[at]!.length)));
  return lines.map((line) => line.map((value, at) => value.padEnd(widths[at]!)).join("  ").trimEnd()).join("\n");
}

/** Flags that take a value (`--on mac`); any other takes one only as `--name=value`. */
const VALUED = new Set(["--port", "--home", "--on", "--project", "-n", "--lines"]);

/**
 * A command's arguments: `--json`, the flags (`--name value` for the valued ones above, `--name=value` for any) and
 * the rest, in order.
 */
export function flags(args: string[]): { json: boolean; rest: string[]; get(name: string): string | undefined; has(name: string): boolean } {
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
  const named = (name: string) => (name.startsWith("-") ? name : name.length === 1 ? `-${name}` : `--${name}`);
  return {
    json: given.has("--json"),
    rest,
    get: (name) => {
      const value = given.get(named(name));
      return typeof value === "string" ? value : undefined;
    },
    has: (name) => given.has(named(name)),
  };
}

/** A project by its full id, short id, a unique prefix (3+) or a link: one, or an Error naming the matches. */
export async function resolveProject(idOrLink: string): Promise<{ id: string; shortId: string; name: string }> {
  const { projects } = await api<{ projects: { id: string; name: string }[] }>("GET", "/api/host/projects");
  const found = matchProjects(idOrLink, projects);
  if (found.length === 1) return { id: found[0]!.id, shortId: shortId(found[0]!.id), name: found[0]!.name };
  if (found.length === 0) throw new Error(`no project matches "${idOrLink}" (edit projects lists them)`);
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
