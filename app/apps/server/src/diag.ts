// Diagnostics: what Edit did, what went wrong and how long things took, so a
// user can hand over one report when something breaks (the UI's "Report a
// problem"). Recent lines stay in memory; everything also goes to
// `~/.edit/logs/edit.log` (rotated), so it survives a crash.

import * as fs from "node:fs";

import { join } from "./paths.ts";
import { BUILD } from "./version.ts";

/** Lines kept in memory for the report. */
const KEEP = 2000;
/**
 * The log file is set aside (as edit.log.1, the one before as .2…) when it
 * grows past `bytes`; `kept` set aside are kept: about a week of a busy
 * Mac's, for an admin asking from afar (remote_ask.ts). Tests make it small.
 */
export const rotation = { bytes: 8 << 20, kept: 5 };
/** Durations kept per operation, for its median. */
const RECENT = 64;
/** Finished work slower than this is logged even when it went fine. */
const SLOW_MS = 2000;

export type Level = "info" | "warn" | "error";

export interface Line {
  /** Milliseconds since the Unix epoch. */
  at: number;
  level: Level;
  /** What it's about: "http", "media", "export", "agent", "ui", … */
  area: string;
  message: string;
}

interface Stat {
  count: number;
  failed: number;
  totalMs: number;
  maxMs: number;
  recent: number[];
}

/** One operation's timings, for the report. */
export interface Timing {
  name: string;
  count: number;
  failed: number;
  total_ms: number;
  median_ms: number;
  max_ms: number;
}

const state = {
  lines: [] as Line[],
  timings: new Map<string, Stat>(),
  file: null as { path: string; fd: number } | null,
  started: performance.now(),
};

/** Starts writing to `<home>/logs/edit.log`. */
export function open(home: string): void {
  const dir = join(home, "logs");
  const path = join(dir, "edit.log");
  try {
    // Private to this user: the log names projects, people and what they said (the audit, Oct 23).
    fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
    fs.chmodSync(dir, 0o700);
    const fd = fs.openSync(path, "a", 0o600);
    fs.chmodSync(path, 0o600);
    if (state.file !== null) fs.closeSync(state.file.fd);
    state.file = { path, fd };
  } catch (error) {
    console.error(`edit: can't write ${path}: ${(error as Error).message}`);
  }
  info("edit", `started ${BUILD} (${osName()} ${archName()})`);
}

/** Rust's names for the OS and architecture (std::env::consts), so reports read the same. */
export function osName(): string {
  return process.platform === "darwin" ? "macos" : process.platform === "win32" ? "windows" : process.platform;
}

export function archName(): string {
  return process.arch === "arm64" ? "aarch64" : process.arch === "x64" ? "x86_64" : process.arch;
}

export function log(level: Level, area: string, message: string): void {
  const line: Line = { at: Date.now(), level, area, message: maskEmails(message) };
  // Problems still show in the terminal running Edit.
  if (level !== "info") console.error(`${stamp(line.at)} edit: ${line.area}: ${line.message}`);
  writeFile(line);
  remember(line);
}

/** A line kept for the report but not written: another thread already wrote it to the log (thread_watch.ts). */
export function remember(line: Line): void {
  if (state.lines.length >= KEEP) state.lines.shift();
  state.lines.push(line);
}

/** The log file being written, once `open`ed. */
export function logPath(): string | null {
  return state.file === null ? null : state.file.path;
}

export function info(area: string, message: string): void {
  log("info", area, message);
}

export function warn(area: string, message: string): void {
  log("warn", area, message);
}

export function error(area: string, message: string): void {
  log("error", area, message);
}

/**
 * A failure the caller carries on past with `fallback`, said in the log with
 * what it was doing: `.catch(diag.warned("thumbnails", "listing models", []))`
 * in place of a `.catch(() => [])` nobody hears about.
 */
export function warned<T>(area: string, what: string, fallback: T): (error: unknown) => T {
  return (error) => {
    warn(area, `${what}: ${messageOf(error)}`);
    return fallback;
  };
}

