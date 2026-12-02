// One removal of what a re-uploader burned into footage (Sphe, Nov 17): what
// a channel takes out comes from its teaching (removal_lesson.ts: their
// subtitles, their watermarks, their labels and text, each on or off, with
// examples; the camera's stamp always kept), and it all runs on one schedule:
//
//   - as soon as the footage is cut onto the timeline (a script's import, the
//     agent's first cut), 2 s after edits rest, in the background beside the
//     agent's cut-ins and graphics; whenever clips change, only the newly
//     needed seconds go (each worker keeps its pieces by file and seconds, so
//     nothing is done or paid for twice);
//   - two workers, both here and free: their watermarks taken out by the
//     engine (watermark_removal.ts; every footage file looked at once for a
//     mark of its own, kept by source; nothing done where there's none),
//     their subtitles and text under a blur tracked tight over their words
//     (text_blur.ts, through text_removal.ts's plan: only the stretches the
//     agent marked, in every section of the edit);
//   - every piece checked: the engine's automatically (how much of the mark
//     is left), then by the agent (`check_removal`: before and after, it
//     rejects what isn't clean; the blur's with render_frame); a watermark
//     that isn't is done once more, then left as it was, and said;
//   - an export waits for pieces still out ("Removing their text · 3 of 19
//     pieces" among its steps): footage of a channel taught to take theirs out
//     never goes out uncleaned while a piece is coming;
//   - each project's run is one job in the timings (trace.ts, Sphe, Dec 2:
//     "know EXACTLY how long each stage takes"): `edit timeline
//     removal:<project>` shows its plan, each file looked at for its mark,
//     each watermark cell (its wait in the line, what it gave way to, called
//     off), each stretch tracked for the blur, each finder read with Claude's
//     look, every strip, track and box uploaded and every clip laid; `edit
//     timings --category removal` the same over every run. A run begins with
//     the plan that queued its first piece (a plan that queues nothing is no
//     run) and ends once nothing has been out for a moment, with its pieces
//     cleaned, failed and waiting counted.

import * as accounts from "./accounts.ts";
import type { App } from "./app.ts";
import * as background from "./background.ts";
import * as cloud from "./cloud.ts";
import * as cloudProjects from "./cloud_projects.ts";
import * as failure from "./failure.ts";
import * as jobs from "./jobs.ts";
import * as burned from "./burned_subtitles.ts";
import { readyWaits } from "./broll.ts";
import { ApiError, json } from "./http/errors.ts";
import { readJson, type Router } from "./http/router.ts";
import * as cloudMedia from "./cloud_media.ts";
import * as diag from "./diag.ts";
import * as found from "./found.ts";
import { image, registerTool, text, type Content, type ToolCall } from "./mcp/registry.ts";
import { framingAt } from "./frames_fill.ts";
import type { Media, Project, VideoClip } from "./model.ts";
import { clipEnd, fps as fpsOf, trackOf } from "./project.ts";
import { isOverlay } from "./clean_strips.ts";
import * as asks from "./removal_asks.ts";
import * as removal from "./removal_lesson.ts";
import * as reuseOwner from "./reuse_owner.ts";
import * as priority from "./removal_priority.ts";
import * as sections from "./removal_sections.ts";
import { EDIT_EVENT } from "./edit_event.ts";
import * as seams from "./seams.ts";
import * as textBlur from "./text_blur.ts";
import * as textRemoval from "./text_removal.ts";
import * as tools from "./tools.ts";
import * as trace from "./trace.ts";
import * as watermarkRemoval from "./watermark_removal.ts";

/** How long an export waits for pieces still out; how soon after the server starts its work resumes. */
export const timing = { exportWaitMs: 3 * 3_600_000, restMs: 2000, resumeMs: 15_000, watchMs: 2000, wakeEveryMs: 3000 };

/** Projects whose work resumes when the server starts: those changed within this. */
const RESUME_WITHIN_MS = 14 * 86_400_000;

/**
 * Picks the work up again after the server starts (a restart, an update):
 * every recent project whose channel's lesson (or what was asked there) takes
 * something out is brought up to date, one after another, as an edit would.
 * Pieces cut short by the stop were never kept, so they're done again; kept
 * ones are laid from the shelf, never made twice (Nov 17, Sphe's M4: after a
 * restart at 15:26 nothing resumed until an edit).
 */
export async function resume(app: App): Promise<number> {
  await removal.refresh().catch(() => {});
  const since = Date.now() - RESUME_WITHIN_MS;
  let count = 0;
  for (const summary of app.store.list()) {
    if (summary.problem !== undefined || summary.modified_ms < since || summary.clips === 0) continue;
    const project = app.store.get(summary.id)?.project;
    if (project === undefined || !project.channel || asks.isUnchangedFromCloud(app.store.home, summary.id, project) || asks.inForce(removal.lessonOf(project), app.store.home, summary.id) === null) continue;
    count += 1;
    await ensure(app, summary.id).catch((error: unknown) => diag.warn("removal", `${summary.id}: resuming: ${diag.messageOf(error)}`));
  }
  if (count > 0) diag.info("removal", `resumed ${count} project(s) taught to take theirs out`);
  return count;
}

/**
 * Brings `id`'s removal up to date with its channel's lesson: each part taught
 * started on what the timeline newly shows. Nothing for a channel taught
 * nothing (theirs left, ours off them).
 */
export function ensure(app: App, id: string): Promise<void> {
  const run = (ensuring.get(id) ?? Promise.resolve()).then(() => ensureNow(app, id));
  const settled = run.catch(() => {});
  ensuring.set(id, settled);
  void settled.finally(() => {
    if (ensuring.get(id) === settled) ensuring.delete(id);
  });
  return run;
}

/** Each project's plan under way (`ensure`), the next one after it. */
const ensuring = new Map<string, Promise<void>>();

