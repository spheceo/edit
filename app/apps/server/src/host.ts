// Edit as this machine's one server, for the `edit` command (cli.ts, cli_client.ts) and host mode.
//
// - Host mode (`edit host on|off`, opt-in): Edit's server becomes a login service, a launchd LaunchAgent on a Mac
//   (`~/Library/LaunchAgents/com.spheceo.edit.server.plist`) or a `systemd --user` unit on Linux
//   (`~/.config/systemd/user/edit.service`, with lingering so it starts at boot without a login). It starts at login
//   and after a reboot, and comes back after a crash (launchd KeepAlive on an unsuccessful exit, systemd
//   Restart=on-failure); its stdout and stderr (a Bun panic, a native abort) go to `<home>/logs/service.log`, and the
//   next start's log says how the last run ended (last_run.ts). A deliberate stop (`edit stop`, Quit in the window)
//   exits 0, which neither restarts. The service runs `edit serve --service`, which waits for the port while another
//   Edit holds it (the window's own server, say) and takes over when it goes: one server, never two.
//   Edit.app's window (crates/edit-window) sees the plist and attaches to the service instead of starting a server;
//   closing the window leaves it serving (and Edit leaves the Dock with the window), Quit stops it.
// - Host mode off, `edit` starting a server (`startOnce`): owned by the system's service manager, not by whatever ran
//   `edit`. On a Mac a one-off launchd job (`<home>/launchd/`): however detached, a process a terminal starts stays in
//   that terminal app's coalition, and Force Quit of the terminal from the Dock ends the whole coalition (Nov 30,
//   Ghostty force-quit took down a server `edit projects` had started), and an agent's session ending ended one it
//   started (Dec 1, #25). On Linux a transient `systemd-run --user` unit, as a process an agent's shell starts ends
//   with its turn however it's detached. Either is given the caller's `EDIT_*` settings (and its display) from a
//   private file, and adopts the login shell's PATH and keys as host mode does. No service manager: a detached child.
// - `edit` on PATH from just installing (`keepOnPath`): a release links itself into Homebrew's bin when that's there
//   and writable (on every Mac shell's PATH, no admin prompt), else into ~/.local/bin, adding one guarded PATH line to
//   the login shell's rc file when that folder isn't on it yet. Done as Edit starts and by `edit launcher`.
// - The CLI's routes (`/api/host/*`): status, stop, open in the window, projects with short ids, jobs, the cache and its clean.
// - With no window and no work for a while, what can be let go is: headroom.ts's memory guard (memory.ts `letGo`).
// - The window's switch (`POST /api/host/mode`, Dec 9: "choose on the desktop app whether you want Edit to run in the
//   background"): on is `edit host on`, run as its own process so launchctl and systemctl never hold this server's
//   thread. Off, from a server the service runs (the window attached to it), leaves this server serving the open
//   window: the service's file goes now (nothing starts it at the next login), and the server stops itself once its
//   window has closed and nothing runs (`leaveWithWindow`), exiting cleanly so launchd and systemd leave it stopped.

import * as fs from "node:fs";
import * as os from "node:os";

import * as accounts from "./accounts.ts";
import type { App } from "./app.ts";
import * as busy from "./busy.ts";
import * as diag from "./diag.ts";
import * as effects from "./effects.ts";
import * as events from "./events.ts";
import * as gpuCard from "./gpu.ts";
import * as firstPrompt from "./first_prompt.ts";
import { footageWhere } from "./footage_map.ts";
import { bad, json } from "./http/errors.ts";
import { readJson, type Router } from "./http/router.ts";
import * as jobs from "./jobs.ts";
import { byArea } from "./ledger.ts";
import * as memory from "./memory.ts";
import { memoryRecord } from "./memory_record.ts";
import { join, parent } from "./paths.ts";
import * as progress from "./progress.ts";
import * as scheduler from "./scheduler.ts";
import { turnsRunning } from "./agent_slots.ts";
import { tasksHere } from "./farm/here.ts";
import { shortId } from "./short_id.ts";
import { diskHooks as storageDisk, keepFreeBytes, ledger } from "./storage.ts";
import { appBundle, compiled } from "./update.ts";
import { BUILD } from "./version.ts";
import { closeWindow } from "./window.ts";
import * as windowFocus from "./window_focus.ts";

export const DEFAULT_PORT = 7700;

/** The bundle id launchd shows the service under in Login Items (Edit.app's own). */
const BUNDLE_ID = "com.spheceo.edit";

/** Commands host mode runs (launchctl, systemctl, loginctl): tests stand in for them. */
export const hostHooks = {
  run(command: string[]): { code: number; out: string } {
    try {
      const done = Bun.spawnSync(command, { stdin: "ignore", stdout: "pipe", stderr: "pipe", timeout: 30_000 });
      return { code: done.exitCode ?? 1, out: `${done.stdout.toString()}${done.stderr.toString()}`.trim() };
    } catch (error) {
      return { code: 127, out: diag.messageOf(error) };
    }
  },
  userHome: () => os.homedir(),
  uid: () => process.getuid?.() ?? 0,
  platform: () => process.platform,
};

/** The tunnel's word for `edit status` (tunnel.ts sets it as it starts: imported here, it'd bring the server into the CLI). */
export const reach: { status: (() => { state: string; hostname: string | null; why: string | null }) | null } = { status: null };

/** When host mode was turned off from the window while the service runs this server: stop once the window has gone. */
let leaving: ReturnType<typeof setInterval> | null = null;

/**
 * Host mode turned off from the window of a server the service runs (`POST /api/host/mode`): the service's file goes
 * now, so nothing starts Edit at the next login; this server carries on for the open window and stops itself (exit 0,
 * which neither launchd nor systemd restarts) once the window has been gone a minute with nothing running.
 */
