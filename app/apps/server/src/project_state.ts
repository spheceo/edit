// What a project has going on, for the `edit` command (#36, #39, #40, Dec 1): one answer to "how is it doing?"
// that needed `/api/projects/<id>/agent`, `/script/job` and the review's state read by hand. Its import and the
// questions it asks the person, its agent's turn (and a first message waiting for its import or a free slot), who
// holds its edit lock, its effects rendering, its export and its share; `edit status` the same for every project in
// flight. And the CLI's reads of a review: the project a review link is, and the notes on it, without taking any.
//
//   GET  /api/host/projects/{id}/state       this project's state (`edit project`)
//   POST /api/host/projects/{id}/answer      {question, value}: answers one of its questions (`edit answer`)
//   GET  /api/host/inflight                  every project with something going on (`edit status`)
//   GET  /api/host/agents                    the agent turns running here, and the ones waiting (`edit agents`)
//   GET  /api/host/review-project?link=      {id, name}: the project a review link (feedback…/r/…) is
//   GET  /api/host/projects/{id}/feedback    its review's notes and the team's own, read only (`edit feedback`)
//   GET  /api/host/note-project?note=        {id, note}: the project a review note is on (`edit feedback done <note>`)
//
// A question is something the app would ask the person and the import waits on (or, laid out already, keeps asking):
// footage it couldn't fetch (another link for it, or go on without it), an import that stopped (try again). Each has
// an id that's the same every time it's asked (its file's short id), so `edit answer <p> <id> <value>` finds it.

import type { App } from "./app.ts";
import { agentCap, budgetOf, turnsRunning } from "./agent_slots.ts";
import * as cloud from "./cloud.ts";
import * as diag from "./diag.ts";
import * as editNotes from "./edit_notes.ts";
import * as effects from "./effects.ts";
import { exportNow } from "./export_steps.ts";
import { reviewCode } from "./finished.ts";
import * as firstPrompt from "./first_prompt.ts";
import { ApiError, bad, notFound } from "./http/errors.ts";
import { isBug } from "./guard.ts";
import { readJson, type Router } from "./http/router.ts";
import * as jobs from "./jobs.ts";
import type { Project } from "./model.ts";
import { fps as fpsOf, mediaOf } from "./project.ts";
import * as reviews from "./reviews.ts";
import * as script from "./script.ts";
import * as seams from "./seams.ts";
import { shortId } from "./short_id.ts";
import * as teachingGate from "./teaching_gate.ts";
import { turnStatus, workingLine } from "./turn_status.ts";

export interface Question {
  /** The same each time it's asked: `edit answer <p> <id> <value>`. */
  id: string;
  kind: "footage" | "import";
  /** What's asked, in a line. */
  asks: string;
  /** What it takes as an answer, in a line. */
  answers: string;
  /** The footage file it's about. */
  file?: string;
}

export interface ProjectState {
  id: string;
  short: string;
  name: string;
  import: { state: string; done: number; total: number; line: string } | null;
  questions: Question[];
  /** `line`: its turn as turn_status.ts says it ("working · 34 min so far · last: “…”"), null when none runs. */
  agent: { running: boolean; since: number | null; line: string | null; queued: number; budget: number | null; first: { at: number; why: string } | null };
  lock: { cloud: boolean; holder: string | null; here: boolean } | null;
  renders: string | null;
  export: { state: string; progress: number; line: string } | null;
  share: string | null;
  /** Waiting on something nobody here has to do (credit, the encoder, a channel's teaching): in words. */
  waiting: string[];
}

const pct = (fraction: number) => `${Math.round(Math.max(0, Math.min(1, fraction)) * 100)}%`;

