// A headless Chrome that Edit drives over the DevTools protocol: started on a
// profile of its own, one page, commands sent and answered by id. The one
// place for it from Nov 10 (effects.ts is its first user); the two older
// copies of this handshake (thumbnails/render.ts, evidence_capture.ts) attach
// through it. Every headless Chrome Edit starts is `headlessCommand`'s, and
// each it drives speaks over its own pipe, not a port (`DEVTOOLS_PIPE`).

import fs from "node:fs";
import os from "node:os";
import { join } from "node:path";
import { takeBrowser, tryBrowser, type BrowserLease } from "./browser_slots.ts";
import * as diag from "./diag.ts";
import * as frameCapture from "./frame_capture.ts";
import * as gpuCard from "./gpu.ts";
import * as isolate from "./isolate.ts";
import * as playing from "./playing.ts";
import * as seams from "./seams.ts";
import * as webkit from "./webkit_page.ts";

export interface Page {
  /** One DevTools command and its answer (`waitMs`: how long before it's given up on, a minute unless said). */
  call(method: string, params?: Record<string, unknown>, waitMs?: number): Promise<Record<string, unknown>>;
  /** A JavaScript expression's value in the page, its promise waited for; what the page threw is the error. */
  evaluate<T>(expression: string, waitMs?: number): Promise<T>;
  /** Calls `listener` with each `event`'s params from this page (Page.loadEventFired…); the function it returns stops it. */
  on(event: string, listener: (params: Record<string, unknown>) => void): () => void;
  /** Chrome went away (it was closed, it crashed, its connection dropped). */
  readonly closed: boolean;
  /** The page's address on its relay, for a second connection from another process (frame_capture.ts); only a `shared` opening's. */
  readonly target?: string;
  /** Chrome stopped and its profile removed. */
  close(): void;
}

export interface Opening {
  /** The profile folder's prefix under the temp folder ("edit-effect-"): names whose Chrome it is. */
  profile: string;
  /** The page's size in CSS pixels, drawn one device pixel each. */
  width: number;
  height: number;
  /** Draw on the graphics card (Metal on a Mac, Vulkan on Linux or OpenGL under WSL, where headless Chrome otherwise draws on the CPU). */
  gpu?: boolean;
  /** What it's for, in an error's words: "Looking at an effect". */
  what: string;
  /**
   * The agent's previews (an effect's looks and renders): started below the person's own work and kept below a play
   * while one is watched here (`playing.belowCommand`, `keepBelow`), so the player plays as if it weren't there.
   */
  below?: boolean;
  /** Drawn in WebKit when it's here (webkit_page.ts: a Mac's own, WebKitGTK on Linux; effects' renders but maps'), else in Chrome. */
  webkit?: boolean;
  /** Another process draws from the page too (a render's frames, frame_capture.ts): its Chrome gets a relay, and the page a `target`. */
  shared?: boolean;
  /** Opened only if the machine's browser budget has room now (a render's pages past its first), else `NoSpareBrowser`. */
  spare?: boolean;
  /** The machine-wide browser lease `open` took (internal; webkit_page.ts releases it as its helper ends). */
  browserLease?: BrowserLease;
}

/** Whether `gpu` asks draw on the graphics card at all: tests on CI's virtual Macs turn it off (test/setup.ts). */
export const drawing = { gpu: true };

/** Whether an opening that asks for WebKit gets it (a Mac, Linux): tests on CI keep Chrome (test/setup.ts). */
export const webkitHooks = { wanted: process.platform === "darwin" || process.platform === "linux" };

/** The Chromes this Edit started and hasn't closed: leaving closes them (an exit handler can't wait on a promise). */
const started = new Set<ReturnType<typeof Bun.spawn>>();
process.on("exit", () => {
  for (const child of started) child.kill();
});

// ---------------------------------------------------------------------------
// Which Chrome: on a Mac, Edit's own copy of Google's headless shell
//
// Google Chrome started headless from its app (`--headless=new`) is a Dock app
// while it starts: an icon popped into the Dock and out again with every look,
// render and map, every few seconds while the agent worked on effects (Sphe's
// M4, Nov 17: "the Dock has a spaz"). The headless shell is Chrome for
// Testing's headless-only build of the same Chrome (same Blink, same Metal
// drawing through ANGLE, H.264 played): a bare program, no app, so never in the
// Dock, and it starts in a third of the time (kenobi, Nov 17: Google Chrome's
// main process a Foreground app for 12-22 ms at each start, the shell never; a
// page's first screenshot 251 ms from the start against 602; the same pixels,
// WebGL on the M1 by ANGLE's Metal). It's Chrome's stable release, fetched
// once into `<home>/bin/chrome-headless-shell/<version>` in the background,
// checked against the size and MD5 Google's storage gives for it and by its
// own signature (an ad-hoc one: Chrome for Testing has no team's), run once
// so the Mac's first look at it (Gatekeeper and XProtect, 5 s) is over before
// any work waits on it, and brought up to the newest stable once a day; until
// it's there, Google Chrome as before. Linux has no Dock and keeps
// Google Chrome: its sandbox (Ubuntu allows only Chrome's own, by AppArmor)
// refuses the shell's.

