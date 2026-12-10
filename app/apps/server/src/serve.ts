// Starting the server: the log, FFmpeg, the store and the
// addon, the data folder's lock, the hosts it answers to, the App with every
// package's services, the speaker watcher, cloud projects, Ctrl-C, and one
// listener per address `bindAddresses` gives.
//
// The start is a job in the timings (trace.ts, Sphe, Dec 2: know exactly how
// long each stage takes; #26: a Mac's first minutes held by its start):
// `edit timeline startup` shows each step above as a stage, each package's
// start under the background work's, then what they began and end later (the
// sign-in back, the jobs a restart cut short resumed, every project's effects
// brought down, Script mode's scripts read) and each hold of
// the server's thread meanwhile with what it was in. Its line in the log as it
// ends says where the time went.

import { TIMING } from "./sync_core.ts";
import * as writerLocks from "./writer/locks.ts";
import type { Server } from "bun";
import * as fs from "node:fs";

import * as accounts from "./accounts.ts";
import { keepAwakeWhile } from "./awake.ts";
import { resumeImport } from "./drive_import.ts";
import { createApp, hostname, type App } from "./app.ts";
import { pauseForExports, setListening, smoothsFast } from "./broll.ts";
import { makeRoomAsync, startCleaning } from "./cache_cleanup.ts";
import * as clean from "./clean.ts";
import { startBoat } from "./farm/boat.ts";
import * as cloud from "./cloud.ts";
import { setSmoothByDefault } from "./cutin.ts";
import * as diag from "./diag.ts";
import * as events from "./events.ts";
import * as waits from "./waits.ts";
import * as folderAccess from "./folder_access.ts";
import { savedExportFolder } from "./export_folder.ts";
import * as modelChoice from "./model_choice.ts";
import * as lastRun from "./last_run.ts";
import * as logShip from "./log_ship.ts";
import { agentHooks } from "./agent.ts";
import * as scriptSync from "./script_sync.ts";
import { registerEditingTools } from "./edit_tools.ts";
import { archiveGoing, archiveJob, exportsChanged, dropLeftSnapshot, ExportRegistry, room as exportRoom, resumeSnapshot, type ExportRecord, type StartExtra } from "./exports.ts";
import * as encoder from "./encoder.ts";
import * as hostMode from "./host.ts";
import * as tunnel from "./tunnel.ts";
import * as drives from "./drives.ts";
import * as jobs from "./jobs.ts";
import * as missingMediaTries from "./missing_media.ts";
import * as outages from "./outages.ts";
import * as relay from "./relay.ts";
import * as storage from "./storage.ts";
import * as thread from "./thread.ts";
import * as threadWatch from "./thread_watch.ts";
import * as wake from "./wake.ts";
import type { ExportOptions, Project } from "./model.ts";
import { listen } from "./http/server.ts";
import { registerEffectTools } from "./effect_tools.ts";
import * as effectFrames from "./effect_frames.ts";
import { registerChannelTools } from "./channel_tools.ts";
import * as changes from "./changes.ts";
import * as busy from "./busy.ts";
import * as gpuCard from "./gpu.ts";
import * as headroom from "./headroom.ts";
import * as isolate from "./isolate.ts";
import * as memoryRecord from "./memory_record.ts";
import * as notices from "./notices.ts";
import * as teachingQueue from "./teaching_queue.ts";
import * as effects from "./effects.ts";
import { prepareShell } from "./chrome_devtools.ts";
import { messageContext, registerMediaTools } from "./media_tools.ts";
import { allowedHosts, API_TOKEN_HEADER, readTailscaleWith } from "./http/host.ts";
import { encodersListed, initNative, native, quitNative } from "./native/index.ts";
import { join } from "./paths.ts";
import * as archive from "./archive.ts";
import * as teamFeed from "./team_feed.ts";
import * as firstPrompt from "./first_prompt.ts";
import * as researchCloud from "./research_cloud.ts";
import * as playbackRender from "./playback_render.ts";
import * as cutPlayback from "./writer/cut_playback.ts";
import * as endCheck from "./end_check.ts";
import * as stereoPass from "./stereo_pass.ts";
import * as houseWordsPass from "./house_words_pass.ts";
import * as agentSessions from "./agent_sessions.ts";
import * as effectCloud from "./effect_cloud.ts";
import * as exportAhead from "./export_ahead.ts";
import * as exportFarm from "./export_farm.ts";
import * as farm from "./farm/index.ts";
import * as remoteAsk from "./remote_ask.ts";
import * as reviews from "./reviews.ts";
import * as retryAfterUpdate from "./retry_after_update.ts";
import { warm as warmRife } from "./rife.ts";
import { buildRouter, carryOnAsked } from "./routes.ts";
import * as seams from "./seams.ts";
import { Store } from "./store.ts";
import * as tools from "./tools.ts";
import * as update from "./update.ts";
import * as paidWork from "./paid.ts";
import { windowPid } from "./window.ts";
import * as exactAfter from "./writer/exact_after.ts";
import * as writer from "./writer/index.ts";
import * as writerImports from "./writer/imports.ts";
import * as writerMissing from "./writer/missing.ts";
import * as writerStore from "./writer/store.ts";
import * as ideas from "./ideas/index.ts";
import * as thumbnails from "./thumbnails/index.ts";
import * as thumbnailRender from "./thumbnails/render.ts";
import * as oldCopies from "./old_copies.ts";
import * as trace from "./trace.ts";
import { BUILD, NIGHTLY, RELEASE } from "./version.ts";
import { transcriptWords } from "./sound_room.ts";

/** A place to listen: an IP and port, as Rust's SocketAddr shows it ("127.0.0.1:7700", "[::1]:7700"). */
export interface Address {
  ip: string;
  port: number;
  v6: boolean;
}

export function showAddress(address: Address): string {
  return address.v6 ? `[${address.ip}]:${address.port}` : `${address.ip}:${address.port}`;
}

/** `text` as Rust parses a SocketAddr: `a.b.c.d:port` or `[v6]:port`; null otherwise (a host name, say). */
export function parseSocketAddr(text: string): Address | null {
  const v4 = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3}):(\d{1,5})$/.exec(text);
  if (v4 !== null) {
    const parts = v4.slice(1, 5).map(Number);
    const port = Number(v4[5]);
    if (parts.some((part, index) => part > 255 || (v4[index + 1]!.length > 1 && v4[index + 1]!.startsWith("0")))) {
      return null;
    }
    if (port > 65535) return null;
    return { ip: parts.join("."), port, v6: false };
  }
  const v6 = /^\[([0-9A-Fa-f:.]+)\]:(\d{1,5})$/.exec(text);
  if (v6 !== null && v6[1]!.includes(":") && Number(v6[2]) <= 65535) {
    return { ip: v6[1]!, port: Number(v6[2]), v6: true };
  }
  return null;
}

