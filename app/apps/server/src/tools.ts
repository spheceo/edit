// The FFmpeg Edit runs. Releases ship it beside the `edit` binary as
// `edit-ffmpeg` (named so it never shadows the user's own on PATH), or in
// Edit.app's Resources; a dev run falls back to the one on PATH. `EDIT_FFMPEG`
// points at another. Edit reads what media hold itself (probe.ts), so no
// ffprobe ships: `ffprobe()` is the tests' (CI installs it as their oracle).

import * as fs from "node:fs";
import * as os from "node:os";

import { Effect } from "effect";

import * as proc from "./effect/proc.ts";
import { runPromise } from "./effect/runtime.ts";

import type * as gpuCard from "./gpu.ts";
import { native } from "./native/index.ts";
import { isAbsolute, isFile, join, parent } from "./paths.ts";

const found = new Map<string, string>();

export function ffmpeg(): string {
  return cached("ffmpeg", "EDIT_FFMPEG");
}

/** ffprobe, for the tests to check Edit's own reading against; Edit never runs it. */
export function ffprobe(): string {
  return cached("ffprobe", "EDIT_FFPROBE");
}

/**
 * The qjs (QuickJS-ng) Edit ships beside `edit` as yt-dlp's JavaScript
 * runtime (`youtube.ts`): `EDIT_QJS`, else `qjs-<target>` beside the binary
 * or in Edit.app's Resources, fetched by `scripts/fetch-quickjs.sh`; null
 * with no bundled copy (a dev run), where an installed runtime serves.
 */
export function qjs(): string | null {
  const given = process.env.EDIT_QJS;
  if (given !== undefined && given !== "") return given;
  const triple = target();
  if (triple === null) return null;
  return beside(`qjs-${triple}`);
}

/**
 * Firecrawl Local, the program Edit reads web pages and PDFs with
 * (`web_page.ts`; AGPL-3.0, so only ever run, never linked in): a release's
 * `edit-firecrawl` beside `edit` or in Edit.app's Resources; in a dev run, the
 * checkout's `target/firecrawl/<target>/edit-firecrawl` (`just firecrawl`),
 * else a `firecrawl-local` on PATH; null with none.
 */
export function firecrawl(): string | null {
  const shipped = beside("edit-firecrawl");
  if (shipped !== null) return shipped;
  const triple = target();
  const built = triple === null ? null : join(import.meta.dir, `../../../target/firecrawl/${triple}/edit-firecrawl`);
  if (built !== null && isFile(built)) return built;
  return Bun.which("firecrawl-local");
}

/** The Rust target this computer's programs are built for; null where Edit ships none. */
function target(): string | null {
  if (process.platform === "darwin" && process.arch === "arm64") return "aarch64-apple-darwin";
  if (process.platform === "darwin" && process.arch === "x64") return "x86_64-apple-darwin";
  if (process.platform === "linux" && process.arch === "x64") return "x86_64-unknown-linux-gnu";
  return null;
}

/** `name` shipped beside the running `edit`, or in Edit.app's Resources; null when it isn't. */
function beside(name: string): string | null {
  let dir: string | null;
  try {
    dir = parent(fs.realpathSync(process.execPath));
  } catch {
    return null;
  }
  if (dir === null) return null;
  for (const candidate of [join(dir, name), join(dir, "../Resources", name)]) {
    if (isFile(candidate)) return candidate;
  }
  return null;
}

/**
 * edit-speech, the on-device word source (`mac_speech.ts`, macOS only): a
 * release's beside `edit` or in Edit.app's Resources; in a dev run, the
 * checkout's `target/speech/edit-speech`, with how to build it from
 * `scripts/edit-speech.swift` (`scripts/build-speech.sh`, as `just
 * speech` does) when it's missing or older than its source. Null off a Mac
 * and where there's neither.
 */