/** Chrome for Testing's newest builds, by channel. */
const SHELL_INDEX = "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json";
export const SHELL_PLATFORM = process.arch === "arm64" ? "mac-arm64" : "mac-x64";
/** How often the copy is checked against Chrome's newest stable release. */
const SHELL_FRESH_MS = 24 * 3600_000;

/** What the tests replace: the shell's index and where its copy lives. */
export const shellHooks = {
  /** Whether this computer runs the shell (macOS). */
  wanted: process.platform === "darwin",
  index: SHELL_INDEX,
  /** Checks the unpacked shell is whole and runs: null when it is, else why not. */
  verify: verifyShell as (binary: string) => Promise<string | null>,
};

/** The shell ready to run, once `prepareShell` found or fetched one. */
let shell: string | null = null;
let shellFetch: Promise<string | null> | null = null;

function shellRoot(home: string): string {
  return join(home, "bin", "chrome-headless-shell");
}

/** The shell's program in a version's folder. */
function shellBinary(dir: string): string {
  return join(dir, `chrome-headless-shell-${SHELL_PLATFORM}`, "chrome-headless-shell");
}

/** Whether `binary` is the headless shell (no `--headless` switch, Chrome's own fonts asked for). */
export function isShell(binary: string): boolean {
  return binary.endsWith("/chrome-headless-shell");
}

function compareVersions(a: string, b: string): number {
  const x = a.split(".").map(Number);
  const y = b.split(".").map(Number);
  for (let at = 0; at < Math.max(x.length, y.length); at++) if ((x[at] ?? 0) !== (y[at] ?? 0)) return (x[at] ?? 0) - (y[at] ?? 0);
  return 0;
}

/** The newest shell unpacked under `root`, or null. */
function installedShell(root: string): string | null {
  let names: string[] = [];
  try {
    names = fs.readdirSync(root).filter((name) => /^\d+(\.\d+)+$/.test(name));
  } catch {
    return null;
  }
  for (const name of names.sort(compareVersions).reverse()) {
    const binary = shellBinary(join(root, name));
    if (fs.existsSync(binary)) return binary;
  }
  return null;
}

/** The shell's own signature checked (every file it seals as it was built) and the shell run once, for its version. */
async function verifyShell(binary: string): Promise<string | null> {
  const checked = await runOff(["/usr/bin/codesign", "--verify", "--strict", binary], "stderr");
  if (checked.code !== 0) return `its signature didn't verify (${checked.text.trim()})`;
  const said = (await runOff(["/usr/bin/codesign", "-dv", binary], "stderr")).text;
  if (!said.includes("Identifier=headless_shell")) return "it isn't Chrome's headless shell";
  // The Mac's first look at a program new to it: done here, not in a look's start.
  const child = Bun.spawn([binary, "--version"], { stdin: "ignore", stdout: "pipe", stderr: "ignore" });
  const timer = setTimeout(() => child.kill(), 60_000);
  const version = await new Response(child.stdout).text();
  await child.exited;
  clearTimeout(timer);
  return /Chrome/.test(version) ? null : `it didn't run (${child.exitCode})`;
}

/**
 * Finds Edit's shell and, in the background, fetches Chrome's newest stable
 * one when there's none yet or the copy wasn't checked today (macOS; the
 * server's start). Nothing waits on it: a Chrome started before it's there is
 * Google Chrome.
 */
export function prepareShell(home: string): void {
  if (!shellHooks.wanted) return;
  const root = shellRoot(home);
  findShell(home);
  let checked = 0;
  try {
    checked = fs.statSync(join(root, "checked")).mtimeMs;
  } catch {}
  if (shell !== null && Date.now() - checked < SHELL_FRESH_MS) return;
  void fetchShell(home).catch((error) => diag.warn("chrome", `fetching Chrome's headless shell: ${diag.messageOf(error)}`));
}

/** Takes up the newest shell unpacked in `home` (none: Google Chrome), fetching nothing. */
export function findShell(home: string): void {
  shell = installedShell(shellRoot(home));
}

/** Brings Edit's shell up to Chrome's newest stable release; its path (null off macOS). Once at a time. */
export function fetchShell(home: string): Promise<string | null> {
  if (!shellHooks.wanted) return Promise.resolve(null);
  shellFetch ??= fetchNewestShell(shellRoot(home)).finally(() => {
    shellFetch = null;
  });
  return shellFetch;
}