/**
 * Where to listen: the address asked for, else 127.0.0.1 alone. Never this
 * machine's Tailscale IP by itself (Nov 4, the security audit): the API has no
 * sign-in of its own, so a listener there let any device on the tailnet run
 * the agent (a shell on this Mac) and use this person's account. Another
 * device reaches Edit through `tailscale serve --bg http://127.0.0.1:7700`,
 * which the owner turns on and Tailscale's own access rules guard.
 */
export function bindAddresses(host: string | null, port: number): Address[] {
  if (host !== null) {
    const parsed = parseSocketAddr(`${host}:${port}`);
    return parsed === null ? [] : [parsed];
  }
  return [{ ip: "127.0.0.1", port, v6: false }];
}

const TAILSCALE = ["tailscale", "/Applications/Tailscale.app/Contents/MacOS/Tailscale"];

function run(binary: string, args: string[]): string | null {
  try {
    const output = Bun.spawnSync([binary, ...args], { stdin: "ignore", stdout: "pipe", stderr: "ignore", timeout: 5000 });
    return output.stdout.toString();
  } catch {
    return null;
  }
}

async function runLater(binary: string, args: string[]): Promise<string | null> {
  try {
    const child = Bun.spawn([binary, ...args], { stdin: "ignore", stdout: "pipe", stderr: "ignore", timeout: 5000 });
    const out = await new Response(child.stdout).text();
    return (await child.exited) === 0 ? out : null;
  } catch {
    return null;
  }
}

/** This machine's Tailscale address and name, read without holding the server (a request's host check, http/host.ts). */
export async function tailscaleLater(): Promise<(string | null)[]> {
  for (const binary of TAILSCALE) {
    const out = await runLater(binary, ["status", "--json"]);
    if (out === null) continue;
    try {
      const status = JSON.parse(out) as { Self?: { DNSName?: unknown; TailscaleIPs?: unknown } };
      const name = typeof status.Self?.DNSName === "string" ? status.Self.DNSName.replace(/\.+$/, "").toLowerCase() : null;
      const ips = Array.isArray(status.Self?.TailscaleIPs) ? status.Self.TailscaleIPs.filter((ip): ip is string => typeof ip === "string" && !ip.includes(":")) : [];
      return [name === "" ? null : name, ...ips];
    } catch {
      continue;
    }
  }
  return [];
}

/** This machine's Tailscale IPv4 address, if Tailscale runs. */
export function tailscaleIp(): string | null {
  for (const binary of TAILSCALE) {
    const first = run(binary, ["ip", "-4"])?.split("\n")[0]?.trim();
    if (first !== undefined && parseSocketAddr(`${first}:0`) !== null) return first;
  }
  return null;
}

/** This machine's Tailscale DNS name (lowercase, no trailing dot), if Tailscale runs. */
export function tailscaleName(): string | null {
  for (const binary of TAILSCALE) {
    const out = run(binary, ["status", "--json"]);
    if (out === null) continue;
    try {
      const status = JSON.parse(out) as { Self?: { DNSName?: unknown } };
      const name = status.Self?.DNSName;
      if (typeof name !== "string") continue;
      const trimmed = name.replace(/\.+$/, "").toLowerCase();
      if (trimmed !== "") return trimmed;
    } catch {
      continue;
    }
  }
  return null;
}

/** "edit: <why>" on stderr, exit 2. */
export function fail(message: string): never {
  console.error(`edit: ${message}`);
  // In the log too: Edit.app's window and a login service keep no stderr anyone reads.
  diag.info("edit", `stopped: ${message}`);
  process.exit(2);
}

/** The start's job while it runs, and the stage its steps go under now (`phase`). */
let starting: { job: trace.Span; under: trace.Span; later: Promise<unknown>[] } | null = null;

/**
 * A step of the start, timed as a stage of its job: run outside any span, so the timers and listeners it leaves (an
 * hourly pass, a watcher) never run as the start's.
 */
function phase<T>(name: string, work: () => T): T {
  const held = starting;
  if (held === null || held.job.ended) return work();
  return held.under.step(name, () => {
    const was = held.under;
    held.under = trace.current() ?? was;
    try {
      return trace.within(null, work);
    } finally {
      held.under = was;
    }
  }, { quiet: true });
}

/**
 * What the start began and ends later (`what`), a stage of its job until it settles; `wait`: a wait of the start's.
 * `after`: it begins only then, the time before it a wait named `before`.
 */
function later(name: string, what: Promise<unknown>, options: { wait?: boolean; after?: Promise<unknown>; before?: string } = {}): void {
  const held = starting;
  if (held === null || held.job.ended) return;
  const delay = options.after === undefined ? null : held.job.waitSpan(options.before ?? `${name} to begin`, { quiet: true });
  held.later.push((options.after ?? Promise.resolve()).then(() => {
    delay?.end();
    const span = options.wait === true ? held.job.waitSpan(name, { quiet: true }) : held.job.child(name, { quiet: true });
    return what.then(
      () => span.end(),
      (error: unknown) => span.fail(error),
    );
  }));
}

/** The start's job ends once what it began has (`later`), or after this at most. */
const STARTUP_MOST_MS = 10 * 60_000;

/** Ends the start's job once what it began has settled; each hold of the server's thread meanwhile a stage of it. */
function startupEnds(): void {
  const held = starting;
  if (held === null) return;
  const job = held.job;
  const hold = (one: thread.Hold) => {
    if (job.ended) return;
    const top = one.ran?.top[0]?.where;
    job.record("the thread held", one.ms, "ok", undefined, { ...(one.during === null ? {} : { during: one.during.slice(0, 80) }), ...(top === undefined ? {} : { in: top.slice(0, 160) }) });
  };
  thread.heard.add(hold);
  const end = (cut: boolean) => {
    thread.heard.delete(hold);
    if (starting === held) starting = null;
    job.set({ holds: thread.recentHolds(job.elapsed() + 1000).length, ...(cut ? { cut_short: true } : {}) }).end();
  };
  const most = setTimeout(() => end(true), STARTUP_MOST_MS);
  most.unref?.();
  // Each one's own stage ends as it settles: the job, once they all have (more may join while they run: a resume's).
  const settle = async () => {
    for (let seen = 0; seen < held.later.length; seen = held.later.length) await Promise.allSettled(held.later.slice(seen));
  };
  void settle().then(() => {
    clearTimeout(most);
    end(false);
  });
}

/** Opens the store and starts listening. */
/**
 * Ends the work a restart left running under this process: a reload (bun
 * --watch) and an update's exec keep the process id, so the agent's
 * `claude` and FFmpeg the last run started are still its
 * children, working for nobody (and, run as the server exits, what it leaves). Their turns and jobs are resumed afresh, so
 * the old ones went on in parallel (Oct 30: a review fix's agent ran twice
 * on one project, both editing it). Nothing of this run has started yet.
 */