function leaveWithWindow(app: App, home: string): void {
  const one = service(home);
  if (one === null) return;
  fs.rmSync(one.file, { force: true });
  if (one.kind === "systemd") void Bun.spawn(["systemctl", "--user", "disable", `${one.name}.service`], { stdin: "ignore", stdout: "ignore", stderr: "ignore" }).exited;
  if (leaving !== null) return;
  let goneSince: number | null = null;
  leaving = setInterval(() => {
    if (hostOn(home)) {
      // Turned on again meanwhile: stays.
      clearInterval(leaving!);
      leaving = null;
      return;
    }
    const idle = !windowFocus.attached() && busy.runningNow(app).length === 0;
    goneSince = idle ? (goneSince ?? Date.now()) : null;
    if (goneSince !== null && Date.now() - goneSince >= 60_000) {
      diag.info("host", "host mode is off and the window has closed: stopping");
      (control.quit ?? ((code: number) => process.exit(code)))(0, "host mode turned off, window closed");
    }
  }, 10_000);
  leaving.unref?.();
}

/** `edit host on|off` run as a process of its own (its launchctl and systemctl calls are synchronous). */
async function runHostCommand(home: string, port: number, what: "on" | "off"): Promise<void> {
  const program = [fs.realpathSync(process.execPath), ...(compiled() ? [] : [Bun.main])];
  const child = Bun.spawn([...program, "host", what, "--home", home, "--port", String(port)], { stdin: "ignore", stdout: "pipe", stderr: "pipe", env: process.env });
  const [out, err, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
  if (code !== 0) throw new Error((err.trim() || out.trim() || `edit host ${what} failed (${code})`).split("\n").slice(-1)[0]!);
}

/** Edit's data folder unless one is given: `~/.edit`. */
export function defaultHome(): string {
  return join(hostHooks.userHome(), ".edit");
}

/** The login service for the Edit on `home`: the default home's is plain, another home's (a test's) is its own. */
export interface Service {
  kind: "launchd" | "systemd";
  /** launchd's label, or systemd's unit name without `.service`. */
  name: string;
  file: string;
}

export function service(home: string): Service | null {
  const own = home === defaultHome() ? "" : `-${shortId(home)}`;
  const platform = hostHooks.platform();
  if (platform === "darwin") {
    const name = `${BUNDLE_ID}.server${own}`;
    return { kind: "launchd", name, file: join(hostHooks.userHome(), "Library", "LaunchAgents", `${name}.plist`) };
  }
  if (platform === "linux") {
    const name = `edit${own}`;
    const config = process.env.XDG_CONFIG_HOME;
    return { kind: "systemd", name, file: join(config !== undefined && config !== "" ? config : join(hostHooks.userHome(), ".config"), "systemd", "user", `${name}.service`) };
  }
  return null;
}

/**
 * Whether host mode is on for `home`: its service file there and, on Linux, enabled (`systemctl enable`'s link in
 * `default.target.wants`). Dec 5, #99: a disabled `edit.service` left from testing on mandalorian read as host mode
 * on, so `edit start` started that stale unit and `edit status` said "Host mode on" of an `edit serve`. A unit file
 * that isn't enabled is `staleUnit`'s: `edit host on` writes over it, `edit host off` removes it, nothing starts it.
 */
export function hostOn(home: string): boolean {
  const one = service(home);
  if (one === null || !fs.existsSync(one.file)) return false;
  return one.kind !== "systemd" || enabled(one);
}

/** systemd's link enabling `one` (WantedBy=default.target), there or dangling. */
function enabled(one: Service): boolean {
  try {
    fs.lstatSync(join(parent(one.file)!, "default.target.wants", `${one.name}.service`));
    return true;
  } catch {
    return false;
  }
}

/** A unit file of host mode's name that isn't enabled, so not host mode (#99): its path, or null. */
export function staleUnit(home: string): string | null {
  const one = service(home);
  return one !== null && one.kind === "systemd" && fs.existsSync(one.file) && !enabled(one) ? one.file : null;
}

/** How the server running now was started, for `edit status` (#99): it said "Host mode on" of an `edit serve`. */
export interface Started {
  /** service: host mode's login service; start: `edit start` (or a command that started one); app: inside `edit app`; serve: `edit serve` in a terminal; unit: `edit serve` under a service manager's unit of someone else's. */
  how: "service" | "start" | "app" | "serve" | "unit";
  /** The unit or launchd job it runs as, when there is one. */
  unit: string | null;
}

/** The systemd unit a process runs in, from its `/proc/<pid>/cgroup` text (none in a terminal's scope). */
export function unitOf(cgroup: string): string | null {
  const segments = cgroup.trim().split("\n").at(-1)?.split("/") ?? [];
  const last = segments.at(-1) ?? "";
  return last.endsWith(".service") && !/^user@\d+\.service$/u.test(last) ? last : null;
}

/** How the server in this process was started (`Started`): from its arguments, and the unit or launchd job it runs as. */
export function startedBy(home: string, argv: readonly string[] = process.argv, env: Record<string, string | undefined> = process.env, cgroup: () => string = () => fs.readFileSync("/proc/self/cgroup", "utf8")): Started {
  const platform = hostHooks.platform();
  let unit: string | null = null;
  if (platform === "linux") {
    try {
      unit = unitOf(cgroup());
    } catch {
      unit = null;
    }
  } else if (platform === "darwin") {
    // launchd's label for a job it started; a terminal app's own ("application.…") or none ("0") isn't one.
    const label = env.XPC_SERVICE_NAME;
    unit = label !== undefined && label !== "" && label !== "0" && !label.startsWith("application.") ? label : null;
  }
  const args = argv.slice(2);
  if (args.includes("--service")) return { how: "service", unit: unit ?? service(home)?.name ?? null };
  const once = onceName(home);
  if (once !== null && (unit === once || unit === `${once}.service`)) return { how: "start", unit };
  if (args[0] === "app") return { how: "app", unit };
  return unit !== null ? { how: "unit", unit } : { how: "serve", unit: null };
}

/** `Started` in words: "started by edit start (edit-once.service)". */
export function startedWords(started: Started): string {
  const unit = started.unit === null ? "" : ` (${started.unit})`;
  switch (started.how) {
    case "service":
      return `serving as its login service${unit}`;
    case "start":
      return `started by edit start${unit}`;
    case "app":
      return "inside Edit's window (edit app)";
    case "serve":
      return "edit serve in a terminal";
    case "unit":
      return `edit serve under ${started.unit}, not host mode's service`;
  }
}

/** The program and arguments the service runs: this `edit` (a dev run: Bun and its script), serving `home` on `port`. */
export function serviceArgs(home: string, port: number): string[] {
  const program = [fs.realpathSync(process.execPath), ...(compiled() ? [] : [Bun.main])];
  return [...program, "serve", "--service", ...(home === defaultHome() ? [] : ["--home", home]), ...(port === DEFAULT_PORT ? [] : ["--port", String(port)])];
}

const xml = (text: string) => text.replace(/&/gu, "&amp;").replace(/</gu, "&lt;").replace(/>/gu, "&gt;");

/**
 * The LaunchAgent: at login, again after a crash (not after a clean stop), as an app is (no background throttling).
 * `once`: started when loaded and never again (`startOnce`).
 */
export function plistText(name: string, args: string[], log: string, bundled: boolean, once = false, env: Record<string, string> = {}): string {
  const strings = (values: string[]) => values.map((value) => `\t\t<string>${xml(value)}</string>`).join("\n");
  const vars = Object.entries({ ...env, EDIT_ADOPT_SHELL_ENV: "1" })
    .map(([key, value]) => `\t\t<key>${xml(key)}</key>\n\t\t<string>${xml(value)}</string>`)
    .join("\n");
  return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
\t<key>Label</key>
\t<string>${xml(name)}</string>
\t<key>ProgramArguments</key>
\t<array>
${strings(args)}
\t</array>
\t<key>EnvironmentVariables</key>
\t<dict>
${vars}
\t</dict>
\t<key>RunAtLoad</key>
\t<true/>
${once ? "" : "\t<key>KeepAlive</key>\n\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n\t<key>ThrottleInterval</key>\n\t<integer>10</integer>\n"}\t<key>ProcessType</key>
\t<string>Interactive</string>
\t<key>StandardOutPath</key>
\t<string>${xml(log)}</string>
\t<key>StandardErrorPath</key>
\t<string>${xml(log)}</string>
${bundled ? `\t<key>AssociatedBundleIdentifiers</key>\n\t<string>${BUNDLE_ID}</string>\n` : ""}</dict>
</plist>
`;
}

/** The systemd user unit: started with the user's manager (at boot, with lingering), again after a crash. */
export function unitText(args: string[], log: string): string {
  const quoted = args.map((arg) => (/[\s"'\\$%]/u.test(arg) ? `"${arg.replace(/(["\\])/gu, "\\$1").replace(/%/gu, "%%")}"` : arg)).join(" ");
  return `[Unit]
Description=Edit's server
After=network-online.target

[Service]
ExecStart=${quoted}
Environment=EDIT_ADOPT_SHELL_ENV=1
Restart=on-failure
RestartSec=5
# A stop asked for (SIGINT, SIGTERM: Edit quits with 130, 143) isn't a failure to restart after.
SuccessExitStatus=130 143
TimeoutStopSec=20
StandardOutput=append:${log}
StandardError=append:${log}

[Install]
WantedBy=default.target
`;
}