async function ensureNow(app: App, id: string): Promise<void> {
  const live = app.store.get(id);
  if (live === null) return;
  // Opened from the cloud with removal already done elsewhere and not re-cut here: stay quiet on open, resume, and export.
  if (asks.isUnchangedFromCloud(app.store.home, id, live.project)) return;
  // A cloud project this computer isn't editing: nothing is done or laid now, and it's brought up to date once this
  // computer takes it (`heldBack`, Dec 1, #35).
  const why = heldBack(app, id);
  if (why?.why === "project") {
    holdBack(app, id, why);
    return;
  }
  // A Reuse link to someone else's upload is a source played whole: planned as any footage (reuse_owner.ts).
  await reuseOwner.check(app, id).catch((error: unknown) => diag.warn("removal", `${id}: checking whose its Reuse links are: ${diag.messageOf(error)}`));
  await removal.refresh();
  // The parts that run by themselves, and those asked for here (a part taught to wait for an ask does nothing until then).
  const lesson = asks.inForce(removal.lessonOf(live.project), app.store.home, id);
  const marks = lesson?.remove.watermarks === true;
  const blurs = removal.kinds(lesson).blur.length > 0;
  // Signed out with its footage only in the cloud: waits for the sign-in (#23), but only when there's removal to do.
  // A project the person stopped, or with nothing to take out, never waits on one: until Dec 2 its export was held
  // "Sign in to Edit to go on" for removal that wasn't going to run (CI, text_blur_travel's Stop scenario).
  if (why !== null && (marks || blurs)) {
    holdBack(app, id, why);
    return;
  }
  waiting.delete(id);
  // The plan: a stage of the run under way, or, with none, the start of the one it opens by queuing a piece (`runOf`);
  // nothing in the timings when it queues nothing (every edit of a taught project plans).
  const run = active.get(id);
  const began = performance.now();
  if (run === undefined) planningSince.set(id, Date.now());
  try {
    const plan = async () => {
      if (marks) await watermarkRemoval.ensure(app, id);
      if (blurs) await textRemoval.ensure(app, id);
    };
    if (run !== undefined) await trace.within(run.job, () => trace.step("plan", plan, priority.SILENT));
    else await trace.within(null, plan);
    noteRun(app, id);
  } finally {
    if (run === undefined) planningSince.delete(id);
  }
  // A run it opened: the plan, its first stage, told now it's known to be one.
  const opened = run === undefined ? active.get(id) : undefined;
  if (opened !== undefined) opened.job.record("plan", performance.now() - began);
}

/** Each project's plan under way with no run open, since when (`runOf`: a run it opens begins with it). */
const planningSince = new Map<string, number>();

// ---------------------------------------------------------------------------
// Waiting for a sign-in, or for this computer to edit the project (Dec 1, #23 and #35)

/** Projects whose removal waits, and on what: a sign-in, or this computer to be the one editing the cloud project. */
const waiting = new Map<string, { why: "signin" | "project"; said: string; since: number; pieces: boolean; refused: boolean }>();
/** How often a waiting project is looked at again (besides a sign-in, which wakes them all at once). */
export const waitTiming = { everyMs: 15_000, refusedMs: 5 * 60_000 };
let waitTimer: ReturnType<typeof setInterval> | null = null;
let waitApp: App | null = null;

/**
 * Why project `id`'s removal can't go on here now, or null: signed out with footage only the cloud has (every piece
 * would be refused "Sign in to Edit (401)" and, until Dec 1, kept failed: "its watermark stays", #23), or a cloud
 * project this computer doesn't hold (Edit's own work never takes its lock: kenobi, restarted, took SMART Cops from
 * mandalorian mid-export, #35).
 */
export function heldBack(app: App, id: string): { why: "signin" | "project"; said: string } | null {
  const refusal = cloudProjects.cloudOf(app)?.backgroundRefusal(id) ?? null;
  if (refusal === "signed out") return { why: "signin", said: textBlur.WAITING_FOR_SIGN_IN };
  if (refusal !== null) return { why: "project", said: `waiting for this computer to edit it (${refusal})` };
  const project = app.store.get(id)?.project;
  if (project !== undefined && project.media.some((one) => textBlur.needsSignIn(app.store.cacheDir(), one))) return { why: "signin", said: textBlur.WAITING_FOR_SIGN_IN };
  return null;
}

/**
 * Notes `id` as waiting (once), and looks at it again by itself until it can go on. `pieces`: pieces of it wait (a
 * worker said so), not only its next look (a restart's resume of a project nobody here has open).
 */
function holdBack(app: App, id: string, held: { why: "signin" | "project"; said: string }, pieces = false): void {
  const was = waiting.get(id);
  if (was?.why !== held.why) diag.info("removal", `${id}: its removal waits: ${held.said}`);
  // Refused its sign-in while one is kept (being renewed, or cut off): not looked at again on every beat (`lookAgain`).
  waiting.set(id, { ...held, since: was?.since ?? Date.now(), pieces: pieces || was?.pieces === true, refused: held.why === "signin" && cloud.enabled() });
  waitApp = app;
  if (waitTimer === null) {
    waitTimer = setInterval(() => lookAgain("looked at again"), waitTiming.everyMs);
    waitTimer.unref?.();
  }
}

/** Each waiting project that can go on now is brought up to date (a sign-in, this computer taking the project). */
function lookAgain(why: string): void {
  const app = waitApp;
  if (app === null) return;
  for (const id of [...waiting.keys()]) {
    if (app.store.get(id) === null) {
      waiting.delete(id);
      continue;
    }
    if (heldBack(app, id) !== null) continue;
    // Refused its sign-in while one is kept (being renewed, or cut off): tried again at the next sign-in, or in a few
    // minutes, never every look into the same refusal.
    const wait = waiting.get(id)!;
    if (wait.refused && why !== "signed in" && Date.now() - wait.since < waitTiming.refusedMs) continue;
    waiting.delete(id);
    diag.info("removal", `${id}: its removal goes on (${why})`);
    void ensure(app, id).catch((error: unknown) => diag.warn("removal", `${id}: ${diag.messageOf(error)}`));
  }
  if (waiting.size === 0 && waitTimer !== null) {
    clearInterval(waitTimer);
    waitTimer = null;
  }
}

/** Removal under way and waiting, as `edit jobs` lists it beside the job table (jobs.ts `show`). */
function shown(): jobs.Shown[] {
  const out: jobs.Shown[] = [];
  const now = Date.now();
  // A project nobody here has open is listed only when pieces of it wait: every recent one waits so after a restart.
  for (const [id, wait] of waiting) if (wait.why === "signin" || wait.pieces) out.push({ key: `removal:${id}`, kind: "removal", project: id, state: "waiting", why: wait.said, updated_ms: wait.since });
  for (const id of active.keys()) {
    if (waiting.has(id)) continue;
    const { done, out: left, waiting: held } = progressOf(id);
    if (left === 0 && held === 0) continue;
    out.push({ key: `removal:${id}`, kind: "removal", project: id, state: left > 0 ? "running" : "waiting", step: `${done} of ${done + left + held} pieces`, ...(left === 0 ? { why: textBlur.WAITING_FOR_SIGN_IN } : {}), updated_ms: active.get(id)?.startedAt ?? now });
  }
  return out;
}

/**
 * What a project's lesson says of marks: where a source's is (its example's
 * box), what's kept (never a mark), and the seconds of each file to look at
 * (all the timeline shows when watermarks run by themselves, else what was
 * asked for).
 */
function hintsOf(app: App, id: string): watermarkRemoval.Hints {
  const project = app.store.get(id)?.project;
  const lesson = project === undefined ? null : removal.lessonOf(project);
  const shown = (lesson?.examples ?? []).filter((one) => one.kind === "watermarks" && one.action === "remove" && one.box !== undefined && one.from !== undefined);
  return {
    hint: (source) => shown.find((one) => one.from!.source === source)?.box ?? null,
    keep: removal.keepBoxes(lesson),
    scope: (media, seconds) => asks.scope(lesson, app.store.home, id, "watermarks", media, seconds),
  };
}