export function endLeftovers(pid = process.pid, port: number | null = null): string[] {
  const listed = Bun.spawnSync(["/bin/ps", "-axo", "pid=,ppid=,command="], { stdout: "pipe", stderr: "ignore" });
  const ended: string[] = [];
  // After a hard crash the old run's agent isn't this process's child (it went to init, or a subreaper) and went on
  // calling this server's /mcp (Nov 21 audit): one whose MCP address is this server's own is a leftover too. Only Edit
  // gives `claude` that address (agent.ts `mcpServers`); no other run listens on this port while this one does.
  // Only an orphan (its parent init, or the reaper systemd or launchd is): a server still running on this port (one
  // started twice by mistake, about to fail to listen) keeps its own agent's turns.
  const ours = port === null ? null : `"url":"http://127.0.0.1:${port}/mcp?`;
  const lines = new TextDecoder().decode(listed.stdout).split("\n");
  const commands = new Map<number, string>();
  for (const line of lines) {
    const found = /^\s*(\d+)\s+\d+\s+(.*)$/.exec(line);
    if (found !== null) commands.set(Number(found[1]), found[2]!);
  }
  const orphaned = (parent: number) => parent === 1 || /(?:^|\/)(?:systemd|launchd|init)(?:\s|$)/.test(commands.get(parent) ?? "");
  for (const line of lines) {
    const found = /^\s*(\d+)\s+(\d+)\s+(.*)$/.exec(line);
    if (found === null || Number(found[1]) === process.pid) continue;
    const child = Number(found[2]) === pid;
    if (!child && (ours === null || !orphaned(Number(found[2])) || !found[3]!.includes("--mcp-config") || !found[3]!.includes(ours))) continue;
    const program = /(?:^|\/)(claude|ffmpeg|edit-ffmpeg|ffprobe|edit-ffprobe|cloudflared(?:-[\d.]+)?)(?:\s|$)/.exec(found[3]!)?.[1] ?? null;
    if (program === null || (!child && program !== "claude")) continue;
    try {
      process.kill(Number(found[1]), "SIGTERM");
      ended.push(program);
    } catch {
      // Gone already.
    }
  }
  return ended;
}

/** How long a quit waits for its cancelled exports to end: after QUIT_BUDGET, inside the window's WINDOW_KILL. */
const QUIT_EXPORTS_MS = 800;

/** How long a restart waits for paid requests in flight (a transcription piece is at most ~90 s of audio). */
const PAID_WAIT_MS = 120_000;

/**
 * Stops every process this one started, and theirs, before Edit restarts
 * itself: asked to end, then made to after `graceMs`. The window is left
 * (the restart closes it last). What each was doing is a job that carries
 * on after the restart from what it kept. Answers the programs stopped.
 */
export async function stopChildren(graceMs = 3_000, pid = process.pid): Promise<string[]> {
  const listed = Bun.spawnSync(["/bin/ps", "-axo", "pid=,ppid=,command="], { stdout: "pipe", stderr: "ignore" });
  const rows = new TextDecoder()
    .decode(listed.stdout)
    .split("\n")
    .flatMap((line) => {
      const found = /^\s*(\d+)\s+(\d+)\s+(.*)$/.exec(line);
      return found === null ? [] : [{ pid: Number(found[1]), parent: Number(found[2]), command: found[3]! }];
    });
  const kept = windowPid();
  const under = new Set<number>();
  const visit = (parent: number) => {
    for (const row of rows) {
      if (row.parent !== parent || row.pid === kept || under.has(row.pid)) continue;
      under.add(row.pid);
      visit(row.pid);
    }
  };
  visit(pid);
  under.delete(process.pid);
  const names = rows.filter((row) => under.has(row.pid)).map((row) => (/^\S*?([^/\s]+)(?:\s|$)/.exec(row.command)?.[1] ?? "?"));
  const signal = (name: NodeJS.Signals) => {
    for (const one of under) {
      try {
        process.kill(one, name);
      } catch {
        under.delete(one);
      }
    }
  };
  signal("SIGTERM");
  const until = Date.now() + graceMs;
  while (under.size > 0 && Date.now() < until) {
    await Bun.sleep(100);
    for (const one of [...under]) {
      try {
        process.kill(one, 0);
      } catch {
        under.delete(one);
      }
    }
  }
  signal("SIGKILL");
  return names;
}

/** The data folder's lock for the life of this process, so a second Edit on the same folder is noticed. */
function holdDataLock(home: string): void {
  try {
    if (!native().holdLock(join(home, "server.lock"))) diag.warn("edit", `another Edit is using ${home}`);
  } catch {
    // No addon: nothing to lock with.
  }
}

export function start(home: string, host: string | null, port: number): { app: App; servers: Server<unknown>[] } | null {
  // The data folder itself on a drive or in Documents (EDIT_HOME, --home): everything reads it, so the start
  // waits for its place to answer, off the event loop, rather than in a sync call that holds the process.
  const asked = folderAccess.unanswered([home]);
  if (asked.length > 0) {
    console.log(`edit: ${folderAccess.waitingLine(asked)}`);
    void folderAccess.reachRoots(asked).then(() => startHere(home, host, port));
    return null;
  }
  return startHere(home, host, port);
}