function must(command: string[]): string {
  const done = hostHooks.run(command);
  if (done.code !== 0) throw new Error(`${command.join(" ")}: ${done.out || `exit ${done.code}`}`);
  return done.out;
}

/** Turns host mode on: the service written and loaded (it starts now, or once the Edit serving now has gone). Answers a note to show, or null. */
export function enableHost(home: string, port: number): string | null {
  const one = service(home);
  if (one === null) throw new Error("host mode is for a Mac or Linux");
  const log = join(home, "logs", "service.log");
  fs.mkdirSync(join(home, "logs"), { recursive: true, mode: 0o700 });
  fs.mkdirSync(parent(one.file)!, { recursive: true });
  const args = serviceArgs(home, port);
  if (one.kind === "launchd") {
    let bundled = false;
    try {
      bundled = appBundle(fs.realpathSync(process.execPath)) !== null;
    } catch {
      bundled = false;
    }
    fs.writeFileSync(one.file, plistText(one.name, args, log, bundled));
    const domain = `gui/${hostHooks.uid()}`;
    // Loaded already (host mode turned on again, a new program path): loaded afresh.
    hostHooks.run(["launchctl", "bootout", `${domain}/${one.name}`]);
    must(["launchctl", "bootstrap", domain, one.file]);
    return null;
  }
  fs.writeFileSync(one.file, unitText(args, log));
  must(["systemctl", "--user", "daemon-reload"]);
  must(["systemctl", "--user", "enable", "--now", `${one.name}.service`]);
  // Started at boot without anyone logging in (a farm machine): lingering. Allowed for oneself on most systems.
  const user = os.userInfo().username;
  const linger = hostHooks.run(["loginctl", "enable-linger", user]);
  return linger.code === 0 ? null : `Edit starts when ${user} logs in; to start it at boot too: sudo loginctl enable-linger ${user}`;
}

/** Turns host mode off: the service unloaded (which stops it) and removed. */
export function disableHost(home: string): void {
  const one = service(home);
  if (one === null) return;
  if (one.kind === "launchd") {
    hostHooks.run(["launchctl", "bootout", `gui/${hostHooks.uid()}/${one.name}`]);
    fs.rmSync(one.file, { force: true });
    return;
  }
  hostHooks.run(["systemctl", "--user", "disable", "--now", `${one.name}.service`]);
  fs.rmSync(one.file, { force: true });
  hostHooks.run(["systemctl", "--user", "daemon-reload"]);
}

/**
 * Starts the login service now (host mode on, nothing serving). False when it couldn't be asked to. A service `edit
 * stop` booted out (it was too busy to stop when asked) is loaded again, which starts it.
 */
export function startService(home: string): boolean {
  const one = service(home);
  // Only host mode's own: a stale unit of its name is never started (#99).
  if (one === null || !hostOn(home)) return false;
  if (one.kind === "launchd") {
    const domain = `gui/${hostHooks.uid()}`;
    return hostHooks.run(["launchctl", "kickstart", `${domain}/${one.name}`]).code === 0 || hostHooks.run(["launchctl", "bootstrap", domain, one.file]).code === 0;
  }
  return hostHooks.run(["systemctl", "--user", "start", `${one.name}.service`]).code === 0;
}

/**
 * Finds the launchd job label owning `pid` on macOS from `launchctl list` (catches both Edit's own host-mode plist
 * and any custom LaunchAgent such as `com.spheceo.edit.prod`, #49). Null when `pid` isn't a launchd job.
 */