async function fetchNewestShell(root: string): Promise<string> {
  const index = (await (await fetch(shellHooks.index, { signal: AbortSignal.timeout(30_000) })).json()) as {
    channels?: { Stable?: { version?: string; downloads?: { "chrome-headless-shell"?: { platform: string; url: string }[] } } };
  };
  const stable = index.channels?.Stable;
  const url = stable?.downloads?.["chrome-headless-shell"]?.find((one) => one.platform === SHELL_PLATFORM)?.url;
  const version = stable?.version;
  if (version === undefined || !/^\d+(\.\d+)+$/.test(version) || url === undefined) throw new Error(`Chrome for Testing names no stable headless shell for ${SHELL_PLATFORM}`);
  fs.mkdirSync(root, { recursive: true });
  const dir = join(root, version);
  if (!fs.existsSync(shellBinary(dir))) {
    await diag.timeOnAsync("chrome", "chrome: fetch the headless shell", version, () => unpackShell(url, root, dir));
    diag.info("chrome", `Chrome's headless shell ${version} is the Chrome effects, thumbnails and pages are drawn in`);
  }
  shell = shellBinary(dir);
  const now = new Date();
  fs.writeFileSync(join(root, "checked"), version);
  fs.utimesSync(join(root, "checked"), now, now);
  await removeOldShells(root, version);
  return shell;
}

/** The zip at `url` downloaded, checked (its size and MD5 as Google's storage gives them, Google's signature) and unpacked into `dir`. */
async function unpackShell(url: string, root: string, dir: string): Promise<void> {
  const part = join(root, `.part-${process.pid}`);
  fs.rmSync(part, { recursive: true, force: true });
  fs.mkdirSync(part, { recursive: true });
  try {
    const response = await fetch(url, { signal: AbortSignal.timeout(30 * 60_000) });
    if (!response.ok || response.body === null) throw new Error(`${response.status} for ${url}`);
    const md5 = response.headers.get("x-goog-hash")?.split(",").map((one) => one.trim()).find((one) => one.startsWith("md5="))?.slice(4);
    const length = Number(response.headers.get("content-length"));
    if (md5 === undefined) throw new Error("Google's storage gave no checksum for it");
    const zip = join(part, "shell.zip");
    const hasher = new Bun.CryptoHasher("md5");
    const writer = Bun.file(zip).writer();
    let bytes = 0;
    for await (const chunk of response.body as unknown as AsyncIterable<Uint8Array>) {
      hasher.update(chunk);
      await writer.write(chunk);
      bytes += chunk.length;
    }
    await writer.end();
    if (Number.isFinite(length) && length > 0 && bytes !== length) throw new Error(`the download stopped at ${bytes} of ${length} bytes`);
    if (hasher.digest("base64") !== md5) throw new Error("the download didn't match its checksum");
    const out = join(part, "unpacked");
    // ditto, as Finder unpacks: the signature's extended attributes kept (unzip where there's none: the tests on Linux).
    const unzipped = await runOff(fs.existsSync("/usr/bin/ditto") ? ["/usr/bin/ditto", "-x", "-k", zip, out] : ["unzip", "-q", zip, "-d", out], "stderr", 10 * 60_000);
    if (unzipped.code !== 0) throw new Error(`unpacking it: ${unzipped.text.trim()}`);
    const binary = shellBinary(out);
    if (!fs.existsSync(binary)) throw new Error("the download has no chrome-headless-shell in it");
    const refused = await shellHooks.verify(binary);
    if (refused !== null) throw new Error(refused);
    fs.rmSync(zip, { force: true });
    fs.rmSync(dir, { recursive: true, force: true });
    fs.renameSync(out, dir);
  } finally {
    fs.rmSync(part, { recursive: true, force: true });
  }
}