function startHere(home: string, host: string | null, port: number): { app: App; servers: Server<unknown>[] } {
  diag.open(home);
  // A hold of the thread that never ends is said from beside it, as it goes on (thread_watch.ts).
  const logPath = diag.logPath();
  if (logPath !== null) threadWatch.watch({ logPath });
  // Every stage's time, beside the log (trace.ts).
  trace.openFile(home);
  // The start itself a job, its steps stages (see the top).
  const startup = trace.job("startup", "startup", { key: "startup", title: BUILD, parent: null });
  starting = { job: startup, under: startup, later: [] };
  // A stop asked for while starting is a quit too, said in the log (Nov 29: a run stopped 0.1 s after it started,
  // before its handlers were there, and the next start would have called it a crash); the full quit takes over below.
  let onSignal: (code: number, why: string) => void = (code, why) => {
    diag.info("edit", `quitting while starting (${why})`);
    lastRun.quitting();
    process.exit(code);
  };
  process.on("SIGINT", () => onSignal(130, "SIGINT"));
  process.on("SIGTERM", () => onSignal(143, "SIGTERM"));
  const apiToken = lastRun.begin(home, undefined, port);
  const ended = phase("end what the last run left", () => endLeftovers(process.pid, port));
  if (ended.length > 0) diag.info("edit", `ended ${ended.length} process(es) the last run left (${[...new Set(ended)].join(", ")}): their work starts again`);
  // And on the way out: a quit, Edit.app closed or a server stopped leaves its FFmpeg and `claude` running for
  // nobody, with a new process id the next start can't tell apart (the 10-hour trial, Nov 4: a sound copy and a
  // thumbnail pass went on reading 58 GB beside the restarted server's own). Their jobs start again with the next run.
  // Exports first (#22): cancelled, their FFmpeg ended, and given QUIT_EXPORTS_MS to stop, so none renders or encodes
  // while the process tears down. Here, inside exit, no answer of theirs reaches the page, the job table or a share:
  // each carries on at the next start from the chunks it made, as after any quit.
  process.on("exit", () => {
    quitNative(() => endLeftovers(), QUIT_EXPORTS_MS);
  });
  phase("FFmpeg looked for", () => {
    for (const [tool, path] of [
      ["ffmpeg", tools.ffmpeg()],
      ["ffprobe", tools.ffprobe()],
    ] as const) {
      let found = false;
      try {
        Bun.spawnSync([path, "-version"], { stdin: "ignore", stdout: "ignore", stderr: "ignore" });
        found = true;
      } catch {
        found = false;
      }
      if (!found) diag.warn("edit", `${tool} not found; importing and export need FFmpeg`);
    }
  });
  diag.info("edit", `FFmpeg: ${tools.ffmpeg()} (${tools.bundled() ? "shipped with Edit" : "from PATH"})`);
  let store: Store;
  try {
    store = phase("the projects opened", () => Store.open(home));
  } catch (error) {
    fail(`${home}: ${diag.messageOf(error)}`);
  }
  phase("the engine", () => {
    initNative({
      home: store.home,
      cacheDir: store.cacheDir(),
      ffmpeg: tools.ffmpeg(),
      ffprobe: tools.ffprobe(),
    });
    holdDataLock(store.home);
  });
  cloud.keepUploadJournalsIn(join(store.home, "uploads"));
  modelChoice.use(store.home);
  const tailscale = phase("Tailscale asked", () => [tailscaleIp(), tailscaleName()]);
  // Read again when a request names it and it wasn't there at start (Tailscale not up yet at a boot).
  readTailscaleWith(tailscaleLater);
  const app = phase("the app", () =>
    createApp({
      store,
      port,
      apiToken,
      allowedHosts: allowedHosts({ host, tailscale }),
      machine: hostname() ?? "this machine",
      services: { exports: new ExportRegistry(home), updater: new update.Updater(home) },
    }),
  );
  seams.cloudMedia.configurePlayback(app);
  thumbnailRender.useApiToken(apiToken ? { [API_TOKEN_HEADER]: apiToken } : null);
  // What happens, as one stream for `edit events` and `edit wait` (waits.ts), and the watches held here.
  waits.attach(app);
  // The places macOS is being asked about (folder_access.ts), for the page's one line while it asks.
  folderAccess.onChange((waiting) => app.store.emit({ type: "access", waiting }));
  // Every save gives footage's sounds their crossfade room from the file's words (sound_room.ts).
  const words = transcriptWords();
  store.setWords((media) => words(app.media.paths(media.path).transcript));
  // The data folder's cache or media made a link to another drive, or the folder itself on one: macOS may ask
  // the person before Edit reads it, and a sync read waits inside the system call, holding the whole server
  // (kenobi, Nov 17: "Edit would like to access files on a removable volume", and nothing answered until Edit
  // was quit). Those places are looked at first off the event loop (folder_access.ts): the server listens
  // meanwhile, and the work below, which reads them, starts once they've answered. Usually there are none,
  // and it all starts here as before.
  const asked = folderAccess.useDataFolder(store.home);
  // The export folder saved on a drive or in Desktop: asked about now, off the event loop, not first in an export's sync mkdir.
  const exportFolder = savedExportFolder(store.home);
  if (exportFolder !== null) void folderAccess.reach([exportFolder]);
  let signedIn: Promise<unknown> = Promise.resolve();
  const background = () => phase("the background work started", () => {
    // Smoothing waits while an export runs (previews and proxies do in the addon).
    pauseForExports(() => app.exports.localRunning?.() ?? app.exports.running());
    // Slowed cut-in shots are smoothed unless asked not to, where it takes seconds.
    setSmoothByDefault(app.native.smoothSupported());
    // The encoders are listed once now, off the thread (Nov 21): the first export plan of a process listed them by
    // running FFmpeg synchronously, 0.7 s of nothing else answered, whoever asked first.
    void encodersListed();
    // On Linux, RIFE on the GPU (rife.ts), looked for at start (a two-frame check, its programs awaited: Nov 21, run
    // synchronously two seconds in it kept the server's thread for as long as RIFE took to answer, 14 s seen).
    if (process.platform === "linux") {
      void warmRife(app.store.home).then(
        () => setSmoothByDefault(smoothsFast(app)),
        (error: unknown) => diag.warn("broll", `looking for RIFE: ${diag.messageOf(error)}`),
      );
    }
    // The cache kept by each project's state; a project with an effect rendering, or an export waiting on one, is in work.
    busy.registerProjectWork((id) => effects.renderingLine(id) !== null || effects.waitingHere(id));
    phase("cache cleaning", () => startCleaning(app));
    // The farm's boat.dev machines, on the one machine set up to drive them (farm/boat.ts).
    startBoat(app);
    exportRoom.make = (wanted) => makeRoomAsync(app, wanted).then(() => {});
    seams.broll.stopLeftoverMaps?.();
    // Tools register here; the subtitles' and captions' register as their modules load (through seams).
    registerEditingTools();
    registerMediaTools();
    registerEffectTools();
    registerChannelTools();
    // The Chrome effects, thumbnails and pages are drawn in, out of the Dock: on a Mac, Edit's own headless shell, fetched
    // in the background the first time and brought up to Chrome's stable release daily (chrome_devtools.ts).
    phase("the headless shell", () => prepareShell(store.home));
    // Coded effects (Edit V2): rendered as their code settles, and those left undone when Edit last closed.
    phase("effects", () => effects.start(app));
    // The frame renderer started now, not by the first frame someone asks for (effect_frames.ts, #48).
    phase("the frame renderer", () => effectFrames.warmRenderer());
    phase("changes", () => changes.start(app));
    // A whole edit that ends with fixable flags gets one follow-up from Edit.
    // The script's comments, written on any Mac, reach the edit before each agent turn.
    agentHooks.beforeTurn = (project) => scriptSync.catchUpComments(app, project);
    // An Edit V2 chat's queued message reads what's at its playhead, and takes the team's notes, as it goes.
    agentHooks.messageContext = (project, playhead) => messageContext(app, project, playhead, true);
    seams.speakers.watch(app);
    // Cloud projects (on with the built-in token): sync, locks, and letting them go on the way out.
    // Signed in before: the access token renewed quietly, before the cloud's first call.
    // The sign-in restored before anything resumes (below): a smoothing resumed
    // at once read its footage before it, got "Sign in to Edit", and kept its
    // shot unsmoothed (the full run-through, Oct 28).
    optional("accounts", () => {
      signedIn = accounts.start(app);
    });
    optional("teaching queue", () => teachingQueue.start(app));
    optional("cloud", () => seams.cloudProjects.start(app));
    // The team's changes as they happen (team_feed.ts), on the line to this Edit's relay.
    optional("team feed", () => teamFeed.start(app));
    // A trial server (EDIT_TRIALS=1, the teaching loop's: app/scripts/trial-server.sh) signs in and syncs
    // cloud projects but takes no team work: this Mac's id is the one Ready for changes is asked of, and two servers on
    // it would both fix the same review notes and Writer jobs (Oct 31, the user: a server for training
    // agents and trials that other sessions' saves never restart).
    const trials = process.env.EDIT_TRIALS === "1";
    if (trials) diag.info("edit", "a trial server: no review fixes, Writer folder or archives, idea runs or remote support here");
    // Repack reviews of exports: their notes followed, and fixed by the agent once they settle.
    if (!trials) optional("review", () => reviews.start(app));
    // What failed on the build before, tried again once on this one, when the Mac is idle.
    if (!trials) optional("retry after update", () => retryAfterUpdate.start(app));
    // Smooth playback: the open edit rendered small in the background, out of the way of exports.
    optional("playback", () => playbackRender.start(app));
    optional("script playback", () => cutPlayback.start(app));
    // An exports sheet (the page's, the phone's) follows its project's exports live.
    exportsChanged.hear = (id) => app.store.emit({ type: "exports", id });
    optional("stereo pass", () => stereoPass.start(app));
    // Footage cut in past what its clean covered (clean.ts `follow`).
    optional("clean follow", () => clean.follow(app));
    optional("house words", () => houseWordsPass.start(app));
    // A channel's end-of-turn check (its add-on end-check): the edit's checks where a turn changed it, in the background.
    optional("end check", () => endCheck.start(app));
    // The agent's old Claude Code sessions (a chat's left ones, one-off questions) removed from this computer.
    if (!trials) optional("agent sessions", () => void agentSessions.start(app));
    // Claude Code's model list asked again once it's a day old, so `edit models` and the menu name today's models (#47).
    if (!trials) optional("models", () => seams.agentPanel(app).freshenModels?.());
    // Effect render files nothing plays from any more (replaced by one in the cloud, or of an effect gone).
    optional("effect renders", () => void effectCloud.start(app));
    // Exports made ahead: once a project's edits rest, its next share's export is made in the background, so the share reuses it.
    if (!trials) optional("export ahead", () => exportAhead.start(app));
    if (!trials) optional("the chunk cache and the idle pre-render", () => exportFarm.start(app));
    // Originals still going up from here, noted before the cache's cleaner runs, so their local copies are kept.
    optional("uploads going up", () => seams.cloudMedia.noteOriginalsGoingUp(app.store.home));
    // Projects archived on Repack: their big files freed here, and restores asked for done.
    if (!trials) optional("archive", () => archive.start(app));
    // The farm (farm/): this machine takes tasks from the person's queue, on a prod Edit only.
    optional("farm", () => farm.start(app));
    // Script mode: Writer's scripts on this Mac brought in once, and its background work.
    optional("writer", () => writer.start(app, { trials }));
    // Ideas: runs this Mac had going when it stopped, marked stopped in the cloud.
    if (!trials) optional("ideas", () => ideas.start(app));
    if (!trials) optional("thumbnails", () => thumbnails.start(app));
    // The "(conflicted copy)" edits and scripts made before Nov 15, folded into their originals' history.
    if (!trials) optional("old copies", () => oldCopies.start(app));
    // A new project's first message, sent to its agent once its import is done.
    // Kept on a trial server too: its prompts are its own projects' (first-prompts.json in its home).
    optional("first prompt", () => firstPrompt.start(app));
    // Research goes to the cloud, so the project opened on another Mac has it.
    optional("research cloud", () => researchCloud.start(app));
    // What they began that ends later, stages of the start until it does.
    later("effects brought down", effects.atStart.broughtDown);
    later("Script mode's scripts read", writer.atStart.primed);
  });
  if (asked.length === 0) background();
  let quitting = false;
  const quit = (code: number, why: string) => {
    // A second signal, or a cloud push that never answers, doesn't hold Edit open: Edit.app's window
    // kills what's left after 6 s (crates/edit-window), and macOS 27 shows Edit "running in background" meanwhile.
    if (quitting) process.exit(code);
    quitting = true;
    // Why it stopped, every time: the restarts the team called random had nothing in the log saying why.
    diag.info("edit", `quitting: ${why}`);
    events.publish("server", `stopping (pid ${process.pid}): ${why}`, { severity: "warn", data: { pid: process.pid, why } });
    lastRun.quitting();
    // TIMING.QUIT_BUDGET: one cloud call fits (sync_core.ts); a push left over is sent by the next start.
    setTimeout(() => process.exit(code), TIMING.QUIT_BUDGET).unref();
    // The agents first: a turn left running goes on editing (and spending) with no Edit to answer it.
    try {
      app.agents.shutdown?.();
    } catch (error) {
      diag.warn("agent", `on the way out: ${diag.messageOf(error)}`);
    }
    void (async () => {
      try {
        // Edits' and scripts' locks let go together, inside the quit budget; the log's last lines go up beside them (at most 3 s).
        // The timings held for their next write go first, so they leave with the log (trace.ts).
        await Promise.all([seams.cloudProjects.shutdown(), writerLocks.releaseAll(), trace.flush().then(() => logShip.finish()), farm.shutdown(), events.drained()]);
      } catch (error) {
        if (!seams.isUnavailable(error)) diag.warn("cloud", `on the way out: ${diag.messageOf(error)}`);
      }
      process.exit(code);
    })();
  };
  // Before Edit restarts itself (an update, remote support's restart): what can stop cleanly does, and the rest
  // carries on after it as after a quit (Sphe, Nov 10: updates shouldn't wait for an import to finish).
  update.onPrepare(async () => {
    events.publish("server", `restarting for an update (pid ${process.pid}): work carries on after it`, { severity: "warn", data: { pid: process.pid, why: "update" } });
    // Paid requests in flight are answered and kept first, so none is paid for twice (paid.ts).
    if (!(await paidWork.settle(PAID_WAIT_MS))) diag.warn("update", `restarting with ${paidWork.count()} paid request(s) still unanswered after ${PAID_WAIT_MS / 1000} s`);
    try {
      app.agents.shutdown?.("Edit is updating. This turn carries on by itself once it's back, in a few seconds.");
    } catch (error) {
      diag.warn("agent", `before the update: ${diag.messageOf(error)}`);
    }
    // Script imports interrupted, so they stay importing and carry on at the next start (writer/imports.ts stopAll);
    // then the job table kept as it is, so nothing the stop below makes fail is written down as failed (jobs.freeze).
    const imports = await writerImports.stopAll().catch((error: unknown) => (diag.warn("writer", `stopping the imports before the update: ${diag.messageOf(error)}`), 0));
    if (imports > 0) diag.info("update", `${imports} script import(s) stopped before restarting: they carry on after it`);
    jobs.freeze();
    // Saves pushed and locks let go, within the quit's budget.
    await Promise.race([Promise.all([seams.cloudProjects.shutdown(), writerLocks.releaseAll(), farm.shutdown(), events.drained()]).catch(() => undefined), Bun.sleep(TIMING.QUIT_BUDGET)]);
    // Every program this run started stops before the new run starts its own on the same files.
    const stopped = await stopChildren();
    if (stopped.length > 0) diag.info("update", `stopped ${stopped.length} process(es) before restarting (${[...new Set(stopped)].join(", ")}): their work carries on after it`);
    jobs.plannedRestart(app.store.home);
  });
  onSignal = quit;
  hostMode.control.quit = quit;
  // A promise nobody waited on that failed: said in the log, where it used to go unseen (the audit, Oct 23).
  process.on("unhandledRejection", (reason) => diag.error("server", `unhandled failure: ${diag.messageOf(reason)}${reason instanceof Error && reason.stack ? `\n${reason.stack}` : ""}`));
  // A throw nobody caught (a timer's, a stream's): said in the log, and Edit carries on, as for a
  // promise. It stopped the server, and Edit.app's window keeps no stderr, so nothing said why.
  process.on("uncaughtException", (error) => diag.error("server", `uncaught failure: ${diag.messageOf(error)}${error.stack ? `\n${error.stack}` : ""}`));
  const router = phase("the routes", () => buildRouter());
  remoteAsk.useRouter(router);
  const servers: Server<unknown>[] = [];
  phase("listening", () => {
    for (const address of bindAddresses(host, port)) {
      const shown = showAddress(address);
      try {
        servers.push(listen(app, router, address.ip, address.port) as Server<unknown>);
        console.log(`edit: http://${shown}`);
        // The first address is where map pages reach this server .
        if (servers.length === 1) setListening(address.ip, address.port);
      } catch (error) {
        console.error(`edit: could not bind ${shown}: ${diag.messageOf(error)}`);
      }
    }
  });
  if (servers.length === 0) fail(`nothing to listen on (is port ${port} taken?)`);
  // This computer reachable from afar by the person signed in here, through its own tunnel (tunnel.ts).
  optional("tunnel", () => tunnel.start(app, router));
  console.log(`edit: data in ${home}`);
  // `edit` a command in this user's shells: a release, on its own data (not a trial server's).
  if (RELEASE && process.env.EDIT_TRIALS !== "1") {
    setTimeout(() => {
      try {
        const did = hostMode.keepOnPath();
        if (did !== null) diag.info("edit", `the edit command: ${did}`);
      } catch (error) {
        diag.warn("edit", `putting the edit command on PATH: ${diag.messageOf(error)}`);
      }
    }, 5_000).unref?.();
  }
  // What runs now, the one answer (busy.ts `runningNow`): Script mode's imports, Claude's runs and shares keep it awake too.
  keepAwakeWhile(() => busy.runningNow(app)[0] ?? null, () => hostMode.hostOn(home));
  // The machine's headroom and the memory guard: with no window and no work for a while, Edit lets go of what it keeps
  // warm; its memory recorded every minute; heavy children kept apart from the server (Linux).
  headroom.start({ idle: () => notices.viewersOpen() === 0 && busy.runningNow(app).length === 0 });
  // The graphics card stopped answering (gpu.ts, read as headroom asks it): said once, as a toast or the system's
  // notification; `edit status` and each project's state keep saying it until it answers again.
  gpuCard.onChange((now) => {
    if (now !== null) notices.notify({ key: "gpu-down", title: "GPU not responding", body: `Since ${gpuCard.clock(now.since)}: restart the computer. Work runs on the CPU meanwhile.`, path: "/" });
  });
  memoryRecord.start(home);
  void isolate.prepare();
  // Once listening (the agents reach Edit's MCP on this port) and signed in
  // again (or 20 s on, signed out): the jobs and agent turns a restart cut short.
  // An export holds the hardware encoder (encoder.ts): an import's encode beside it isn't called stuck, and one that waits for it is woken when it ends.
  encoder.register(() => ((app.exports.localRunning?.() ?? app.exports.running()) ? "an export" : null));
  const afterListen = () => {
    // First start of each installed nightly only (also works when an older
    // updater installed this build). Ordinary launches do no maintenance.
    if (RELEASE && NIGHTLY !== null && !process.env.CI && process.env.EDIT_CLAUDE_MAINTENANCE !== "0") seams.agentPanel(app).claudeSupport?.afterNightly(BUILD);
    const back = Promise.race([signedIn.catch(() => undefined), Bun.sleep(20_000)]);
    later("the sign-in", back, { wait: true });
    const resumed = back.then(() => resumeJobs(app));
    later("the jobs a restart cut short resumed", resumed);
    wakeAfterTrouble(app);
    // A hold names what its JavaScript was in (#26), now the beat that lets the samples go runs (wakeAfterTrouble).
    thread.sampleHolds();
  };
  if (asked.length === 0) {
    afterListen();
    startupEnds();
  } else {
    diag.info("edit", `waiting for ${asked.join(", ")} to answer (macOS may be asking) before reading Edit's cache and media there`);
    folderAccess.hold(
      folderAccess.reachRoots(asked).then(async () => {
        try {
          await fs.promises.mkdir(join(store.home, "cache"), { recursive: true });
        } catch (error) {
          diag.warn("store", `the cache folder: ${diag.messageOf(error)}`);
        }
        try {
          background();
          afterListen();
          startupEnds();
        } catch (error) {
          diag.error("edit", `starting once ${asked.join(", ")} answered: ${diag.messageOf(error)}`);
        }
      }),
    );
  }
  if (update.enabled()) {
    void update
      .check(update.readChannel(home))
      .then((release) => {
        if (release !== null) {
          console.log(
            `edit: ${release.tag} is out (this is ${update.BUILD}); update from the editor or run \`edit update\``,
          );
        }
      })
      .catch(() => {});
  }
  return { app, servers };
}