export function launchdLabelOf(pid: number): string | null {
  if (hostHooks.platform() !== "darwin") return null;
  const listed = hostHooks.run(["launchctl", "list"]);
  if (listed.code !== 0) return null;
  for (const line of listed.out.split("\n")) {
    const match = /^\s*(\d+)\s+\S+\s+(\S+)\s*$/u.exec(line);
    if (match !== null && Number(match[1]) === pid) return match[2]!;
  }
  return null;
}

/**
 * Restarts a hosted Edit service in place (`edit update --restart`, #49): on macOS kickstarts the launchd job owning
 * `pid` (or the host-mode plist's job), on Linux restarts the systemd user unit. False when Edit isn't hosted by a
 * service manager (the caller stops and starts it instead).
 */
export function restartService(home: string, pid?: number | null): boolean {
  const platform = hostHooks.platform();
  if (platform === "darwin") {
    const domain = `gui/${hostHooks.uid()}`;
    const owned = pid != null && pid > 0 ? launchdLabelOf(pid) : null;
    if (owned !== null && hostHooks.run(["launchctl", "kickstart", "-k", `${domain}/${owned}`]).code === 0) return true;
    const one = service(home);
    if (one !== null && fs.existsSync(one.file)) {
      return hostHooks.run(["launchctl", "kickstart", "-k", `${domain}/${one.name}`]).code === 0 || hostHooks.run(["launchctl", "bootstrap", domain, one.file]).code === 0;
    }
    return false;
  }
  if (platform === "linux") {
    const one = service(home);
    if (one !== null && hostOn(home)) {
      return hostHooks.run(["systemctl", "--user", "restart", `${one.name}.service`]).code === 0;
    }
  }
  return false;
}

/**
 * Stops the login service's server through its manager, for a server too busy to be asked (`edit stop`): a signal
 * would read as a crash, which launchd's KeepAlive starts again. launchd's is booted out (loaded again at the next
 * login, or by `startService`); systemd's stopped. False when host mode is off or the manager refused.
 */
export function stopService(home: string): boolean {
  const one = service(home);
  if (one === null || !fs.existsSync(one.file)) return false;
  if (one.kind === "launchd") return hostHooks.run(["launchctl", "bootout", `gui/${hostHooks.uid()}/${one.name}`]).code === 0;
  return hostHooks.run(["systemctl", "--user", "stop", `${one.name}.service`]).code === 0;
}

/** What a server `edit` starts is given of the caller's environment: its `EDIT_*` settings, and its display on Linux. */
export function passedEnv(env: Record<string, string | undefined> = process.env): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [key, value] of Object.entries(env)) {
    if (value === undefined || value === "" || value.includes("\n") || key === "EDIT_ADOPT_SHELL_ENV") continue;
    if (key.startsWith("EDIT_") || ["DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY"].includes(key)) out[key] = value;
  }
  return out;
}

/** `env` as a systemd EnvironmentFile: each value double-quoted, with what's special inside quotes escaped. */
export function envFileText(env: Record<string, string>): string {
  return Object.entries(env)
    .map(([key, value]) => `${key}="${value.replace(/([\\"`$])/gu, "\\$1")}"\n`)
    .join("");
}

/** The transient unit or job `startOnce` starts the server of `home` as, or null where there's no service manager. */
export function onceName(home: string): string | null {
  const one = service(home);
  if (one === null) return null;
  return one.kind === "launchd" ? `${one.name}.once` : `${one.name}-once`;
}

/**
 * Starts `edit serve` as a job of the service manager's own, once (see the top of this file for why): a launchd job
 * on a Mac (it stays loaded after the server ends, so a start boots the last one out first), a transient systemd
 * user unit on Linux (collected once it ends). False when there's no manager to ask or it refused.
 */
export function startOnce(home: string, port: number, log: string, env: Record<string, string> = passedEnv()): boolean {
  const one = service(home);
  const name = onceName(home);
  if (one === null || name === null) return false;
  const program = [fs.realpathSync(process.execPath), ...(compiled() ? [] : [Bun.main])];
  const args = [...program, "serve", ...(home === defaultHome() ? [] : ["--home", home]), ...(port === DEFAULT_PORT ? [] : ["--port", String(port)])];
  const dir = join(home, one.kind === "launchd" ? "launchd" : "systemd");
  const file = join(dir, one.kind === "launchd" ? `${name}.plist` : `${name}.env`);
  try {
    // Private: the settings may carry a relay token.
    fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
    fs.writeFileSync(file, one.kind === "launchd" ? plistText(name, args, log, false, true, env) : envFileText({ ...env, EDIT_ADOPT_SHELL_ENV: "1" }), { mode: 0o600 });
    fs.chmodSync(file, 0o600);
  } catch {
    return false;
  }
  if (one.kind === "launchd") {
    const domain = `gui/${hostHooks.uid()}`;
    hostHooks.run(["launchctl", "bootout", `${domain}/${name}`]);
    return hostHooks.run(["launchctl", "bootstrap", domain, file]).code === 0;
  }
  // A unit of the same name that failed stays listed until reset; nothing serves (the caller checked), so none runs.
  hostHooks.run(["systemctl", "--user", "reset-failed", `${name}.service`]);
  const unit = [
    "systemd-run", "--user", "--quiet", "--collect", "--same-dir", `--unit=${name}`,
    `--property=EnvironmentFile=${file}`,
    `--property=StandardOutput=append:${log}`, `--property=StandardError=append:${log}`,
    // Edit stops its own children as it quits; anything left after 20 s goes with it.
    "--property=KillMode=mixed", "--property=TimeoutStopSec=20", "--property=SuccessExitStatus=130 143",
    ...args,
  ];
  return hostHooks.run(unit).code === 0;
}

/** Unloads the one-off job a server `edit` started ran as, once that server has stopped (a Mac's stays loaded). */
export function endOnce(home: string): void {
  const one = service(home);
  const name = onceName(home);
  if (one === null || name === null) return;
  if (one.kind === "launchd") hostHooks.run(["launchctl", "bootout", `gui/${hostHooks.uid()}/${name}`]);
  else hostHooks.run(["systemctl", "--user", "stop", `${name}.service`]);
}

