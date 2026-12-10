// `edit clean <project> --on <machine> | --anywhere` (#61): a project's footage cleaned on another machine of the
// farm (Convex's editFarm `clean` task: heavy, one render a machine, placed at a sw-x264 chunk's speed), imported
// here as it ends. Only on the farm when asked, as `edit export` (farm/routes.ts `askedFor`); here, `edit clean`
// cleans as it always has (clean.ts `cleanProjectMedia`).
//
//   here      `sendClean`: each footage's options (saved ones merged with what was asked, as a clean here takes them)
//             and the stretches the timeline plays of it (`usedRanges`, as they are now) go in the task. The project's
//             clean job (jobs.ts "clean", with the task and the ticket) follows it (`follow`): its share done, its
//             chunks and time left, where it runs or why it waits, so `edit clean --wait`, `edit jobs` and the app
//             read it as a clean here; cancelling the job cancels the task.
//   the farm  `cleanOnFarm`: the original read from R2 (clean.ts `localOriginalPath`), cleaned only where it plays,
//             its chunks sw-x264 (the one profile any machine makes alike, as a split export's), put up as any file
//             Edit makes is (cloud_media `uploadMade`: deduplicated by content, with its proxy), and handed back in
//             the task's result: its media, the stretches cleaned and how it went. The chunk cache stays there, so
//             the same footage cleaned there again reuses every chunk.
//   here      as the task ends, each cleaned copy goes in as a clean here's does (clean.ts `adoptCleaned`:
//             `cleaned_ranges` set, only the clips it's clean through moved onto it); a clip cut in past it meanwhile
//             is cleaned again here in the background (`cleanPlayed`). A restart follows the task again (serve.ts's
//             `clean` resumer); a task failed or cancelled on the farm fails the job with its reason.
//
// Every wait here names what ends it: the task's end (Convex's live answer), or the job cancelled.

import * as fs from "node:fs";
import * as nodePath from "node:path";

import type { App } from "./app.ts";
import {
  adoptCleaned,
  movedNotes,
  derivedOf,
  cleanFile,
  cleanPlayed,
  detectFile,
  detectProjectMedia,
  localOriginalPath,
  readState,
  holdChunks,
  resumeHere,
  statePathOf,
  usedRanges,
  chunkDirOf,
  drainCleanQueue,
  writeState,
  type CleanProjectItemResult,
} from "./clean.ts";
import * as cloudMedia from "./cloud_media.ts";
import * as diag from "./diag.ts";
import type { Backend } from "./farm/backend.ts";
import { askedFor, backendFor, createTask } from "./farm/routes.ts";
import { Final, type Claimed, type TaskIo } from "./farm/worker.ts";
import * as jobs from "./jobs.ts";
import * as media from "./media.ts";
import type { Media, Project } from "./model.ts";
import { native, type CleanOutput, type CleanRemoveOptions } from "./native/index.ts";
import { join } from "./paths.ts";
import { mediaOf } from "./project.ts";

/** What a clean task asks: each footage, the options it's cleaned with and the source seconds the timeline plays. */
export interface CleanItem {
  media: string;
  options: CleanRemoveOptions;
  used?: [number, number][];
}

/** One footage cleaned on the farm: its cleaned copy as put up there, and how it went. */
export interface FarmCleaned {
  media: string;
  name: string;
  made: { name: string; probe: media.Probe; cloud: NonNullable<Media["cloud"]> };
  used: [number, number][];
  stats: CleanOutput["stats"];
  chunksTotal: number;
  chunksReused: number;
  chunksCleaned: number;
  chunksCopied: number;
  chunksUnused: number;
  backend?: string;
  encoder?: string;
}

/** A task as Convex's `task` answers it (what's read here). */
type TaskRow = { state: string; progress: number; step: string | null; machine: string | null; why: string | null; error: string | null; result: string | null };

/** How a farm clean's copy goes up (cloud_media `uploadMade`); replaceable in tests. */
export const farmCleanHooks = {
  upload: (cache: string, path: string, probe: media.Probe, name: string) => cloudMedia.uploadMade(cache, path, probe, name),
};

/** How long after a farm clean is imported the footage cut in past it meanwhile is cleaned here (clean.ts `follow`'s settle); tests shorten it. */
export const timing = { againMs: 60_000 };

/** The memory a clean takes (the neural model and its frames), for placing it. */
const CLEAN_MEMORY = 4e9;

/** Whether a clean asked `on` a machine or `anywhere` goes to the farm (`on` this machine doesn't). */
export function farmed(app: App, given: { on?: unknown; anywhere?: unknown }): boolean {
  return askedFor(app, given).farmed;
}

