// What's happening in this Edit, as one stream (#38): a render done, an export's percent, a share on its link, the
// full-quality file going up, a farm task's state, an agent's turn, new review notes, a lock taken, the sign-in
// dropped, the relay refusing, memory short, the server stopping. The places that know publish here, a line each;
// waits.ts serves it (`/api/events`, `edit events`) and waits on it (`edit wait`, watches). A client that attaches
// late gets the last minutes (`recent`). Nothing here reaches into other modules: they call it.

import * as diag from "./diag.ts";

export type Severity = "info" | "warn" | "error";

export interface EditEvent {
  /** Rises by one each event, for a client to ask for what came after the last it saw. */
  seq: number;
  at: number;
  severity: Severity;
  /** What it's about: export, review, full, render, task, agent, notes, lock, account, cloud, machine, server, job. */
  kind: string;
  project: { id: string; name: string } | null;
  text: string;
  data?: Record<string, unknown>;
}

/** How long and how many events are kept for a late client. */
const KEEP_MS = 15 * 60_000;
const KEEP_MOST = 2_000;

const kept: EditEvent[] = [];
const listeners = new Set<(event: EditEvent) => void>();
let seq = 0;

/** A project's name by its id (waits.ts `attach` gives the store's). */
export const naming = { name: (_id: string): string | null => null };

/** Publishes one event to everyone listening, and keeps it for those who come later. */
export function publish(kind: string, text: string, more: { project?: string | null; severity?: Severity; data?: Record<string, unknown> } = {}): EditEvent {
  const project = more.project ?? null;
  let name: string | null = null;
  try {
    name = project === null ? null : naming.name(project);
  } catch {
    name = null;
  }
  const event: EditEvent = {
    seq: ++seq,
    at: Date.now(),
    severity: more.severity ?? "info",
    kind,
    project: project === null ? null : { id: project, name: name ?? project },
    text,
    ...(more.data === undefined ? {} : { data: more.data }),
  };
  kept.push(event);
  const old = event.at - KEEP_MS;
  while (kept.length > KEEP_MOST || (kept.length > 0 && kept[0]!.at < old)) kept.shift();
  for (const listener of [...listeners]) {
    try {
      listener(event);
    } catch (error) {
      diag.warn("events", `a listener failed: ${diag.messageOf(error)}`);
    }
  }
  return event;
}

/** Hears every event from now on; the returned function stops it. */
export function subscribe(listener: (event: EditEvent) => void): () => void {
  listeners.add(listener);
  return () => void listeners.delete(listener);
}

/** How many are listening (waits.ts follows the farm's tasks only while someone is). */
export function listening(): number {
  return listeners.size;
}

/** The events kept from `since` (ms) on, of one project when given (and the machine's own, which have none). */
export function recent(since: number, project?: string | null): EditEvent[] {
  return kept.filter((event) => event.at >= since && matches(event, project));
}

/** Whether an event is one a client asking about `project` hears: that project's, or the machine's own. */
export function matches(event: EditEvent, project?: string | null): boolean {
  return project === undefined || project === null || event.project === null || event.project.id === project;
}

/** Where each progress said last was: its tenth and when. */
const told = new Map<string, { tenth: number; at: number }>();
const PROGRESS_EVERY_MS = 60_000;

/**
 * Work moving (`fraction` of it done): said when it reaches the next tenth, or a minute after it was last said, never
 * on every tick. `key` is the work's own (a job's key).
 */
export function progress(kind: string, key: string, project: string | null, fraction: number, text: string, data: Record<string, unknown> = {}): void {
  const tenth = Math.floor(Math.max(0, Math.min(1, fraction)) * 10);
  const now = Date.now();
  const was = told.get(key);
  if (was !== undefined && tenth <= was.tenth && now - was.at < PROGRESS_EVERY_MS) return;
  told.set(key, { tenth, at: now });
  for (const [one, at] of told) if (now - at.at > 3_600_000) told.delete(one);
  publish(kind, text, { project, data: { ...data, progress: Math.round(fraction * 1000) / 1000 } });
}

