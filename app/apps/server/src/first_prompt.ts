// The first message to a project's agent, given when the project is made and
// sent once its import is done, so a new project needs nothing more from
// anyone until it's ready to check (the user, Oct 30: "have the initial prompt
// be included in the importing stage so that once import is done the prompt is
// sent and it's out of your way"). Kept on disk, so a restart doesn't lose it.
// A channel's project not taught yet keeps it until it is, then it goes by
// itself (teaching_gate.ts; Sphe, Nov 16).

import * as fs from "node:fs";
import { join } from "node:path";

import type { App } from "./app.ts";
import * as agentSlots from "./agent_slots.ts";
import * as diag from "./diag.ts";
import { writeAtomic } from "./files.ts";
import { ApiError, bad } from "./http/errors.ts";
import { readJson, type Router } from "./http/router.ts";
import * as seams from "./seams.ts";
import * as teachingGate from "./teaching_gate.ts";
import * as trace from "./trace.ts";

/** How often waiting prompts are looked at. */
const EVERY_MS = 5_000;

type Waiting = Record<string, { text: string; at: number }>;

const fileOf = (home: string) => join(home, "first-prompts.json");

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

/** Notes `text` as `project`'s first message, sent when its import is done (now, if there's none). */
export function give(app: App, project: string, text: string): void {
  write(app.store.home, { ...read(app.store.home), [project]: { text, at: Date.now() } });
  void sendReady(app);
}

/** The first message still waiting for `project`'s import, if any. */
export function waiting(app: App, project: string): string | null {
  return read(app.store.home)[project]?.text ?? null;
}

/** Why each waiting first message was last held for an agent slot ("" when it wasn't). */
const held = new Map<string, string>();

/** Every first message still waiting, oldest first: its project, since when, and why it hasn't gone (null: its import). */
export function waitingAll(app: App): { project: string; text: string; at: number; why: string | null }[] {
  return Object.entries(read(app.store.home))
    .map(([project, { text, at }]) => ({ project, text, at, why: held.get(project) || null }))
    .sort((a, b) => a.at - b.at);
}

const preparing = new Set<string>();
let sending = false;
/** The projects whose message is said to wait for their channel's teaching (once each, not every 5 s). */
const untaughtSaid = new Set<string>();

/** Sends each waiting message whose project is ready: imported, and its agent not on a turn. */
export async function sendReady(app: App): Promise<void> {
  if (sending) return;
  sending = true;
  try {
    const waitingNow = read(app.store.home);
    for (const [project, { text }] of Object.entries(waitingNow)) {
      const live = app.store.get(project);
      if (live === null) {
        // The project went: its message goes with it.
        forget(app, project);
        continue;
      }
      const job = app.scripts.get(project);
      const key = `${app.store.home}:${project}`;
      if (job?.state !== "voicing") preparing.delete(key);
      else if (!preparing.has(key)) {
        preparing.add(key);
        void import("./clean.ts").then(({ prepareVoicing }) => prepareVoicing(app, live.project))
          .catch((error) => diag.warn("agent", `Preparing footage: ${diag.messageOf(error)}`));
      }
      // Still importing, or waiting on the person (a file it couldn't get, a failure): not yet.
      if (job !== null && job.state !== "done") continue;
      if (live.project.script !== undefined && live.project.script !== null && !seams.script.laidOut(live.project)) continue;
      // A channel not taught yet: the agent doesn't start on the edit until it is.
      if (await teachingGate.stillWaiting(live.project)) {
        if (!untaughtSaid.has(project)) diag.info("agent", `${live.project.name}: its first message waits for its channel to be taught`);
        untaughtSaid.add(project);
        continue;
      }
      untaughtSaid.delete(project);
      const panel = seams.agentPanel(app);
      if ((panel.turn?.(project) ?? (panel.chat(project) as { running?: boolean })).running === true) continue;
      // The machine's agent turns at their most (agent_slots.ts): it starts as one frees, oldest first. The slot is
      // held from here until the turn is running (send returns) or didn't start.
      const slot = agentSlots.takeSlot(app, project);
      held.set(project, "why" in slot ? slot.why : "");
      // Its wait for a slot timed (trace.ts): a job from its first refusal, the turn it starts nested under it.
      let span = waits.get(project);
      if ("why" in slot) {
        if (span === undefined) {
          span = trace.job("task", "first message", { subject: project, title: live.project.name, parent: null });
          waits.set(project, span);
        }
        span.waiting("an agent slot");
        continue;
      }
      span ??= trace.job("task", "first message", { subject: project, title: live.project.name, parent: null });
      waits.delete(project);
      span.working();
      try {
        await app.store.mayWrite(project);
        await trace.within(span, () => panel.send(project, text, null, null));
        span.end();
        diag.info("agent", `${live.project.name}: its import is done, so its first message went to the agent`);
        forget(app, project);
      } catch (error) {
        span.fail(error);
        diag.warn("agent", `${live.project.name}: sending its first message: ${diag.messageOf(error)}; trying again`);
      } finally {
        slot.release();
      }
    }
  } finally {
    sending = false;
  }
}

/** A first message's job while it waits for an agent slot (trace.ts), by project. */
const waits = new Map<string, trace.Span>();

function forget(app: App, project: string): void {
  preparing.delete(`${app.store.home}:${project}`);
  held.delete(project);
  waits.get(project)?.end("cancelled", "the message went without its turn");
  waits.delete(project);
  const now = read(app.store.home);
  delete now[project];
  write(app.store.home, now);
}

export function start(app: App): void {
  const timer = setInterval(() => void sendReady(app), EVERY_MS);
  timer.unref?.();
}

export function routes(router: Router<App>): void {
  router.post("/api/projects/{id}/first-prompt", async (context) => {
    const id = context.params.id ?? "";
    if (context.app.store.get(id) === null) throw new ApiError(404, "no such project");
    const given = await readJson<unknown>(context);
    const text = typeof (given as { text?: unknown } | null)?.text === "string" ? (given as { text: string }).text.trim() : "";
    if (text === "") throw bad("say something");
    give(context.app, id, text);
    return Response.json({ ok: true });
  });
}