/** What placing a clean counts: the seconds it cleans (where clips play it, else all of it) and the footage it reads. */
export function cleanEstimates(project: Project, ids: string[]): { seconds: number; memoryBytes: number; footageBytes: number } {
  let seconds = 0;
  let footageBytes = 0;
  for (const id of ids) {
    const one = mediaOf(project, id);
    if (one === undefined) continue;
    const used = usedRanges(project, id);
    seconds += used.length > 0 ? used.reduce((sum, [from, to]) => sum + Math.max(0, to - from), 0) : (one.duration ?? 0);
    footageBytes += one.cloud?.size ?? 0;
  }
  return { seconds: Math.round(seconds), memoryBytes: CLEAN_MEMORY, footageBytes };
}

/**
 * The clean sent to the farm (`on` a machine or `anywhere`), and the project's clean job begun with `ticket` and
 * following it to its import here. Refused as `edit export --on/--anywhere` is (a dev Edit's project, one only here,
 * the farm not there), and nothing starts.
 */
export async function sendClean(
  app: App,
  id: string,
  ticket: string,
  options: { media: string; options: CleanRemoveOptions }[],
  chunkSeconds: number | undefined,
  where: { on?: unknown; anywhere?: unknown },
): Promise<{ shortId: string; state: string; machine: string | null; why: string | null }> {
  const project = app.store.get(id)?.project;
  if (project === undefined) throw new Error("no such project");
  // What's played of each, with what effects and stills were made from it (clean.ts `derivedOf`, #63).
  const items: CleanItem[] = [];
  for (const one of options) {
    const made = (await derivedOf(app, id, project, new Set([one.media, ...project.media.filter((m) => m.cleaned_from === one.media).map((m) => m.id)]))).made;
    items.push({ ...one, used: usedRanges(project, one.media, made.map((m): [number, number] => [m.start, m.end])) });
  }
  const backend = backendFor.make(app);
  const made = await createTask(app, backend, { kind: "clean", project: id, ...where, clean: { items, ...(chunkSeconds === undefined ? {} : { chunkSeconds }) } });
  const key = jobs.begin(app.store.home, "clean", id, { files: items.length, ticket, task: made.taskId, short: made.shortId, items, machine: made.machine, why: made.why }, "", `on the farm (${made.shortId})`);
  follow(app, backend, key);
  return { shortId: made.shortId, state: made.state, machine: made.machine, why: made.why };
}

/** serve.ts's resumer: a farm clean followed again after a restart; one here carried on as clean.ts `resumeHere` decides. */
export function resume(app: App, job: jobs.Job): void {
  // Detection has its own row (`clean:<project>:detect`, #98): start its scan again; files already detected answer from
  // their saved state at once, so it carries on where the restart cut it off rather than becoming a removal clean.
  if (job.key.endsWith(":detect")) {
    if (app.store.get(job.project) === null) throw new jobs.Gone("the project is gone");
    void detectProjectMedia(app, job.project).catch((error: unknown) => diag.warn("clean", `${job.project}: starting its detection again: ${diag.messageOf(error)}`));
    return;
  }
  if (typeof job.args.task !== "string") return resumeHere(app, job);
  if (app.store.get(job.project) === null) throw new jobs.Gone("the project is gone");
  follow(app, backendFor.make(app), job.key);
}

/** "3 of 8 chunks" in a task's step, as `cleanOnFarm` says it. */
export function chunksOf(step: string | null): { done: number; total: number } | null {
  const found = /(\d+) of (\d+) chunks/u.exec(step ?? "");
  return found === null ? null : { done: Number(found[1]), total: Number(found[2]) };
}

/**
 * The clean job `key` follows its farm task to its end (Convex's live answer): its progress noted as a clean here
 * notes it (jobs.ts `chunkProgress`), then its cleaned copies imported (`adoptFarmClean`), or its failure kept.
 * The job's cancel cancels the task. A watch that fails (signed out, Convex down) leaves the job waiting, tried
 * again by the job table (the resumer).
 */
