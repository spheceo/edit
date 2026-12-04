// Drives that can stop answering. An external disk (a USB drive under
// /Volumes on a Mac, /media or /mnt on Linux) can hang: plugged in, listed,
// and every call on it waits for good, `ls` included. A synchronous call
// there takes Edit's one thread with it (thread.ts), and nothing answers
// again (Dec 4, #74: kenobi's exports were saved on /Volumes/External; the
// drive hung, the archive job that carries on at start deleted a file there,
// and Edit froze within a second of every restart).
//
// So a path on such a drive is touched synchronously only while its drive
// has answered lately: `answering` says so from what's known, at once, and
// asks the drive again off the thread (an fs.promises stat of its root, given
// `probe.ms`) when what's known is older than `FRESH_MS`. A drive that hasn't
// answered is taken as not there for now: its files are left alone, not
// crossed off (`settled` lets a job wait for the answer first). The window
// left is a drive hanging within `FRESH_MS` of answering.
//
// Everything else (the Mac's own disk, the home folder, /tmp) is always taken
// as answering: it's what Edit runs from.

import * as fs from "node:fs";

/** How long the drive is given to answer a look at its root (`ms` changed by tests only). */
export const probe = { ms: 3000 };
/** How long an answer is taken as still true; past it, the drive is asked again (and taken as answering meanwhile until `STALE_MS`). */
export const FRESH_MS = 5000;
/** Past this with no new answer, the drive is taken as not answering until it does. */
export const STALE_MS = 15_000;

/** The root of the external drive holding `path`, or null for the computer's own disk. */
export function driveOf(path: string): string | null {
  const parts = path.split("/");
  // /Volumes/<name>/…, /mnt/<name>/…, /media/<user>/<name>/…, /run/media/<user>/<name>/…
  if (parts[0] !== "") return null;
  if ((parts[1] === "Volumes" || parts[1] === "mnt") && parts[2]) return `/${parts[1]}/${parts[2]}`;
  if (parts[1] === "media" && parts[2] && parts[3]) return `/media/${parts[2]}/${parts[3]}`;
  if (parts[1] === "run" && parts[2] === "media" && parts[3] && parts[4]) return `/run/media/${parts[3]}/${parts[4]}`;
  return null;
}

type State = { ok: boolean; at: number; asking: Promise<boolean> | null; looking: boolean };
const drives = new Map<string, State>();

/** For tests: how a drive's look at its root goes (the real one by default). */
let look: (root: string) => Promise<unknown> = (root) => fs.promises.stat(root);
export function lookWith(fn: ((root: string) => Promise<unknown>) | null): void {
  look = fn ?? ((root) => fs.promises.stat(root));
  drives.clear();
}

function ask(root: string): Promise<boolean> {
  const state = drives.get(root) ?? { ok: false, at: 0, asking: null, looking: false };
  drives.set(root, state);
  if (state.asking !== null) return state.asking;
  // One look at a drive at a time, however long it's stuck: each stuck one keeps a thread of the pool the disk calls
  // share, so a hung drive asked every few seconds would take them all. Still stuck, the drive still isn't answering.
  const answered = state.looking ? Promise.resolve(false) : (() => {
    state.looking = true;
    return look(root).then(() => true, () => false).finally(() => { state.looking = false; });
  })();
  let timer: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise<boolean>((resolve) => {
    timer = setTimeout(() => resolve(false), probe.ms);
  });
  state.asking = Promise.race([answered, late]).then((ok) => {
    clearTimeout(timer);
    state.asking = null;
    if (ok !== state.ok || (!ok && state.at === 0)) say(ok ? "info" : "warn", ok ? `${root} answers again` : `${root} isn't answering: its files are left alone until it does`);
    state.ok = ok;
    state.at = performance.now();
    return ok;
  });
  return state.asking;
}

/**
 * Whether `path`'s drive may be touched synchronously now, from what's known (never waits). A drive not asked yet,
 * or not answering, is asked in the background and taken as not there until it answers.
 */
export function answering(path: string): boolean {
  const root = driveOf(path);
  if (root === null) return true;
  const state = drives.get(root);
  const age = state === undefined ? Infinity : performance.now() - state.at;
  if (age > FRESH_MS) void ask(root);
  return state !== undefined && state.ok && age <= STALE_MS;
}

/** Whether `path`'s drive answers, asking it now when what's known is old (at most `probe.ms`, or what a stuck look takes). */
export async function settled(path: string): Promise<boolean> {
  const root = driveOf(path);
  if (root === null) return true;
  const state = drives.get(root);
  if (state !== undefined && state.asking === null && performance.now() - state.at <= FRESH_MS) return state.ok;
  return ask(root);
}

/** Every external drive mounted now, asked once (at start, so the first `answering` knows): a stuck one at most `probe.ms`. */
export async function warm(): Promise<void> {
  const user = process.env.USER ?? "";
  const holders = ["/Volumes", "/mnt", `/media/${user}`, `/run/media/${user}`];
  const roots = (await Promise.all(holders.map((dir) => fs.promises.readdir(dir).then((names) => names.map((name) => `${dir}/${name}`), () => [])))).flat();
  await Promise.all(roots.filter((root) => driveOf(root) === root).map((root) => ask(root)));
}

// diag.ts reads paths.ts as it loads; asked for only when there's something to say.
function say(level: "info" | "warn", text: string): void {
  void import("./diag.ts").then((diag) => diag[level]("drives", text), () => undefined);
}