export function speech(): { path: string; build: string[] | null } | null {
  if (process.platform !== "darwin") return null;
  let beside: string | null = null;
  try {
    beside = parent(fs.realpathSync(process.execPath));
  } catch {
    beside = null;
  }
  if (beside !== null) {
    for (const candidate of [join(beside, "edit-speech"), join(beside, "../Resources", "edit-speech")]) {
      if (isFile(candidate)) return { path: candidate, build: null };
    }
  }
  // A dev run: this file is the checkout's, so the source is beside it.
  const app = join(import.meta.dir, "../../..");
  const source = join(app, "scripts/edit-speech.swift");
  if (!isFile(source)) return null;
  const path = join(app, "target/speech/edit-speech");
  const stale = !isFile(path) || fs.statSync(path).mtimeMs < fs.statSync(source).mtimeMs;
  return { path, build: stale ? [join(app, "scripts/build-speech.sh"), path] : null };
}

/**
 * edit-webkit, the WebKit effects are drawn in (`webkit_page.ts`): the Mac's own, or WebKitGTK on Linux. Found as
 * `speech` finds edit-speech; a dev run's built from scripts/edit-webkit.swift, or on Linux edit-webkit-linux.c and its
 * page shim (`scripts/build-webkit.sh`, as `just webkit` does).
 */
export function webkit(): { path: string; build: string[] | null } | null {
  if (process.platform !== "darwin" && process.platform !== "linux") return null;
  let beside: string | null = null;
  try {
    beside = parent(fs.realpathSync(process.execPath));
  } catch {
    beside = null;
  }
  if (beside !== null) {
    for (const candidate of [join(beside, "edit-webkit"), join(beside, "../Resources", "edit-webkit")]) {
      if (isFile(candidate)) return { path: candidate, build: null };
    }
  }
  const app = join(import.meta.dir, "../../..");
  const sources = process.platform === "darwin" ? ["scripts/edit-webkit.swift"] : ["scripts/edit-webkit-linux.c", "scripts/edit-webkit-linux.js"];
  if (!sources.every((source) => isFile(join(app, source)))) return null;
  const path = join(app, "target/webkit/edit-webkit");
  const stale = !isFile(path) || sources.some((source) => fs.statSync(path).mtimeMs < fs.statSync(join(app, source)).mtimeMs);
  return { path, build: stale ? [join(app, "scripts/build-webkit.sh"), path] : null };
}

/** The video hardware FFmpeg encodes H.264 on here. */
export type VideoHardware = "videotoolbox" | "nvenc";

/**
 * The video hardware a piece of work encodes and decodes on: VideoToolbox on a Mac, always; NVENC and CUDA only with
 * a slot of the NVIDIA card's (gpu.ts `video`: the card answering, NVENC answering, room in the machine's budget),
 * given back when its FFmpeg ends; else null, and libx264 encodes. No slot asked for is the CPU's: work can't land on
 * the card without being counted (#113: 30+ contexts at once wedged mandalorian's driver). Whether NVENC answers is
 * the engine's check, made off the server's thread (export.rs `encoders`; this was a synchronous one-frame encode,
 * which a wedged driver would have held the server's thread on for good).
 */
export function videoHardware(slot: gpuCard.Slot | null = null): VideoHardware | null {
  if (process.platform === "darwin") return "videotoolbox";
  return slot?.nvidia === true ? "nvenc" : null;
}

/**
 * `-c:v` for H.264 on the video hardware, with its speed setting (the rate
 * options are the caller's: `-b:v`, `-maxrate`, `-g` and `-bf` mean the same to
 * each); null where there's none (`slot`: as `videoHardware`).
 */
export function hardwareH264(slot: gpuCard.Slot | null = null): string[] | null {
  const found = videoHardware(slot);
  if (found === "videotoolbox") return ["-c:v", "h264_videotoolbox", "-prio_speed", "1"];
  if (found === "nvenc") return ["-c:v", "h264_nvenc", "-preset", "p3"];
  return null;
}

/**
 * The encoder's settings for footage Edit makes and then edits (maps,
 * smoothed slow motion, RIFE's or FFmpeg's; libx264, NVENC and VideoToolbox
 * alike): a keyframe every half second and no B-frames, as the previews are.
 * x264's defaults put a keyframe every 250 frames, so a jump into a 12 s map
 * decoded up to 90 frames first (436 ms in Edit.app's window, Nov 15, where a
 * preview's jump takes 20–60 ms).
 */