/** The questions `project`'s import asks the person now. */
export function questionsOf(app: App, project: Project): Question[] {
  const job = app.scripts.get(project.id);
  const out: Question[] = [];
  if (job !== null && job.state === "waiting") {
    for (const file of job.files.filter((one) => one.state === "failed")) {
      const name = file.name ?? script.footageLabel(project, file.file);
      out.push({
        id: shortId(file.file),
        kind: "footage",
        file: file.file,
        asks: `“${name}” couldn't be fetched${file.error ? ` (${file.error.replace(/\s+/gu, " ").slice(0, 160)})` : ""}: is there another link for it, or should the edit go on without it?`,
        answers: "another link (a Drive file or YouTube video of the same recording), or skip (its parts laid out as black cards)",
      });
    }
  }
  if (job === null || job.state === "done") {
    for (const one of script.unansweredFiles(project)) {
      out.push({
        id: shortId(one.file),
        kind: "footage",
        file: one.file,
        asks: `Laid out without “${one.name}” (${one.why}): its parts are black cards. Is there another link for it?`,
        answers: "another link (fills its cards in place), or keep (they stay black)",
      });
    }
  }
  if (job !== null && job.state === "failed" && !app.scripts.working(project.id)) {
    out.push({ id: "import", kind: "import", asks: `The import stopped: ${job.error ?? "it failed"}.`, answers: "retry" });
  }
  return out;
}

/** What the import is doing, in a line, with its files in. */
function importOf(app: App, project: Project): ProjectState["import"] {
  const job = app.scripts.get(project.id);
  if (job === null) return null;
  const total = job.files.length;
  const done = job.files.filter((file) => file.state === "done").length;
  const fetching = job.files.filter((file) => file.state === "downloading" || file.state === "cutting");
  const bytes = fetching.reduce((sum, file) => sum + file.bytes, 0);
  const of = fetching.reduce((sum, file) => sum + (file.total ?? 0), 0);
  const line =
    job.state === "done"
      ? "imported"
      : job.state === "downloading"
        ? `fetching footage: ${done} of ${total} files in${of > 0 ? `, ${pct(bytes / of)} of the rest` : ""}`
        : job.state === "waiting"
          ? job.files.some((file) => file.state === "failed")
            ? "waiting for an answer (edit answer)"
            : `waiting: ${job.error ?? "it carries on by itself"}`
          : job.state === "failed"
            ? `stopped: ${job.error ?? "it failed"}`
            : job.state;
  return { state: job.state, done, total, line };
}

/** The project's cloud lock: who holds it (from the cloud's list, `holders`), and whether that's this machine. */
function lockOf(id: string, holders: Map<string, { holder: string | null; here: boolean }> | null): ProjectState["lock"] {
  if (holders === null) return null;
  const one = holders.get(id);
  if (one === undefined) return { cloud: false, holder: null, here: true };
  return { cloud: true, holder: one.holder, here: one.here };
}

/** Who holds each cloud project's lock, by id (null: the cloud can't be read now). */
export async function holdersNow(app: App): Promise<Map<string, { holder: string | null; here: boolean }> | null> {
  try {
    const listed = (await (await import("./cloud_projects.ts")).list(app)) as { on?: boolean; projects?: { id: string; holder?: string | null; here?: boolean }[] };
    if (listed.on !== true || listed.projects === undefined) return null;
    return new Map(listed.projects.map((one) => [one.id, { holder: one.holder ?? null, here: one.here === true }]));
  } catch (error) {
    diag.warn("host", `reading the cloud's locks: ${diag.messageOf(error)}`);
    return null;
  }
}