export function follow(app: App, backend: Backend, key: string): void {
  const home = app.store.home;
  const job = jobs.get(home, key);
  if (job === undefined || typeof job.args.task !== "string") return;
  const task = job.args.task;
  let ended = false;
  // Whether its chunks' start is noted (once, as they start: a follow after a restart keeps the one noted before).
  let timed = typeof job.args.chunks_since_ms === "number";
  let stop: () => void = () => {};
  const stopCancel = jobs.cancels((asked) => {
    if (asked !== key) return null;
    // The project's queued cleans are the person's too: stopping the clean stops what waited behind it.
    jobs.patch(home, key, { queue: [] });
    void backend.mutation("cancel", { task }).catch((error: unknown) => diag.warn("clean", `cancelling the farm's clean ${job.args.short}: ${diag.messageOf(error)}`));
    return {};
  });
  const end = () => {
    ended = true;
    stop();
    stopCancel();
  };
  stop = backend.watch<TaskRow>(
    "task",
    { task },
    (t) => {
      if (ended) return;
      if (t.state === "done") {
        end();
        void adoptFarmClean(app, key, t.result).catch((error: unknown) => {
          diag.warn("clean", `${job.project}: importing the farm's clean: ${diag.messageOf(error)}`);
          jobs.settle(home, key, "failed", { error: diag.messageOf(error) });
          drainCleanQueue(app, job.project);
        });
        return;
      }
      if (t.state === "failed" || t.state === "cancelled") {
        end();
        jobs.settle(home, key, "failed", { error: t.error ?? `the farm's clean was ${t.state}` });
        drainCleanQueue(app, job.project);
        return;
      }
      const chunks = chunksOf(t.step);
      const fraction = Math.max(0, Math.min(1, t.progress));
      // Time left is measured from its chunks' start (the engine's first word there), as a clean here measures it.
      const start = t.state === "running" && chunks !== null && !timed ? { chunks_since_ms: Date.now(), chunks_from: fraction } : {};
      if ("chunks_since_ms" in start) timed = true;
      jobs.patch(home, key, {
        percent: Math.floor(fraction * 100),
        fraction,
        machine: t.machine,
        why: t.state === "running" ? null : t.why,
        ...start,
        ...(chunks === null ? {} : { chunks_done: chunks.done, chunks_total: chunks.total }),
      });
      if (t.state === "running") jobs.progressed(home, key);
    },
    (error) => {
      if (ended) return;
      end();
      diag.warn("clean", `${job.project}: following the farm's clean ${job.args.short}: ${diag.messageOf(error)}`);
      jobs.wait(home, key, error);
    },
  );
}

/** The farm's cleaned copies into the project (clean.ts `adoptCleaned`), the job settled done with what each did. */
export async function adoptFarmClean(app: App, key: string, result: string | null): Promise<CleanProjectItemResult[]> {
  const home = app.store.home;
  const job = jobs.get(home, key);
  if (job === undefined) return [];
  const id = job.project;
  const sent = (job.args.items as CleanItem[] | undefined) ?? [];
  const cleaned = (JSON.parse(result ?? "{}") as { items?: FarmCleaned[] }).items ?? [];
  const results: CleanProjectItemResult[] = [];
  let again = false;
  for (const one of cleaned) {
    const live = app.store.get(id);
    if (live === null) throw new Error("the project is gone");
    const original = mediaOf(live.project, one.media);
    if (original === undefined) continue;
    // Its address on this machine (a cloud file's path is this server's loopback address of its proxy).
    const made = { ...one.made, path: cloudMedia.previewOf(app.store.cacheDir(), one.made.cloud.proxy ?? one.made.cloud.original) };
    const adopted = await adoptCleaned(app, id, original, { made }, one.used, original.path);
    if (adopted.notCovered > 0) again = true;
    // The options it was cleaned with, saved here as a clean here saves them (when this machine has its state).
    const options = sent.find((item) => item.media === one.media)?.options;
    const at = statePathOf(app, original);
    const state = readState(at);
    if (state !== null && options !== undefined) writeState(at, { ...state, options, lastStats: one.stats });
    results.push({
      originalMediaId: original.id,
      cleanedMediaId: adopted.importedId,
      name: one.name,
      clipsUpdated: adopted.clipsUpdated,
      detections: [],
      stats: one.stats,
      chunksTotal: one.chunksTotal,
      chunksReused: one.chunksReused,
      chunksCleaned: one.chunksCleaned,
      chunksCopied: one.chunksCopied,
      chunksUnused: one.chunksUnused,
      ...(one.backend ? { backend: one.backend } : {}),
      ...(one.encoder ? { encoder: one.encoder } : {}),
      ...(adopted.moved.length + adopted.stayed.length > 0 ? { notes: movedNotes(original.id, adopted.importedId, adopted.moved, adopted.stayed) } : {}),
    });
  }
  jobs.settle(home, key, "done", { args: { items: results, percent: 100 } });
  drainCleanQueue(app, id);
  // Clips cut in past what it cleaned while it ran: cleaned again here, as a clean here goes again for them. After a
  // while, as `follow` cleans footage cut in past a clean: that clean is the project's clean job, and `--wait` reads
  // this one's outcome first.
  if (again) {
    const timer = setTimeout(() => void cleanPlayed(app, id).catch((error: unknown) => diag.warn("clean", `${id}: cleaning footage cut in during the farm's clean: ${diag.messageOf(error)}`)), timing.againMs);
    timer.unref?.();
  }
  return results;
}

