// Kill the worker, not Edit (Nov 30): a Linux machine ran out of memory and
// systemd-oomd killed Edit's whole cgroup at once, the server with every
// Chrome, finder and FFmpeg it had started, and all the work under way was
// dropped. oomd picks a cgroup, not a process, so a child sharing the server's
// cgroup takes the server down with it.
//
// So on Linux each heavy child (a headless Chrome, whatever starts one, the
// finder) starts:
// - in a transient scope of its own (`systemd-run --user --scope`), its own
//   cgroup beside the server's, so oomd's choice falls on it and not on Edit;
//   asked once whether the user's systemd answers (`prepare`), and without
//   it as before;
// - with a high `oom_score_adj` (`CHILD_OOM_SCORE`, set by the child itself
//   before it becomes the program, which needs no privilege), so the kernel's
//   own OOM killer takes it before the server.
// The server asks for a low score for itself (`SERVER_OOM_SCORE`); without
// privilege Linux refuses anything under where it started, so it keeps that.
// The pid is the program's own through each step (`systemd-run --scope` and
// `sh -c 'exec'` both become it), so stopping it and its group work as before.
// FFmpeg's runs stay as they are: many, short and small beside these, and
// their errors name the program. The engine's renders (exports, smooth
// playback) run inside the server itself (the addon), so nothing here can
// part them from it: the memory guard holds them back instead, and a render
// in a child process of its own is the farm's chunk work's to do.
//
// A child killed this way (SIGKILL) fails its work with words failure.ts
// takes as passing (`killedWords`): the job waits and is tried again by
// itself, and the server goes on. A Mac has no such scores for an
// unprivileged program (jetsam's bands need an entitlement, and macOS swaps
// and compresses before it kills a foreground app's children): there the
// memory guard (headroom.ts) is the protection, and a child that dies is
// retried the same way.

import * as fs from "node:fs";

import * as diag from "./diag.ts";

/** What a heavy child is: its scope's name says it (`edit-chrome-<server pid>-<n>`). */
export type HeavyKind = "chrome" | "finder" | "render";

/** A heavy child's `oom_score_adj` (-1000..1000): the kernel's OOM killer takes it well before the server. */
export const CHILD_OOM_SCORE = 800;
/** What the server asks for itself; unprivileged, Linux keeps it where it started (usually 0). */
export const SERVER_OOM_SCORE = -500;

export const hooks = {
  platform: process.platform as string,
  /** A program's exit code (-1 when it couldn't start), ended after 5 s. */
  run: async (command: string[]): Promise<number> => {
    try {
      const child = Bun.spawn(command, { stdin: "ignore", stdout: "ignore", stderr: "ignore", timeout: 5_000 });
      return await child.exited;
    } catch {
      return -1;
    }
  },
  readScore: () => fs.promises.readFile("/proc/self/oom_score_adj", "utf8").then((text) => Number.parseInt(text, 10)).catch(() => null),
  writeScore: (score: number) => fs.promises.writeFile("/proc/self/oom_score_adj", String(score)).then(() => true).catch(() => false),
  /** Whether a program is there to run (else it's started as it is, so its absence still says so). */
  exists: (program: string) => (program.includes("/") ? fs.existsSync(program) : Bun.which(program) !== null),
};

/** Whether heavy children get scopes of their own (null: not asked yet, so none). */
let scopes: boolean | null = null;
let serverScore: number | null = null;
let made = 0;

/** Linux, once at the start: asks whether the user's systemd makes scopes here, and asks for the server's low score. */
export async function prepare(): Promise<void> {
  if (hooks.platform !== "linux") return;
  const [code] = await Promise.all([hooks.run(["systemd-run", "--user", "--scope", "--quiet", "--collect", "--", "true"]), hooks.writeScore(SERVER_OOM_SCORE)]);
  scopes = code === 0;
  serverScore = await hooks.readScore();
  diag.info(
    "isolate",
    `heavy work runs ${scopes ? "in scopes of its own" : "in Edit's own cgroup (the user's systemd makes no scopes here)"}, out-of-memory score ${CHILD_OOM_SCORE}; the server's is ${serverScore ?? "unknown"}`,
  );
}

/**
 * `command` started as a heavy child of `kind` (Linux: its own scope when there are scopes, and a high out-of-memory
 * score); as it is elsewhere, or when its program isn't there (so its absence still says so).
 */
export function heavyCommand(command: readonly string[], kind: HeavyKind): string[] {
  const [program] = command;
  if (hooks.platform !== "linux" || program === undefined || !hooks.exists(program)) return [...command];
  const scored = ["/bin/sh", "-c", `echo ${CHILD_OOM_SCORE} > /proc/self/oom_score_adj 2>/dev/null; exec "$@"`, `edit-${kind}`, ...command];
  if (scopes !== true) return scored;
  made += 1;
  return ["systemd-run", "--user", "--scope", "--quiet", "--collect", `--unit=edit-${kind}-${process.pid}-${made}`, "--", ...scored];
}

/** How heavy work is kept apart here, for `edit status` and the memory record. */
export function isolation(): { scopes: boolean; childScore: number | null; serverScore: number | null } {
  return { scopes: scopes === true, childScore: hooks.platform === "linux" ? CHILD_OOM_SCORE : null, serverScore };
}

/** Whether a child that ended so was killed outright (SIGKILL: the OOM killer's, oomd's), not ended by Edit or itself. */
export function killedOutright(signal: string | number | null | undefined, exitCode: number | null | undefined): boolean {
  return signal === "SIGKILL" || signal === 9 || exitCode === 137;
}

/** A killed child's failure (failure.ts takes it as passing: tried again by itself). */
export function killedWords(what: string): string {
  return `${what} was killed by the system (SIGKILL), most likely short of memory; Edit tries it again by itself`;
}

/** Tests: not asked yet. */
export function resetForTests(): void {
  scopes = null;
  serverScore = null;
  made = 0;
}
