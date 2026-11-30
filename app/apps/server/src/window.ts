// The desktop app's side here: the window is its own small program
// now (crates/edit-window, a Tauri helper), extracted from the binary to
// `<home>/bin/Edit` (that file name is what the Dock shows) and started onto
// the server's URL. It quits when its stdin closes, so a server that dies
// leaves no window behind; when the window closes, Edit lets go of its cloud
// projects and exits.

import * as fs from "node:fs";
import * as os from "node:os";

import * as diag from "./diag.ts";
import { embedded } from "./embedded.ts";
import { isFile, join, parent } from "./paths.ts";
import * as seams from "./seams.ts";
import { onRestart } from "./update.ts";

/** The keys a Finder launch lacks that Edit needs: Homebrew's PATH (FFmpeg) and the library's sign-in. */
const KEYS = ["PATH", "CLAUDE_CONFIG_DIR", "GOOGLE_DRIVE_CLIENT_ID", "GOOGLE_DRIVE_CLIENT_SECRET", "GOOGLE_DOCS_REFRESH_TOKEN"];

/**
 * Opened from Finder, the app gets launchd's bare environment: no Homebrew on
 * PATH (FFmpeg) and none of the shell's keys. Borrow them from the
 * user's login shell, as a terminal would have them.
 */
export function adoptShellEnv(): void {
  if (process.stdin.isTTY === true) return;
  // A login service (host.ts) is given no SHELL: the user's own, as the system has it.
  const shell = process.env.SHELL ?? (os.userInfo().shell || "/bin/zsh");
  let output: Bun.SyncSubprocess<"pipe", "ignore">;
  try {
    // A shell profile that waits on something mustn't keep the app from opening.
    output = Bun.spawnSync([shell, "-ilc", "env -0"], {
      stdin: "ignore",
      stdout: "pipe",
      stderr: "ignore",
      timeout: 3000,
    });
  } catch {
    return;
  }
  if (output.signalCode !== null && output.signalCode !== undefined) return;
  for (const entry of output.stdout.toString().split("\0")) {
    const at = entry.indexOf("=");
    if (at < 0) continue;
    const key = entry.slice(0, at);
    const value = entry.slice(at + 1);
    const current = process.env[key];
    const missing = current === undefined || current === "";
    if (KEYS.includes(key) && (key === "PATH" || missing) && value !== "") process.env[key] = value;
  }
}

/** Whether something already listens on 127.0.0.1:`port` (another Edit, most likely). */
export function portTaken(port: number): boolean {
  try {
    const probe = Bun.listen({ hostname: "127.0.0.1", port, socket: { data() {} } });
    probe.stop(true);
    return false;
  } catch {
    return true;
  }
}

/**
 * The window helper to run: the binary's own, written to `<home>/bin/Edit`
 * when it differs from what's there; else one beside this binary, or the
 * dev build's. Null when this build has none.
 */
export function windowHelper(home: string): string | null {
  const inside = embedded()?.window ?? null;
  if (inside !== null) {
    // Its own folder: "Edit" and "edit" are one name on a case-insensitive disk.
    const target = join(home, "bin", "Edit");
    const bytes = new Uint8Array(fs.readFileSync(inside));
    const want = new Bun.CryptoHasher("sha256").update(bytes).digest("hex");
    let have: string | null = null;
    try {
      have = new Bun.CryptoHasher("sha256").update(fs.readFileSync(target)).digest("hex");
    } catch {
      have = null;
    }
    if (have !== want) {
      const temp = `${target}.${process.pid}.tmp`;
      fs.mkdirSync(join(home, "bin"), { recursive: true });
      fs.writeFileSync(temp, bytes, { mode: 0o755 });
      fs.chmodSync(temp, 0o755);
      fs.renameSync(temp, target);
    }
    return target;
  }
  const candidates: string[] = [];
  const beside = parent(fs.realpathSync(process.execPath));
  if (beside !== null) candidates.push(join(beside, "edit-window"));
  // A dev run: the cargo build of crates/edit-window.
  const repo = join(import.meta.dir, "../../..");
  for (const dir of [process.env.CARGO_TARGET_DIR, join(repo, "target")]) {
    if (dir === undefined || dir === "") continue;
    candidates.push(join(dir, "debug", "edit-window"), join(dir, "release", "edit-window"));
  }
  return candidates.find((candidate) => isFile(candidate)) ?? null;
}

/** The window open now: its command and process (null headless, or while it's being reopened). */
let open: { command: string[]; child: Bun.Subprocess<"pipe", "inherit", "inherit"> } | null = null;

/**
 * Opens the editor in its window (`command`: the helper onto a URL on a Mac,
 * Chrome's app window on Linux, linux_desktop.ts) and runs until it closes:
 * then cloud projects open here are pushed and their locks let go, and Edit
 * exits (with the window's code when it couldn't open).
 */
/** The window's process, which a restart's clean-up leaves alone (it closes it last, onRestart), or null. */
export function windowPid(): number | null {
  return open?.child.pid ?? null;
}

/** Closes the window this process opened (`edit stop`: the server is quitting by itself, so the close doesn't quit it). */
export function closeWindow(): void {
  const now = open;
  open = null;
  now?.child.kill();
}

export function runWindow(command: string[]): void {
  let restarting = false;
  // An update execs a new `edit app`, which opens a fresh window: this one goes first.
  onRestart(() => {
    restarting = true;
    open?.child.kill();
  });
  const start = (given: string[]) => {
    const child = Bun.spawn(given, { stdin: "pipe", stdout: "inherit", stderr: "inherit" });
    open = { command: given, child };
    void child.exited.then(async (code) => {
      // Reopened (reopenWindow): the new window carries on.
      if (restarting || open?.child !== child) return;
      diag.info("edit", `the window closed${code === 0 ? "" : ` (code ${code})`}: quitting`);
      try {
        await seams.cloudProjects.shutdown();
      } catch (error) {
        if (!seams.isUnavailable(error)) diag.warn("cloud", `on the way out: ${diag.messageOf(error)}`);
      }
      process.exit(code === 0 ? 0 : code);
    });
  };
  reopener = async (url, between) => {
    const now = open;
    if (now === null) return false;
    open = null;
    now.child.kill("SIGTERM");
    await now.child.exited;
    between();
    start(now.command.map((arg) => (arg.startsWith("--app=") && url !== null ? `--app=${url}` : arg)));
    return true;
  };
  start(command);
}

let reopener: ((url: string | null, between: () => void) => Promise<boolean>) | null = null;

/**
 * Closes Edit's window and opens it again (on `url`, Linux's Chrome window),
 * `between` run once it has gone: Chrome reads its profile only as it
 * starts (linux_desktop.ts `allowNotifications`). False when this Edit has
 * no window of its own (headless, or a window opened onto another Edit).
 */
export async function reopenWindow(url: string | null, between: () => void): Promise<boolean> {
  return reopener === null ? false : reopener(url, between);
}
