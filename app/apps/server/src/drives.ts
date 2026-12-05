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
//
// A drive can answer a look and still hang a delete (Dec 5, #74 again on
// nightly-118: macOS remounted kenobi's stuck USB drive, and a stat of its
// root and of the file came back while listings and `unlink` hung; the archive
// that found its export "in the cloud already" deleted it on the thread, and
// Edit froze for 16+ min). So nothing on an external drive is deleted on the
// thread: `remove` sends the delete to the disk pool and gives it
// `removal.ms`; one not back by then leaves the drive taken as not answering
// (`stuck`) until it comes back, whatever a look at its root says, and one
// delete at a time goes to a drive, so a hung one keeps one pool thread.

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

/** How long a delete on an external drive is given before the drive is taken as not answering (`ms` changed by tests only). */
export const removal = { ms: 10_000 };

type State = { ok: boolean; at: number; asking: Promise<boolean> | null; looking: boolean; stuck: boolean; removing: Promise<unknown> };
const drives = new Map<string, State>();

/** For tests: how a drive's look at its root goes (the real one by default). */
let look: (root: string) => Promise<unknown> = (root) => fs.promises.stat(root);
export function lookWith(fn: ((root: string) => Promise<unknown>) | null): void {
  look = fn ?? ((root) => fs.promises.stat(root));
  drives.clear();
}
/** For tests: how a delete on an external drive goes (the real one, off the thread, by default). */
let unlink: (path: string) => Promise<unknown> = (path) => fs.promises.rm(path, { force: true });
export function removeWith(fn: ((path: string) => Promise<unknown>) | null): void {
  unlink = fn ?? ((path) => fs.promises.rm(path, { force: true }));
  drives.clear();
}

function stateOf(root: string): State {
  const state = drives.get(root) ?? { ok: false, at: 0, asking: null, looking: false, stuck: false, removing: Promise.resolve() };
  drives.set(root, state);
  return state;
}

function ask(root: string): Promise<boolean> {
  const state = stateOf(root);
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
  return state !== undefined && state.ok && !state.stuck && age <= STALE_MS;
}

/** Whether `path`'s drive answers, asking it now when what's known is old (at most `probe.ms`, or what a stuck look takes). */
export async function settled(path: string): Promise<boolean> {
  const root = driveOf(path);
  if (root === null) return true;
  const state = drives.get(root);
  if (state?.stuck === true) return false;
  if (state !== undefined && state.asking === null && performance.now() - state.at <= FRESH_MS) return state.ok;
  return (await ask(root)) && drives.get(root)?.stuck !== true;
}

/**
 * Deletes the file at `path` without ever holding the thread on a drive that hangs. Whether it's gone: on the
 * computer's own disk it's deleted at once (synchronously: what Edit runs from); on an external drive, only one that
 * answers is asked, and the delete goes off the thread, one at a time per drive, given `removal.ms`. A delete not back
 * by then is taken as not done and leaves its drive not answering (`stuck`) until it comes back.
 */
export async function remove(path: string): Promise<boolean> {
  const root = driveOf(path);
  if (root === null) {
    try {
      fs.rmSync(path, { force: true });
    } catch {
      return false;
    }
    return !fs.existsSync(path);
  }
  if (!(await settled(path))) return false;
  const state = stateOf(root);
  // Behind the drive's last delete (one at a time; each ends within `removal.ms` of its turn, stuck or not), and not
  // tried while that one is stuck.
  const going = state.removing.then(async () => {
    if (state.stuck) return false;
    const sent = unlink(path).then(() => true, (error: unknown) => {
      say("warn", `deleting ${path}: ${error instanceof Error ? error.message : String(error)}`);
      return false;
    });
    let timer: ReturnType<typeof setTimeout> | undefined;
    const late = new Promise<"late">((resolve) => {
      timer = setTimeout(() => resolve("late"), removal.ms);
    });
    const went = await Promise.race([sent, late]);
    clearTimeout(timer);
    if (went !== "late") return went;
    state.stuck = true;
    say("warn", `${root} didn't finish deleting ${path} within ${removal.ms >= 1000 ? `${Math.round(removal.ms / 1000)} s` : `${removal.ms} ms`}: its files are left alone until it does`);
    // Back at last: the drive is asked again as any other.
    void sent.then(() => {
      state.stuck = false;
      state.at = 0;
      say("info", `${root} finished deleting ${path}`);
    });
    return false;
  });
  state.removing = going.catch(() => false);
  return going;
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
