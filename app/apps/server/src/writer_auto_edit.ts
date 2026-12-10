// An edit queued to be made from a Writer script once its first build is
// written (`edit new <trello card>`, #135): the CLI starts the script and
// queues its handoff here, and the server makes the edit when the build job
// ends. Kept on disk, so a restart carries the queue on with the job; when
// `--start` was given, its first message is kept too and goes once the edit's
// own import is in (first_prompt.ts).

import * as fs from "node:fs";

import type { App } from "./app.ts";
import * as diag from "./diag.ts";
import { writeAtomic } from "./files.ts";
import * as firstPrompt from "./first_prompt.ts";
import * as narrationHold from "./narration_hold.ts";
import { join } from "./paths.ts";
import { importScript, projectFor } from "./writer_handoff.ts";
import * as jobs from "./writer/jobs.ts";
import * as store from "./writer/store.ts";

type Waiting = Record<string, { start: boolean; prompt?: string; card?: string; hold?: boolean; at: number }>;

const fileOf = (home: string): string => join(home, "writer-auto-edits.json");

function read(home: string): Waiting {
  try {
    return JSON.parse(fs.readFileSync(fileOf(home), "utf8")) as Waiting;
  } catch {
    return {};
  }
}

function write(home: string, waiting: Waiting): void {
  writeAtomic(fileOf(home), JSON.stringify(waiting));
}

/** Queues `id`'s edit handoff; `prompt`, when given, is the edit's first message. */
export function queue(home: string, id: string, options: { start: boolean; prompt?: string; card?: string; hold?: boolean }): void {
  write(home, { ...read(home), [id]: { start: options.start, ...(options.hold === true ? { hold: true } : {}), ...(options.prompt === undefined ? {} : { prompt: options.prompt }), ...(options.card === undefined ? {} : { card: options.card }), at: Date.now() } });
  for (const app of apps.values()) void settle(app, id);
}

function forget(home: string, id: string): void {
  const waiting = read(home);
  delete waiting[id];
  write(home, waiting);
}

/** The queued handoff for `id`, if this home has one. */
export function waiting(home: string, id: string): Waiting[string] | null {
  return read(home)[id] ?? null;
}

const settling = new Set<string>();

async function settle(app: App, id: string): Promise<void> {
  const key = `${app.store.home}:${id}`;
  if (settling.has(key)) return;
  settling.add(key);
  try {
    await settleOne(app, id);
  } finally {
    settling.delete(key);
  }
}

async function settleOne(app: App, id: string): Promise<void> {
  const queued = waiting(app.store.home, id);
  if (queued === null) return;
  const data = store.dataDir(app.store.home);
  const dir = store.scriptDir(data, id);
  let script: Awaited<ReturnType<typeof store.readAsync>>;
  try {
    script = await store.readAsync(dir);
  } catch {
    forget(app.store.home, id);
    return;
  }
  if (projectFor(app, id) !== null || script.edit !== undefined) {
    forget(app.store.home, id);
    return;
  }
  const job = jobs.status(data, id);
  if (job?.running === true) return;
  // Not written yet (still importing, or the build failed and waits for a retry): keep it queued.
  if (script.status !== "ready" || script.builtAt === undefined) return;
  try {
    const made = await importScript(app, id, {});
    // `--hold-narration`: held before its first message, so the agent drafts narration for review instead of voicing it.
    if (queued.hold === true) narrationHold.hold(app.store.home, made.project);
    forget(app.store.home, id);
    diag.info("writer", `${script.title}: its script is written, so its edit was made (${made.project})`);
    if (queued.start && queued.prompt !== undefined) firstPrompt.give(app, made.project, queued.prompt);
  } catch (error) {
    // Kept queued and tried again at the next start: a dropped line or a full disk at this moment isn't a reason the edit is never made.
    diag.warn("writer", `${script.title}: making its edit after writing: ${diag.messageOf(error)}`);
  }
}

/** The running servers, by home (tests run several in one process). */
const apps = new Map<string, App>();
let listening = false;

/** Watches Writer job endings for queued handoffs. */
export function start(app: App): void {
  apps.set(app.store.home, app);
  // One ready while Edit was off is imported now, not left queued for a job ending that already happened.
  for (const id of Object.keys(read(app.store.home))) void settle(app, id);
  if (listening) return;
  listening = true;
  jobs.endedListeners.add((id) => {
    for (const app of apps.values()) void settle(app, id);
  });
}