export const seekable = (fps: number): string[] => ["-g", String(Math.max(1, Math.round(fps / 2))), "-bf", "0"];

/** As `hardwareH264`, else libx264 at `superfast` (what plays and scrubs, never an export: media.rs `preview_encoder`). */
export function h264(slot: gpuCard.Slot | null = null): string[] {
  return hardwareH264(slot) ?? ["-c:v", "libx264", "-preset", "superfast"];
}

/** Decoding on the video hardware, frames handed back in memory (the filters are FFmpeg's): `-hwaccel …`, or none (`slot`: as `videoHardware`). */
export function hardwareDecode(slot: gpuCard.Slot | null = null): string[] {
  const found = videoHardware(slot);
  if (found === "videotoolbox") return ["-hwaccel", "videotoolbox"];
  if (found === "nvenc") return ["-hwaccel", "cuda"];
  return [];
}

/** Whether the FFmpeg in use is the one shipped with Edit. */
export function bundled(): boolean {
  return isAbsolute(ffmpeg());
}

/** Forgets what was found (tests that change the environment). */
export function forget(): void {
  found.clear();
}

function cached(tool: string, variable: string): string {
  let path = found.get(tool);
  if (path === undefined) {
    path = find(tool, variable);
    found.set(tool, path);
  }
  return path;
}

function find(tool: string, variable: string): string {
  const given = process.env[variable];
  if (given !== undefined && given !== "") return given;
  // The binary that was started (process.execPath: the compiled `edit`, or bun in dev).
  let beside: string | null = null;
  try {
    beside = parent(fs.realpathSync(process.execPath));
  } catch {
    beside = null;
  }
  const shipped = `edit-${tool}`;
  const candidates = beside === null ? [] : [join(beside, shipped), join(beside, "../Resources", shipped)];
  for (const candidate of candidates) {
    if (isFile(candidate)) return candidate;
  }
  return tool;
}

/**
 * A media file's cache folder (where `media.Processor.paths` keeps its
 * previews and waveform), for work that has no `App` at hand; null before the
 * addon knows the cache folder.
 */
export function mediaCache(source: string): string | null {
  return native().mediaCache(source);
}

/**
 * Whether `path` is an http(s) URL (a cloud original read through a
 * presigned URL, `cloud_media`) rather than a file.
 */
export function isUrl(path: string): boolean {
  return path.startsWith("https://") || path.startsWith("http://");
}

/**
 * The protocols FFmpeg may use to read `path`: files and pipes, plus HTTPS for
 * a URL (never for a file, so a crafted playlist can't reach the network).
 */
export function protocols(path: string): string {
  return isUrl(path) ? "file,pipe,http,https,tcp,tls,crypto" : "file,pipe";
}

/** macOS's certificates, then Debian's and Ubuntu's, then Fedora's. */
const SYSTEM_CERTIFICATES = ["/etc/ssl/cert.pem", "/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt"];
// A read that gets nothing for 30 s fails (and reconnects) rather than waiting forever.
const RECONNECT = [
  "-reconnect",
  "1",
  "-reconnect_on_network_error",
  "1",
  "-reconnect_delay_max",
  "10",
  "-rw_timeout",
  "30000000",
];
let certificates: string | null | undefined;

/**
 * Every child process reads HTTPS with the system's certificates by OpenSSL's own variable, not only the calls that
 * pass `urlArgs`: the shipped static FFmpeg's OpenSSL doesn't know where macOS keeps them, and a call that forgot
 * `-ca_file` failed every read ("certificate verify failed": the watch tool's windows on the M4, Nov 17). Set once,
 * where it isn't set already; children inherit it.
 */
export function shareCertificates(env: Record<string, string | undefined> = process.env): void {
  if (env.SSL_CERT_FILE !== undefined && env.SSL_CERT_FILE !== "") return;
  const found = SYSTEM_CERTIFICATES.find((file) => isFile(file));
  if (found !== undefined) env.SSL_CERT_FILE = found;
}
shareCertificates();