/** Runs a package's start-up step, whose service may not be available (then it's skipped, quietly); a stage of the start. */
function optional(area: string, work: () => void): void {
  phase(area, () => {
    try {
      work();
    } catch (error) {
      if (!seams.isUnavailable(error)) diag.warn(area, diag.messageOf(error));
    }
  });
}

/**
 * When the trouble is over, the work waiting on it goes at once (honest council changes 2e and 6, Nov 19): the
 * machine woke (wake.ts), so the sign-in is renewed first and only then is what fell due started (each try used to
 * land in the same second as the renewal, with no token); or the relay or R2 answered again after an outage.
 */
function wakeAfterTrouble(app: App): void {
  // Work waiting for room starts again only once there's room for what it needs (jobs.ts `due`).
  // The same rule as the line it said ("needs about N GB free"), so doing what it says is enough.
  jobs.roomCheck.has = (bytes) => storage.roomToGoOn(app.store.cacheDir(), bytes);
  wake.onWake((sleptMs) => {
    // Nothing that fell due is woken until the sign-in is back (its first tries can fail: the network comes back
    // seconds after a wake), up to two minutes; the table's own timer holds meanwhile (jobs.holdWaking).
    const renewed = (async () => {
      // Renewed only when the token is near its end: swapping a good sign-in at every wake, while the network is least
      // sure, is a chance to lose it (verify.md finding 10).
      if (!accounts.hasSession() || accounts.tokenLeftMs() > accounts.WAKE_RENEW_UNDER_MS) return;
      const until = Date.now() + 120_000;
      for (;;) {
        await accounts.renew().catch(() => undefined);
        if (accounts.accessToken() !== null || Date.now() > until || !accounts.hasSession()) return;
        await Bun.sleep(5_000);
      }
    })();
    jobs.holdWaking(app.store.home, renewed);
    void renewed.then(() => jobs.wakePassing(app.store.home, `the machine woke after ${diag.human(sleptMs)}`));
  });
  outages.onBack((destination) => void jobs.wakePassing(app.store.home, `${destination === "relay" ? "Edit's relay" : "R2"} answers again`));
  // And while the relay is down it's asked every few seconds whether it answers yet (its /health, 2.5 s at most), so
  // that wake comes within seconds of the line coming back, not at some request's next try (outages.ts `lookers`).
  outages.lookers.relay = () => relay.answers(2_500);
  // Someone signed in (or back in): work waiting on a sign-in goes now, not at its next look (verify.md finding 4).
  // Only when there was no good token before: a routine renewal ends no wait (Nov 20: each one woke every waiting
  // job and spent the passing schedule's tries, three in six seconds on the fault-injection run).
  accounts.onSessionChange((what) => {
    if (what === "signed-in" && accounts.hasSession()) void jobs.wakePassing(app.store.home, "signed in");
  });
}

