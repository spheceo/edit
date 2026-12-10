// Lessons remembered while Edit's cloud hasn't answered yet (#173): `remember` used to refuse until the first read of
// what's taught came back, so a lesson the person had just asked for was lost unless the agent remembered to try again.
// One is kept here instead, durably in `<home>/teaching-queue.json`, and the tool answers "kept; it will reach the
// cloud when it answers". Each entry's id is sent as the version's `source`: the relay makes no second version for a
// source already newest, so a crash after the cloud write but before the local mark can't save the lesson twice.
// Entries marked saving by a process that died are tried again with that same id. One that the cloud or the teaching
// checks keep refusing is left in the file as failed, never dropped silently.

import * as fs from "node:fs";
import { join } from "node:path";

import type { App } from "./app.ts";
import * as agentLibrary from "./agent_library.ts";
import * as cloud from "./cloud.ts";
import * as diag from "./diag.ts";
import { writeAtomic } from "./files.ts";

type Entry = {
  id: string;
  at: number;
  project: string;
  channel?: string;
  args: Record<string, unknown>;
  state: "waiting" | "saving" | "done" | "failed";
  tries: number;
  not_before?: number;
  error?: string;
};

const FILE = "teaching-queue.json";
const TRIED_MOST = 3;
const RETRY_MS = [0, 5_000, 30_000];

let running: { app: App; timer: ReturnType<typeof setInterval> } | null = null;
let flushing: Promise<void> | null = null;

function pathOf(home: string): string {
  return join(home, FILE);
}

function read(home: string): Entry[] {
  try {
    const value = JSON.parse(fs.readFileSync(pathOf(home), "utf8")) as unknown;
    if (!Array.isArray(value)) return [];
    return value.filter((one): one is Entry => typeof one === "object" && one !== null && typeof (one as Entry).id === "string" && typeof (one as Entry).project === "string");
  } catch {
    return [];
  }
}

function write(home: string, entries: Entry[]): void {
  writeAtomic(pathOf(home), `${JSON.stringify(entries, null, 2)}\n`, 0o600);
}

function stable(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(stable).join(",")}]`;
  if (typeof value === "object" && value !== null) {
    return `{${Object.keys(value as Record<string, unknown>).sort().map((key) => `${JSON.stringify(key)}:${stable((value as Record<string, unknown>)[key])}`).join(",")}}`;
  }
  return JSON.stringify(value) ?? "null";
}

export function idOf(project: string, args: Record<string, unknown>): string {
  return new Bun.CryptoHasher("sha256").update(stable({ project, args })).digest("hex").slice(0, 24);
}

/** Whether a cloud mutation's answer never came usefully back (offline, the relay down or its 5xx): queued and tried later. */
export function cloudUnanswered(error: unknown): boolean {
  if (!(error instanceof cloud.ConvexFailure)) return false;
  if (error.kind === "unreachable") return true;
  return error.kind === "relay" && error.status !== null && (error.status === 408 || error.status === 429 || error.status >= 500);
}

/** What the person hears for a lesson held here until the cloud answers. */
export const QUEUED_LINE = "kept; it will reach the cloud when it answers";

/**
 * Keeps a `remember` call until what's taught has been read. Exact repeats of the same lesson for the same project are
 * the one entry: the hash of its project and arguments is both the queue id and the cloud version's idempotency source.
 */
export function enqueue(app: App, project: string, args: Record<string, unknown>, channel?: string): string {
  const entries = read(app.store.home);
  const id = idOf(project, args);
  if (!entries.some((one) => one.id === id && one.state !== "failed")) {
    entries.push({ id, at: Date.now(), project, ...(channel !== undefined ? { channel } : {}), args, state: "waiting", tries: 0 });
    write(app.store.home, entries);
  }
  start(app);
  return QUEUED_LINE;
}

/** Starts the queue for this server (idempotent), and tries anything a restart left in it. */
export function start(app: App): void {
  if (running?.app === app) return;
  if (running !== null) clearInterval(running.timer);
  // Tried every two seconds; the interval ends when this server process does (the queue itself survives in the file).
  const timer = setInterval(() => void flush(), 2_000);
  timer.unref();
  running = { app, timer };
  void flush();
}

async function flush(): Promise<void> {
  if (running === null) return;
  flushing ??= (async () => {
    const { app } = running!;
    try {
      if (!agentLibrary.enabled()) return;
      if (!agentLibrary.teachingKnown()) await agentLibrary.refreshSkills();
      if (!agentLibrary.teachingKnown()) return;
      // Read what is there now before each save. One whose answer was lost may already be the newest version; seeing
      // that lets its same `source` answer `made: false` rather than tripping the optimistic-version check first.
      agentLibrary.forgetSkills();
      await agentLibrary.refreshSkills();
      if (!agentLibrary.teachingKnown()) return;
      const entries = read(app.store.home);
      const now = Date.now();
      const due = entries.find((one) => (one.state === "waiting" || one.state === "saving") && (one.not_before ?? 0) <= now);
      if (due === undefined) return;
      due.state = "saving";
      write(app.store.home, entries);
      try {
        const { rememberEditLesson } = await import("./effect_tools.ts");
        await rememberEditLesson({ app, args: { ...due.args, queued_source: `teaching-queue:${due.id}` }, projectId: due.project, ...(due.channel !== undefined ? { channel: due.channel } : {}) } as never);
        const after = read(app.store.home);
        const entry = after.find((one) => one.id === due.id);
        if (entry !== undefined) {
          entry.state = "done";
          delete entry.error;
          write(app.store.home, after);
        }
        diag.info("teaching", `queued lesson ${String(due.args.skill ?? "?")} reached the cloud`);
      } catch (error) {
        const after = read(app.store.home);
        const entry = after.find((one) => one.id === due.id);
        if (entry !== undefined) {
          entry.tries += 1;
          entry.error = diag.messageOf(error);
          if (entry.tries >= TRIED_MOST) entry.state = "failed";
          else {
            entry.state = "waiting";
            entry.not_before = Date.now() + RETRY_MS[Math.min(entry.tries, RETRY_MS.length - 1)]!;
          }
          write(app.store.home, after);
        }
        diag.warn("teaching", `a queued lesson couldn't be kept yet: ${diag.messageOf(error)}`);
      }
    } finally {
      flushing = null;
    }
  })();
  await flushing;
}

/** Tests: one flush now (the two-second timer is the server's). */
export async function flushForTests(): Promise<void> {
  await flush();
}

/** Tests: stop the interval and forget the app; the queue files themselves are the test's. */
export function resetForTests(): void {
  if (running !== null) clearInterval(running.timer);
  running = null;
  flushing = null;
}