/** Where a fontconfig of the system's own keeps its config: a computer with one needs nothing of Edit's. */
const SYSTEM_FONT_CONFIGS = ["/etc/fonts/fonts.conf", "/opt/homebrew/etc/fonts/fonts.conf", "/usr/local/etc/fonts/fonts.conf"];

/**
 * The shipped static FFmpeg is built with fontconfig, which looks for its config where Homebrew or Linux keep one;
 * a Mac with neither printed "Fontconfig error: Cannot load default config file" on every drawtext (#178), though
 * Edit's labels name their font file. A small config naming the system's font folders is written once and every
 * child reads it, as with the certificates above; a computer's own config, or one already set, is left as it is.
 */
export function shareFontConfig(env: Record<string, string | undefined> = process.env, configs = SYSTEM_FONT_CONFIGS, dir = os.tmpdir()): void {
  if ((env.FONTCONFIG_FILE ?? "") !== "" || configs.some((file) => isFile(file))) return;
  const file = join(dir, "edit-fonts.conf");
  const folders = ["/System/Library/Fonts", "/Library/Fonts", join(os.homedir(), "Library", "Fonts"), "/usr/share/fonts"];
  const text = `<?xml version="1.0"?>\n<!DOCTYPE fontconfig SYSTEM "fonts.dtd">\n<fontconfig>\n${folders.map((folder) => `  <dir>${folder}</dir>\n`).join("")}  <cachedir>${join(dir, "edit-fontconfig-cache")}</cachedir>\n</fontconfig>\n`;
  try {
    if (!isFile(file) || fs.readFileSync(file, "utf8") !== text) fs.writeFileSync(file, text);
    env.FONTCONFIG_FILE = file;
  } catch {
    // A temporary folder that can't be written: FFmpeg says its line, as before.
  }
}
shareFontConfig();

/**
 * FFmpeg's input options for reading `path` over HTTPS: the system's
 * certificates (the shipped static FFmpeg's OpenSSL doesn't know where macOS
 * keeps them, so without them every HTTPS read fails verification; Linux's
 * are where Debian and Fedora keep them), and
 * picking a long read from R2 back up when the connection drops.
 */
export function urlArgs(path: string): string[] {
  if (!isUrl(path)) return [];
  if (certificates === undefined) certificates = SYSTEM_CERTIFICATES.find((file) => isFile(file)) ?? null;
  // Plain HTTP (a local stand-in) has no TLS to give certificates to.
  return certificates !== null && path.startsWith("https:") ? ["-ca_file", certificates, ...RECONNECT] : [...RECONNECT];
}

/** The last non-empty line of FFmpeg's stderr: what it says went wrong. */
export function lastLine(stderr: string, fallback = "ffmpeg failed"): string {
  const line = stderr
    .split("\n")
    .reverse()
    .find((text) => text.trim() !== "");
  return (line ?? fallback).trim();
}

/** The lines every FFmpeg failure ends with, whatever went wrong: never the reason (the engine's util.rs `ffmpeg_said`). */
const KNOCK_ON = [
  "Nothing was written into output file",
  "Task finished with error code",
  "Terminating thread with return code",
  "Error sending frames to consumers",
  "Could not open encoder before EOF",
  "Conversion failed",
  "Error while filtering",
  "Error while processing the decoded data",
  "Error muxing a packet",
];

/**
 * What FFmpeg said that names why it failed, from its stderr: its first two lines that aren't the knock-on ones
 * (`KNOCK_ON`), each without its `[name @ 0x…]` prefix (an encoder's name kept), joined; else its last line; null when
 * it said nothing. As the engine's util.rs `ffmpeg_said` (Nov 22): the last line alone is always a knock-on, and an
 * effect's render whose NVENC wouldn't open said only "Nothing was written into output file" for five minutes.
 */