/** `id`'s state now (`holders`: the cloud's locks, read once for many projects). */
export async function stateOf(app: App, id: string, holders: Map<string, { holder: string | null; here: boolean }> | null): Promise<ProjectState | null> {
  const live = app.store.get(id);
  if (live === null) return null;
  const project = live.project;
  const panel = seams.agentPanel(app);
  let running = false;
  let since: number | null = null;
  let queued = 0;
  try {
    const chat = panel.chat(id) as { running?: boolean; entries?: { kind?: string; at?: number }[]; queue?: unknown[] };
    running = chat.running === true;
    queued = chat.queue?.length ?? 0;
    if (running) since = [...(chat.entries ?? [])].reverse().find((entry) => entry.kind === "user")?.at ?? null;
  } catch {
    // No agent here (tests).
  }
  const first = firstPrompt.waitingAll(app).find((one) => one.project === id) ?? null;
  const waiting: string[] = [];
  const job = app.scripts.get(id);
  if (job?.state === "waiting" && !job.files.some((file) => file.state === "failed") && job.error) waiting.push(job.error);
  if (first !== null && (await teachingGate.stillWaiting(project).catch(() => false))) waiting.push("its first message waits for its channel to be taught");
  else if (first !== null && first.why !== null) waiting.push(`its first message waits for an agent slot: ${first.why}`);
  let exporting: ProjectState["export"] = null;
  try {
    const row = exportNow(app, id);
    if (row !== null && (row.state === "queued" || row.state === "running")) {
      exporting = { state: row.state, progress: row.progress, line: row.state === "queued" ? (row.waiting ?? "queued") : (row.phase ?? `exporting ${pct(row.progress)}`) };
    }
  } catch {
    // No exports here (tests).
  }
  let share: string | null = null;
  try {
    share = (reviews.view(app, id) as { sharing?: string | null }).sharing ?? null;
  } catch {
    share = null;
  }
  return {
    id,
    short: shortId(id),
    name: project.name,
    import: importOf(app, project),
    questions: questionsOf(app, project),
    agent: { running, since, line: running ? workingLine(turnStatus(app, id)) : null, queued, budget: budgetOf(app, id) ?? null, first: first === null ? null : { at: first.at, why: first.why ?? (job !== null && job.state !== "done" ? "waits for its import" : "about to go") } },
    lock: lockOf(id, holders),
    renders: effects.renderingLine(id),
    export: exporting,
    share,
    waiting,
  };
}

/** Whether anything goes on in `state` (or waits on the person). */
export function inFlight(state: ProjectState): boolean {
  return (
    (state.import !== null && state.import.state !== "done") ||
    state.questions.length > 0 ||
    state.agent.running ||
    state.agent.queued > 0 ||
    state.agent.first !== null ||
    state.renders !== null ||
    state.export !== null ||
    state.share !== null
  );
}

/** How far back a project's last change still makes it worth a look for `edit status` (an import, a question). */
const RECENT_MS = 3 * 86_400_000;

/** Every project with something going on here, newest change first. */
export async function inFlightAll(app: App, now = Date.now()): Promise<ProjectState[]> {
  const ids = new Set<string>();
  for (const job of jobs.list(app.store.home).filter(jobs.live)) ids.add(job.project);
  for (const id of turnsRunning(app)) ids.add(id);
  for (const one of firstPrompt.waitingAll(app)) ids.add(one.project);
  try {
    for (const row of app.exports.activity?.() ?? []) if (row.state === "queued" || row.state === "running") ids.add(row.id);
  } catch {
    // No exports here (tests).
  }
  const summaries = app.store.visible();
  for (const summary of summaries) if (now - summary.modified_ms < RECENT_MS) ids.add(summary.id);
  const holders = ids.size === 0 ? null : await holdersNow(app);
  const out: ProjectState[] = [];
  for (const id of ids) {
    const state = await stateOf(app, id, holders).catch(() => null);
    if (state !== null && inFlight(state)) out.push(state);
  }
  const changed = new Map(summaries.map((one) => [one.id, one.modified_ms]));
  return out.sort((a, b) => (changed.get(b.id) ?? 0) - (changed.get(a.id) ?? 0));
}