/** A job table row's kind (jobs.ts), as the stream names it. */
const JOB_KINDS: Record<string, string> = { export: "export", share: "review", full: "full", archive: "upload", upload: "upload", turn: "agent", fix: "review", case: "import", footage: "import", media: "media", drive: "upload" };

/** What a job row is, in a word or two. */
const JOB_WORDS: Record<string, string> = { export: "the export", share: "the share", full: "the full-quality upload", archive: "the export's cloud copy", upload: "an upload", turn: "the agent's turn", fix: "the review fix", case: "an import", footage: "footage from Drive", media: "missing footage", drive: "the upload to Drive" };

/**
 * A row of the job table stopped (jobs.ts): failed, or waiting to be tried again (a full disk, the sign-in, the
 * network), with why. Only the kinds people wait on; the rest stay in the log.
 */
export function job(key: string, state: "failed" | "waiting", why: string | undefined, retryAt?: number | null): void {
  const [kind = "", project = ""] = key.split(":");
  const named = JOB_KINDS[kind];
  if (named === undefined) return;
  const what = JOB_WORDS[kind] ?? kind;
  const when = retryAt === undefined || retryAt === null ? "" : `; tried again by itself at ${clock(retryAt)}`;
  const text = state === "failed" ? `${what} failed: ${why ?? "?"}` : `${what} is waiting: ${why ?? "?"}${when}`;
  publish(named, text, { project: project === "" ? null : project, severity: state === "failed" ? "error" : "warn", data: { job: key, state, ...(why === undefined ? {} : { why }), ...(retryAt ? { retry_at: retryAt } : {}) } });
}

/** Resolves once what was just said has had a moment to reach those listening (a quit's last line, "stopping"). */
export function drained(): Promise<void> {
  return listeners.size === 0 ? Promise.resolve() : Bun.sleep(150);
}

/** When each refusal from the relay was last said, by status: once in five minutes. */
const refused = new Map<number, number>();

/** The relay answered 401 or a 5xx (relay.ts): said once in five minutes per status. */
export function relayRefused(route: string, status: number): void {
  const now = Date.now();
  if (now - (refused.get(status) ?? 0) < 5 * 60_000) return;
  refused.set(status, now);
  const what = status === 401 ? "refused the sign-in" : `answered ${status}`;
  publish("cloud", `Edit's relay ${what} (${route.split("?")[0]})`, { severity: status === 401 ? "error" : "warn", data: { status, route: route.split("?")[0] } });
}

/** "22:27:58", local time. */
export function clock(ms: number): string {
  const at = new Date(ms);
  return [at.getHours(), at.getMinutes(), at.getSeconds()].map((part) => String(part).padStart(2, "0")).join(":");
}

/** An event as one line: `22:27:58 ERROR export  71-Year-Old…  disk full: …`. */
export function line(event: EditEvent): string {
  const name = event.project === null ? "" : event.project.name.length > 28 ? `${event.project.name.slice(0, 27)}…` : event.project.name;
  return `${clock(event.at)} ${event.severity.toUpperCase().padEnd(5)} ${event.kind.padEnd(7)} ${name.padEnd(28)} ${event.text}`.trimEnd();
}

/**
 * A desktop notification, as far as this machine has one: macOS's (osascript), Linux's notify-send where it's
 * installed; nothing elsewhere. Never waits on it, never fails.
 */
export function notify(title: string, body: string): void {
  const clean = (text: string) => text.replace(/["\\]/gu, "'").slice(0, 240);
  let command: string[] | null = null;
  if (process.platform === "darwin") command = ["/usr/bin/osascript", "-e", `display notification "${clean(body)}" with title "${clean(title)}"`];
  else if (process.platform === "linux" && Bun.which("notify-send") !== null) command = ["notify-send", "--app-name=Edit", title, body];
  if (command === null) return;
  try {
    Bun.spawn(command, { stdin: "ignore", stdout: "ignore", stderr: "ignore" }).unref();
  } catch (error) {
    diag.warn("events", `a desktop notification: ${diag.messageOf(error)}`);
  }
}

/** For tests: nothing kept, no one listening. */
export function resetForTests(): void {
  kept.length = 0;
  listeners.clear();
  told.clear();
  refused.clear();
  naming.name = () => null;
}