/** The project's copy of a file made by a farm clean, kept only until it's up. */
function scratch(app: App): string {
  const dir = join(app.store.cacheDir(), "farm-cleans");
  fs.mkdirSync(dir, { recursive: true });
  return dir;
}

/**
 * A clean task on this machine (farm/run.ts, the project brought here first): each footage's original from R2,
 * cleaned where the timeline plays it with sw-x264 chunks, put up, and handed back (`FarmCleaned`). Its progress is
 * its share of the footage done, its step "N of M chunks" while it cleans (`chunksOf`). Stopped (cancelled, the
 * person back at this machine), the engine is told and the chunks made so far stay for the next try.
 */
export async function cleanOnFarm(app: App, task: Claimed, io: TaskIo): Promise<{ items: FarmCleaned[] }> {
  const id = task.projectId!;
  const args = JSON.parse(task.args) as { items?: CleanItem[]; chunkSeconds?: number };
  const items = args.items ?? [];
  if (items.length === 0) throw new Final("The clean names no footage.");
  const jobKey = `farm-clean-${task.taskId}`;
  const cancel = () => void native().cleanCancel(jobKey);
  io.signal.addEventListener("abort", cancel, { once: true });
  const out: FarmCleaned[] = [];
  try {
    for (const [i, item] of items.entries()) {
      io.signal.throwIfAborted();
      const project = app.store.get(id)?.project;
      if (project === undefined) throw new Final(`The project ${id} is gone.`);
      const original = mediaOf(project, item.media);
      if (original === undefined) throw new Final(`${item.media} isn't in the project any more.`);
      io.progress(i / items.length, `reading ${original.name}`);
      io.log(`${original.name}: reading the original`);
      const src = await localOriginalPath(app, original);
      io.signal.throwIfAborted();
      const detections = readState(src)?.detections ?? (await detectFile(src, { jobKey })).detections;
      if (detections.length === 0 && (item.options.custom_regions?.length ?? 0) === 0) {
        io.log(`${original.name}: nothing to remove`);
        continue;
      }
      const used = item.used ?? usedRanges(project, original.id);
      const name = `${nodePath.parse(original.name).name.replaceAll("/", "-")} (cleaned ${Date.now().toString(36)}).mp4`;
      const outPath = join(scratch(app), `${task.shortId}-${name}`);
      // Its chunk folder held through the run as a clean here holds it (clean.ts `holdChunks`, #72).
      const chunks = chunkDirOf(app, original, src);
      const unhold = await holdChunks([src], chunks.workDir);
      try {
        const cleaned = await cleanFile(src, outPath, item.options, {
          detections,
          ...chunks,
          ...(args.chunkSeconds === undefined ? {} : { chunkSeconds: args.chunkSeconds }),
          encoder: "sw-x264",
          jobKey,
          ...(used.length > 0 ? { used } : {}),
          // The cleaning is 90% of each footage's share; putting it up the rest.
          onProgress: (fraction, chunks) => io.progress((i + fraction * 0.9) / items.length, chunks === null ? "cleaning" : `${chunks.done} of ${chunks.total} chunks`),
        });
        io.signal.throwIfAborted();
        io.progress((i + 0.9) / items.length, "putting it up");
        io.log(`${original.name}: ${cleaned.chunks_cleaned} chunks cleaned, ${cleaned.chunks_reused} reused, ${cleaned.chunks_copied} copied; putting it up`);
        const probe = await media.probe(outPath);
        const made = await farmCleanHooks.upload(app.store.cacheDir(), outPath, probe, name);
        if (made.cloud === null) throw new Error("The cleaned copy couldn't go to the cloud.");
        out.push({
          media: original.id,
          name: original.name,
          made: { name: made.name, probe: made.probe, cloud: made.cloud },
          used,
          stats: cleaned.stats,
          chunksTotal: cleaned.chunks_total,
          chunksReused: cleaned.chunks_reused,
          chunksCleaned: cleaned.chunks_cleaned,
          chunksCopied: cleaned.chunks_copied,
          chunksUnused: cleaned.chunks_unused ?? 0,
          ...(cleaned.backend ? { backend: cleaned.backend } : {}),
          ...(cleaned.encoder ? { encoder: cleaned.encoder } : {}),
        });
      } finally {
        unhold();
        // Up (or failed): R2 has it, and the chunks made stay in the chunk cache for the next try.
        fs.rmSync(outPath, { force: true });
      }
    }
    io.progress(1, "cleaned");
    return { items: out };
  } finally {
    io.signal.removeEventListener("abort", cancel);
  }
}