watermarkRemoval.hintsFor.project = hintsOf;
/**
 * Pieces out (queued or being done), done, and waiting (for a sign-in, or this computer to edit the project), of both
 * workers, for the line and the export's step. Only those out are work running here (busy.ts): a wait keeps nothing awake.
 * Watermark cells out are counted from the queue itself (watermark_removal.ts `outOf`): one stopped or called off is
 * never out, whatever its note says.
 */
export function progressOf(id: string): { done: number; out: number; waiting: number } {
  const marks = watermarkRemoval.piecesOf(id);
  // A file still being looked at for its mark counts as out: its pieces aren't known yet.
  const blurs = textBlur.piecesOf(id);
  // A file the finder is still reading counts as out too: its stretches aren't known yet (found.ts).
  const out = watermarkRemoval.outOf(id) + watermarkRemoval.lookingAt(id) + textBlur.outOf(id) + found.outOf(id) + (textRemoval.planningAfterRead(id) ? 1 : 0);
  const done = marks.filter((one) => one.state === "done" || one.state === "none").length + blurs.filter((one) => one.state === "done").length;
  const held = marks.filter((one) => one.state === "waiting").length + textBlur.waitingOf(id);
  return { done, out, waiting: held };
}

/** What `progressOf`'s out is made of, for the removal line's detail: which part an export still waits on. */
export function outParts(id: string): Record<string, number | string[]> {
  return {
    marks: watermarkRemoval.outOf(id),
    looks: watermarkRemoval.lookingAt(id),
    blur: textBlur.outOf(id),
    finder: found.outOf(id),
    planning: textRemoval.planningAfterRead(id) ? 1 : 0,
  };
}

/** The export's step while pieces are out: "3 of 19 pieces" (null when none is). */
export function exportLine(id: string): string | null {
  const { done, out } = progressOf(id);
  return out === 0 ? null : `Removing their text · ${done} of ${done + out} pieces`;
}

export async function waitForPieces(app: App, id: string, limitMs = timing.exportWaitMs, signal?: AbortSignal): Promise<void> {
  // An export asked for here of a project nobody here edits: it's the person's own (an export, a share), so the
  // project is taken as an edit here would take it, its removal then going on (Edit's own work alone never does, #35).
  if (heldBack(app, id)?.why === "project") await app.store.mayWrite(id).catch((error: unknown) => diag.info("removal", `${id}: its removal stays as it is for this export: ${diag.messageOf(error)}`));
  await ensure(app, id).catch((error: unknown) => diag.warn("removal", `${id}: ${diag.messageOf(error)}`));
  // While it waits, its pieces are taken ahead of projects nobody waits on (removal_priority.ts).
  const release = priority.waitedOn(id);
  try {
    // A wait of whatever waits (an export's): for this project's removal pieces still out.
    if (progressOf(id).out > 0) await trace.wait("their text and marks taken out", () => waitForOut(id, limitMs, signal), { attrs: { pieces: progressOf(id).out } });
    else await waitForOut(id, limitMs, signal);
  } finally {
    release();
  }
}

async function waitForOut(id: string, limitMs: number, signal?: AbortSignal): Promise<void> {
  const started = Date.now();
  for (;;) {
    const now = progressOf(id);
    // Pieces only a sign-in lets go on (or the whole project's removal waiting on one): the export waits for the
    // sign-in too and goes by itself then (failure.ts "signin"), never out with their watermark in it (#23).
    if (now.out === 0 && (waiting.get(id)?.why === "signin" || (now.waiting > 0 && !cloud.enabled()))) throw new failure.SignedOut("Sign in to Edit to go on: their watermarks and text are taken out once you're signed in, then it exports.");
    if (now.out === 0) break;
    if (signal?.aborted === true) throw new Error("cancelled while waiting for their text to be taken out");
    // The quick look an export takes in its request: said "still rendering", it waits on in the background (routes.ts `whenReady`).
    if (limitMs <= 10_000 && Date.now() - started > limitMs) throw new Error("still rendering: their text is being taken out of the footage");
    if (Date.now() - started > Math.max(limitMs, timing.exportWaitMs)) {
      throw new Error("Their text is still being taken out of the footage; export again once the chat says it is done.");
    }
    await Bun.sleep(1000);
  }

}

// ---------------------------------------------------------------------------
// The agent's look at each piece

/**
 * Pieces the agent has looked at (it says what isn't clean in the same call, or a later one), by project and the
 * strip each came back as: another project's piece of the same footage, or the same piece done again, is shown too.
 */
const looked = new Set<string>();

/**
 * Before and after of one strip (shares `box` of the footage, from its file's
 * second `at`): the footage's frame and the same frame with the strip laid,
 * cropped round the box, side by side.
 */