/** Versions older than `kept` no Chrome runs from any more (one still running keeps its own until it's gone). */
async function removeOldShells(root: string, kept: string): Promise<void> {
  let running = "";
  try {
    running = await processList("command=");
  } catch {
    return;
  }
  for (const name of fs.readdirSync(root)) {
    const dir = join(root, name);
    if (name === kept || name === "checked" || name.startsWith(".part-") || running.includes(`${dir}/`)) continue;
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

/** The Chrome Edit runs headless: Edit's shell where it has one (macOS), else Google Chrome (or Chromium, or Edge); null with none. */
export function headlessBinary(): string | null {
  if (shell !== null && shellHooks.wanted && fs.existsSync(shell)) return shell;
  return seams.broll.chrome();
}

/**
 * The switches that make the binary draw on the graphics card: Metal on a Mac, Vulkan on Linux, where headless Chrome
 * otherwise draws on the CPU. Under WSL, OpenGL on Mesa's Direct3D 12 driver, which Chrome reads from its environment:
 * WSL has no Vulkan driver for the card, so `--use-angle=vulkan` found only the CPU's and WebGL never started (Nov 25,
 * Boyfriends on mandalorian's RTX 4060: "The browser supports WebGL, but initialization failed", so the 3D date maps
 * couldn't be drawn). Chrome is started with that driver chosen (`headlessEnv`); the engine's exports go the same way
 * (crates/edit-engine render.rs `wsl_gpu`).
 */
function gpuSwitches(): string[] {
  if (process.platform === "darwin") return ["--use-angle=metal"];
  if (process.platform !== "linux") return [];
  if (wsl()) return ["--use-angle=gl-egl"];
  return gpuHooks.vulkan === false ? [] : ["--use-angle=vulkan"];
}

function wsl(): boolean {
  return process.platform === "linux" && gpuHooks.wsl;
}

/**
 * The environment a headless Chrome on the graphics card starts with: under WSL, Edit's own with Mesa's Direct3D 12
 * driver chosen (`gpuSwitches`); elsewhere, Edit's own (undefined). Given to the spawn: Bun's child sees what
 * Edit's environment was when it started, not a change made to `process.env` since.
 */
export function headlessEnv(gpu: boolean): Record<string, string | undefined> | undefined {
  return gpu && wsl() ? { ...process.env, GALLIUM_DRIVER: process.env.GALLIUM_DRIVER ?? "d3d12" } : undefined;
}

/**
 * Linux outside WSL: whether headless Chrome draws WebGL on Vulkan here, asked once (`gpuChecked`); null until then.
 * Where it can't (no Vulkan driver for the card), `--use-angle=vulkan` left Chrome with no WebGL at all and every map
 * failed ("The browser supports WebGL, but initialization failed", mandalorian, Nov 25), where without it Chrome
 * draws on the CPU (SwiftShader), slower but drawn. `wsl`: Linux under WSL, where the card is reached through
 * `/dev/dxg` and Chrome draws on Mesa's Direct3D 12 driver instead (tests: either).
 */
export const gpuHooks = {
  wsl: process.platform === "linux" && fs.existsSync("/dev/dxg"),
  vulkan: null as boolean | null,
  /** Whether a WebGL page draws in headless Chrome on Vulkan; true when it can't be told (as before it was asked). */
  async webglOnVulkan(): Promise<boolean> {
    return (await webglDraws(["--use-angle=vulkan"])) !== false;
  },
};

/**
 * Whether a WebGL page draws in headless Chrome started with `switches`; null when it can't be told (no Chrome, no
 * answer in 20 s). Read from the page's title alone: the dumped DOM also holds the page's script, which names both
 * answers (PR #14's Codex review: matching the whole DOM answered "no" everywhere).
 */
export async function webglDraws(switches: readonly string[]): Promise<boolean | null> {
  const binary = headlessBinary();
  if (binary === null) return null;
  // On the card (switches given): with a slot of the machine's (gpu.ts), else it can't be told now.
  const card = switches.length > 0 ? gpuCard.card("Chrome: is there WebGL on Vulkan") : null;
  if (switches.length > 0 && card === null) return null;
  const profile = fs.mkdtempSync(join(os.tmpdir(), "edit-gl-check-"));
  const page = "<script>const c=document.createElement('canvas');document.title=(c.getContext('webgl2')||c.getContext('webgl'))?'GL:yes':'GL:no'</script>";
  const child = Bun.spawn(
    [binary, ...(isShell(binary) ? [] : ["--headless=new"]), ...switches, "--no-first-run", `--user-data-dir=${profile}`, "--dump-dom", `data:text/html,${encodeURIComponent(page)}`],
    { stdin: "ignore", stdout: "pipe", stderr: "ignore" },
  );
  card?.until(child.exited);
  const timer = setTimeout(() => child.kill(), 20_000);
  try {
    const title = /<title>GL:(yes|no)<\/title>/.exec(await new Response(child.stdout).text())?.[1];
    return title === undefined ? null : title === "yes";
  } finally {
    clearTimeout(timer);
    void child.exited.then(() => fs.rmSync(profile, { recursive: true, force: true }));
  }
}

let gpuChecking: Promise<void> | null = null;

/** Asks once (Linux outside WSL) whether Chrome draws on Vulkan here, before a Chrome that draws on the card starts. */
export function gpuChecked(): Promise<void> {
  if (process.platform !== "linux" || wsl() || gpuHooks.vulkan !== null) return Promise.resolve();
  gpuChecking ??= gpuHooks
    .webglOnVulkan()
    .catch(() => true)
    .then((vulkan) => {
      gpuHooks.vulkan = vulkan;
      if (!vulkan) diag.warn("chrome", "headless Chrome has no WebGL on Vulkan here: effects and maps draw on the CPU");
    })
    .finally(() => {
      gpuChecking = null;
    });
  return gpuChecking;
}

/**
 * The command that starts a headless Chrome with `switches` (its profile, its
 * port or page, and what else it needs), `gpu` drawing on the graphics card;
 * null when this computer has no Chrome. Every headless Chrome Edit starts.
 */
export function headlessCommand(switches: readonly string[], options: { gpu?: boolean } = {}): string[] | null {
  const binary = headlessBinary();
  if (binary === null) return null;
  return [binary, ...(isShell(binary) ? [] : ["--headless=new"]), ...(options.gpu === true ? gpuSwitches() : []), ...switches];
}

/**
 * The fonts Google Chrome on a Mac gives CSS's generic families (its
 * locale_settings_mac.grd): the shell has no settings of its own, so a page
 * asking for `serif` or `monospace` gets these there as in Google Chrome.
 * `monospace` is Menlo, not the .grd's Courier (kenobi, Chrome 157, Nov 17:
 * Google Chrome's monospace measured as Menlo to the hundredth of a pixel, and
 * with Menlo every generic family drew the same pixels in both).
 */
const CHROME_FONTS = { standard: "Times", fixed: "Menlo", serif: "Times", sansSerif: "Helvetica", cursive: "Apple Chancery", fantasy: "Papyrus" };

/** Gives a page of the shell Google Chrome's generic fonts (`call`: the page's DevTools); nothing in Google Chrome. */
export async function chromeFonts(binary: string, call: (method: string, params: Record<string, unknown>) => Promise<unknown>): Promise<void> {
  if (!isShell(binary) || process.platform !== "darwin") return;
  await call("Page.setFontFamilies", { fontFamilies: CHROME_FONTS });
}

const swept = new Set<string>();

/** The program that lists processes (tests: a stand-in). */
export const psHooks = { program: "ps" };

/**
 * A program's exit code and what it wrote (`stdout` or `stderr`), run off the server's thread and ended after `ms`
 * (Nov 21: `ps`, `codesign` and the shell's unzip ran as synchronous programs, every page and play waiting on them;
 * `ps -axo` on a Mac with a few hundred processes takes 50-300 ms, and longer under load).
 */
async function runOff(command: string[], what: "stdout" | "stderr", ms = 30_000): Promise<{ code: number; text: string }> {
  const child = Bun.spawn(command, { stdin: "ignore", stdout: what === "stdout" ? "pipe" : "ignore", stderr: what === "stderr" ? "pipe" : "ignore" });
  const timer = setTimeout(() => child.kill("SIGKILL"), ms);
  try {
    const text = await new Response(what === "stdout" ? (child.stdout as ReadableStream) : (child.stderr as ReadableStream)).text();
    return { code: await child.exited, text };
  } finally {
    clearTimeout(timer);
  }
}

/** Every process as `ps -axo <format>` lists it (thumbnails/render.ts' sweep too), off the server's thread. */
export async function processList(format: string): Promise<string> {
  return (await runOff([psHooks.program, "-axo", format], "stdout", 10_000)).text;
}

/**
 * Chromes an Edit before this one left running on `profile` (a restart that
 * couldn't say goodbye: a crash, `bun --watch`, an update's exec): whatever
 * has nobody left to answer to is closed, its profile gone, and so is every
 * profile of the prefix no Chrome uses. Once a prefix.
 */
async function sweepOrphans(profile: string): Promise<void> {
  if (swept.has(profile)) return;
  swept.add(profile);
  try {
    const listed = await processList("pid=,ppid=,command=");
    for (const line of listed.split("\n")) {
      const match = /^\s*(\d+)\s+(\d+)\s+(.*)$/.exec(line);
      if (match === null || match[2] !== "1" || !match[3]!.includes(`--user-data-dir=${join(os.tmpdir(), profile)}`)) continue;
      process.kill(Number(match[1]));
      const dir = /--user-data-dir=(\S+)/.exec(match[3]!)?.[1];
      if (dir !== undefined) fs.rmSync(dir, { recursive: true, force: true });
      diag.info("chrome", `closed a Chrome an earlier Edit left running (pid ${match[1]}, ${profile})`);
    }
    // And the profiles no Chrome uses any more, ten minutes old or more (another Edit on this computer may have just
    // made one): one for every Chrome started (Nov 11: 225 left here by a day's looks and renders).
    const now = await processList("command=");
    for (const entry of fs.readdirSync(os.tmpdir())) {
      if (!entry.startsWith(profile)) continue;
      const dir = join(os.tmpdir(), entry);
      if (now.includes(`--user-data-dir=${dir}`)) continue;
      try {
        if (Date.now() - fs.statSync(dir).mtimeMs < 10 * 60_000) continue;
      } catch {
        continue;
      }
      fs.rmSync(dir, { recursive: true, force: true });
    }
  } catch (error) {
    diag.warn("chrome", `looking for Chromes left running: ${diag.messageOf(error)}`);
  }
}

/**
 * DevTools over Chrome's own pipe (fd 3 to it, fd 4 from it), never a port: Edit listens on one port and nothing else
 * (Nov 30). Every Chrome Edit drives is started with this switch and `PIPE_STDIO`, and reached with `attach`.
 */
export const DEVTOOLS_PIPE = "--remote-debugging-pipe";
export const PIPE_STDIO: ["ignore", "ignore", "ignore", "pipe", "pipe"] = ["ignore", "ignore", "ignore", "pipe", "pipe"];

/** A Chrome started with `DEVTOOLS_PIPE` on `PIPE_STDIO`: its pipe's two ends, and its end. */
type Piped = { stdio: [unknown, unknown, unknown, ...unknown[]]; exited: Promise<unknown> };

const pipesLetGo = new WeakSet<object>();
/**
 * Closes this server's two ends of a piped Chrome's DevTools pipe, once: Bun never closes them itself (Nov 30 review:
 * 20 Chromes left 40 handles open after their ends, reads and a GC), so every Chrome would leak two until the server
 * ran out. Once Chrome has gone (`watchPipes`), or as soon as a relay holds its own copies (`open`).
 */
export function letGoOfPipes(child: Piped): void {
  if (pipesLetGo.has(child)) return;
  pipesLetGo.add(child);
  for (const fd of [child.stdio[3], child.stdio[4]]) {
    if (typeof fd !== "number") continue;
    try {
      fs.closeSync(fd);
    } catch {}
  }
}

/** Every piped Chrome's ends go a moment after it has (after its last answer is read). */
export function watchPipes(child: Piped): void {
  void child.exited.then(() => setTimeout(() => letGoOfPipes(child), 1_000));
}

/** The command that runs a Chrome's relay (frame_capture.ts): the compiled `edit capture-frames`, or the file run by bun. */
function relayCommand(socket: string): string[] {
  const compiled = Bun.main.startsWith("/$bunfs/") || Bun.main.startsWith("B:\\~BUN\\");
  return [...(compiled ? [process.execPath, "capture-frames"] : [process.execPath, join(import.meta.dir, "frame_capture.ts")]), "relay", socket];
}

/** A spare page asked for (`spare`) with the machine's browsers all in use: not an error, just no more pages. */
export class NoSpareBrowser extends Error {}

/** A Chrome with one blank page, ready for commands. */
export async function open(given: Opening): Promise<Page> {
  // Every browser tree counts against the machine's one budget first (#94). The lease is released by the browser's
  // exit path below (or WebKit's), never merely by a caller remembering to close its page.
  const lease = given.spare === true ? tryBrowser(given.what) : await takeBrowser(given.what);
  if (lease === null) throw new NoSpareBrowser(`${given.what}: the machine's browsers are all in use`);
  const opening: Opening = { ...given, browserLease: lease };
  try {
    // Linux's WebKit draws on the card whatever it's asked: only with a slot of the machine's (gpu.ts), else in Chrome,
    // which draws on the CPU without one. A Mac's is free. `gpu: false` is a software render's second slot: the CPU there too.
    const onCard = opening.webkit === true && opening.gpu === true && webkitHooks.wanted ? (process.platform === "linux" ? gpuCard.card(`WebKit: ${opening.what}`) : null) : null;
    if (opening.webkit === true && webkitHooks.wanted && (process.platform !== "linux" || onCard !== null)) {
      const binary = await webkit.helper();
      if (binary !== null) {
        try {
          return await webkit.open(binary, opening, onCard);
        } catch (error) {
          diag.warn("webkit", `${diag.messageOf(error)}: drawn in Chrome instead`);
        }
      }
    }
    onCard?.release();
    // A Chrome that didn't start goes, and another is started, once: Dec 4, #93, on a busy 32-core machine Chrome's first
    // answers timed out (Target.getTargets, Target.attachToTarget) three times in five minutes, and each failed its
    // render's try outright.
    try {
      return await chromeStarts.open(opening);
    } catch (error) {
      if (!/Chrome didn't start|Chrome has no page/u.test(diag.messageOf(error))) throw error;
      diag.warn("chrome", `${diag.messageOf(error)} Starting another.`);
      return chromeStarts.open(opening);
    }
  } catch (error) {
    lease.release();
    throw error;
  }
}

/** How a Chrome is started and its page reached (a seam: tests make a start fail). */
export const chromeStarts = { open: (opening: Opening): Promise<Page> => openChrome(opening) };

async function openChrome(opening: Opening): Promise<Page> {
  await sweepOrphans(opening.profile);
  // On the card with a slot of the machine's (gpu.ts: a Mac's is always free), given back when Chrome ends; none (the
  // card full or not responding, or tests) draws on the CPU (#113: ~15 render Chromes on Vulkan helped wedge it).
  const card = opening.gpu === true && drawing.gpu ? gpuCard.card(`Chrome: ${opening.what}`) : null;
  try {
    if (card !== null) await gpuChecked();
    return await chromeOn(opening, card);
  } catch (error) {
    card?.release();
    throw error;
  }
}

async function chromeOn(opening: Opening, card: gpuCard.Slot | null): Promise<Page> {
  const profile = fs.mkdtempSync(join(os.tmpdir(), opening.profile));
  const command = headlessCommand(
    [
      "--no-first-run",
      "--no-default-browser-check",
      "--disable-extensions",
      "--mute-audio",
      "--hide-scrollbars",
      "--force-color-profile=srgb",
      // Room for the page at full size: a headless window loses some height to the browser's own frame.
      `--window-size=${opening.width + 64},${opening.height + 200}`,
      DEVTOOLS_PIPE,
      `--user-data-dir=${profile}`,
      "about:blank",
    ],
    { gpu: card !== null },
  );
  if (command === null) {
    fs.rmSync(profile, { recursive: true, force: true });
    throw new Error(`${opening.what} needs Google Chrome installed.`);
  }
  // Linux: a scope of its own and a high out-of-memory score (isolate.ts): short of memory, Chrome goes, not Edit.
  const child = Bun.spawn(isolate.heavyCommand(opening.below === true ? playing.belowCommand(command) : command, "chrome"), {
    stdio: PIPE_STDIO,
    env: headlessEnv(card !== null),
  });
  card?.until(child.exited);
  started.add(child);
  watchPipes(child);
  const release = opening.below === true ? playing.keepBelow(child.pid) : () => {};
  void child.exited.then(() => {
    started.delete(child);
    release();
    opening.browserLease?.release();
  });
  // A page another process draws from (a render's, frame_capture.ts) is reached through a relay of its own, which
  // the capture connects to as well; any other through the pipe itself.
  const socket = opening.shared === true ? join(profile, "cdp") : null;
  const relay = socket === null ? null : Bun.spawn(relayCommand(socket), { stdio: ["pipe", "pipe", "ignore", child.stdio[3] as number, child.stdio[4] as number] });
  if (relay !== null) {
    // The relay has its own copies of the pipe now.
    letGoOfPipes(child);
    started.add(relay);
    void relay.exited.then(() => started.delete(relay));
  }
  // The profile goes once Chrome has gone: removed while it was still closing, Chrome wrote parts of it back and
  // they were left (Nov 11, on kenobi: 169 profiles, 619 MB, from renders started and stopped).
  const stop = () => {
    relay?.kill();
    child.kill();
    void child.exited.then(() => fs.rmSync(profile, { recursive: true, force: true }));
  };
  try {
    const connection = relay === null ? pipeClient(child, opening.what) : streamClient(relay.stdin, relay.stdout, opening.what);
    const { session, targetId } = await firstPage(connection, opening.what);
    const page = pageOn(connection, session, () => {
      connection.close();
      stop();
    });
    await page.call("Page.enable");
    await chromeFonts(command[0]!, page.call);
    await page.call("Emulation.setDeviceMetricsOverride", { width: opening.width, height: opening.height, deviceScaleFactor: 1, mobile: false });
    return socket === null ? page : Object.assign(page, { target: frameCapture.pageAddress(socket, targetId) });
  } catch (error) {
    // A Chrome that never got as far as its page goes, with its profile: none is left running.
    stop();
    throw error;
  }
}

/**
 * The first page of a Chrome started with `DEVTOOLS_PIPE` (`child`), attached: what thumbnails' and evidence's own
 * Chromes are driven by. Closing it closes the connection only; the Chrome is its starter's to stop.
 */
export async function attach(child: Piped, what: string): Promise<Page> {
  const connection = pipeClient(child, what);
  try {
    const { session } = await firstPage(connection, what);
    return pageOn(connection, session, () => connection.close());
  } catch (error) {
    connection.close();
    throw error;
  }
}

/** The page Chrome opened with (about:blank), attached as a flat session; Chrome that never answers in 15 s didn't start. */
async function firstPage(connection: Client, what: string): Promise<{ session: string; targetId: string }> {
  const until = Date.now() + 15_000;
  for (;;) {
    const listed = await connection.call("Target.getTargets", {}, null, 15_000).catch((error: unknown) => {
      throw new Error(`${what}: Chrome didn't start (${diag.messageOf(error)}).`);
    });
    const target = (listed.targetInfos as { type: string; targetId: string }[] | undefined)?.find((one) => one.type === "page");
    if (target !== undefined) {
      const attached = await connection.call("Target.attachToTarget", { targetId: target.targetId, flatten: true }, null, 15_000).catch((error: unknown) => {
        throw new Error(`${what}: Chrome didn't start (${diag.messageOf(error)}).`);
      });
      return { session: String(attached.sessionId), targetId: target.targetId };
    }
    if (Date.now() >= until) throw new Error(`${what}: Chrome has no page.`);
    await Bun.sleep(50);
  }
}

/** One DevTools connection: commands by id (to a tab's session when given), its events to whoever listens. */
interface Client {
  call(method: string, params: Record<string, unknown>, session: string | null, waitMs: number): Promise<Record<string, unknown>>;
  on(listener: (method: string, params: Record<string, unknown>, session: string | null) => void): () => void;
  readonly closed: boolean;
  close(): void;
}

/** The connection on a piped Chrome's own two ends. */
function pipeClient(child: Piped, what: string): Client {
  const input = child.stdio[3];
  const output = child.stdio[4];
  if (typeof input !== "number" || typeof output !== "number") throw new Error(`${what}: Chrome has no DevTools pipe.`);
  const sink = Bun.file(input).writer();
  // Its end of the pipe let go once Chrome has gone, not as the connection closes: Google Chrome told by its pipe to
  // close and stopped meanwhile left its renderers running for nobody (seen Nov 30).
  void child.exited.then(() => {
    try {
      void sink.end();
    } catch {}
  });
  return streamClient(sink, Bun.file(output).stream(), what);
}

/**
 * DevTools messages written to `sink` and read from `source`, each ended by a NUL: Chrome's pipe, or its relay's
 * stdin and stdout. Written as they're asked, never held on the thread: a full pipe waits in the sink. Closing it
 * only stops answering: the pipe is closed with the Chrome (or relay) it goes to.
 */
function streamClient(sink: Bun.FileSink, source: ReadableStream<Uint8Array>, what: string): Client {
  let next = 0;
  const pending = new Map<number, { resolve: (value: Record<string, unknown>) => void; reject: (error: Error) => void; timer: ReturnType<typeof setTimeout> }>();
  const listeners = new Set<(method: string, params: Record<string, unknown>, session: string | null) => void>();
  const state = { closed: false };
  const ended = () => {
    state.closed = true;
    for (const one of pending.values()) {
      clearTimeout(one.timer);
      one.reject(new Error("Chrome closed"));
    }
    pending.clear();
  };
  void frameCapture
    .readFrames(source, (raw) => {
      let message: { id?: number; method?: string; params?: Record<string, unknown>; sessionId?: string; result?: Record<string, unknown>; error?: { message?: string } };
      try {
        message = JSON.parse(raw.toString()) as typeof message;
      } catch {
        return;
      }
      if (message.id === undefined) {
        if (message.method !== undefined) for (const listener of listeners) listener(message.method, message.params ?? {}, message.sessionId ?? null);
        return;
      }
      const own = pending.get(message.id);
      if (own === undefined) return;
      pending.delete(message.id);
      clearTimeout(own.timer);
      if (message.error) own.reject(new Error(message.error.message ?? "Chrome refused"));
      else own.resolve(message.result ?? {});
    })
    .catch((error: unknown) => diag.warn("chrome", `${what}: reading Chrome: ${diag.messageOf(error)}`))
    .finally(ended);
  return {
    call: (method, params, session, waitMs) =>
      new Promise((resolve, reject) => {
        if (state.closed) return reject(new Error("Chrome closed"));
        const id = ++next;
        const timer = setTimeout(() => {
          pending.delete(id);
          reject(new Error(`Chrome ${method} timed out`));
        }, waitMs);
        pending.set(id, { resolve, reject, timer });
        try {
          void sink.write(`${JSON.stringify({ id, method, params, ...(session !== null ? { sessionId: session } : {}) })}\0`);
          void sink.flush();
        } catch (error) {
          pending.delete(id);
          clearTimeout(timer);
          reject(new Error(`Chrome ${method}: ${diag.messageOf(error)}`));
        }
      }),
    on(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    get closed() {
      return state.closed;
    },
    close() {
      ended();
    },
  };
}

/** A page on `socket` (a tab's flat session, or the page's own socket with null). */
function pageOn(socket: Client, session: string | null, close: () => void): Page {
  const call: Page["call"] = (method, params = {}, waitMs = 60_000) => socket.call(method, params, session, waitMs);
  const evaluate: Page["evaluate"] = async <T>(expression: string, waitMs?: number) => {
    const answer = await call("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true }, waitMs);
    const thrown = answer.exceptionDetails as { text?: string; exception?: { description?: string; value?: unknown } } | undefined;
    if (thrown !== undefined) {
      const value = thrown.exception?.value;
      throw new Error(thrown.exception?.description ?? (value === undefined ? undefined : JSON.stringify(value)) ?? thrown.text ?? "the page threw");
    }
    return (answer.result as { value?: T } | undefined)?.value as T;
  };
  let gone = false;
  return {
    call,
    evaluate,
    on: (event, listener) => socket.on((method, params, from) => {
      if (method === event && from === session) listener(params);
    }),
    get closed() {
      return gone || socket.closed;
    },
    close() {
      if (gone) return;
      gone = true;
      close();
    },
  };
}