// ── `edit` on PATH ──

/** Where an `edit` that's an Edit's own may be replaced: one Edit.app's, or a link to one gone. */
function ours(at: string, program: string): boolean {
  let stat: fs.Stats;
  try {
    stat = fs.lstatSync(at);
  } catch {
    return true;
  }
  if (!stat.isSymbolicLink()) return false;
  const target = fs.readlinkSync(at);
  if (target === program || /\/Contents\/Resources\/edit$/u.test(target)) return true;
  // A link to nothing any more (an Edit moved or deleted).
  return !fs.existsSync(at);
}

/** `<dir>/edit` made a link to `program`: "linked", "there" already, or null when it can't be (not ours, or no room). */
function linkInto(dir: string, program: string): "linked" | "there" | null {
  const at = join(dir, "edit");
  if (!ours(at, program)) return null;
  try {
    if (fs.realpathSync(at) === program) return "there";
  } catch {
    // Not there, or dangling.
  }
  const temp = join(dir, `.edit.${process.pid}.link`);
  try {
    fs.rmSync(temp, { force: true });
    fs.symlinkSync(program, temp);
    fs.renameSync(temp, at);
    return "linked";
  } catch {
    fs.rmSync(temp, { force: true });
    return null;
  }
}

function writable(dir: string): boolean {
  try {
    fs.accessSync(dir, fs.constants.W_OK);
    return fs.statSync(dir).isDirectory();
  } catch {
    return false;
  }
}

const MARK = "# Edit's command (edit) on PATH";

/** The interactive shell's rc file for `shell` and the guarded line putting `dir` on PATH there. */
export function pathLine(shell: string, dir: string, userHome: string, platform: string): { file: string; line: string } {
  const shown = dir.startsWith(`${userHome}/`) ? `$HOME/${dir.slice(userHome.length + 1)}` : dir;
  const name = shell.split("/").pop() ?? "";
  // First on PATH, not only on it: a folder already on PATH after /usr/bin left Arch's /usr/bin/edit (vi's ex) winning (#140).
  if (name === "fish") return { file: join(userHome, ".config", "fish", "conf.d", "edit.fish"), line: `${MARK}\nfish_add_path -gm "${shown}"\n` };
  const file = name === "zsh" ? join(userHome, ".zshrc") : name === "bash" ? join(userHome, platform === "darwin" ? ".bash_profile" : ".bashrc") : join(userHome, ".profile");
  return { file, line: `${MARK}\ncase "$PATH:" in "${shown}:"*) ;; *) export PATH="${shown}:$PATH" ;; esac\n` };
}

/**
 * Makes `edit` a command in this user's shells, quietly (a release, as it starts, and `edit launcher`). Answers what
 * it did, for the log, or null when it was already so. `env.PATH` is the login shell's (window.ts `adoptShellEnv`).
 */
export function keepOnPath(program = fs.realpathSync(process.execPath), env: Record<string, string | undefined> = process.env, shell = process.env.SHELL ?? (os.userInfo().shell || "/bin/zsh")): string | null {
  const userHome = hostHooks.userHome();
  const platform = hostHooks.platform();
  const onPath = (env.PATH ?? "").split(":").filter((dir) => dir !== "");
  // Homebrew's bin is on every Mac shell that has Homebrew, and its own user's to write: no admin prompt.
  const brew = platform === "darwin" ? ["/opt/homebrew/bin", "/usr/local/bin"].filter((dir) => fs.existsSync(dir)) : [];
  const firstEdit = () => {
    for (const dir of onPath) {
      const at = join(dir, "edit");
      try {
        if (fs.existsSync(at)) return { at, real: fs.realpathSync(at) };
      } catch {
        // A link to nothing: the shell tries the next folder too.
      }
    }
    return null;
  };
  for (const dir of brew) if (writable(dir) && linkInto(dir, program) !== null) return `linked ${join(dir, "edit")}`;
  const local = join(userHome, ".local", "bin");
  const done: string[] = [];
  if (parent(program) !== local) {
    fs.mkdirSync(local, { recursive: true });
    const linked = linkInto(local, program);
    if (linked === null) return null;
    if (linked === "linked") done.push(`linked ${join(local, "edit")}`);
  }
  // Arch and Omarchy carry vi's `ex` as /usr/bin/edit. When that (or anything else) wins, being on PATH
  // already isn't enough: the rc line must put ~/.local/bin first, and the person is told what still wins here (#140).
  const winner = firstEdit();
  const shadowed = winner !== null && winner.real !== program;
  if (!onPath.includes(local) || shadowed) {
    const { file, line } = pathLine(shell, local, userHome, platform);
    let text = "";
    try {
      text = fs.readFileSync(file, "utf8");
    } catch {
      text = "";
    }
    if (!text.includes(MARK)) {
      fs.mkdirSync(parent(file)!, { recursive: true });
      fs.appendFileSync(file, `${text === "" || text.endsWith("\n") ? "" : "\n"}${line}`);
      done.push(`put ${local} on PATH in ${file}`);
    } else {
      // An older Edit's line (one that only added the folder when it was missing) is replaced by today's.
      const at = text.indexOf(MARK);
      const end = text.indexOf("\n", text.indexOf("\n", at) + 1);
      const block = text.slice(at, end === -1 ? text.length : end + 1);
      if (block.replace(/\n?$/, "\n") !== line) {
        fs.writeFileSync(file, `${text.slice(0, at)}${line}${end === -1 ? "" : text.slice(end + 1)}`);
        done.push(`put ${local} first on PATH in ${file}`);
      }
    }
    if (shadowed) done.push(`${winner!.at} still runs instead in this terminal; new shells put ${local} first, or run: export PATH="${local}:$PATH"`);
  } else if (winner !== null && winner.real === program) {
    return done.length === 0 ? null : done.join("; ");
  }
  return done.length === 0 ? null : done.join("; ");
}

// ── The server's side ──

/** How the server quits (serve.ts sets it): `edit stop` and Quit in a host-mode window end here. */
export const control: { quit: ((code: number, why: string) => void) | null } = { quit: null };