/** Answers question `question` of project `id` with `value`, as the app's buttons would; what was done, in a line. */
export async function answer(app: App, id: string, question: string, value: string): Promise<string> {
  const live = app.store.get(id);
  if (live === null) throw notFound("no such project");
  const asked = questionsOf(app, live.project);
  const found = asked.find((one) => one.id === question.trim().toLowerCase());
  if (found === undefined) throw bad(asked.length === 0 ? "Nothing is asked of this project now." : `No question ${question} here: ${asked.map((one) => one.id).join(", ")}.`);
  const said = value.trim();
  await app.store.mayWrite(id);
  if (found.kind === "import") {
    if (!/^(retry|again|yes)$/iu.test(said)) throw bad("Answer retry to start the import again.");
    void script.start(app, id, false);
    return "the import starts again";
  }
  const file = found.file!;
  if (/^(skip|keep|black|without|no)$/iu.test(said)) {
    await script.skipFootage(app, id, file);
    return script.laidOut(live.project) ? "its parts stay black" : "going on without it: its parts are laid out as black cards";
  }
  if (!/^https?:\/\//iu.test(said)) throw bad(`Answer with another link (a Drive file or YouTube video), or skip.`);
  await script.replaceFootage(app, id, file, said);
  return "fetching it from the new link";
}

/** The agent turns running here and the ones waiting for this machine (first messages), with the cap. */
export function agentsHere(app: App): { cap: number; running: { project: string; short: string; name: string; since: number | null; line: string; budget: number | null }[]; waiting: { project: string; short: string; name: string; since: number; why: string }[] } {
  const named = (id: string) => app.store.get(id)?.project.name ?? id;
  const running = turnsRunning(app).map((project) => {
    const turn = turnStatus(app, project);
    return { project, short: shortId(project), name: named(project), since: turn.since, line: workingLine(turn), budget: budgetOf(app, project) ?? null };
  });
  const waiting = firstPrompt.waitingAll(app).map((one) => {
    const job = app.scripts.get(one.project);
    const why = one.why ?? (job !== null && job.state !== "done" ? "its import first" : "about to start");
    return { project: one.project, short: shortId(one.project), name: named(one.project), since: one.at, why };
  });
  return { cap: agentCap(), running, waiting };
}

/** The project a review link is: one shared from here, else the team's open reviews (its id is the review's source). */
export async function reviewProject(app: App, link: string): Promise<{ id: string; name: string }> {
  const code = reviewCode(link.trim());
  if (code === null) throw bad("That isn't a review link (feedback…/r/…).");
  for (const [id, shared] of Object.entries(reviews.read(app.store.home).shared)) {
    if (reviewCode(shared.url) === code) return { id, name: app.store.get(id)?.project.name ?? id };
  }
  if (cloud.enabled()) {
    const rows = (await cloud.query("reviews:open", {})) as { sourceId?: string; url?: string; title?: string }[];
    const row = rows.find((one) => typeof one.url === "string" && reviewCode(one.url) === code);
    if (row !== undefined && typeof row.sourceId === "string") return { id: row.sourceId, name: app.store.get(row.sourceId)?.project.name ?? row.title ?? row.sourceId };
  }
  throw notFound("No project of Edit's has that review link (only a video shared for review from Edit has one).");
}

export interface FeedbackNote {
  id: string;
  /** "review" (on the review link) or "app" (the team's own, left in Edit). */
  on: "review" | "app";
  /** Seconds into the edit now (its note followed its footage), null when it's on no moment. */
  at: number | null;
  /** The footage on top there: its media's name. */
  clip: string | null;
  author: string;
  text: string;
  status: string;
  replies: { author: string; text: string }[];
  fix: string | null;
}

/** `id`'s notes, read only: the review's (its open ones first in time) and the team's own in Edit. Nothing is taken. */
export async function feedbackOf(app: App, id: string): Promise<FeedbackNote[]> {
  const live = app.store.get(id);
  if (live === null) throw notFound("no such project");
  const project = live.project;
  const fps = fpsOf(project);
  const clipAt = (frame: number | null) => {
    if (frame === null) return null;
    const clip = editNotes.footageAt(project, frame);
    return clip === null ? null : (clip.name ?? mediaOf(project, clip.media)?.name ?? null);
  };
  type ViewNote = { id: string; author?: string; text: string; status: string; reply_to: string | null; frame: number | null; fix: { summary: string } | null; unfixed: string | null };
  const notes = ((reviews.view(app, id) as { notes?: ViewNote[] }).notes ?? []).filter((note) => note.text !== undefined);
  const out: FeedbackNote[] = notes
    .filter((note) => note.reply_to === null)
    .map((note) => ({
      id: note.id,
      on: "review" as const,
      at: note.frame === null ? null : Math.round((note.frame / fps) * 10) / 10,
      clip: clipAt(note.frame),
      author: note.author ?? "",
      text: note.text,
      // By how it stands on the review first: a note done there is done, whatever was written on it before (#41:
      // notes fixed after a stopped turn still carried its "didn't get to this note" and read as left open).
      status: note.status !== "open" ? note.status : note.fix !== null ? "fixed here, not shared yet" : note.unfixed !== null ? `left open: ${note.unfixed}` : "open",
      replies: notes.filter((reply) => reply.reply_to === note.id).map((reply) => ({ author: reply.author ?? "", text: reply.text })),
      fix: note.fix?.summary ?? null,
    }));
  if (cloud.enabled()) {
    try {
      for (const note of await editNotes.list(app, id)) {
        out.push({
          id: `${editNotes.PREFIX}${note.id}`,
          on: "app",
          at: Math.round((note.now / fps) * 10) / 10,
          clip: clipAt(note.now),
          author: note.by?.name ?? "",
          text: note.text,
          status: note.status === "left" ? `left open: ${note.reason ?? ""}` : note.status === "sent" ? "with the agent" : note.status === "queued" ? "open" : note.status,
          replies: [],
          fix: note.fix?.summary ?? null,
        });
      }
    } catch (error) {
      diag.warn("host", `${project.name}: reading the team's notes: ${diag.messageOf(error)}`);
    }
  }
  return out.sort((a, b) => (a.at ?? Infinity) - (b.at ?? Infinity));
}

/** The project a review note is on (its whole id, or a unique start of six letters or more), from what's heard here. */
export function noteProject(app: App, given: string): { id: string; note: string } {
  const id = given.trim().replace(/^\[|\]$/gu, "");
  const notes = Object.values(reviews.read(app.store.home).notes);
  const found = notes.filter((note) => note.id === id);
  const starting = found.length > 0 ? found : id.length >= 6 ? notes.filter((note) => note.id.startsWith(id)) : [];
  const projects = [...new Set(starting.map((note) => note.project))];
  if (projects.length === 1) return { id: projects[0]!, note: starting.length === 1 ? starting[0]!.id : id };
  if (projects.length > 1) throw bad(`${given} could be a note on ${projects.length} projects: give its whole id, or --project`);
  throw notFound(`No review note ${given} is known here: give --project <p> (edit feedback <p> lists its notes).`);
}

export function routes(router: Router<App>): void {
  router
    .get("/api/host/projects/{id}/state", async ({ app, params }) => {
      const id = params.id ?? "";
      const state = await stateOf(app, id, await holdersNow(app));
      if (state === null) throw notFound("no such project");
      return Response.json(state);
    })
    .post("/api/host/projects/{id}/answer", async (context) => {
      const given = await readJson<{ question?: unknown; value?: unknown }>(context);
      if (typeof given?.question !== "string" || typeof given.value !== "string" || given.value.trim() === "") throw bad("question (its id) and value (the answer) are required");
      try {
        return Response.json({ done: await answer(context.app, context.params.id ?? "", given.question, given.value) });
      } catch (error) {
        // The import's own refusals ("That's the only footage in the script…") are the person's to read.
        if (error instanceof ApiError || isBug(error)) throw error;
        throw bad(diag.messageOf(error));
      }
    })
    .get("/api/host/inflight", async ({ app }) => Response.json({ projects: await inFlightAll(app) }))
    // Each running turn with what it runs on and its spend against its budget (agent_models.ts, `edit agents`; #47).
    .get("/api/host/agents", ({ app }) => {
      const here = agentsHere(app);
      return Response.json({ ...here, running: here.running.map((one) => ({ ...one, turn: seams.agentPanel(app).turnUse?.(one.project) ?? null })) });
    })
    .get("/api/host/note-project", ({ app, query }) => Response.json(noteProject(app, query.get("note") ?? "")))
    .get("/api/host/review-project", async ({ app, query }) => Response.json(await reviewProject(app, query.get("link") ?? "")))
    .get("/api/host/projects/{id}/feedback", async ({ app, params }) => Response.json({ notes: await feedbackOf(app, params.id ?? "") }));
}
