// Keeps the Mac awake while Edit works: an import, an export, an upload or an
// agent's turn left running while the editor walks away used to stop when the
// Mac went to sleep, and looked stuck when they came back. macOS's own
// `caffeinate -i -s -w <this pid>` holds off idle sleep (and sleep on power)
// for as long as it runs; it's stopped once nothing's running, and it ends by
// itself if Edit does. A closed lid on battery still sleeps: that's the user's.
// On Linux, systemd's inhibitor lock does the same (idle and sleep), held by a
// `tail --pid` that ends with Edit.
//
// In host mode with nothing running (Dec 9), the computer is still meant to be
// reachable from the phone (tunnel.ts): a Mac on power doesn't sleep
// (`caffeinate -s` alone, which macOS honours only on AC), one on battery
// sleeps as it would; Linux doesn't idle-suspend (sleep asked for, a lid
// closed, still does).

import * as diag from "./diag.ts";
import { THE_MACHINE } from "./machine.ts";

/** How often what's running is looked at. */
const EVERY_MS = 15_000;

/** "work": something runs; "reachable": host mode, nothing running. */
type Hold = "work" | "reachable";

let held: { process: Bun.Subprocess; kind: Hold } | null = null;
const MACHINE = THE_MACHINE;

/** What holds the machine awake until it's killed or Edit ends, or null where there's nothing to. */
export function holder(why: string, kind: Hold, platform = process.platform, hasInhibit = Bun.which("systemd-inhibit") !== null): string[] | null {
  if (platform === "darwin") return ["/usr/bin/caffeinate", ...(kind === "work" ? ["-i", "-s"] : ["-s"]), "-w", String(process.pid)];
  if (platform === "linux" && hasInhibit) {
    return ["systemd-inhibit", `--what=${kind === "work" ? "idle:sleep" : "idle"}`, "--who=Edit", `--why=${why}`, "--mode=block", "tail", `--pid=${process.pid}`, "-f", "/dev/null"];
  }
  return null;
}

function hold(why: string, kind: Hold): void {
  if (held !== null && held.kind === kind) return;
  release(false);
  const command = holder(why, kind);
  if (command === null) return;
  try {
    held = { process: Bun.spawn(command, { stdin: "ignore", stdout: "ignore", stderr: "ignore" }), kind };
    diag.info("awake", kind === "work" ? `keeping ${MACHINE} awake: ${why}` : `keeping ${MACHINE} reachable: ${why}`);
  } catch (error) {
    diag.warn("awake", `couldn't keep ${MACHINE} awake: ${diag.messageOf(error)}`);
  }
}

function release(say = true): void {
  if (held === null) return;
  held.process.kill();
  held = null;
  if (say) diag.info("awake", `nothing running: ${MACHINE} may sleep again`);
}

/**
 * Looks every few seconds at `working` (what's running, or null) and holds the Mac awake while it says something;
 * with nothing running and `reachable` (host mode), held as host mode keeps it.
 */
export function keepAwakeWhile(working: () => string | null, reachable: () => boolean = () => false): void {
  const look = () => {
    let why: string | null = null;
    let host = false;
    try {
      why = working();
      host = why === null && reachable();
    } catch (error) {
      diag.warn("awake", diag.messageOf(error));
    }
    if (why !== null) hold(why, "work");
    else if (host) hold("host mode: reachable from the phone", "reachable");
    else release();
  };
  setInterval(look, EVERY_MS).unref();
  look();
}