/** A project row for the CLI: local and cloud merged. */
export interface HostProject {
  id: string;
  short: string;
  name: string;
  channel: string | null;
  cloud: boolean;
  here: boolean;
  locked_by: string | null;
  modified_ms: number | null;
  /** The computer its last change in the cloud was made on, as teammates see it, or "here" (null: only on this computer, or not said). */
  edited_on?: string | null;
  /** The script link it was made from (a Doc, Trello card or Writer script), when it's on this computer. */
  script_source?: string | null;
  machines?: { machine: string; bytes: number; complete: boolean; lastSeen: number }[];
}


// Project lists are read snapshots too (#175): several CLI reads together share one cloud scan instead of queueing
// identical work on the server's one thread.
const PROJECTS_SNAPSHOT_MS = 2_000;
type Snapshot = { at: number; seen: string; rows: HostProject[]; reading: Promise<HostProject[]> | null };
const projectsCache = new WeakMap<App, { local: Snapshot; machines: Snapshot }>();

/** `projects` behind a two-second snapshot per app and shape (`machines` or not). */
export async function projectsSnapshot(app: App, machines: boolean): Promise<HostProject[]> {
  const now = Date.now();
  let kept = projectsCache.get(app);
  if (kept === undefined) {
    kept = { local: { at: 0, seen: "", rows: [], reading: null }, machines: { at: 0, seen: "", rows: [], reading: null } };
    projectsCache.set(app, kept);
  }
  const one = machines ? kept.machines : kept.local;
  // This Mac's own projects as they are now: one made, renamed or deleted here is never answered from before it
  // (`edit new` then a command on its short id at once).
  const seen = app.store.visible().map((project) => `${project.id}\u0000${project.name}`).join("\u0001");
  if (one.reading !== null) return one.reading;
  if (now - one.at < PROJECTS_SNAPSHOT_MS && seen === one.seen) return one.rows;
  one.reading = projects(app, machines);
  try {
    one.rows = await one.reading;
    one.at = Date.now();
    one.seen = seen;
    return one.rows;
  } finally {
    one.reading = null;
  }
}

export async function projects(app: App, machines: boolean): Promise<HostProject[]> {
  const rows = new Map<string, HostProject>();
  for (const one of app.store.visible()) {
    rows.set(one.id, { id: one.id, short: shortId(one.id), name: one.name, channel: one.channel ?? null, cloud: false, here: true, locked_by: null, modified_ms: one.modified_ms, script_source: one.script_source ?? null });
  }
  try {
    // Loaded as asked: the command (cli.ts) loads this module too, and needs none of the cloud.
    const cloud = (await (await import("./cloud_projects.ts")).list(app)) as { projects?: { id: string; name?: unknown; holder?: string | null; summary?: { channel?: unknown } | null; updated_ms?: unknown; updated_by?: unknown; updated_here?: unknown }[] };
    for (const item of cloud.projects ?? []) {
      if (item.id === "") continue;
      const local = rows.get(item.id);
      const channel = typeof item.summary?.channel === "string" ? item.summary.channel : null;
      const updated = typeof item.updated_ms === "number" ? item.updated_ms : null;
      rows.set(item.id, {
        id: item.id,
        short: shortId(item.id),
        name: local?.name ?? (typeof item.name === "string" ? item.name : item.id),
        channel: local?.channel ?? channel,
        cloud: true,
        here: local !== undefined,
        locked_by: item.holder ?? null,
        modified_ms: Math.max(local?.modified_ms ?? 0, updated ?? 0) || null,
        // Which computer edited it last (#43: kenobi's edit project said nothing of the one that edited it for a week).
        edited_on: item.updated_here === true ? "here" : typeof item.updated_by === "string" && item.updated_by !== "" ? item.updated_by : null,
        ...(local?.script_source ? { script_source: local.script_source } : {}),
      });
    }
  } catch (error) {
    diag.warn("host", `listing the cloud's projects: ${diag.messageOf(error)}`);
  }
  const out = [...rows.values()].sort((a, b) => (b.modified_ms ?? 0) - (a.modified_ms ?? 0));
  if (machines) await Promise.all(out.map(async (row) => (row.machines = await footageWhere(row.id, app.store.home).catch(() => []))));
  return out;
}

let startedHere: Started | null = null;

/** What `edit status` shows of the server. */
export function status(app: App): Record<string, unknown> {
  const account = accounts.status() as { signed_in?: boolean; restoring?: boolean; person?: { email?: string; name?: string } | null; admin?: boolean; problem?: string | null; renewal?: { words: string } | null };
  let running: string[] = [];
  try {
    running = busy.runningNow(app);
  } catch {
    running = [];
  }
  // The memory record (memory_record.ts).
  const record = memoryRecord();
  let bundle: string | null = null;
  try {
    bundle = appBundle(fs.realpathSync(process.execPath));
  } catch {
    bundle = null;
  }
  return {
    pid: process.pid,
    build: BUILD,
    port: app.port,
    home: app.store.home,
    machine: app.machine,
    up_ms: Math.round(diag.uptime()),
    host: hostOn(app.store.home),
    // Reachable from afar through this computer's tunnel (tunnel.ts), and as what.
    tunnel: reach.status?.() ?? null,
    // Started by the login service (`edit serve --service`), not a window or a terminal.
    service: process.argv.includes("--service"),
    // How, in full (#99), worked out once: it doesn't change while this server runs.
    started: (startedHere ??= startedBy(app.store.home)),
    stale_unit: staleUnit(app.store.home),
    window: windowFocus.attached(),
    bundle,
    signed_in: account.signed_in === true,
    sign_in_restoring: account.restoring === true,
    person: account.person?.email ?? null,
    admin: account.admin === true,
    sign_in_problem: account.problem ?? null,
    // Signed in, but renewing it keeps failing: said beside "Signed in as …" (accounts.ts `renewalTrouble`, #86).
    sign_in_renewal: account.renewal?.words ?? null,
    running,
    jobs: jobs.list(app.store.home).filter(jobs.live).length,
    // Heavy work competing for this machine (cleans, renders, exports, agent turns), beside the system's load (#123).
    heavy: (() => {
      const heavy = scheduler.heavySnapshot(app.store.home, turnsRunning(app));
      const name = (project: string) => app.store.get(project)?.project.name ?? project;
      return {
        ...heavy,
        entries: heavy.entries.map((one) => (one.kind === "agent" ? { ...one, label: `agent turn on ${name(one.project)}` } : one.kind === "export" ? { ...one, label: one.label.replace(`export of ${one.project}`, `export of ${name(one.project)}`) } : one)),
        memoryWaits: heavy.memoryWaits.map(name),
        load: os.loadavg()[0] ?? 0,
        cores: os.cpus().length,
      };
    })(),
    memory: record,
    rss: memory.usageNow().rss,
    // "GPU not responding since 14:41 — restart the computer", or null (gpu.ts).
    gpu: gpuCard.downWords(),
    cache: cacheNow(app),
    // Media a clean swapped for a new copy in the last minutes (#110), old → new: ids read before are out of date.
    replaced: events
      .recent(Date.now() - 15 * 60_000)
      .filter((event) => event.kind === "clean" && Array.isArray(event.data?.replaced) && event.data.replaced.length > 0)
      .map((event) => `${event.project?.name ?? "?"}: ${event.text} (${events.clock(event.at)})`),
  };
}