/**
 * An export a restart cut short, carried on (the job table's `export` row): an Export waiting for its graphics or a
 * batch of stretches as asked, a share's from its share, else the export again from the timeline it was started with.
 */
export async function resumeExport(app: App, job: jobs.Job, project: (id: string) => Project): Promise<void> {
  // An Export that was waiting for its graphics, or a batch of marked stretches, when Edit stopped: carried on as it
  // was asked (routes.ts; Nov 21: both lived in memory, and after an update the export someone asked for was gone).
  if (await carryOnAsked(app, job)) return;
  const { options, output, drive, keepLocal, share, note, watermark, replace, language } = job.args as unknown as { options: ExportOptions; output: string } & StartExtra;
  // The timeline it was started with, not edits made since.
  const current = project(job.project);
  const kept = resumeSnapshot(app.store.home, job.project, job.args);
  // Its kept timeline unreadable: made from the edit as it is now, and said so, never swapped silently.
  const asNow = kept === null ? "Exported as the edit is now: the timeline it was started with couldn't be read after the restart." : null;
  if (asNow !== null) diag.warn("export", `${job.project} (key ${job.key}): ${asNow}`);
  const asked = kept ?? current;
  const said = asNow === null ? note : note === undefined ? asNow : `${note} · ${asNow}`;
  // A share's export is its share's: the share job carries it on (and starts it again under this key).
  if (share === true) {
    const owner = jobs.get(app.store.home, jobs.keyOf("share", job.project));
    if (owner !== undefined && jobs.live(owner)) {
      // Its kept timeline goes with it (the share keeps its own), where it stayed in jobs/ for good.
      dropLeftSnapshot(app.store.home, job.project, job.args);
      throw new jobs.Gone("its share carries it on");
    }
    // From a build before shares were jobs: listed as a share now, at its export.
    void reviews
      // Its note as said, "Exported as the edit is now" among it when the timeline couldn't be read (it was lost here).
      .resumeShare(app, job.project, asked, options, { ...(replace === true ? { replace } : {}), ...(said === undefined ? {} : { note: said }), ...(watermark === undefined ? {} : { watermark }) })
      .catch((error: unknown) => diag.warn("review", `sharing ${job.project} after the restart (key ${job.key}): ${diag.messageOf(error)}`));
    return;
  }
  await app.exports.start(app.store, app.library, asked, options, output, { drive, ...(keepLocal === true ? { keepLocal } : {}), ...(said === undefined ? {} : { note: said }), ...(watermark === undefined ? {} : { watermark }), ...(language === undefined ? {} : { language }) });
}