async function beforeAfter(app: App, footage: Media, strip: Media, at: number): Promise<Uint8Array> {
  const input = await cloudMedia.originalInput(app.store.cacheDir(), footage);
  const [x0, y0, x1, y1] = strip.cleans!.box;
  const [w, h] = [footage.width || 1920, footage.height || 1080];
  const even = (value: number) => Math.max(2, Math.round(value / 2) * 2);
  const [bx, by, bw, bh] = [even(x0 * w), even(y0 * h), even((x1 - x0) * w), even((y1 - y0) * h)];
  const into = Math.max(0, at - strip.cleans!.from);
  const filter = [
    `[0:v]scale=${w}:${h},split[o1][o2];`,
    `[1:v]split[s1][s2];[s1]crop=iw:ih/2:0:0[p];[s2]crop=iw:ih/2:0:ih/2,format=gray[a];[p][a]alphamerge,scale=${bw}:${bh}[pa];`,
    `[o2][pa]overlay=${bx}:${by}:alpha=premultiplied[c];`,
    `[o1]crop=${bw}:${bh}:${bx}:${by}[l];[c]crop=${bw}:${bh}:${bx}:${by}[r];[l][r]hstack,scale='min(1280,iw)':-2`,
  ].join("");
  return tools.run(
    [tools.ffmpeg(), "-hide_banner", "-loglevel", "error", ...tools.urlArgs(input), "-ss", String(at), "-i", input, "-ss", String(into), "-i", strip.path, "-filter_complex", filter, "-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "-"],
    { background: true },
  );
}

/** `check_removal`: the pieces back from removal, each before and after; `reject` the ones that aren't clean. */
async function checkRemoval({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const live = app.store.get(projectId);
  if (live === null) throw new Error(`no project ${projectId}`);
  const out: Content[] = [];
  const said: string[] = [];
  for (const one of Array.isArray(args.reject) ? (args.reject as { piece?: unknown; why?: unknown }[]) : []) {
    const key = typeof one.piece === "string" ? one.piece : "";
    const why = typeof one.why === "string" && one.why.trim() !== "" ? one.why.trim() : "the agent saw it isn't clean";
    if (key.startsWith("watermark:")) said.push(`${key}: ${await watermarkRemoval.reject(app, projectId, key, why)}`);
    else if (key.startsWith("blur:")) said.push(`${key}: the tracked blur follows their words as read; if it misses some, mark that stretch again tighter`);
    else throw new Error(`no piece ${key}: the pieces are listed by check_removal`);
  }
  const project = app.store.get(projectId)!.project;
  const strips = project.media.filter((one) => one.cleans != null);
  const rows: string[] = [];
  let shown = 0;
  const pieces = [
    ...watermarkRemoval.piecesOf(projectId).map((one) => ({ key: `watermark:${one.media}@${Math.round(one.from * 1000)}`, media: one.media, name: one.name, from: one.from, to: one.to, state: one.state, why: one.error, what: "watermark" as const })),
    // The tracked blur's stretches: looked at with render_frame (nothing to compare), never rejected here.
    ...textBlur.piecesOf(projectId).map((one) => ({ key: one.key, media: one.media, name: one.name, from: one.from, to: one.to, state: one.state, why: one.why, what: "blur" as const })),
  ];
  for (const piece of pieces) {
    rows.push(`${piece.key} · ${piece.name} ${Math.round(piece.from)}–${Math.round(piece.to)} s · ${piece.what} · ${piece.state}${piece.why ? ` (${piece.why})` : ""}`);
    if (shown >= 4) continue;
    const strip = strips.find((one) => one.cleans!.media === piece.media && one.cleans!.what === piece.what && Math.abs(one.cleans!.from - piece.from) < 0.01);
    const footage = project.media.find((one) => one.id === piece.media);
    if (strip === undefined || footage === undefined) continue;
    const seen = `${projectId}|${piece.key}|${strip.id}`;
    if (looked.has(seen)) continue;
    const at = Math.min(piece.to - 0.5, piece.from + (piece.to - piece.from) / 2);
    try {
      out.push(...image(await beforeAfter(app, footage, strip, at), `${piece.key} at ${Math.round(at)} s of ${piece.name}: before (left), after (right)`));
      looked.add(seen);
      shown += 1;
    } catch (error) {
      diag.warn("removal", `${projectId}: looking at ${piece.key}: ${diag.messageOf(error)}`);
    }
  }
  const head =
    pieces.length === 0
      ? "Nothing has come back from removal yet (it runs by itself as footage is cut; get_edit_context says when pieces are out)."
      : `${rows.join("\n")}\n\nCompare the watermark before (left) and after (right). Check that the mark is gone and the camera stamp and picture are intact. Reject a watermark piece that needs another try (reject: [{piece, why}]). For tracked blurs, check that they cover the words throughout the stretch. Mark any missed seconds with start_removal.`;
  return [...text([...said, head].filter(Boolean).join("\n\n")), ...out];
}

registerTool("check_removal", checkRemoval);

/** The source seconds of each footage file the timeline shows between `from` and `to` (timeline seconds). */
export const shownBetween = textRemoval.shownBetween;

/**
 * `start_removal`: what the person asked to have taken out, now (a part the
 * lesson says runs only when asked, or one not taught at all): the whole
 * project, some footage files, a case, the intro (removal_sections.ts), or a
 * stretch of the timeline. Kept (removal_asks.ts) and started at once; its
 * pieces are checked and counted as any others.
 */
async function startRemoval({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const live = app.store.get(projectId);
  if (live === null) throw new Error(`no project ${projectId}`);
  const project = live.project;
  await removal.refresh();
  const lesson = removal.lessonOf(project);
  if (args.marks !== undefined || args.unmark !== undefined) return markRemoval(app, projectId, args);
  if (args.stop === true) return stopRemoval(app, projectId, args);
  const given = Array.isArray(args.kinds) ? (args.kinds as unknown[]) : [];
  if (given.some((kind) => !removal.KINDS.includes(kind as removal.Kind))) throw new Error('kinds are "subtitles", "watermarks" and "text"');
  // What the person didn't name: the parts taught to wait for an ask, else every part taught.
  const waiting = removal.KINDS.filter((kind) => lesson?.remove[kind] === true && lesson.when[kind] === "asked");
  const taught = removal.KINDS.filter((kind) => lesson?.remove[kind] === true);
  const kinds = given.length > 0 ? (given as removal.Kind[]) : waiting.length > 0 ? waiting : taught;
  if (kinds.length === 0) throw new Error('say what to take out: kinds ["subtitles", "watermarks", "text"] (nothing is taught for this channel)');
  const ids = Array.isArray(args.media) ? (args.media as unknown[]).filter((one): one is string => typeof one === "string") : [];
  for (const one of ids) {
    const media = project.media.find((m) => m.id === one);
    if (media === undefined || media.kind !== "video" || media.cleans != null || media.effect != null) throw new Error(`${one} isn't a footage file of this project`);
  }
  // A case or the intro: its stretch of the timeline, as removal_sections finds the edit's sections.
  const number = typeof args.case === "number" && Number.isInteger(args.case) && args.case >= 1 ? args.case : null;
  if (args.case !== undefined && args.case !== null && number === null) throw new Error("case is the case's number, from 1");
  let stretch: [number, number] | null = null;
  let said: string | undefined;
  if (number !== null || args.intro === true) {
    stretch = sections.stretchOf(project, number ?? "intro");
    const cases = sections.parts(project).filter((part) => part.case !== null).length;
    if (stretch === null) throw new Error(number === null ? "this edit has no intro it can tell (no script on the timeline): say from/to" : `this edit has no case ${number}: it has ${cases === 1 ? "one" : cases} (get_edit_context's removal lists them)`);
    said = number === null ? "the intro" : sections.isCompilation(project) ? `case ${number}` : "the case";
  }
  const from = stretch?.[0] ?? (typeof args.from === "number" ? args.from : null);
  const to = stretch?.[1] ?? (typeof args.to === "number" ? args.to : null);
  let scope: asks.Ask["media"];
  if (args.whole === true) scope = "all";
  else if (from !== null || to !== null) {
    // What's on the timeline there, a finished video of ours reused included: the person pointed at it.
    const between = shownBetween(project, from ?? 0, to ?? Number.MAX_SAFE_INTEGER / 1e6, true);
    scope = Object.fromEntries([...between].filter(([id]) => ids.length === 0 || ids.includes(id)));
  } else if (ids.length > 0) scope = Object.fromEntries(ids.map((id) => [id, "all" as const]));
  else throw new Error("say where: whole: true (the whole project, as it grows), case (its number), intro: true, media (footage files), or from/to (timeline seconds)");
  if (scope !== "all" && Object.keys(scope).length === 0) throw new Error("no footage is on the timeline there");
  const names = scope === "all" ? "the whole project" : (said ?? Object.keys(scope).map((id) => project.media.find((m) => m.id === id)?.name ?? id).join(", "));
  asks.add(app.store.home, projectId, { at: Date.now(), kinds, media: scope });
  await ensure(app, projectId);
  const words: Record<removal.Kind, string> = { subtitles: "their subtitles", watermarks: "their watermarks", text: "their labels and other text" };
  const { done, out } = progressOf(projectId);
  return text(
    `Taking ${kinds.map((kind) => words[kind]).join(", ")} out of ${names}, in the background, wherever the footage has them (their subtitles and text under a tight tracked blur, the camera's stamp kept)${out > 0 ? `: ${out} piece${out === 1 ? "" : "s"} out${done > 0 ? `, ${done} done` : ""}` : ""}. ` +
      "Look at pieces with check_removal as they come back (the blur's with render_frame); exports wait for them." +
      (kinds.includes("subtitles") ? " Lay ours with add_subtitles over theirs as usual." : ""),
  );
}

/**
 * start_removal `stop`: the parts the person wants stopped (their watermarks only, say), the rest going on; what's done
 * is kept. Asked again, a part runs on what that ask names.
 */
function stopRemoval(app: App, projectId: string, args: Record<string, unknown>): Content[] {
  const given = Array.isArray(args.kinds) ? (args.kinds as unknown[]) : [];
  if (given.some((kind) => !removal.KINDS.includes(kind as removal.Kind))) throw new Error('kinds are "subtitles", "watermarks" and "text"');
  const kinds = given.length > 0 ? (given as removal.Kind[]) : [...removal.KINDS];
  const said = stop(app, projectId, kinds);
  const words: Record<removal.Kind, string> = { subtitles: "their subtitles", watermarks: "their watermarks", text: "their labels and other text" };
  const { out } = progressOf(projectId);
  return text(
    `Stopped taking ${kinds.map((kind) => words[kind]).join(", ")} out: nothing more is done there, what's done stays${said.kept === undefined ? "" : ` (${said.kept})`}${said.dropped === undefined ? "" : `; ${said.dropped}`}${out > 0 ? `; ${out} piece${out === 1 ? "" : "s"} of the rest still out` : ""}. ` +
      "It starts again only when someone asks (start_removal on what they point to).",
  );
}

/**
 * The agent's in and out points (start_removal `marks`, `unmark`), for a
 * channel taught to take their text out: timeline stretches where it saw
 * their text, kept as the source seconds of each footage file shown there
 * (so a re-cut keeps them), and only those get the tracked blur.
 */
async function markRemoval(app: App, projectId: string, args: Record<string, unknown>): Promise<Content[]> {
  const project = app.store.get(projectId)!.project;
  if (!textRemoval.marksOnly(project)) throw new Error("this channel isn't taught to take their text out: ask with start_removal on what the person points to (media, case, intro, from/to)");
  const lesson = removal.lessonOf(project);
  const kinds = removal.kinds(lesson).blur;
  const stretches = (value: unknown, name: string): [number, number][] => {
    if (value === undefined) return [];
    if (!Array.isArray(value)) throw new Error(`${name} is a list of {from, to} (timeline seconds)`);
    return value.map((one: { from?: unknown; to?: unknown }) => {
      const [from, to] = [Number(one?.from), Number(one?.to)];
      if (!Number.isFinite(from) || !Number.isFinite(to) || to <= from || from < 0) throw new Error(`${name}: each is {from, to} with to after from (timeline seconds), not ${JSON.stringify(one)}`);
      return [from, to];
    });
  };
  const said: string[] = [];
  if (args.marks === "proposed") {
    // Every stretch detection proposes, as it finds more: the agent looked and they're all theirs.
    asks.add(app.store.home, projectId, { at: Date.now(), kinds, media: "all", mark: "add" });
    said.push("Marked every stretch proposed");
  }
  for (const [name, mark] of [["unmark", "remove"], ["marks", "add"]] as const) {
    if (args[name] === "proposed") continue;
    const given = stretches(args[name], name);
    if (given.length === 0) continue;
    // Their watermark's box with a mark (shares of the frame as render_frame shows it): onto each file's own picture.
    const boxes = mark === "add" ? boxMarks(project, args[name] as { box?: unknown }[], given) : {};
    const media: Record<string, [number, number][]> = {};
    const bare: [number, number][] = [];
    for (const [from, to] of given) {
      // Every footage file shown there, under our own see-through subtitles or a finished video of ours reused: the agent saw their text on it.
      const shown = shownBetween(project, from, to, true);
      if (shown.size === 0) bare.push([from, to]);
      for (const [id, spans] of shown) media[id] = [...(media[id] ?? []), ...spans];
    }
    if (Object.keys(media).length === 0) throw new Error(`${name}: no footage is on the timeline at ${given.map(([a, b]) => `${a}–${b}`).join(", ")}`);
    asks.add(app.store.home, projectId, { at: Date.now(), kinds, media, mark, ...(Object.keys(boxes).length > 0 ? { boxes } : {}) });
    // Which files the stretches landed on, so a file that should be there and isn't is seen at once.
    const files = Object.entries(media)
      .map(([id, spans]) => ({ name: project.media.find((one) => one.id === id)?.name ?? id, id, seconds: spans.reduce((sum, [a, b]) => sum + b - a, 0) }))
      .sort((a, b) => b.seconds - a.seconds);
    const listed = files
      .slice(0, 8)
      .map((one) => `${one.id} ${one.seconds.toFixed(1)} s`)
      .join(", ");
    said.push(
      `${mark === "add" ? "Marked" : "Unmarked"} ${given.length} stretch${given.length === 1 ? "" : "es"} (${given.reduce((sum, [a, b]) => sum + b - a, 0).toFixed(1)} s) on ${files.length} file${files.length === 1 ? "" : "s"}: ${listed}${files.length > 8 ? `, and ${files.length - 8} more` : ""}` +
        (bare.length > 0 ? ` (no footage at ${bare.map(([a, b]) => `${a}–${b}`).join(", ")})` : ""),
    );
  }
  if (said.length === 0) throw new Error('marks: [{from, to}] (timeline seconds) where their text shows, or "proposed" for every stretch proposed; or unmark: [{from, to}]');
  await ensure(app, projectId);
  const { done, out } = progressOf(projectId);
  return text(
    `${said.join("; ")}. Only marked stretches get the tracked blur, tight to their words, in every section, in the background${out > 0 ? `: ${out} piece${out === 1 ? "" : "s"} out${done > 0 ? `, ${done} done` : ""}` : ""}. ` +
      "Look at them with render_frame as they're done; exports wait for them.",
  );
}

/**
 * Each mark's `box` (shares of the frame as render_frame shows it: their watermark, a logo or name laid over the
 * footage) as the source seconds and box of each file shown under it there, through its clip's framing (Nov 19, the
 * Boyfriends intro: ARRESTFLIX moves about 4PuH2FjxQJA, so no one place of the file is its).
 */
function boxMarks(project: Project, given: { box?: unknown }[], stretches: [number, number][]): Record<string, asks.BoxMark[]> {
  const out: Record<string, asks.BoxMark[]> = {};
  const fps = fpsOf(project);
  const { width, height } = project.settings;
  stretches.forEach(([from, to], at) => {
    const box = given[at]?.box;
    if (box === undefined || box === null) return;
    if (!Array.isArray(box) || box.length !== 4 || box.some((value) => typeof value !== "number" || value < 0 || value > 1) || box[2] <= box[0] || box[3] <= box[1]) {
      throw new Error(`marks: box is [x0, y0, x1, y1], shares of the frame from its top left (0 to 1), not ${JSON.stringify(box)}`);
    }
    const shown = shownBetween(project, from, to, true);
    for (const clip of project.clips) {
      if (clip.type !== "video" || isOverlay(clip) || trackOf(project, clip.track)?.hidden === true || !(clip.speed > 0)) continue;
      const media = project.media.find((one) => one.id === clip.media);
      const spans = media === undefined ? undefined : shown.get(media.id);
      if (media === undefined || spans === undefined) continue;
      const [a, b] = [Math.max(clip.start, Math.round(from * fps)), Math.min(clipEnd(clip), Math.round(to * fps))];
      if (b <= a) continue;
      const at = (frame: number) => clip.source_in + ((frame - clip.start) / fps) * clip.speed;
      const mine = sections.intersect([[at(a), at(b)]], spans);
      if (mine.length === 0) continue;
      // The frame's box on the file's picture, by the clip's framing halfway through (a push-in moves it little).
      const { x, y, scale } = framingAt(clip as VideoClip, Math.round((a + b) / 2) - clip.start);
      const [mw, mh] = [media.width || width, media.height || height];
      const fit = Math.min(width / mw, height / mh) * scale;
      const share = (value: number) => Math.round(Math.min(1, Math.max(0, value)) * 1e4) / 1e4;
      const onPicture: [number, number, number, number] = [
        share(((box[0] as number) * width - width / 2 - x) / (mw * fit) + 0.5),
        share(((box[1] as number) * height - height / 2 - y) / (mh * fit) + 0.5),
        share(((box[2] as number) * width - width / 2 - x) / (mw * fit) + 0.5),
        share(((box[3] as number) * height - height / 2 - y) / (mh * fit) + 0.5),
      ];
      if (onPicture[2] <= onPicture[0] || onPicture[3] <= onPicture[1]) continue;
      out[media.id] = [...(out[media.id] ?? []), ...mine.map(([s0, s1]): asks.BoxMark => [s0, s1, onPicture])];
    }
  });
  return out;
}

registerTool("start_removal", startRemoval);

// ---------------------------------------------------------------------------
// Watching edits

const resting = new Map<string, ReturnType<typeof setTimeout>>();

/**
 * The chat's waiting row (background.ts): pieces out
 * of both workers counted ("Removing their text · 3 of 19 pieces"), null
 * when none is.
 */
export interface Status {
  background: { label: string; done: number; total: number; started_at: number } | null;
}

export function statusOf(app: App, id: string): Status {
  if (app.store.get(id) === null) throw new ApiError(404, "no such project");
  return { background: backgroundOf(id) };
}

export function routes(router: Router<App>): void {
  // The chat's waiting row: its Details (every piece, its seconds, how it came out and the check) and its Stop.
  // `stopped`: the person's Stop is kept; `runs`: the parts that go on all the same (`runsOf`).
  router.get("/api/projects/{id}/removal", ({ app, params }) => {
    const id = params.id ?? "";
    if (app.store.get(id) === null) throw new ApiError(404, "no such project");
    return json({ pieces: pieceRows(id), background: backgroundOf(id), stopped: asks.isStopped(app.store.home, id), runs: runsOf(app, id), out: outParts(id) });
  });
  // `edit removal start <project> [--kinds …]` (#46): what start_removal does when asked for the whole project (the
  // parts taught, or `kinds`), the Stop before it set aside. Its Stop is the chat's (background.ts, `edit removal stop`).
  router.post("/api/projects/{id}/removal/start", async (context) => {
    const { app, params } = context;
    const id = params.id ?? "";
    if (app.store.get(id) === null) throw new ApiError(404, "no such project");
    const given = await readJson<{ kinds?: unknown }>(context).catch(() => ({}) as { kinds?: unknown });
    try {
      await startRemoval({ app, args: { whole: true, ...(given.kinds === undefined ? {} : { kinds: given.kinds }) }, projectId: id, scope: id });
    } catch (error) {
      const said = diag.messageOf(error);
      // The agent's words for it name the tool's arguments: the command's name its flag.
      throw new ApiError(400, said.startsWith("say what to take out") ? "nothing is taught for its channel: say what to take out (--kinds subtitles,watermarks,text)" : said);
    }
    const { done, out, waiting: held } = progressOf(id);
    return json({ runs: runsOf(app, id), done, out, waiting: held, why: waiting.get(id)?.said ?? null });
  });
}

/**
 * The parts of `id`'s removal that run now: taught and never stopped, or asked for since their Stop. Dec 2: Gen Alpha's
 * route said "stopped" (its Stop of Nov 29) while its watermarks, stopped on Nov 30 at 20:19 and asked for again at
 * 20:57, ran all night; this says which parts go on all the same.
 */
export function runsOf(app: App, id: string): removal.Kind[] {
  const project = app.store.get(id)?.project;
  const lesson = project === undefined ? null : asks.inForce(removal.lessonOf(project), app.store.home, id);
  return removal.KINDS.filter((kind) => lesson?.remove[kind] === true);
}

// The chat's waiting row reads every line under way from one place (background.ts, Nov 21): removal's is this one,
// the same numbers and the same Stop as its own routes above.
background.provide("removal", { line: (_app, id) => backgroundOf(id), stop, underWay: (id) => progressOf(id).out > 0 || wakes.has(id) });

// ---------------------------------------------------------------------------
// A project's run in the background: the chat's waiting row, and the agent told when it's done

/** One piece of either worker, as the waiting row's Details lists it. */
export interface PieceRow {
  key: string;
  what: "watermark" | "blur";
  media: string;
  name: string;
  from: number;
  to: number;
  /** queued, running, done, none (no mark there), failed (given up on). */
  state: string;
  why?: string;
}

export function pieceRows(id: string): PieceRow[] {
  return [
    ...watermarkRemoval.piecesOf(id).map((one): PieceRow => ({ key: `watermark:${one.media}@${Math.round(one.from * 1000)}`, what: "watermark", media: one.media, name: one.name, from: one.from, to: one.to, state: one.state, ...(one.error ? { why: one.error } : {}) })),
    ...textBlur.piecesOf(id).map((one): PieceRow => ({ key: one.key, what: "blur", media: one.media, name: one.name, from: one.from, to: one.to, state: one.state, ...(one.why ? { why: one.why } : {}) })),
  ];
}

interface Run {
  app: App;
  startedAt: number;
  /** Each piece's state when it started: what changed since is this run's. */
  before: Map<string, string>;
  /** When nothing was out since (a run ends only once it stays so: one worker hands over to the other). */
  quietSince: number | null;
  /** Its job in the timings (`edit timeline removal:<project>`): every piece's stage is under it. */
  job: trace.Span;
}

const active = new Map<string, Run>();
let watcher: ReturnType<typeof setInterval> | null = null;

/** Notes a project's run when pieces are out and none was noted; watched until nothing is. */
function noteRun(app: App, id: string): void {
  if (active.has(id) || progressOf(id).out === 0) return;
  runOf(app, id);
}

/**
 * `id`'s run, opened when there's none (a worker starting a piece, `priority.runs.of`, or pieces out after a plan):
 * begun with the plan under way, if one is, and watched until nothing is out.
 */
function runOf(app: App, id: string): Run {
  const had = active.get(id);
  if (had !== undefined) return had;
  const startedAt = planningSince.get(id) ?? Date.now();
  // Quiet: said in the log when it fails or takes 2 s or more (a strip laid from the shelf after a re-cut is a run too).
  const job = trace.job("removal", "removal", { key: `removal:${id}`, subject: id, title: app.store.get(id)?.project.name ?? id, startedAt, parent: null, quiet: true });
  const run: Run = { app, startedAt, before: new Map(pieceRows(id).map((row) => [row.key, row.state])), quietSince: null, job };
  active.set(id, run);
  if (watcher === null) {
    watcher = setInterval(() => void tick(), timing.watchMs);
    watcher.unref?.();
  }
  return run;
}

/** What a run's pieces came to (its job's facts): those that changed since it began, by how they ended. */
function counted(id: string, run: Run): trace.Attrs {
  const rows = pieceRows(id).filter((row) => run.before.get(row.key) !== row.state);
  const of = (state: string) => rows.filter((row) => row.state === state).length;
  const marks = rows.filter((row) => row.what === "watermark").length;
  return { cleaned: of("done"), failed: of("failed"), no_mark: of("none"), waiting: of("waiting"), left: of("queued") + of("running"), watermark_pieces: marks, blur_pieces: rows.length - marks };
}

/** The row's label, using each kind's actual treatment. */
function labelOf(rows: PieceRow[]): string {
  const blurs = rows.some((row) => row.what === "blur");
  const marks = rows.some((row) => row.what === "watermark");
  return blurs && marks ? "Blurring their text and removing watermarks" : marks ? "Removing their watermarks" : "Blurring their text";
}

/** The waiting row's numbers: what, how far, since when. */
export function backgroundOf(id: string): Status["background"] {
  const { done, out } = progressOf(id);
  if (out === 0) return null;
  const run = active.get(id);
  const rows = pieceRows(id);
  return { label: labelOf(rows.filter((row) => row.state === "queued" || row.state === "running" || run?.before.get(row.key) !== row.state)), done, total: done + out, started_at: run?.startedAt ?? Date.now() };
}

/**
 * The person's Stop: nothing more done (what's done is kept); kept across restarts until someone asks again. With
 * `kinds`, only those parts (start_removal `stop`): their watermarks stopped, say, while their captions go on.
 */
export function stop(app: App, id: string, kinds: readonly removal.Kind[] = removal.KINDS): background.Said {
  const all = removal.KINDS.every((kind) => kinds.includes(kind));
  // What it had done and had still to do, read before the workers let go of what's queued.
  const said = stopSaid(pieceRows(id).filter((row) => (row.what === "watermark" ? kinds.includes("watermarks") : kinds.includes("subtitles") || kinds.includes("text"))));
  if (all) {
    clearTimeout(resting.get(id));
    resting.delete(id);
    // Not waiting any more either (a sign-in, this computer taking the project): `edit jobs` no longer lists it.
    waiting.delete(id);
    asks.setStopped(app.store.home, id, true);
  } else asks.stopParts(app.store.home, id, [...kinds]);
  if (kinds.includes("watermarks")) watermarkRemoval.stop(id);
  if (kinds.includes("subtitles") || kinds.includes("text")) {
    textRemoval.stopped(id);
    textBlur.stop(id);
    found.stop(id);
  }
  if (all) {
    const run = active.get(id);
    active.delete(id);
    run?.job.set(counted(id, run)).end("cancelled", "stopped by the person");
  }
  diag.info("removal", `${id}: ${all ? "stopped" : `${kinds.join(" and ")} stopped`} by the person`);
  // What goes on is planned again (a text part stopped alone takes the other's queued pieces with it).
  if (!all) void ensure(app, id).catch((error: unknown) => diag.warn("removal", `${id}: after a part's Stop: ${diag.messageOf(error)}`));
  return said;
}

const piecesWord = (count: number) => `${count} piece${count === 1 ? "" : "s"}`;

/**
 * A Stop's words of the pieces it ends (#46): the cleaned ones kept (on the timeline, never made again), and those it
 * leaves as they were (not done yet, or given up on).
 */
export function stopSaid(rows: readonly PieceRow[]): background.Said {
  const cleaned = rows.filter((row) => row.state === "done").length;
  const left = rows.filter((row) => row.state === "queued" || row.state === "running" || row.state === "waiting").length;
  const failed = rows.filter((row) => row.state === "failed").length;
  const dropped = [...(left > 0 ? [`${piecesWord(left)} not done`] : []), ...(failed > 0 ? [`${piecesWord(failed)} that failed`] : [])];
  return {
    ...(cleaned > 0 ? { kept: `${cleaned} cleaned piece${cleaned === 1 ? "" : "s"} kept` } : {}),
    ...(dropped.length > 0 ? { dropped: `${dropped.join(" and ")} left as ${left + failed === 1 ? "it was" : "they were"}` } : {}),
  };
}

async function tick(): Promise<void> {
  for (const [id, run] of active) {
    const app = run.app;
    if (progressOf(id).out > 0) {
      run.quietSince = null;
      run.job.working();
      continue;
    }
    // Its last moments said as a wait in its timings: nothing out, looked at again to see it stays so.
    run.job.waiting("nothing out, to see it stays so");
    run.quietSince ??= Date.now();
    if (Date.now() - run.quietSince < timing.watchMs) continue;
    active.delete(id);
    run.job.set(counted(id, run)).end();
    // A run the person stopped was let go then (`stop`): one after an ask is told as any.
    finished(app, id, run);
  }
  if (active.size === 0 && watcher !== null) {
    clearInterval(watcher);
    watcher = null;
  }
}

const seconds = (row: PieceRow) => `${Math.round(row.from)}–${Math.round(row.to)} s`;

/** What a run did, by file: "tape A (0–30 s, 30–60 s)". */
function byFile(rows: PieceRow[], withWhy = false): string {
  const files = new Map<string, PieceRow[]>();
  for (const row of rows) files.set(row.name, [...(files.get(row.name) ?? []), row]);
  return [...files].map(([name, mine]) => `- ${name}: ${mine.map((row) => `${row.what === "watermark" ? "watermark" : "text"} ${seconds(row)}${withWhy && row.why ? ` (${row.why})` : ""}`).join(", ")}`).join("\n");
}

/** The agent's turn when a run is done. */
export function wakeText(rows: PieceRow[]): string {
  const cleaned = rows.filter((row) => row.state === "done");
  const left = rows.filter((row) => row.state === "failed");
  const unblurred = left.filter((row) => row.what === "blur").length;
  const kept = left.length - unblurred;
  const said = [`${cleaned.length} piece${cleaned.length === 1 ? "" : "s"}`, ...(unblurred > 0 ? [`${unblurred} not blurred`] : []), ...(kept > 0 ? [`${kept} with the mark left`] : [])].join(", ");
  return (
    `${EDIT_EVENT} ${labelOf(rows)} finished (${said}).\n\n` +
    (cleaned.length > 0 ? `Finished pieces:\n${byFile(cleaned.slice(0, 60))}\n\n` : "") +
    (left.length > 0 ? `Unfinished pieces:\n${byFile(left.slice(0, 30), true)}\n\n` : "") +
    "Now lay OUR subtitles, and the intro's titles and captions, wherever they're missing over the treated footage (add_subtitles with missing_only; the intro's as its lesson says). Check that the blurs cover their words under ours and that any watermark work kept the camera stamp and picture intact. " +
    "Then tell the person in one plain message what was blurred or removed, what was left and why, and that our subtitles are on. If there's nothing to add, say what was blurred or removed."
  );
}

/** A run done: the agent is woken with what it did, once any turn under way ends (Edit's own event, not the person's message). */
function finished(app: App, id: string, run: Run): void {
  const rows = pieceRows(id).filter((row) => run.before.get(row.key) !== row.state && row.state !== "none" && row.state !== "queued");
  if (!rows.some((row) => row.state === "done" || row.state === "failed")) return;
  // How long it took and where: its job's line (`runOf`), just before this.
  // One wake-up a project: a run done while an earlier one's still waits for a turn to end joins it (one turn, not two).
  const waiting = wakes.get(id);
  if (waiting !== undefined) {
    for (const row of rows) waiting.set(row.key, row);
    return;
  }
  wakes.set(id, new Map(rows.map((row) => [row.key, row])));
  void wake(app, id);
}

/** Pieces each project's waiting wake-up will tell of. */
const wakes = new Map<string, Map<string, PieceRow>>();

/** Starts the agent's turn on what's done once no turn is under way (a person's message meanwhile goes first; this waits behind it). */
async function wake(app: App, id: string): Promise<void> {
  const until = Date.now() + 12 * 3_600_000;
  const mine = wakeGeneration;
  let failures = 0;
  while (Date.now() < until && mine === wakeGeneration) {
    const panel = seams.agentPanel(app);
    const running = (panel.turn?.(id) ?? (panel.chat(id) as { running?: boolean })).running === true;
    if (!running) {
      // Taken as it goes: a run done after this joins a wake-up of its own.
      const rows = wakes.get(id) ?? new Map<string, PieceRow>();
      wakes.delete(id);
      try {
        await app.store.mayWrite(id);
        await panel.send(id, wakeText([...rows.values()]), null, null);
        return;
      } catch (error) {
        // Said once; tried again less and less often (Claude not set up here can be a long while).
        if (failures === 0) diag.warn("removal", `${id}: telling the agent removal is done: ${diag.messageOf(error)}; trying again`);
        failures += 1;
        // Not sent: what it would have told goes with the next try (and whatever joined meanwhile).
        const joined = wakes.get(id);
        if (joined !== undefined) {
          for (const [key, row] of rows) if (!joined.has(key)) joined.set(key, row);
          return;
        }
        wakes.set(id, rows);
      }
    }
    await Bun.sleep(timing.wakeEveryMs * Math.min(20, 1 + failures * 4));
  }
  if (mine === wakeGeneration) wakes.delete(id);
}

/** Bumped by `reset`: wake-ups waiting from before give up. */
let wakeGeneration = 0;

/** What the start began and ends later, for its timings (serve.ts): the resume's start (`timing.resumeMs` in) and the projects it resumed. */
export const atStart = { resuming: Promise.resolve(), resumed: Promise.resolve(0) };

/** Update removal when footage changes here and resume interrupted work after startup. */
export function start(app: App): () => void {
  const previous = burned.theirs.takenOut;
  const takenOut: typeof previous = (project, one) => textRemoval.theirsTakenOut(app, project, one);
  burned.theirs.takenOut = takenOut;
  const wait: (typeof readyWaits)[number] = (ready, id, limitMs, signal) => waitForPieces(ready, id, limitMs, signal);
  readyWaits.push(wait);
  let later: ReturnType<typeof setTimeout> | undefined;
  let begun = () => {};
  atStart.resuming = new Promise<void>((resolve) => (begun = resolve));
  atStart.resumed = new Promise<number>((resolve) => {
    later = setTimeout(() => {
      begun();
      void resume(app).then(resolve, (error: unknown) => {
        diag.warn("removal", `resuming: ${diag.messageOf(error)}`);
        resolve(0);
      });
    }, timing.resumeMs);
    later.unref?.();
  });
  // Every piece's stage goes under its project's run, opened as the first starts (removal_priority.ts).
  const runsBefore = priority.runs.of;
  // Only this server's projects (a test's schedule left started never times another's).
  const runs = (id: string) => (app.store.get(id) === null ? null : runOf(app, id).job);
  priority.runs.of = runs;
  // A piece that waits (either worker) waits with its project; a sign-in lets every one waiting on it go at once.
  waitApp = app;
  textBlur.waits.onWait = (id, why) => holdBack(app, id, { why, said: why === "signin" ? textBlur.WAITING_FOR_SIGN_IN : textBlur.WAITING_FOR_PROJECT }, true);
  const unshow = jobs.show(shown);
  const offSession = accounts.onSessionChange((what) => {
    if (what === "signed-in") lookAgain("signed in");
  });
  const off = app.store.subscribe((event) => {
    if (event.type !== "project" || typeof event.id !== "string" || event.origin === "cloud") return;
    const before = (event.before as { project: Project } | undefined)?.project;
    const after = event.project as Project | undefined;
    // A save that only changes the name, media bookkeeping, or existing removal clips doesn't start another pass.
    if (before !== undefined && after !== undefined && before.channel === after.channel && asks.clipFingerprint(before, true) === asks.clipFingerprint(after, true)) return;
    const id = event.id;
    asks.clearFromCloud(app.store.home, id);
    clearTimeout(resting.get(id));
    const later = setTimeout(() => {
      resting.delete(id);
      ensure(app, id).catch((error: unknown) => diag.warn("removal", `${id}: ${diag.messageOf(error)}`));
    }, timing.restMs);
    later.unref?.();
    resting.set(id, later);
  });
  return () => {
    off();
    unshow();
    offSession();
    clearTimeout(later);
    const index = readyWaits.indexOf(wait);
    if (index !== -1) readyWaits.splice(index, 1);
    if (burned.theirs.takenOut === takenOut) burned.theirs.takenOut = previous;
    if (priority.runs.of === runs) priority.runs.of = runsBefore;
  };
}

/** For tests. */
export function reset(): void {
  for (const timer of resting.values()) clearTimeout(timer);
  resting.clear();
  looked.clear();
  for (const run of active.values()) run.job.end("cancelled", "reset");
  active.clear();
  planningSince.clear();
  wakes.clear();
  ensuring.clear();
  textRemoval.resetState();
  wakeGeneration += 1;
  if (watcher !== null) clearInterval(watcher);
  watcher = null;
  waiting.clear();
  if (waitTimer !== null) clearInterval(waitTimer);
  waitTimer = null;
  waitApp = null;
}