/**
 * What Edit holds on this computer (the ledger, kept up between the cleaner's passes) and the room on its disk, for
 * `edit status` (Dec 5, #95: a Linux Edit's cache grew to 200 GB in a day and a half, free space 447 → 186 GB, and
 * nothing said so). Null until the ledger is first counted, a minute after the start.
 */
function cacheNow(app: App): { bytes: number; free: number; keep_free: number; areas: { area: string; bytes: number }[] } | null {
  const cache = app.store.cacheDir();
  if (!ledger.covers(cache)) return null;
  const areas = byArea(ledger.all(), cache, app.store.home);
  return { bytes: areas.reduce((sum, one) => sum + one.bytes, 0), free: storageDisk.free(cache), keep_free: keepFreeBytes(cache), areas: areas.slice(0, 3) };
}

/** A running row's progress and time left, where they're measured (an export's, a full-quality upload's): `edit jobs`. */
function timeLeft(app: App, job: jobs.Job): jobs.Job & { progress?: number; eta_s?: number; speed_x?: number } {
  // An export's queue and pace live in its registry: a queued row gets its place and the queue-inclusive estimate,
  // and a running row the smoothed throughput estimate, rather than progress.ts counting its wait as encoding time.
  if (job.kind === "export") {
    const row = app.exports.activity?.().find((one) => one.id === job.project);
    if (row !== undefined && (row.state === "queued" || row.state === "running")) {
      return {
        ...job,
        state: row.state,
        step: job.step ?? undefined,
        ...(row.state === "queued" ? {} : { progress: row.progress }),
        ...(row.eta_s !== undefined ? { eta_s: row.eta_s } : {}),
      };
    }
  }
  // A share waiting for its graphics says how many and, when every render's pace is known, about how long (#98).
  if (job.kind === "share" && typeof job.step === "string" && job.step.startsWith("Waiting for its graphics")) {
    const wait = effects.graphicsWait(app, job.project);
    if (wait !== null) return { ...job, step: effects.graphicsWaitLine(wait), ...(wait.eta_s === null ? {} : { eta_s: wait.eta_s }) };
  }
  if (job.state !== "running") return job;
  if (job.kind === "clean") {
    const now = jobs.chunkProgress(job);
    if (now === null) return job;
    const percent = job.args.percent;
    return {
      ...job,
      step: `${job.step ?? "cleaning"}${now.chunks !== undefined ? ` · ${now.chunks.done} of ${now.chunks.total} chunks` : ""}${now.speed_x !== undefined ? ` · ${now.speed_x}× realtime` : ""}`,
      progress: typeof percent === "number" ? percent / 100 : now.fraction,
      ...(now.eta_s !== undefined ? { eta_s: now.eta_s } : {}),
      ...(now.speed_x !== undefined ? { speed_x: now.speed_x } : {}),
    };
  }
  const work = job.kind === "export" ? "export" : job.kind === "full" ? "upload" : null;
  if (work === null) return job;
  const moving = progress.pending(job.project, [work])[0];
  const left = progress.remainingMs(job.project, [work]);
  return { ...job, ...(moving !== undefined && moving.total > 0 ? { progress: moving.done / moving.total } : {}), ...(left ? { eta_s: Math.round(left / 1000) } : {}) };
}


/** Work waiting on this machine that the job table doesn't own: first agent turns held for a slot or memory, and tasks here saying what they wait for (#144). */
function waitingRows(app: App): jobs.Shown[] {
  const out: jobs.Shown[] = [];
  const now = Date.now();
  const memory = new Set(scheduler.heavySnapshot(app.store.home, turnsRunning(app)).memoryWaits);
  for (const one of firstPrompt.waitingAll(app)) {
    memory.delete(one.project);
    if (one.why === null) continue;
    out.push({ key: `agent:${one.project}:first-message`, kind: "agent", project: one.project, state: "waiting", step: "its first message waits for an agent slot", why: one.why, updated_ms: now });
  }
  for (const project of memory) out.push({ key: `agent:${project}:memory`, kind: "agent", project, state: "waiting", step: "an agent turn waits for memory", why: "memory is short here", updated_ms: now });
  for (const task of tasksHere()) {
    if (task.state !== "running") continue;
    const waiting = task.step !== null && /\bwaiting\b/iu.test(task.step);
    if (!waiting) continue;
    out.push({ key: `task:${task.taskId}`, kind: "task", project: task.projectId, state: "waiting", step: task.step ?? task.what, ...(task.why === null || task.why === "" ? {} : { why: task.why }), updated_ms: now });
  }
  return out;
}

/** The job table, work shown beside it, and these waits: deduplicated by key, table rows winning over a mirror of themselves. */
function jobRows(app: App): ((jobs.Job & { progress?: number; eta_s?: number; speed_x?: number }) | jobs.Shown)[] {
  const rows: ((jobs.Job & { progress?: number; eta_s?: number; speed_x?: number }) | jobs.Shown)[] = [...jobs.list(app.store.home).map((job) => timeLeft(app, job)), ...jobs.shownNow(), ...waitingRows(app)];
  const byKey = new Map<string, (typeof rows)[number]>();
  for (const row of rows) if (!byKey.has(row.key)) byKey.set(row.key, row);
  return [...byKey.values()];
}