/**
 * Starts again everything a restart cut short (jobs.ts), from the one table:
 * exports, archives, shares, fixes, agent turns, Ideas and Thumbnails runs,
 * uploads, smoothing, watches and map renders.
 */
/** How long resuming waits for the jobs' folders to answer before it goes on without them. */
const RESUME_FOLDERS_MS = 60_000;

async function resumeJobs(app: App): Promise<void> {
  // A job reads its files synchronously as it starts (an upload's original, an export's folder, its project's
  // footage): the places those are in that macOS may ask about answer first, off the event loop.
  try {
    const left = jobs.list(app.store.home).filter(jobs.live);
    const paths = left.flatMap((job) => {
      const footage = app.store.footageOf(job.project);
      return [...(Array.isArray(footage) ? footage : footage.media.map((media) => media.path)), ...absolutePaths(job.args)];
    });
    const roots = folderAccess.unanswered(paths);
    if (roots.length > 0) {
      diag.info("jobs", `resuming once ${roots.join(", ")} answer${roots.length === 1 ? "s" : ""} (macOS may be asking)`);
      // At most a minute (Nov 20: one hung network mount held every resume and wake of the run): a minute is long
      // enough for someone at the Mac to answer macOS's question; after it, the work goes on and what's there waits.
      if (!(await folderAccess.reachRootsWithin(roots, RESUME_FOLDERS_MS))) diag.warn("jobs", `${roots.join(", ")} didn't answer within ${RESUME_FOLDERS_MS / 1000} s (a drive gone, or macOS still asking): resuming the work anyway; what's there waits for it`);
    }
  } catch (error) {
    diag.warn("jobs", `looking at the jobs' folders before resuming them: ${diag.messageOf(error)}`);
  }
  const project = (id: string) => {
    const live = app.store.get(id);
    if (live === null) throw new jobs.Gone("the project is gone");
    return live.project;
  };
  // External drives asked first, so a job carried on knows which answer (one hung froze every start: drives.ts, #74).
  await drives.warm();
  // Awaited for the start's timings (each resumer has a minute at most to start: jobs.ts `started`).
  await jobs.resume(app.store.home, {
    case: (job) => {
      project(job.project);
      // Carried on from what the job kept (script.carryOn: the same way Retry, a remote resume and unstick do). Nothing left to do: crossed off.
      const did = seams.script.carryOn(app, job.project);
      if (did === "finished" || did === "nothing") throw new jobs.Gone("its import has nothing left to do");
    },
    export: (job) => resumeExport(app, job, project),
    archive: async (job) => {
      // The export finished before the restart: only its upload is done again.
      const { output, key, record } = job.args as { output: string; key: string; record: ExportRecord };
      // Crossed off once it's up (or its file gone), put off and tried again by itself when it isn't, as after its export (exports.ts archiveJob).
      await archiveJob(app.store.home, job.key, () => app.exports.sendUp?.(app.store.home, job.project, output, key, record) ?? archiveGoing(app.store.home, job.project, output, key, record));
    },
    drive: (job) => {
      const { path } = job.args as { path: string };
      if (!fs.existsSync(path)) throw new jobs.Gone(`${path} is gone`);
      seams.drive.start(app.store, app.library, project(job.project), path);
    },
    smooth: (job) => {
      const { clip } = job.args as { clip: string };
      if (!project(job.project).clips.some((one) => one.id === clip)) throw new jobs.Gone("the clip is gone");
      seams.broll.smoothInBackground(app, job.project, [clip]);
    },
    watch: (job) => {
      project(job.project);
      seams.watch.watchInBackground(app, job.project);
    },
    upload: (job) => {
      seams.cloudMedia.resumeUpload(app.store.home, job.args);
    },
    full: (job) => {
      // A review version's full-quality file for its Download button: the rest of its parts, from its export here or
      // fetched back from its cloud copy (gone only when it's neither: reviews.resumeFull).
      const { path } = job.args as { path: string };
      void reviews.resumeFull(app.store.home, job).catch(settleBehind(app.store.home, job.key, "review", `${job.project}: its full-quality file`, () => reviews.fullGone(app.store.home, path)));
    },
    share: (job) => reviews.resumeShareJob(app, job),
    // A clean sent to the farm (`edit clean --on/--anywhere`): its task followed again, its cleaned copies imported as it ends.
    clean: async (job) => (await import("./clean_farm.ts")).resume(app, job),
    fix: (job) => reviews.resumeFix(app, job),
    turn: (job) => {
      if (app.agents.resumeTurn === undefined) throw new jobs.Gone("no agent panel here");
      app.agents.resumeTurn(job);
    },
    // A Writer script's import, or its chosen footage's exact hearing (writer/exact_after.ts), that waited on the transcription plan's credit: tried again (it waits again if there's still none).
    script: async (job) => {
      const data = writerStore.dataDir(app.store.home);
      if (!writerStore.ids(data).includes(job.project)) throw new jobs.Gone("the script is gone");
      if (job.args.waiting_on === "exact") {
        jobs.end(app.store.home, job.key);
        exactAfter.soon(data, job.project);
        return;
      }
      if (writerImports.importing(job.project)) return;
      // Its row stays from start to "ready" (the import ends it, or waits in it again); one that can't even start waits too.
      void writerImports.resume(app, data, job.project, { kind: "retry" }).catch((error: unknown) => {
        diag.warn("writer", `trying ${job.project}'s import again: ${diag.messageOf(error)}`);
        if (writerImports.importing(job.project)) return;
        try {
          jobs.wait(app.store.home, job.key, error);
          // Its row failed (the same refusal four times): the script says it stopped, never "Importing" for ever (Nov 20).
          const after = jobs.get(app.store.home, job.key);
          if (after === undefined || after.state === "failed") {
            writerStore.update(writerStore.scriptDir(data, job.project), (script) => {
              if (script.status !== "processing") return;
              script.status = "error";
              script.error = diag.messageOf(error);
            }, true);
          }
        } catch (failed) {
          diag.warn("writer", `settling ${job.project}'s import: ${diag.messageOf(failed)}`);
        }
      });
    },
    // An edit's footage that isn't here: fetched again from where it came from.
    media: (job) => {
      project(job.project);
      void missingMediaTries.tryAgain(app, job.project).catch(settleBehind(app.store.home, job.key, "cloud", `${job.project}: trying its missing footage again`, () => app.store.get(job.project) === null));
    },
    // A script's recordings that didn't come in: every one tried now (its row woke at the soonest's time, or as the connection came back).
    missing: (job) => {
      const data = writerStore.dataDir(app.store.home);
      if (!writerStore.ids(data).includes(job.project)) throw new jobs.Gone("the script is gone");
      void writerMissing.tryAgain(job.project, true).catch(settleBehind(app.store.home, job.key, "writer", `${job.project}: trying its missing recordings again`, () => !writerStore.ids(data).includes(job.project)));
    },
    // Claude on a Writer script (a build, a revision, review fixes…): started again from what it was started with and kept.
    writer: async (job) => (await import("./writer/work.ts")).carryOn(app, job),
    idea: (job) => ideas.resumeRun(app, job),
    thumbnail: (job) => thumbnails.resumeRun(app, job),
    // Footage from a Drive link into an edit: downloaded on from what came down, then added.
    // From its last step (drive_import.resumeImport): what the cut import already put on the timeline isn't put there twice.
    footage: (job) => {
      project(job.project);
      resumeImport(app, job);
    },
    // Smooth playback renders are made again when wanted; listed only so a restart or an update waits for them.
    playback: () => {
      throw new jobs.Gone("made again when it's wanted");
    },
    map: (job) => {
      const { first } = job.args as { first: string };
      if (!seams.broll.resumeMap?.(app, job.project, first)) throw new jobs.Gone("its stand-in or job file is gone");
    },
  });
}

/**
 * Settles a row whose work a resumer left going in the background, once that work fails (Nov 20: a `void` promise
 * with no catch left its row "running" for the rest of the run, nothing trying it again): crossed off when what it
 * needs is gone, else it waits by what the failure is, unless its own work settled it first.
 */
function settleBehind(home: string, key: string, area: string, what: string, gone: () => boolean): (error: unknown) => void {
  return (error) => {
    diag.warn(area, `${what}: ${diag.messageOf(error)}`);
    try {
      if (error instanceof jobs.Gone || gone()) jobs.end(home, key);
      else if (jobs.get(home, key)?.state === "running") jobs.wait(home, key, error);
    } catch (failed) {
      diag.warn("jobs", `settling ${key}: ${diag.messageOf(failed)}`);
    }
  };
}

/** The absolute paths among a job's arguments (two levels down: `options.output` too). */
function absolutePaths(value: unknown, depth = 0): string[] {
  if (typeof value === "string") return value.startsWith("/") ? [value] : [];
  if (depth >= 2 || value === null || typeof value !== "object") return [];
  return Object.values(value as Record<string, unknown>).flatMap((one) => absolutePaths(one, depth + 1));
}