/** A moment as this Mac's local time, to the millisecond: 2026-10-22 21:23:05.123. */
export function stamp(at: number): string {
  const date = new Date(at);
  const two = (n: number) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${two(date.getMonth() + 1)}-${two(date.getDate())} ${two(date.getHours())}:${two(date.getMinutes())}:${two(date.getSeconds())}.${String(date.getMilliseconds()).padStart(3, "0")}`;
}

function writeFile(line: Line): void {
  const file = state.file;
  if (file === null) return;
  const level = line.level === "info" ? "INFO" : line.level === "warn" ? "WARN" : "ERROR";
  try {
    fs.writeSync(file.fd, `${stamp(line.at)} ${level} [${line.area}] ${line.message}\n`);
    if (fs.fstatSync(file.fd).size > rotation.bytes) {
      for (let n = rotation.kept - 1; n >= 1; n--) {
        if (fs.existsSync(`${file.path}.${n}`)) fs.renameSync(`${file.path}.${n}`, `${file.path}.${n + 1}`);
      }
      fs.renameSync(file.path, `${file.path}.1`);
      const fresh = fs.openSync(file.path, "a");
      fs.closeSync(file.fd);
      file.fd = fresh;
    }
  } catch {
    // A full disk mustn't take the server down with it.
  }
}

/** Records that `name` took `ms`, and logs it if it failed or was slow. */
export function record(area: string, name: string, ms: number, failure?: string | null): void {
  keep(name, ms, failure !== undefined && failure !== null);
  if (failure !== undefined && failure !== null) error(area, `${name} failed after ${human(ms)}: ${failure}`);
  else if (ms >= SLOW_MS) info(area, `${name} took ${human(ms)}`);
}

/** Records that `name` took `ms` for the report's table, with no line (its time is in trace.ts's timings: a cloud call). */
export function keep(name: string, ms: number, failed = false): void {
  let stat = state.timings.get(name);
  if (stat === undefined) {
    stat = { count: 0, failed: 0, totalMs: 0, maxMs: 0, recent: [] };
    state.timings.set(name, stat);
  }
  stat.count += 1;
  stat.totalMs += ms;
  stat.maxMs = Math.max(stat.maxMs, ms);
  if (failed) stat.failed += 1;
  if (stat.recent.length >= RECENT) stat.recent.shift();
  stat.recent.push(ms);
}

/** The text an error shows: its message (a thrown string as it is). */
export function messageOf(error: unknown): string {
  if (error instanceof Error) return error.message;
  return String(error);
}

/**
 * Times `work`, recording it under `name` (failed if it throws); the log line
 * names what it worked on (a file, a project).
 */
export function timeOn<T>(area: string, name: string, subject: string, work: () => T): T {
  const started = performance.now();
  try {
    const result = work();
    record(area, name, performance.now() - started, null);
    return result;
  } catch (thrown) {
    record(area, name, performance.now() - started, `${subject}: ${messageOf(thrown)}`);
    throw thrown;
  }
}

/** `timeOn` for async work. */
export async function timeOnAsync<T>(area: string, name: string, subject: string, work: () => Promise<T>): Promise<T> {
  const started = performance.now();
  try {
    const result = await work();
    record(area, name, performance.now() - started, null);
    return result;
  } catch (thrown) {
    record(area, name, performance.now() - started, `${subject}: ${messageOf(thrown)}`);
    throw thrown;
  }
}

/** Times async work, recording it under `name`. */
export async function timeAsync<T>(area: string, name: string, work: Promise<T> | (() => Promise<T>)): Promise<T> {
  const started = performance.now();
  try {
    const result = await (typeof work === "function" ? work() : work);
    record(area, name, performance.now() - started, null);
    return result;
  } catch (thrown) {
    record(area, name, performance.now() - started, messageOf(thrown));
    throw thrown;
  }
}

/** "850 ms", "12.4 s", "3 min 05 s". */
export function human(ms: number): string {
  const seconds = ms / 1000;
  if (seconds < 1) return `${(seconds * 1000).toFixed(0)} ms`;
  if (seconds < 60) return `${seconds.toFixed(1)} s`;
  const whole = Math.round(seconds);
  return `${Math.floor(whole / 60)} min ${String(whole % 60).padStart(2, "0")} s`;
}

/** The most recent lines (oldest first). */
export function lines(limit: number): Line[] {
  return state.lines.slice(Math.max(state.lines.length - limit, 0)).map((line) => ({ ...line }));
}

/** Every operation timed so far, the most time spent first. */
export function timings(): Timing[] {
  const out: Timing[] = [];
  for (const [name, stat] of state.timings) {
    const recent = [...stat.recent].sort((a, b) => a - b);
    out.push({
      name,
      count: stat.count,
      failed: stat.failed,
      total_ms: Math.round(stat.totalMs),
      median_ms: Math.round(recent[Math.floor(recent.length / 2)] ?? 0),
      max_ms: Math.round(stat.maxMs),
    });
  }
  return out.sort((a, b) => b.total_ms - a.total_ms);
}

/** Milliseconds since the server started. */
export function uptime(): number {
  return performance.now() - state.started;
}

/**
 * `text` with each email address masked (`someone@gmail.com` → `s***@gmail.com`): logs and reports are read by the
 * team, never by anyone who needs the address itself. The domain stays whole so which account provider it was still
 * diagnoses sign-in trouble; the mailbox is the private part.
 */
export function maskEmails(text: string): string {
  // Each address is tried only from the start of its run (linear: a few KB of hex with no "@" once froze the thread for seconds).
  return text.replace(/(?<![A-Za-z0-9._%+-])[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}/gu, (found) => {
    const at = found.indexOf("@");
    return /[A-Za-z]/u.test(found.slice(0, at)) ? `${found[0]}***@${found.slice(at + 1)}` : found;
  });
}

/**
 * `text` with every URL replaced: presigned URLs are credentials, never shown
 * or logged (native lines and errors go through it). The page's own built
 * code on this Mac's server stays, as `assets/<file>:<line>:<column>`: it's
 * where a UI error came from, and the only clue when WebKit gives no stack
 * (JJ's Mac, Nov 5–6: React's #185, twelve times, said only "(<url>").
 */
export function scrub(text: string): string {
  let out = "";
  let rest = text;
  for (;;) {
    const at = ["https://", "http://"]
      .map((scheme) => rest.indexOf(scheme))
      .filter((index) => index >= 0)
      .reduce((a, b) => Math.min(a, b), Number.POSITIVE_INFINITY);
    if (at === Number.POSITIVE_INFINITY) break;
    const tail = rest.slice(at);
    const end = tail.search(/[\s'"<>]/u);
    const url = end < 0 ? tail : tail.slice(0, end);
    const asset = /^http:\/\/(?:127\.0\.0\.1|localhost):\d+\/(assets\/[\w.-]+\.js(?::\d+){0,2}\)?)$/u.exec(url)?.[1];
    out += `${rest.slice(0, at)}${asset ?? "<url>"}`;
    rest = end < 0 ? "" : tail.slice(end);
  }
  return maskEmails(out + rest);
}

/**
 * A tool's error output (FFmpeg's stderr) short enough to keep: each message
 * once, in order (the same line with another decoder address or count is the
 * same message), at most `max` characters, and how many lines were left out.
 * Nov 1: a damaged file's "could not extract audio" kept all 545 KB of
 * FFmpeg's "Invalid NAL unit size" lines as the script's error, and its
 * summary was then too large for the cloud, so the script never got there.
 */
export function gist(text: string, max = 600): string {
  const all = text.split(/\r?\n/u).map((line) => line.trim()).filter(Boolean);
  const seen = new Set<string>();
  const kept: string[] = [];
  let length = 0;
  for (const line of all) {
    const key = line.replace(/@ 0x[0-9a-f]+/giu, "@").replace(/-?\d+/gu, "#");
    if (seen.has(key)) continue;
    seen.add(key);
    if (length + line.length > max) break;
    kept.push(line);
    length += line.length + 2;
  }
  if (kept.length === 0 && all.length > 0) kept.push(`${all[0]!.slice(0, max)}…`);
  const left = all.length - kept.length;
  return kept.join("; ") + (left > 0 ? ` (and ${left} more line${left === 1 ? "" : "s"})` : "");
}

/** Who hears the engine's timings of a project's stages (trace.ts sets it: diag can't import trace, which imports diag). */
export const engineTimings: { heard: ((area: string, name: string, ms: number, failure: string | undefined, subject: string, attrs: string | undefined) => boolean) | null } = { heard: null };

/** Where native log lines go (`native.init({log})`): logged, scrubbed, timings kept. */
export function nativeLog(
  line:
    | { level: Level; area: string; message: string }
    | { timing: true; area: string; name: string; ms: number; failure?: string; subject?: string; attrs?: string },
): void {
  if ("timing" in line) {
    // A stage the engine timed on a project: also under the job that claims it (trace.ts `fromEngine`).
    const placed = line.subject !== undefined && line.subject !== null && engineTimings.heard?.(line.area, line.name, line.ms, line.failure ?? undefined, line.subject, line.attrs ?? undefined) === true;
    const failure = line.failure === undefined || line.failure === null ? null : scrub(line.failure);
    // Placed under a job: its time is in that job's line as it ends ("export: video took 29 min" said it twice), so
    // only the table keeps it; a failure is still said. A chunk is never a line of the table.
    if (placed && failure === null) {
      if (!line.name.endsWith(": chunk")) keep(line.name, line.ms);
      return;
    }
    if (line.name.endsWith(": chunk") && failure === null) return;
    record(line.area, line.name, line.ms, failure);
  } else {
    log(line.level, line.area, scrub(line.message));
  }
}