export function routes(router: Router<App>): void {
  router
    .get("/api/host/status", ({ app }) => json(status(app)))
    // The window's "keep running in the background" (see the top): host mode on or off.
    .post("/api/host/mode", async (context) => {
      const { on } = await readJson<{ on?: unknown }>(context);
      if (typeof on !== "boolean") throw bad("on: true or false");
      const { app } = context;
      const home = app.store.home;
      if (service(home) === null) throw bad("Running in the background is for a Mac or Linux.");
      if (on) await runHostCommand(home, app.port, "on");
      else if (process.argv.includes("--service")) leaveWithWindow(app, home);
      else await runHostCommand(home, app.port, "off");
      diag.info("host", `host mode turned ${on ? "on" : "off"} from the window`);
      return json({ host: hostOn(home) });
    })
    .post("/api/host/stop", ({ app }) => {
      // The window goes first (it doesn't start the server again, and quits its own once told), then the server.
      windowFocus.quit();
      closeWindow();
      setTimeout(() => (control.quit ?? ((code: number) => process.exit(code)))(0, "asked to stop (edit stop, or Quit)"), 300).unref?.();
      return json({ stopping: true, pid: process.pid, home: app.store.home });
    })
    .post("/api/host/open", async (context) => {
      const { path } = await readJson<{ path?: unknown }>(context);
      if (typeof path !== "string" || !path.startsWith("/")) throw bad("path is a page of Edit's, starting with /");
      return json({ shown: windowFocus.open(path) });
    })
    .get("/api/host/projects", async ({ app, query }) => json({ projects: await projectsSnapshot(app, query.get("machines") === "1") }))
    // The table's rows, then the work that keeps its own state (an effect's render with its progress, footage being
    // cleaned, work waiting for a sign-in): jobs.ts `show`.
    .get("/api/host/jobs", ({ app }) => json({ jobs: jobRows(app).map((job) => ({ ...job, short: shortId(job.project) })) }))
    .post("/api/host/jobs/cancel", async (context) => {
      const { key } = await readJson<{ key?: unknown }>(context);
      const home = context.app.store.home;
      if (typeof key !== "string" || key === "") throw bad("key: one of those edit jobs lists");
      const job = jobs.get(home, key);
      // Work listed beside the table (an effect's render, the end-of-turn check): stopped by the
      // module that lists it, the app's Stop where it has one, saying what it kept (#46).
      if (job === undefined) {
        if (jobs.crossedOffRecently(key)) return json({ cancelled: key, ended: true });
        if (!jobs.shownNow().some((one) => one.key === key)) throw bad(`no job ${key} (edit jobs lists them)`);
        const done = jobs.cancelShown(context.app, key);
        if (done === null) throw bad(`${key} can't be cancelled here: nothing that lists it can stop it`);
        jobs.notePersonCancel(key);
        diag.info("jobs", `${key} cancelled from the edit command${done.kept === undefined ? "" : `: ${done.kept}`}`);
        return json({ ...done, ended: false });
      }
      // An ended row cancelled again says so plainly (#134); nothing is stopped twice.
      if (!jobs.live(job)) return json({ cancelled: job.key, ended: true });
      // An export running stops now; any registered cancel handler (e.g. `clean:<project>` killing
      // its edit-ffmpeg workers, #58) runs before the job row is cleared.
      if (job.kind === "export") context.app.exports.cancel(job.project);
      // A turn is stopped as the chat's Stop stops it, its queued messages with it (#134: the row was crossed off and
      // the agent's heartbeat listed it again within a minute, the turn still running, while the command said
      // "Cancelled").
      if (job.kind === "turn") {
        const chat = typeof job.args?.chat === "string" && job.args.chat !== "" ? job.args.chat : job.project;
        const panel = context.app.agents as { stop?: (project: string) => Promise<number | undefined> };
        const dropped = panel.stop === undefined ? 0 : ((await panel.stop(chat)) ?? 0);
        jobs.cancelled(job.key);
        jobs.end(home, job.key);
        jobs.notePersonCancel(job.key);
        diag.info("jobs", `${job.key} cancelled from the edit command: its turn stopped${dropped > 0 ? `, ${dropped} queued message${dropped === 1 ? "" : "s"} dropped` : ""}`);
        return json({ cancelled: job.key, ended: false, ...(dropped > 0 ? { kept: `${dropped} queued message${dropped === 1 ? "" : "s"} dropped with it` } : {}) });
      }
      // A wait on it (edit wait <key>) says it was cancelled, not that it ended well.
      jobs.cancelled(job.key);
      jobs.notePersonCancel(job.key);
      const done = jobs.cancelShown(context.app, job.key);
      jobs.end(home, job.key);
      diag.info("jobs", `${job.key} cancelled from the edit command${done?.kept === undefined ? "" : `: ${done.kept}`}`);
      return json({ ...(done ?? { cancelled: job.key }), ended: false });
    })
    // What the cache holds by area and by project, and why each project's copies are here (#37).
    .get("/api/host/cache", async ({ app }) => json(await (await import("./cache_cleanup.ts")).cacheView(app)))
    // The pass now (an older client posts nothing), or one project let go, or projects not opened here in a while.
    .post("/api/host/cache/clean", async (context) => {
      const asked = context.request.headers.get("content-type")?.includes("json") === true ? await readJson<{ project?: unknown; older_than_ms?: unknown; need_bytes?: unknown }>(context) : {};
      const project = typeof asked.project === "string" && asked.project !== "" ? asked.project : undefined;
      const older = typeof asked.older_than_ms === "number" && Number.isFinite(asked.older_than_ms) && asked.older_than_ms > 0 ? asked.older_than_ms : undefined;
      const need = typeof asked.need_bytes === "number" && Number.isFinite(asked.need_bytes) && asked.need_bytes > 0 ? asked.need_bytes : undefined;
      if (project !== undefined && !context.app.store.list().some((one) => one.id === project)) throw bad(`no project ${project} here`);
      return json(await (await import("./cache_cleanup.ts")).cleanNow(context.app, { ...(project === undefined ? {} : { project }), ...(older === undefined ? {} : { olderThanMs: older }), ...(need === undefined ? {} : { needBytes: need }) }));
    });
}
