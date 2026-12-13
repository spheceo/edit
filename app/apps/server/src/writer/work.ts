// What each of Claude's jobs on a script runs, made from what it was started
// with (jobs.ts `Work`): the routes start it from here, and so does the next
// run when a restart cut it off (serve.ts's resumer, `carryOn`), from the
// same inputs kept in the job table, so the two never drift apart (Sphe,
// Nov 10: an update goes through at any time, and the work it cuts carries
// on by itself after it).

import type { BuildStatus } from "@edit/types/writer";

import type { App } from "../app.ts";
import * as diag from "../diag.ts";
import * as durable from "../jobs.ts";
import * as archive from "./archive.ts";
import * as fixing from "./fixing.ts";
import * as finder from "./finder.ts";
import * as imports from "./imports.ts";
import * as jobs from "./jobs.ts";
import * as links from "./links.ts";
import * as reuse from "./reuse.ts";
import * as scripting from "./scripting.ts";
import * as store from "./store.ts";
import * as styleLearn from "./style_learn.ts";

/** The run that does `work` on script `id`. */
export function runFor(app: App, id: string, work: jobs.Work): (job: jobs.Job) => Promise<jobs.Outcome> {
  const data = store.dataDir(app.store.home);
  switch (work.kind) {
    case "build":
      return (job) => scripting.buildAndReview(app, data, id, work.note, work.format, work.review ?? scripting.scriptFreshEyes(undefined), job);
    case "revise":
      return (job) => scripting.reviseWith(data, id, work.request, work.request, work.focus, false, job);
    case "link":
      return (job) => links.addFootage(app, data, id, work, job);
    case "hunt":
      return (job) => finder.findFootage(app, data, id, work, job);
    case "style":
      return (job) => styleLearn.learn(app, data, id, work, job);
    case "reuse":
      return (job) => reuse.importReused(app, data, id, work.urls, job);
    case "review":
      return (job) => fixing.run(data, id, work.notes, job);
    case "restore":
      return (job) => archive.restoreAgain(app, data, id, job);
    case "speakers":
      return (job) => imports.retrySpeakers(app, data, id, job);
    case "exact":
      return (job) => scripting.exactOnce(app, data, id, job);
    case "transcribe":
      return (job) => imports.complete(app, data, id, job);
    default:
      throw new Error(`retired job kind: ${(work as { kind: string }).kind}`);
  }
}

/** Starts `work` on script `id` as a job (refused while one runs). */
export function begin(app: App, id: string, title: string, work: jobs.Work, starting: jobs.Starting = {}): BuildStatus {
  const data = store.dataDir(app.store.home);
  return jobs.start(data, id, title, work, runFor(app, id, work), undefined, starting);
}

/**
 * Carries on a job the last run left running (a "writer" job in the job
 * table): started again from what it was started with and what it kept, so
 * the producer's request isn't said twice and the steps it finished aren't
 * done again. One started meanwhile on the script is left to it.
 */
export function carryOn(app: App, listed: durable.Job): void {
  const data = store.dataDir(app.store.home);
  const id = listed.project;
  if (!store.ids(data).includes(id)) throw new durable.Gone("the script is gone");
  const { work, title, kept } = listed.args as { work?: jobs.Work; title?: string; kept?: Record<string, unknown> };
  if (work === undefined || typeof work.kind !== "string") {
    jobs.letGo(data, id);
    throw new durable.Gone("it kept nothing to carry on from");
  }
  if (jobs.workingHere(id)) return;
  try {
    begin(app, id, title || store.read(store.scriptDir(data, id)).title, work, { resumed: true, kept: kept ?? {} });
  } catch (error) {
    const why = diag.messageOf(error);
    jobs.letGo(data, id, `Claude's work on this script didn't carry on after Edit restarted (${why}). Start it again.`);
    throw new durable.Gone(`it didn't start again: ${why}`);
  }
}