export function ffmpegSaid(stderr: string): string | null {
  const plain = (line: string): string => {
    let rest = line.trim();
    let name: string | null = null;
    for (;;) {
      const found = /^\[([^\]]*?) @ [^\]]*\]\s*/u.exec(rest);
      if (found === null) break;
      if (name === null && !/[#:/]/u.test(found[1]!)) name = found[1]!;
      rest = rest.slice(found[0].length);
    }
    return name === null ? rest : `${name}: ${rest}`;
  };
  const lines = stderr.split("\n").filter((line) => line.trim() !== "");
  const kept: string[] = [];
  for (const line of lines) {
    const said = plain(line);
    if (KNOCK_ON.some((knock) => said.includes(knock)) || kept.includes(said)) continue;
    kept.push(said);
    if (kept.length === 2) break;
  }
  if (kept.length === 0) return lines.length === 0 ? null : plain(lines[lines.length - 1]!);
  const said = kept.join("; ");
  return said.length > 400 ? `${said.slice(0, 400)}…` : said;
}

/** Why a tool `run` failed, in FFmpeg's own words where it said more than its last line (`ffmpegSaid`); else its message. */
export function saidOf(error: unknown): string {
  const stderr = typeof error === "object" && error !== null ? (error as { stderr?: unknown }).stderr : undefined;
  return (typeof stderr === "string" ? ffmpegSaid(stderr) : null) ?? (error instanceof Error ? error.message : String(error));
}

/**
 * How far below everything else background work's tools run (nice), as the
 * engine's own (`util::BACKGROUND_NICE`): thumbnail strips, waveforms, censor
 * checks, burned-in subtitle reads. On a Mac a nice of 10 takes a process's base
 * priority from 31 to 21, about utility QoS's 20, still on the performance
 * cores; Linux's scheduler weighs it about a tenth of a default process
 * (kenobi, Nov 17: those tools beside a cold play, the load at 16.7 on 8 cores).
 * Never for exports, previews, the player or a render a person waits on.
 */
export const BACKGROUND_NICE = 10;

let niceTool: string | null | undefined;

/**
 * `command` started at background priority (`nice -n BACKGROUND_NICE …`);
 * as it is where there's no `nice` or the tool itself isn't there (so a missing
 * FFmpeg still says so).
 */
export function lowPriority(command: readonly string[]): string[] {
  if (niceTool === undefined) niceTool = ["/usr/bin/nice", "/bin/nice"].find((path) => isFile(path)) ?? null;
  const [program = ""] = command;
  const there = program.includes("/") ? isFile(program) : Bun.which(program) !== null;
  return niceTool === null || !there ? [...command] : [niceTool, "-n", String(BACKGROUND_NICE), ...command];
}

/** How long a tool may run before it's taken as stuck and ended (a review copy of a long edit takes a while; none takes this long). */
export const TOOL_MS = 4 * 3600_000;

/**
 * Runs FFmpeg (or any tool) to the end within `timeoutMs`, stdin closed: its
 * stdout, or why it failed, the last line it wrote (as the engine's
 * media.rs `run` says it). In Effect since Nov 1: the tool's whole process group is the run's, ended when
 * its time runs out or the work around it is interrupted, and its failures
 * are typed with kinds (`proc.failureKind`: a network read that dropped is
 * temporary, a damaged file permanent).
 */
export const runTool = Effect.fn("tools.run")(function* (command: readonly string[], timeoutMs: number = TOOL_MS) {
  const [program = "", ...args] = command;
  const done = yield* proc.capture(program, args, timeoutMs).pipe(
    Effect.mapError((error) =>
      error._tag === "ProcessNotStarted" ? new proc.ProcessNotStarted({ command: error.command, message: `ffmpeg is not available (${error.message}); install FFmpeg` }) : error,
    ),
  );
  if (done.exitCode !== 0) {
    return yield* new proc.ProcessFailed({ command: program.slice(program.lastIndexOf("/") + 1), exitCode: done.exitCode, stderr: done.stderr, message: lastLine(done.stderr) });
  }
  return done.stdout;
});

/**
 * `runTool` for code that isn't Effect yet; `signal` ends the tool's group.
 * `background`: background work's tool, started below the rest (`lowPriority`).
 */
export function run(command: string[], options: { readonly timeoutMs?: number; readonly signal?: AbortSignal; readonly background?: boolean } = {}): Promise<Uint8Array> {
  const started = options.background === true ? lowPriority(command) : command;
  return runPromise(runTool(started, options.timeoutMs), options.signal ? { signal: options.signal } : undefined);
}
