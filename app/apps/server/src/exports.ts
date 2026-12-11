// The server's export registry: a durable queue on this Mac, its
// `export` events, the files it may hand out, and the Drive upload after a
// subtitled video (or whenever asked). The local rendering, mixing, the partial
// file beside the destination and its rename are the addon's (`ExportJob`).
//
// Each export is a job of trace.ts's (`edit timeline <its id>`, Dec 2): its planning, the room made for it, its wait
// for a place here (by what it waits on), the footage prepared, each effect render it waits for, the last export
// fetched back, the engine's render (its chunks, sound and join under it, as the engine times them), and its cloud
// copy as a job of its own under it. Under the share or task that asked for it, when one did.

import { createHash } from "node:crypto";
import * as fs from "node:fs";

import { Effect } from "effect";
import { inLanguage, ORIGINAL } from "@edit/types/languages";

import * as cloud from "./cloud.ts";
import * as diag from "./diag.ts";
import * as encoder from "./encoder.ts";
import * as failure from "./failure.ts";
import { cachePath } from "./effect_cloud.ts";
import * as filePins from "./file_pins.ts";
import * as folderAccess from "./folder_access.ts";
import * as capacity from "./export_capacity.ts";
import { diskFull, outOfSpace, shownProgress } from "./export_prep.ts";
import * as speeds from "./export_speeds.ts";
import { runPromise } from "./effect/runtime.ts";
import * as jobs from "./jobs.ts";
import { trackMemory } from "./memory_record.ts";
import * as missingMedia from "./missing_media.ts";
import * as playing from "./playing.ts";
import { ioMessage, nowMs, writeAtomic } from "./files.ts";
import { subtitleVideo } from "./drive.ts";
import { catchBugsAsync } from "./guard.ts";
import type { ExportOptions, Media, Plan, Project } from "./model.ts";
import { native, withProject } from "./native/index.ts";
import * as drives from "./drives.ts";
import { canonical, extension, fileName, homePath, isFile, join, parent } from "./paths.ts";
import { duration } from "./project.ts";
import { fixed, jsonForSerde } from "./rust.ts";
import * as seams from "./seams.ts";
import * as storage from "./storage.ts";
import type { Store } from "./store.ts";
import * as trace from "./trace.ts";
import { BUILD } from "./version.ts";
import * as wake from "./wake.ts";

/** How many finished exports are remembered (handed out, revealed). */
const KEEP_FINISHED = 50;

/** How an export is started beyond its options (a restart passes back what it was). */
export interface StartExtra {
  /** The project revision this export was asked from. */
  rev?: number;
  /** Upload the finished file to Drive; by default only a whole subtitled video is (`drive.wanted`). */
  drive?: boolean;
  /** The file stays on this computer and no copy of it goes to the cloud (the Share dialog's Export; by default it's archived there, and deleted here when the disk is short). */
  keepLocal?: boolean;
  /** A share's export (reviews.exportAndShare): a failure is the share's to try again, not the export's (retry_after_update.ts). */
  share?: boolean;
  /** Said beside it in the Exports panel ("Trying again after the update"). */
  note?: string;
  /** A channel's watermark over the whole export (channel_marks.ts): its picture's Drive id in the Watermarks folder. */
  watermark?: string;
  /** A share's export: its file goes over the review's latest version rather than adding one (reviews.share's `replace`), kept so a restart shares it the same way. */
  replace?: boolean;
  /**
   * One of a batch of marked stretches (ranges.ts), which follows it: kept out of jobs.json (never resumed or tried
   * again after an update as a lone export, never in place of the project's own failed export).
   */
  stretch?: boolean;
  /** A stretch's batch's row in jobs.json (ranges.ts): noted as moving as the stretch's render moves, as an export's own row is. */
  beats?: string;
  /** Every chunk of its picture is in the chunk cache (export_farm.ts `assemble`): its footage isn't fetched or cut, only its sound copied. */
  stitch?: boolean;
  /** The edit in this language (`Project::languages`, @edit/types `inLanguage`); its own when absent. */
  language?: string;
}

/**
 * An export that failed, kept in jobs.json as its export job, `failed` (the
 * panel's outcomes are in memory and gone with a restart, an update's too),
 * until the project's next export: what an update tries again, once, with the
 * same settings (retry_after_update.ts).
 */
export interface ExportFailure {
  project: string;
  name: string;
  options: ExportOptions;
  output: string;
  error: string;
  at: number;
  /** The build it failed on. */
  build: string;
  drive?: boolean;
  keepLocal?: boolean;
  share?: boolean;
}

/** The exports that failed and haven't been exported since, by project. */
export function failedExports(home: string): Record<string, ExportFailure> {
  const out: Record<string, ExportFailure> = {};
  for (const job of jobs.list(home, "export")) {
    if (job.state !== "failed") continue;
    const args = job.args as { options?: ExportOptions; output?: string; name?: string; drive?: boolean; keepLocal?: boolean; share?: boolean };
    if (args.options === undefined || typeof args.output !== "string") continue;
    out[job.project] = {
      project: job.project, name: args.name ?? job.project, options: args.options, output: args.output, error: job.error ?? "failed", at: job.updated_ms, build: job.build ?? "",
      ...(args.drive === true ? { drive: true } : {}), ...(args.keepLocal === true ? { keepLocal: true } : {}), ...(args.share === true ? { share: true } : {}),
    };
  }
  return out;
}

interface Running {
  output: string;
  /** Its project's name, for the queue's "behind …" without the store back. */
  name: string;
  /** Its chunk folder's name when it isn't the project's own (a framed export's: `exportPlan`'s `chunks`). */
  chunks?: string;
  /** Its entry in the jobs a restart resumes. */
  key: string;
  cancelled: boolean;
  /** Aborts in-flight export prep (cloud sound copies, excerpts, downloads) immediately on cancel or preemption. */
  stop: AbortController;
  job: { cancel(): void } | null;
  /** The timeline kept for a restart (`snapshotFile`), removed when it ends. */
  snapshot: string | null;
  /** What it exports, as `timelineHash`. */
  timeline: string;
  /** The project revision it exports, when the store could say. */
  rev?: number;
  /** The language it's the edit in, when not the edit's own (languages.ts). */
  language?: string;
  /** The options it exports with, as JSON with sorted keys (and its watermark: `withWatermarkKey`). */
  options: string;
  /** The edit's picture clips, for the review's clip map: the watermark's own isn't one. */
  clips?: [string, number, number][];
  keepLocal: boolean;
  queued: boolean;
  share?: boolean;
  note?: string;
  /** What it waits for while queued (export_capacity.ts `noRoom`). */
  waiting?: string;
  cancelQueued?: () => void;
  /** A batch's stretch (`StartExtra.stretch`). */
  stretch?: boolean;
  /** Its picture all in the chunk cache (`StartExtra.stitch`). */
  stitch?: boolean;
  /** The row in jobs.json its progress notes as moving (`beatRows`): its own, or a stretch's batch's. */
  beats?: string;
  /** About how big its file is (`expectedBytes`), a share's review copy beside it, and the last export fetched back to copy its chunks from: what the disks are asked for again as it starts (`exportNeed`, the same sum as at its start). */
  bytes?: number;
  review?: number;
  restore?: number;
  /** How long the video is, how many frames of the edit it renders, and when it was asked for: its steps and the queue's estimate. */
  seconds?: number;
  frames?: number;
  /** About how much picture work it is (frames × pixels), for shortest-first ordering behind what's already running. */
  cost?: number;
  started_ms?: number;
  /** When this run left the queue (never while it waits in it). */
  run_started_ms?: number;
  /** The last progress published for this run, for its own pace. */
  current?: number;
  /** The time left as smoothed here (`etaMs`), and when. */
  eta?: { value: number; at: number };
  /** The queue line last written to jobs.json, so only a change rewrites it. */
  queueLine?: string;
  /** The share of its video made before this run, once known (`ExportBar`). */
  made?: number;
  /** Lets go of the files it holds (`holdFiles`), once its render has ended or it never starts. */
  unpin?: () => void;
  /** Lets go of only the export it copies unchanged chunks from: the room it needs comes first. */
  letReuseGo?: () => void;
  /** Its job in the timings (trace.ts), and its wait for a place here now, named as `drain` says what it waits on. */
  span?: trace.Span;
  queueWait?: trace.Span | null;
}

/** `running` waits for `what` now (a wait in its timings; null: it waits no more). */
function waitsFor(running: Running, what: string | null): void {
  if ((running.queueWait?.name ?? null) === (what === null ? null : waitName(what))) return;
  running.queueWait?.end();
  running.queueWait = what === null ? null : (running.span?.waitSpan(waitName(what)) ?? null);
}

/** What a queued export's `waiting` line waits on, as its wait is named in the timings. */
function waitName(why: string): string {
  return why.replace(/^waiting (?:for|on) /u, "").slice(0, 80);
}

/** Export jobs across projects, including the recent outcomes. Local jobs
 * queue for one renderer: each renderer owns several decoder/frame buffers. */
export interface ExportActivity {
  id: string;
  name: string;
  path: string;
  state: "queued" | "running" | "done" | "failed" | "cancelled";
  progress: number;
  updated_ms: number;
  error?: string;
  /** Said beside it: "Trying again after the update". */
  note?: string;
  /** Queued: what it waits for ("waiting for the encoder (this Mac has one)", export_capacity.ts). */
  waiting?: string;
  /** Running, before frames are encoding: "cutting the footage, 12 of 225". Absent once the encoder reports, so the line goes back to the percent, until it's past its frames (`MIXING`, `JOINING`). */
  phase?: string;
  /** The file is still on this Mac. Set only once the export is done, and checked again each time the queue is read: the archive deletes it after upload. */
  onDisk?: boolean;
  /** Where that file is, with home as `~` (`~/Movies/Edit/Name.mp4`). Set only while `onDisk`. */
  saved?: string;
  /** How long the video is, when it was asked for, and whether it's a share's: its steps (export_steps.ts). */
  seconds?: number;
  started_ms?: number;
  share?: boolean;
  /** Running: the share of its video made before this run (chunks kept from one cut short), counted as done (`ExportBar`). */
  made?: number;
  /** Running or queued: seconds left at the export's own pace where it can tell (a queued one's includes the queue). */
  eta_s?: number;
  /** Queued: its place in the encoder order, the running export counted as #1; what export holds it up; and how many exports are in that order. */
  queue_position?: number;
  queue_behind?: string;
  queue_length?: number;
}

/**
 * A finished export, kept per project in `<home>/exports.json` (this
 * machine's files, never shared): the project's exports list, with a
 * download (on the Mac or over Tailscale) and a delete each, survives a
 * restart. A normal edit isn't uploaded anywhere; this is how it's handed out.
 */
export interface ExportRecord {
  path: string;
  name: string;
  finished_ms: number;
  /** How long it took (seconds). */
  seconds: number;
  bytes: number | null;
  /** Frames exported, and whether that was the whole edit. */
  frames: number;
  whole: boolean;
  /** The first frame exported: an opening (0) can be shared as a preview. */
  start?: number;
  format: string;
  /**
   * Frames a second this Mac rendered it at when every frame was new (a first
   * export on this Mac, H.264, no restart), and whether it was a subtitle
   * video: this Mac's own speed for the house export.
   */
  fresh_fps?: number;
  subtitles?: boolean;
  /** The exported timeline's fingerprint (`timelineHash`): an edit since makes the project "not exported". */
  timeline?: string;
  /** R2 key of the verified cloud copy, when the local file was deleted after upload. */
  cloudKey?: string;
  /** The project revision it was made from, when the store could say. */
  rev?: number;
  /** The language it's the edit in, when not the edit's own (languages.ts): a share of the edit takes only its own. */
  language?: string;
}

/** The R2 key an export of `project` named `name` is archived under. */
export function exportCloudKey(project: string, name: string): string {
  return `edit/exports/${project}/${name}`;
}

/** Injectable cloud IO for `archiveExportFile` (tests stand in for R2). */
export const exportCloud = {
  enabled: (): boolean => cloud.enabled(),
  // Behind whatever someone waits on (cloud.first: a share on its way to its link): nobody waits for this copy.
  // `moving` hears each part's bytes: the archive's row is noted as moving by them (an upload of hours on a home line).
  upload: (path: string, key: string, signal?: AbortSignal, moving?: () => void): Promise<void> => cloud.uploadFile(path, key, moving === undefined ? undefined : () => moving(), signal, true),
  head: (key: string): Promise<{ size: number } | null> => cloud.head(key),
};

/**
 * Uploads `output` to `key` and deletes the local file — only after R2 is
 * verified to hold an object of exactly the local size. Any failure keeps
 * the local file (it may be the only copy) and returns false.
 */
/** Exports being read (a share making its copies): how many readers each. */
const reading = new Map<string, number>();
/** Exports archived while being read: their local copy goes when the last reader is done. */
const archivedMeanwhile = new Set<string>();

/**
 * Marks an export as being read until `release` is called: its archive keeps
 * the local copy meanwhile. A share started the moment the Cop video's export
 * said done lost its file to the archive mid-way ("No such file or
 * directory", Oct 29).
 */
export function holdExport(path: string): () => void {
  reading.set(path, (reading.get(path) ?? 0) + 1);
  let held = true;
  return () => {
    if (!held) return;
    held = false;
    const left = (reading.get(path) ?? 1) - 1;
    if (left > 0) {
      reading.set(path, left);
      return;
    }
    reading.delete(path);
    // Archived while it was read: gone now, as it would have been then (the
    // kept copies filled the disk and card 1's export failed, Oct 29).
    if (archivedMeanwhile.delete(path)) void drives.remove(path);
  };
}

/** Finished exports going up to the cloud now, by their file: how each is stopped, and when it has. */
const archiving = new Map<string, { stop: AbortController; done: Promise<void> }>();

/** Whether something is reading the export at `path` now (a share making its copies, its own upload to the cloud), or its one cloud copy is still to go up (`owedNow`). */
export function beingRead(path: string): boolean {
  return reading.has(path) || archiving.has(path) || owedNow(path);
}

/**
 * A share's export goes to the cloud once, as its review's full-quality file (Nov 21: it went up twice in full, as
 * its archive and as `full.mp4`, and one was deleted only after; on JJ's 8 Mbit/s line a 5 GB export is about 85
 * minutes a copy). Its `archive` row is listed as the export ends, as any export's, so a restart at any point leaves
 * a row that sees it into the cloud; but while its share (`share:<project>`, until its export is named) or the
 * share's `full` upload of the file is still to do, even waiting on a dropped line, the row waits behind it with
 * this step. It's crossed off once the export's record names the review's copy (`heldByReview`), and goes up as an
 * archive only once the share ended with no full-quality file on its way (failed, cancelled, given up).
 */
const BEHIND_SHARE = "waiting for its share's full-quality file";

/** How often a row waiting behind its share looks that the share still carries it (`watchBehind`), and its last-resort wake in the job table. */
export const behindShare = { everyMs: 30_000, backstopMs: 60 * 60_000 };

/** Data folders whose share-made exports are watched (an ExportRegistry's, and any that archived here). */
const homes = new Set<string>();

/** The archive row of the export at `output`, by its file: a share's is keyed by it, a plain one's by its project. */
function archiveRow(home: string, id: string, output: string): jobs.Job | undefined {
  return jobs.list(home, "archive").find((job) => job.project === id && job.args.output === output);
}

/**
 * What still sends a share's export up as `full.mp4`, so its own archive waits: the share's `full` job for this file
 * (live: going, or waiting for the line), or the share itself while it hasn't ended (its export not named yet, or
 * named as this file). Null once neither is there.
 */
function carriedBy(home: string, id: string, output: string): "full" | "share" | null {
  // A full-quality upload whose file is up (`up`: only its version still to tell) carries nothing more.
  if (jobs.list(home, "full").some((job) => jobs.live(job) && job.args.path === output && job.args.up !== true)) return "full";
  const share = jobs.get(home, jobs.keyOf("share", id));
  if (share === undefined || !jobs.live(share) || share.args.export === undefined) return null;
  const named = share.args.path;
  return named === undefined || named === output ? "share" : null;
}

/** The files whose one cloud copy is still owed (a share's archive row, live), read at most once a second. */
let owed = { at: 0, paths: new Set<string>() };

/**
 * Whether the export at `path` has a cloud copy still to go up (its `archive` row is live: going, or put off for a
 * dropped line or a full cloud): the cleaners leave it (cache_cleanup's retention and the Storage page ask
 * `beingRead`), as it's the only copy there is until its archive (or a share's `full.mp4`) is up. A share's alone was
 * kept so (Nov 22): a plain export whose upload was put off could be cleaned away before it went up.
 */
function owedNow(path: string): boolean {
  if (homes.size === 0) return false;
  const now = Date.now();
  if (now - owed.at > 1000) {
    const paths = new Set<string>();
    for (const home of homes) {
      for (const job of jobs.list(home, "archive")) if (jobs.live(job) && typeof job.args.output === "string") paths.add(job.args.output);
    }
    owed = { at: now, paths };
  }
  return owed.paths.has(path);
}

let watching: ReturnType<typeof setTimeout> | null = null;

/**
 * Looks, every `behindShare.everyMs`, at the rows waiting behind their share in `home` (from now until Edit quits):
 * one whose share no longer carries it is woken (`wakeBehindShare`). Only the job table is read meanwhile; nothing is
 * written, and no row says running, until one has something to do.
 */
function watchBehind(home: string): void {
  homes.add(home);
  if (watching !== null) return;
  const look = () => {
    for (const one of homes) {
      if (!fs.existsSync(one)) {
        homes.delete(one);
        continue;
      }
      try {
        for (const project of new Set(jobs.list(one, "archive").filter(waitsBehind).map((job) => job.project))) wakeBehindShare(one, project);
      } catch (error) {
        diag.warn("export", `looking at exports waiting behind their share: ${diag.messageOf(error)}`);
      }
    }
  };
  const tick = () => {
    look();
    watching = setTimeout(tick, failure.scaled(behindShare.everyMs));
    watching.unref?.();
  };
  watching = setTimeout(tick, failure.scaled(behindShare.everyMs));
  watching.unref?.();
}

function waitsBehind(job: jobs.Job): boolean {
  return job.state === "waiting" && job.args.share === true && job.step === BEHIND_SHARE;
}

/**
 * The share of project `id` ended, or its full-quality file did (reviews.ts says so; the watch looks too): each of
 * its exports waiting behind it that nothing carries any more goes now, to be crossed off (its record names the
 * review's copy) or sent up as its archive. One still carried is left as it is.
 */
export function wakeBehindShare(home: string, id: string): void {
  for (const job of jobs.list(home, "archive")) {
    if (job.project !== id || !waitsBehind(job) || typeof job.args.output !== "string") continue;
    if (carriedBy(home, id, job.args.output) !== null) continue;
    jobs.settle(home, job.key, "waiting", { retry_at: nowMs(), step: "uploading" });
  }
}

/** For tests: the watch stopped and its folders forgotten. */
export function resetBehindShare(): void {
  if (watching !== null) clearTimeout(watching);
  watching = null;
  homes.clear();
  owed = { at: 0, paths: new Set() };
}

/**
 * Holds `path` for the scope it's in: let go however the work ends (done, failed, interrupted), so an archive
 * waits for the reading and never waits for ever.
 */
export const holdingExport = (path: string) => Effect.acquireRelease(Effect.sync(() => holdExport(path)), (release) => Effect.sync(release));

/** `use`, with `path` held while it runs (`holdingExport`) for the code that isn't Effect yet. */
export function withExport<T>(path: string, use: () => Promise<T>): Promise<T> {
  return runPromise(Effect.scoped(holdingExport(path).pipe(Effect.andThen(Effect.tryPromise({ try: use, catch: (error) => error as Error })))));
}

/** An export with no progress for `ms` has stalled: it's started again, `tries` times at most (looked at every `everyMs`). */
export const stall = { ms: 8 * 60_000, tries: 3, everyMs: 15_000 };

/**
 * How long the engine has, once its job is told to stop (a Cancel, a stall, a person's export wanting the place), to
 * end it before the server stops waiting for it (Nov 20). A job that ends at all ends within a second or two of a
 * cancel; one that doesn't is stuck inside the engine (a VideoToolbox session or GPU lost across a lid close, a
 * writer's cancel that never returns), and before this it held its export, the encoder's place, the share behind it
 * and every export in line for ever. On a slow home line nothing here waits on the line (the engine reads from the
 * excerpts cut before it started); after a lid close the clock starts again at the wake. Looked at every
 * `stall.everyMs`, so it's given up 60 to 75 s after the stop.
 */
export const abandon = { ms: 60_000 };

/** Engine jobs given up on in this run (`EngineWatch`): the second means the engine itself is stuck, and only a new Edit frees it. */
let abandonedJobs = 0;

/**
 * Whether an export that failed with `kind` (failure.ts `surely`) waits and goes again by itself: trouble that passes
 * with time or by itself, said as it waits (room: it goes once the disk has it; the cloud's allowance, Drive's limit, a
 * sign-in, the encoder). What nothing recognises (null) fails with Retry, as a person's question and Edit's own bug do:
 * it's often Edit's own fault, and tried again blind it would hold the encoder for nothing (Nov 22).
 */
export function waitsOn(kind: failure.Kind | null): boolean {
  return kind === "room" || kind === "quota" || kind === "limit" || kind === "signin" || kind === "encoder";
}

/** What an export of footage only the cloud has says while this Edit is signed out: it waits for the sign-in. */
export const SIGN_IN_TO_EXPORT = "Sign in to Edit to go on: the export reads its footage from the cloud, and goes by itself once you're signed in.";

/**
 * Why an export of `project`'s frames `start`–`end` can't read its footage now, or null: signed out (no cloud at all),
 * with a clip there whose footage is only a cloud address here (its picture streamed through this Edit's previews,
 * which answer only signed in). Footage on this computer exports signed out as ever.
 */
export function signedOutFor(project: Project, start: number, end: number): string | null {
  if (cloud.enabled()) return null;
  const shown = new Set(project.clips.filter((clip) => clip.start < end && clip.start + clip.duration > start).map((clip) => (clip as { media?: unknown }).media));
  const remote = project.media.some((media) => shown.has(media.id) && media.cloud != null && media.path.includes("://"));
  return remote ? SIGN_IN_TO_EXPORT : null;
}

/** The relay's or this Edit's previews' refusal of a read signed out (401, or 503 from the previews), in an export's error. */
const REFUSED_SIGNED_OUT = /(?:Server returned |HTTP error |\()(?:401|503)\b|401 Unauthori[sz]ed|503 Service Unavailable/i;

/** An engine job told to stop that never ended (`abandon`): passing trouble, tried again by itself on a fresh job. */
export class EngineAbandoned extends failure.StoodStill {}

/** The engine gave up on twice in this run: only quitting Edit frees it, so nothing tries again by itself. */
export const STUCK_ENGINE = "The video encoder stopped answering. Quit Edit and open it again, then press Retry.";

/**
 * Watches an engine job to its end (an export's or smooth playback's render): no progress for `stall.ms` stops it
 * (`stalled`), and once it's been told to stop (that, or `cancelled()`), it has `abandon.ms` to end before it's left
 * to itself. A wake starts both clocks again: a closed lid is no stall (Nov 20, finding 10: `performance.now()` may
 * count the sleep on a Mac, and three lid closes failed a healthy export).
 */
export class EngineWatch {
  private moved = performance.now();
  private sentAt: number | null = null;
  stalled = false;
  constructor(
    private readonly what: string,
    private readonly cancelled: () => boolean,
  ) {}

  /** Progress heard: any change is movement. */
  move(): void {
    this.moved = performance.now();
  }

  /** The job's end ("ended"), its error, or "abandoned" when it was told to stop and didn't end in time. */
  async wait(job: { cancel(): void; wait(): Promise<unknown> }): Promise<"ended" | "abandoned"> {
    const ending = job.wait();
    let give!: () => void;
    const given = new Promise<"abandoned">((resolve) => {
      give = () => resolve("abandoned");
    });
    const look = () => {
      const now = performance.now();
      if (this.cancelled() || this.stalled) {
        this.sentAt ??= now;
        if (now - this.sentAt >= abandon.ms) give();
        return;
      }
      if (now - this.moved < stall.ms) return;
      this.stalled = true;
      this.sentAt = now;
      job.cancel();
    };
    const timer = setInterval(look, stall.everyMs);
    const offWake = wake.onWake(() => {
      const now = performance.now();
      this.moved = now;
      if (this.sentAt !== null) this.sentAt = now;
    });
    try {
      const how = await Promise.race([ending.then(() => "ended" as const), given]);
      if (how === "abandoned") {
        abandonedJobs += 1;
        diag.warn("export", `${this.what}: the engine didn't end its job within ${Math.round(abandon.ms / 1000)} s of being stopped; left to itself. It may still hold a thread and the encoder: quitting and reopening Edit (or restarting the Mac) frees them${abandonedJobs > 1 ? ` (${abandonedJobs} in this run)` : ""}`);
      }
      return how;
    } finally {
      clearInterval(timer);
      offWake();
      // An abandoned job's late end (or error) is nobody's now.
      ending.catch(() => {});
    }
  }
}

/**
 * How long an export waits for an effect's render it found missing or unreadable to be made again (`remake`), as long
 * as an export asked for waits for its effects at the start (routes.ts `READY_WAIT_MS`). It's drawn here from its code
 * (a slow home line doesn't slow it; a copy in the cloud is only a quicker way back); a lid closed meanwhile may count.
 * Past it the export waits and goes again by itself, the render carrying on meanwhile.
 */
export const REMAKE_MS = { value: 20 * 60_000 };

/** An effect's render made again for an export took past `REMAKE_MS`: passing, the export tried again by itself. */
export class RemakeTimedOut extends failure.StepTimedOut {}

/** `work`, unless `signal` stops it ("cancelled") or `ms` runs out first (`late()` is thrown); `work` itself goes on. */
async function untilDone<T>(work: Promise<T>, signal: AbortSignal, ms: number, late: () => Error): Promise<T> {
  if (signal.aborted) throw new Error("cancelled");
  let timer: ReturnType<typeof setTimeout> | undefined;
  let onAbort: (() => void) | undefined;
  const stopped = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(late()), ms);
    onAbort = () => reject(new Error("cancelled"));
    signal.addEventListener("abort", onAbort, { once: true });
  });
  try {
    return await Promise.race([work, stopped]);
  } finally {
    clearTimeout(timer);
    if (onAbort !== undefined) signal.removeEventListener("abort", onAbort);
  }
}

/** Whether the engine was given up on more than once in this run (`STUCK_ENGINE`). */
export function engineStuck(): boolean {
  return abandonedJobs > 1;
}

/** For tests: no engine job given up on yet. */
export function resetAbandoned(): void {
  abandonedJobs = 0;
}

/** Free space where `path` is (bytes); 0 when it can't be told. */
function freeBytes(path: string): number {
  // A drive not answering: taken as roomy, so nothing on it goes for room (drives.ts).
  if (!drives.answering(path)) return Number.MAX_SAFE_INTEGER;
  try {
    const found = fs.statfsSync(parent(path) ?? ".");
    return Number(found.bavail) * Number(found.bsize);
  } catch {
    return 0;
  }
}

/**
 * Room enough on the disk to keep every archived export here too: the next
 * re-export copies its unchanged chunks straight out of it instead of
 * fetching it back from the cloud first (2–3 minutes for a 90-minute edit).
 */
export const KEEP_WHEN_FREE = 60e9;

/**
 * Below that, each project's newest export still stays while the disk keeps
 * this much free: at 60 GB, a Mac with a 256 GB disk (Sphe's M1, 26 GB free)
 * fetched the last export back from R2 before every re-export (Sphe, Nov 3:
 * "keep newest per project"). The older copies go first (`dropKept`).
 */
export const KEEP_NEWEST_FREE = 20e9;

export async function archiveExportFile(
  output: string,
  key: string,
  io: typeof exportCloud = exportCloud,
  room: (path: string) => number = freeBytes,
  signal?: AbortSignal,
  carriedOn = false,
  moving?: () => void,
  wanted?: () => boolean,
  unshared = false,
): Promise<boolean> {
  let size: number;
  try { size = fs.statSync(output).size; } catch { return false; }
  try {
    // Carried on after a restart and up already (the restart came after the upload, before its job ended): not sent
    // again (Sphe, Nov 10: an update goes through at any time, and nothing it cuts is uploaded twice). Only then: right
    // after an export, what's under its name is the one it writes over, whose size could happen to be the same.
    const there = carriedOn ? await io.head(key).catch(() => null) : null;
    if (there === null || there.size !== size) {
      await io.upload(output, key, signal, moving);
      const found = await io.head(key);
      if (found === null || found.size !== size) return false;
    }
  } catch { return false; }
  // Stopped for a newer export of this file: that one is written here now, and goes up itself.
  if (signal?.aborted) return false;
  return await letGoHere(output, room, wanted, unshared);
}

/** An export now in the cloud: kept here while the disk has room or something still reads it, else deleted. Whether that went as it should. */
async function letGoHere(output: string, room: (path: string) => number, wanted?: () => boolean, unshared = false): Promise<boolean> {
  // Archived; while the disk keeps its room it stays here too: it's the project's newest.
  if (room(output) > KEEP_NEWEST_FREE) return true;
  // Not on a review yet, it stays however short the disk is: a share comes after nearly every export, and it fetched
  // the same bytes back first (Nov 28, the MacBook Air at 15 GB free: Gen Alpha's 5.1 GB export deleted once it was up,
  // then fetched back for its share, an hour before the link). Room asked for later takes it (`dropArchived`).
  if (unshared) return true;
  // A copy being read stays until the reading's done; so does one a share's full-quality upload still has to send
  // (`wanted`: its row in the job table). After a restart that upload's own hold isn't taken yet when this carries on,
  // and on a Mac under 20 GB free the file went from under it: it then tried a file that wasn't there twenty times
  // over an hour and a half and gave up with a line in the log (the bad-day run on Sphe's MacBook Air, Nov 21).
  if (reading.has(output) || wanted?.() === true) {
    archivedMeanwhile.add(output);
    return true;
  }
  // Off the thread on an external drive, with a deadline: one can answer a look and hang a delete (drives.ts, #74).
  return await drives.remove(output);
}

/**
 * How an archive went: up (or in the cloud already), stopped for a newer
 * export of the file, or not up (offline, signed out, the relay down): that
 * one's job waits and is tried again by itself (jobs.ts `wait`, failure.ts's schedule).
 */
export type Archived = "up" | "stopped" | "not up" | "behind";

/**
 * Puts a finished export in the cloud (`archiveExportFile`) and lists it
 * there: after the export, or after a restart cut the upload short (the
 * `archive` job). A file gone meanwhile is said, never exported again here.
 * A share's export waits behind its share instead ("behind", `BEHIND_SHARE`).
 */
export async function archiveFinished(home: string, id: string, output: string, key: string, record: ExportRecord, signal?: AbortSignal): Promise<Archived> {
  watchBehind(home);
  // Its drive asked first: one not answering would take the thread with the first look at the file (#74). Put off.
  if (!(await drives.settled(output))) {
    diag.warn("export", `${id}: ${output}'s drive isn't answering: its archive waits`);
    return "not up";
  }
  // Its row, found by its file (a share's export has its own: `ExportRegistry.run`); none in some tests.
  const row = archiveRow(home, id, output);
  const rowKey = row?.key ?? jobs.keyOf("archive", id);
  const forShare = row?.args.share === true;
  if (forShare && fs.existsSync(output)) {
    const by = carriedBy(home, id, output);
    if (by !== null) {
      diag.info("export", `${id}: ${output} goes to the cloud once, as its review's full-quality file: its archive waits for ${by === "full" ? "that upload" : "its share"}`);
      return "behind";
    }
  }
  if (!fs.existsSync(output)) {
    // Its review's copy stands in for it (`heldByReview`): listed as that.
    const kept = record.bytes === null ? null : reviewCopyOf(home, id, output, record.bytes);
    if (kept !== null) {
      remember(home, id, { ...record, cloudKey: kept });
      return "up";
    }
    // Archived and deleted here before a restart crossed its job off: listed in the cloud, and done.
    const there = record.bytes === null ? null : await exportCloud.head(key).catch(() => null);
    if (there !== null && there.size === record.bytes) {
      remember(home, id, { ...record, cloudKey: key });
      return "up";
    }
    // Nothing to send: the job is crossed off, not tried at every start until it's given up.
    throw new jobs.Gone(`${output} is gone`);
  }
  // Its review's full-quality download is this very file already: not sent a second time.
  const size = fs.statSync(output).size;
  const wanted = () => jobs.list(home, "full").some((job) => jobs.live(job) && job.args.path === output);
  const held = reviewCopyOf(home, id, output, size);
  if (held !== null) {
    remember(home, id, { ...record, cloudKey: held });
    diag.info("export", `${id}: ${output} is in the cloud already as ${held}: not archived again`);
    // A share's export, its one copy up as `full.mp4`: kept here or not by the archive's own rule (the disk's room),
    // as it would have been had the archive sent it; only once the cloud holds that copy whole.
    if (forShare) {
      dropKept(home, output);
      const there = await exportCloud.head(held).catch(() => null);
      if (there !== null && there.size === size) await letGoHere(output, freeBytes, wanted);
    }
    return "up";
  }
  // Short of room: the older copies kept while there was some go first, so this one may stay.
  dropKept(home, output);
  // Its job begun by an earlier run, or tried before and put off: carried on (what's up already isn't sent again).
  const listed = row ?? jobs.get(home, rowKey);
  const carriedOn = (listed?.started_ms ?? Infinity) < performance.timeOrigin || listed?.put_off !== undefined;
  // Its bytes going up are its row's beat (Nov 21): noted only as it began, an upload of hours read as still.
  const moving = () => jobs.beat(home, rowKey);
  if (await archiveExportFile(output, key, exportCloud, freeBytes, signal, carriedOn, moving, wanted, !forShare)) {
    try {
      remember(home, id, record);
    } catch { /* the list keeps the local-only record */ }
    // Its review's copy landed while this one went up: this one goes again.
    const held = fs.existsSync(output) ? reviewCopyOf(home, id, output, fs.statSync(output).size) : null;
    if (held !== null) await heldByReview(home, id, output, held, fs.statSync(output).size);
    diag.info("export", `${id}: archived ${output} to ${key}${fs.existsSync(output) ? " (the local copy kept: being read, or the newest with room for it)" : " and deleted the local copy"}`);
    return "up";
  }
  if (signal?.aborted) {
    diag.info("export", `${id}: the upload of ${output} to the cloud stopped: a newer export of it is being made`);
    return "stopped";
  }
  diag.warn("export", `${id}: cloud archive of ${output} unverified; local copy kept`);
  return "not up";
}

/**
 * An `archive` job's upload, however it goes: up, stopped for a newer export,
 * or its file gone, it's crossed off; not up (offline, signed out, the relay
 * down: Marc's Mac, Nov 18, where three restarts left one "given up"), it's
 * put off and tried again by itself, an hour and then a day later.
 */
export async function archiveJob(home: string | null, job: string, send: () => Promise<Archived>): Promise<void> {
  let went: Archived;
  try {
    went = await send();
  } catch (error) {
    if (error instanceof jobs.Gone) {
      jobs.end(home, job);
      return;
    }
    went = "not up";
    diag.warn("export", `${job}: archiving: ${diag.messageOf(error)}`);
  }
  // Behind its share: waiting, so nothing counts it as running (the Mac may sleep, an update isn't held), until the
  // share or its full-quality file ends (`wakeBehindShare`, from reviews.ts and the watch); the table's own wake is
  // only the last resort, an hour on. A restart meanwhile leaves it waiting, and the watch of the next run looks again.
  if (went === "behind") jobs.settle(home, job, "waiting", { step: BEHIND_SHARE, retry_at: nowMs() + failure.scaled(behindShare.backstopMs) });
  else if (went === "not up") jobs.wait(home, job, "its export's cloud copy didn't go up");
  else jobs.end(home, job);
}

/**
 * `archiveFinished`, noted as going up while it does: a newer export of the
 * same file stops it (`ExportRegistry.start`) rather than writing the file
 * under it, and the cleaners leave the file alone (`beingRead`).
 */
export async function archiveGoing(home: string, id: string, output: string, key: string, record: ExportRecord): Promise<Archived> {
  const stop = new AbortController();
  const sent = archiveFinished(home, id, output, key, record, stop.signal);
  const entry = { stop, done: sent.then(() => undefined, () => undefined) };
  archiving.set(output, entry);
  try {
    return await sent;
  } finally {
    if (archiving.get(output) === entry) archiving.delete(output);
  }
}

/** The chunk folder of a project's exports (the engine's chunks::folder), or of the ones named `project` (`exportPlan`'s `chunks`). */
export function chunkFolder(cache: string, project: string): string {
  return join(cache, "export-chunks", project.replace(/[^A-Za-z0-9_-]/g, "_"));
}

/** Every chunk folder of `project`'s exports: its own, each framed export's (`<id>.<w>x<h>-<fill>`) and each part's (`….part-<from>-<to>`, render.rs `chunk_name`). */
export function chunkFolders(cache: string, project: string): string[] {
  const own = chunkFolder(cache, project);
  const framed = new RegExp(`^${own.slice(own.lastIndexOf("/") + 1)}(_\\d+x\\d+-[A-Za-z]+(_part-\\d+-\\d+)?|_part-\\d+-\\d+)$`);
  let names: string[] = [];
  try {
    names = fs.readdirSync(join(cache, "export-chunks"));
  } catch {
    // None yet.
  }
  return [own, ...names.filter((name) => framed.test(name)).map((name) => join(cache, "export-chunks", name))];
}

/** Whether `path`, a URL, reads the cloud object `object`: named in its `key`, or at the end of its path (a signed URL's). */
function readsObject(path: string, object: string): boolean {
  try {
    const url = new URL(path);
    const named = url.searchParams.get("key") ?? decodeURIComponent(url.pathname).replace(/^\/+/, "");
    return named === object || named.endsWith(`/${object}`);
  } catch {
    return false;
  }
}

/**
 * What a media of an edit about to be exported is, for the keys of its chunks and sound, or null when that can't be
 * told (it's then keyed by its file, as it was). Nov 23, Boyfriends: a graphic drawn again, a render going up to the
 * cloud or coming back to the cache, and a strip attached again each changed the path or media id its chunks were keyed
 * by, with the same picture. A graphic is its code (`effect_key`, which holds what it draws over, its fonts, Edit's
 * runtime and the frame): its render at that key is what's shown, wherever the file is. Footage is its cloud source,
 * only while what's read is that very original: its object's URL, or a file here of its size. A proxy, a stand-in
 * still or a file changed in place is never taken for it.
 */
export function contentOf(media: Media, sizeOf: (path: string) => number | null = (path) => (drives.answering(path) ? fs.statSync(path, { throwIfNoEntry: false })?.size ?? null : null)): string | null {
  const picture = `${media.width}x${media.height}`;
  const known = pictureContent(media);
  if (known !== null) return known;
  if (typeof media.effect === "string") {
    if (typeof media.effect_key !== "string") return null;
    return `effect:${media.effect}:${media.effect_key}:${media.stacked_alpha === true ? "stacked" : "whole"}:${picture}`;
  }
  const cloud = media.cloud;
  if (cloud === undefined || cloud === null || cloud.source === "" || cloud.original === "" || !(cloud.size > 0)) return null;
  const isIt = media.path.includes("://") ? readsObject(media.path, cloud.original) : sizeOf(media.path) === cloud.size;
  return isIt ? `cloud:${cloud.source}:${cloud.size}:${picture}` : null;
}

/**
 * Pictures told by their bytes, by file (Nov 30): a channel's watermark (channel_marks.ts `addWatermark` notes its
 * picture as it lays it), keyed by what it is rather than by its file here, so a chunk under a watermark is the same
 * chunk whichever machine renders or joins it (export_farm.ts: the farm, the idle pre-render).
 */
const pictures = new Map<string, string>();

/** `path` holds the picture whose bytes hash to `sha256`. */
export function notePicture(path: string, sha256: string): void {
  pictures.set(path, sha256);
}

/** The sha256 of the picture at `path`, when it's one noted. */
export function pictureSha(path: string): string | null {
  return pictures.get(path) ?? null;
}

/** A noted picture's content (`picture:<sha256>:<w>x<h>`), else null. */
export function pictureContent(media: Media): string | null {
  const sha = media.kind === "image" ? pictures.get(media.path) : undefined;
  return sha === undefined ? null : `picture:${sha}:${media.width}x${media.height}`;
}

/** Each media of `project` that can be told by its content (`contentOf`), by id: what the engine keys its chunks by. */
export function contentsOf(project: Project, sizeOf?: (path: string) => number | null): Record<string, string> {
  const contents: Record<string, string> = {};
  for (const media of project.media) {
    const content = contentOf(media, sizeOf);
    if (content !== null) contents[media.id] = content;
  }
  return contents;
}

/**
 * The last export's file, fetched back from the cloud when it was archived,
 * so a re-export copies the chunks that didn't change out of it: with the
 * file gone the engine reuses nothing (its manifest wants the file as it was
 * written), and every re-export since exports went to the cloud rendered the
 * whole video again: 30–40 minutes for a fix in the intro (Oct 29). Its
 * manifest gets the fetched copy's time. The path fetched, else null.
 */
export async function restorePrevious(cache: string, home: string, project: string, fetch: (key: string, dest: string) => Promise<void> = (key, dest) => cloud.download(key, dest), signal?: AbortSignal): Promise<string | null> {
  if (signal?.aborted) return null;
  const manifest = join(chunkFolder(cache, project), "manifest-v1.json");
  let text: string;
  let output: string;
  let size: number;
  try {
    text = fs.readFileSync(manifest, "utf8");
    const value = JSON.parse(text) as { output?: unknown; size?: unknown };
    if (typeof value.output !== "string" || typeof value.size !== "number") return null;
    [output, size] = [value.output, value.size];
  } catch {
    return null;
  }
  if (!drives.answering(output) || fs.existsSync(output)) return null;
  const key = cloudKeyFor(home, output);
  if (key === null) return null;
  try {
    fs.mkdirSync(parent(output) ?? ".", { recursive: true });
    await fetch(key, output);
  } catch (error) {
    if (!signal?.aborted) diag.warn("export", `fetching the last export back to reuse its chunks: ${diag.messageOf(error)}; it renders whole`);
    fs.rmSync(output, { force: true });
    return null;
  }
  if (!fs.existsSync(output) || fs.statSync(output).size !== size) {
    fs.rmSync(output, { force: true });
    return null;
  }
  // The time as text: nanoseconds are past what a JS number holds exactly.
  const ns = fs.statSync(output, { bigint: true }).mtimeNs.toString();
  writeAtomic(manifest, text.replace(/"modified_ns"\s*:\s*\d+/, `"modified_ns":${ns}`));
  diag.info("export", `${project}: fetched the last export back so its unchanged chunks are reused`);
  return output;
}

/** The chunks the last whole export of `project` was joined from: each one's content key, first frame in the file and length. */
export function lastChunks(cache: string, project: string): { output: string; size: number; fps: number; chunks: { key: string; at: number; frames: number }[] } | null {
  try {
    const value = JSON.parse(fs.readFileSync(join(chunkFolder(cache, project), "manifest-v1.json"), "utf8")) as Record<string, unknown>;
    if (typeof value.output !== "string" || typeof value.size !== "number" || typeof value.fps !== "number" || !Array.isArray(value.chunks)) return null;
    const chunks = (value.chunks as Record<string, unknown>[]).filter((one) => typeof one.key === "string" && typeof one.at === "number" && typeof one.frames === "number") as { key: string; at: number; frames: number }[];
    return chunks.length === value.chunks.length && chunks.length > 0 ? { output: value.output, size: value.size, fps: value.fps, chunks } : null;
  } catch {
    return null;
  }
}

// ---------------------------------------------------------------- the bar
//
// What the bar says while the engine renders (Nov 21, a MacBook Air): an export killed at 29.9% was carried on by
// itself a second later, reused 6 of its 26 chunks and came out right, but its bar went back to 1%, crawled, and went
// from 77% to 100% at the end; a fresh export's join (22 s there) said 100% all the while. The engine's fraction
// counts only the chunks it has left to make (render.rs `export_chunked`: their share of the frames, and 5% for the
// sound when it's mixed again) and says nothing while it joins. What it writes says the rest, read here without the
// engine knowing: its plan and the chunks already there (`plan-v1.json`, a file per chunk made, the last export's
// manifest), the list it joins from, and its file growing as it's joined. So the chunks made before count as done
// from the start, the join and the sound's mix are said and the join has the end of the bar to itself, and the bar
// never goes back within an export.

/** The end of the bar a chunked export's join fills: its chunks copied into one file, the file's index moved to its front, its frames counted. */
export const JOIN_SHARE = 0.06;
/** The sound mix's share of the engine's fraction when it's mixed again (render.rs `sound_share`). */
const SOUND_SHARE = 0.05;
/** Of the join's end of the bar, what its copy fills (by the bytes written); its +faststart pass and frame count the rest, by the clock. */
const JOIN_COPY = 0.45;
/** A plan written this long before the engine job started is still its own (a disk that keeps times to the second). */
const PLAN_SLACK_MS = 2_000;
/** How often the bar looks at what the engine has written (tests look more often). */
export const barLooks = { everyMs: 500 };
/** Said while the engine joins its chunks into the file, and while the sound's mix goes on after the picture is done. */
export const JOINING = "joining the pieces into one file";
export const MIXING = "mixing the sound";

/** An engine job's chunks as it planned them (`plan-v1.json`, chunks.rs `write_plan`). */
interface ChunkPlan {
  extension: string;
  chunks: { key: string; frames: number }[];
  frames: number;
}

async function statOf(path: string): Promise<fs.Stats | null> {
  try {
    return await fs.promises.stat(path);
  } catch {
    return null;
  }
}

/**
 * The plan in chunk folder `dir` and the share of its frames already made: chunk files there from before `since` (any,
 * with `since` null), and the chunks the engine copies out of the last export (`last`, while its file is the one its
 * manifest names). Null with no plan, or one older than `since` (another run's, not this engine job's).
 */
export async function madeShare(dir: string, since: number | null, last: ReturnType<typeof lastChunks>): Promise<{ plan: ChunkPlan; made: number } | null> {
  const file = join(dir, "plan-v1.json");
  const stat = await statOf(file);
  if (stat === null || (since !== null && stat.mtimeMs < since - PLAN_SLACK_MS)) return null;
  let plan: ChunkPlan;
  try {
    const value = JSON.parse(await fs.promises.readFile(file, "utf8")) as { extension?: unknown; chunks?: unknown };
    if (typeof value.extension !== "string" || !Array.isArray(value.chunks)) return null;
    const chunks = (value.chunks as Record<string, unknown>[])
      .filter((one) => typeof one.key === "string" && typeof one.start === "number" && typeof one.end === "number")
      .map((one) => ({ key: one.key as string, frames: Math.max(0, (one.end as number) - (one.start as number)) }));
    plan = { extension: value.extension, chunks, frames: chunks.reduce((sum, one) => sum + one.frames, 0) };
  } catch {
    return null;
  }
  if (plan.frames <= 0) return null;
  const old = last !== null && (await statOf(last.output))?.size === last.size ? new Map(last.chunks.map((one) => [one.key, one.frames])) : new Map<string, number>();
  const files = await Promise.all(plan.chunks.map((chunk) => statOf(join(dir, `${chunk.key}.${plan.extension}`))));
  let made = 0;
  plan.chunks.forEach((chunk, at) => {
    const own = files[at];
    if (own !== null && own !== undefined) {
      if (since === null || own.mtimeMs < since) made += chunk.frames;
    } else if (since !== null && old.get(chunk.key) === chunk.frames) made += chunk.frames;
  });
  return { plan, made: made / plan.frames };
}

/** The engine's file for `output` while it's made (render.rs `partial_path`: this server's pid, as the engine runs in it). */
export function partialOf(output: string, project: string, format: ExportOptions["format"]): string {
  const extension = { h264: "mp4", hevc: "mp4", prores: "mov", gif: "gif", wav: "wav", mp3: "mp3", png: "png" }[format] ?? "mp4";
  return `${output}.${process.pid}-${project}.partial.${extension}`;
}

/**
 * One export's bar (0–1 of its encode, `shownProgress` adds its prep): the engine's fraction with the chunks made
 * before counted as done, the join's end of the bar, and what it's on. Looked at as the engine reports and every
 * `barLooks.everyMs`; `engineBegins` for each engine job of the export (a stall's restart is another).
 */
export class ExportBar {
  /** The share of the video made before this engine job; null until its plan is read. */
  made: number | null = null;
  /** Its plan is read: the chunks and the join are known (else the engine's fraction is the whole bar, as before). */
  private plan: ChunkPlan | null = null;
  /** Looked for its plan once the engine had reported: a whole export (not in chunks) writes none. */
  private settled = false;
  private since = 0;
  /** The engine's fraction last heard. */
  private engine = 0;
  private heard = false;
  /** Its sound is mixed again: assumed when the edit has sound, seen as the mix's files appear. */
  private mixing: boolean;
  private picture = false;
  private mixDone = false;
  /** The join: when it began, the bytes it copies, those written and when they last grew, and when its copy was done. */
  private join: { at: number; expected: number; written: number; grew: number; copied: number | null } | null = null;
  private looking = false;
  /** The last export's manifest, read once an engine job's plan is (`madeShare`). */
  private lastRead: ReturnType<typeof lastChunks> = null;

  /** The engine's file while it's made (`partialOf`), set as each engine job begins. */
  private partial = "";

  constructor(
    private readonly folder: string,
    audio: boolean,
    private readonly last: () => ReturnType<typeof lastChunks>,
    private readonly now: () => number = Date.now,
  ) {
    this.mixing = audio;
  }

  /** A new engine job starts (`since`: the time just before it did), making `partial`. */
  engineBegins(since: number, partial: string): void {
    this.partial = partial;
    this.made = null;
    this.plan = null;
    this.settled = false;
    this.since = since;
    this.engine = 0;
    this.heard = false;
    this.picture = false;
    this.mixDone = false;
    this.join = null;
  }

  /** The engine's fraction (render.rs `export_chunked`'s, 0–1). */
  hear(fraction: number): void {
    this.engine = Math.min(1, Math.max(0, fraction));
    this.heard = true;
  }

  /** Whether the bar can be said: its plan read, or none to read. */
  get ready(): boolean {
    return this.plan !== null || this.settled;
  }

  /** The encode's share of the bar now, 0–1. */
  get encode(): number {
    if (this.plan === null) return this.engine;
    const made = this.made ?? 0;
    const sound = this.mixing ? SOUND_SHARE : 0;
    // The engine's fraction leaves out the picture made before: (1 − the sound's share) of its frames (render.rs `picture_share`).
    const render = this.join !== null ? 1 : Math.min(1, this.engine + (1 - sound) * made);
    return (1 - JOIN_SHARE) * render + JOIN_SHARE * this.joined();
  }

  /** What it's on, when it's past its frames: the sound's mix after the picture, or the join. */
  get phase(): string | undefined {
    if (this.join !== null) return JOINING;
    if (this.picture && this.mixing && !this.mixDone) return MIXING;
    return undefined;
  }

  /** The join's own part done, 0–1: its copy by the bytes written, then by the clock (never 1 until the engine ends). */
  private joined(): number {
    const join = this.join;
    if (join === null) return 0;
    const copy = join.expected > 0 ? Math.min(1, join.written / join.expected) : 0;
    if (join.copied === null) return JOIN_COPY * copy;
    // The +faststart pass rewrites the file and the frame count reads it: about as long again as the copy took.
    const took = Math.max(1_000, join.copied - join.at);
    const rest = 1 - Math.exp(-(this.now() - join.copied) / took);
    return Math.min(0.99, JOIN_COPY + (1 - JOIN_COPY) * rest);
  }

  /** Looks at what the engine has written: its plan, the sound's mix, the join. Never two looks at once. */
  async look(): Promise<void> {
    if (this.looking) return;
    this.looking = true;
    try {
      if (this.plan === null && !this.settled) {
        const heardBefore = this.heard;
        this.lastRead = this.last();
        const read = await madeShare(this.folder, this.since, this.lastRead);
        if (read !== null) {
          this.plan = read.plan;
          this.made = read.made;
        } else if (heardBefore) this.settled = true;
      }
      const plan = this.plan;
      if (plan === null) return;
      const sound = `${this.partial}.sound.m4a`;
      if (!this.mixDone) {
        const [mixed, mixing, scratch] = await Promise.all([statOf(sound), statOf(`${sound}.mixing.m4a`), statOf(`${sound}.mix.f32`)]);
        if (mixed !== null) this.mixDone = true;
        if (mixed !== null || mixing !== null || scratch !== null) this.mixing = true;
      }
      if (this.join === null) {
        if ((await statOf(`${this.partial}.chunks.txt`)) !== null) {
          // Its chunks are all made: what it copies is about their bytes, those copied from the last export, and the sound.
          const last = this.lastRead;
          const files = await Promise.all(plan.chunks.map((chunk) => statOf(join(this.folder, `${chunk.key}.${plan.extension}`))));
          const own = new Set(plan.chunks.filter((_, at) => files[at] !== null).map((chunk) => chunk.key));
          const lastFrames = last?.chunks.reduce((sum, one) => sum + one.frames, 0) ?? 0;
          const old = last === null || lastFrames <= 0 ? 0 : plan.chunks.filter((chunk) => !own.has(chunk.key)).reduce((sum, chunk) => sum + chunk.frames, 0) * (last.size / lastFrames);
          const bytes = files.reduce((sum, one) => sum + (one?.size ?? 0), 0) + old + ((await statOf(sound))?.size ?? 0);
          this.join = { at: this.now(), expected: bytes, written: 0, grew: this.now(), copied: null };
        } else if (this.mixing && !this.mixDone && !this.picture && this.engine >= (1 - SOUND_SHARE) * (1 - (this.made ?? 0)) - 0.005) {
          // Its frames may all be there: the picture is done when every chunk's file is (each renamed into place whole).
          const files = await Promise.all(plan.chunks.map((chunk) => statOf(join(this.folder, `${chunk.key}.${plan.extension}`))));
          const copied = new Set(this.lastRead?.chunks.map((one) => one.key) ?? []);
          this.picture = plan.chunks.every((chunk, at) => files[at] !== null || copied.has(chunk.key));
        }
      }
      const join_ = this.join;
      if (join_ !== null && join_.copied === null) {
        const written = (await statOf(this.partial))?.size ?? 0;
        if (written > join_.written) {
          join_.written = written;
          join_.grew = this.now();
        }
        // Copied: about all its bytes there, or the file standing still once it has some (the guess was over).
        const still = join_.written > 0 && this.now() - join_.grew >= 3 * barLooks.everyMs;
        if (join_.expected <= 0 || join_.written >= join_.expected * 0.98 || still) join_.copied = this.now();
      }
    } finally {
      this.looking = false;
    }
  }
}

/**
 * Deletes local copies of exports archived in the cloud (verified by size),
 * never `except` or one being read, as the disk `except` is on runs short
 * (four of them filled this Mac on Oct 29): with `KEEP_WHEN_FREE` or less
 * free, every one but each project's newest; with under `KEEP_NEWEST_FREE`
 * still, the newest of other projects on that disk too, the oldest first,
 * until there's room again. Bytes freed.
 */
export function dropKept(home: string, except: string, free: (path: string) => number = freeBytes): number {
  if (!drives.answering(except) || free(except) > KEEP_WHEN_FREE) return 0;
  const records = Object.values(readRecords(home));
  const newest = new Set(records.map((own) => own.reduce<ExportRecord | null>((best, one) => (best === null || one.finished_ms >= best.finished_ms ? one : best), null)?.path).filter((path) => path !== undefined));
  const droppable = (record: ExportRecord): number | null => {
    // Nor one another export copies its unchanged chunks out of (`holdFiles`: the last export, held as its render goes).
    if (record.cloudKey === undefined || record.path === except || reading.has(record.path) || filePins.pinned(record.path) || !drives.answering(record.path) || !fs.existsSync(record.path)) return null;
    const size = fs.statSync(record.path).size;
    return record.bytes !== null && size !== record.bytes ? null : size;
  };
  let freed = 0;
  for (const record of records.flat()) {
    if (newest.has(record.path)) continue;
    const size = droppable(record);
    if (size === null) continue;
    void drives.remove(record.path);
    freed += size;
  }
  const disk = (path: string): number => { if (!drives.answering(path)) return -2; try { return fs.statSync(path).dev; } catch { return -1; } };
  const here = disk(parent(except) ?? ".");
  const others = records.flat().filter((record) => newest.has(record.path) && disk(record.path) === here).sort((a, b) => a.finished_ms - b.finished_ms);
  // What's freed counts as it's asked for: a delete on an external drive comes back after this (drives.ts `remove`).
  let going = 0;
  for (const record of others) {
    if (free(except) + going >= KEEP_NEWEST_FREE) break;
    const size = droppable(record);
    if (size === null) continue;
    if (drives.driveOf(record.path) !== null) going += size;
    void drives.remove(record.path);
    freed += size;
  }
  if (freed > 0) diag.info("export", `freed ${(freed / 1e9).toFixed(1)} GB: exports already in the cloud, kept here while there was room`);
  return freed;
}

/**
 * Room asked for on the disk holding `dir` (an export, the cache's cleaner): the local copies of exports already in the
 * cloud (verified by size) go, the oldest first, until `free()` is `wanted` (the project's newest unshared one kept
 * while there was room among them: `letGoHere`). Never one being read, pinned for its chunks, or a share's
 * full-quality upload still to send. Bytes freed.
 */
export function dropArchived(home: string, dir: string, wanted: number, free: () => number): number {
  if (free() >= wanted) return 0;
  const here = deviceOf(dir);
  if (here === -1) return 0;
  const sending = new Set(jobs.list(home, "full").filter((job) => jobs.live(job)).map((job) => job.args.path));
  let freed = 0;
  // Deletes on an external drive come back after this (drives.ts `remove`): what they free counts as asked for.
  let going = 0;
  for (const record of Object.values(readRecords(home)).flat().sort((a, b) => a.finished_ms - b.finished_ms)) {
    if (free() + going >= wanted) break;
    if (record.cloudKey === undefined || reading.has(record.path) || filePins.pinned(record.path) || sending.has(record.path) || !drives.answering(record.path) || deviceOf(record.path) !== here) continue;
    let size: number;
    try {
      size = fs.statSync(record.path).size;
    } catch {
      continue;
    }
    if (record.bytes !== null && size !== record.bytes) continue;
    if (drives.driveOf(record.path) !== null) going += size;
    void drives.remove(record.path);
    freed += size;
  }
  if (freed > 0) diag.info("export", `freed ${(freed / 1e9).toFixed(1)} GB for room asked: exports already in the cloud, kept here`);
  return freed;
}

/** The cloud key recorded for `path`, when its local copy was archived. */
export function cloudKeyFor(home: string, path: string): string | null {
  for (const own of Object.values(readRecords(home))) {
    const hit = own.find((record) => record.path === path);
    if (hit?.cloudKey !== undefined) return hit.cloudKey;
  }
  return null;
}

/** A project's timeline as a fingerprint: the same whatever revision or machine saved it, different after any edit. */
export function timelineHash(project: Project): string {
  return createHash("sha256").update(jsonForSerde(project)).digest("hex").slice(0, 16);
}

/** The picture clips of an export's timeline ([id, start, duration] frames): a review note's moment finds its clip by them after later edits. */
export function clipMap(project: Project): [string, number, number][] {
  return project.clips.filter((clip) => clip.type === "video").map((clip): [string, number, number] => [clip.id, clip.start, clip.duration]);
}

/** Where an export's clip map is kept, by its timeline (`timelineHash`). */
export function mapFile(home: string, timeline: string): string {
  return join(home, "export-maps", `${timeline}.json`);
}

/** How many exports of the whole edit a project keeps listed (the oldest drop off the list; their files stay). */
const KEEP_LISTED = 30;
/** And of parts of it (an in/out span, a marked stretch, stretches joined), apart: a batch of 36 cut-ins pushed every whole export off the list, and its own first six. */
const KEEP_PARTS = 200;

/**
 * Holds what an export of `project` reads against everything that deletes
 * Edit's own files (file_pins.ts), from the moment it's asked for until its
 * render ends: its files here (an effect's render before it goes up, footage
 * added here), the cache's copies of its renders, and the file its unchanged
 * chunks are copied out of (the last export; the engine's manifest names
 * it). Sphe's M4, Nov 17: the render the export had planned was deleted 5 s
 * in by the swap into the cache once it went up, and Retry's room-making took
 * the 7.3 GB file it would have copied every chunk from. `reuse` lets go of
 * only the latter (when there's no room for both, the room comes first).
 */
export function holdFiles(cache: string, project: Project, chunks: string = project.id): { media: () => void; reuse: () => void; reusable: boolean } {
  const paths: string[] = [];
  for (const media of project.media) {
    if (!media.path.includes("://")) paths.push(media.path);
    const cloud = media.cloud;
    if (cloud !== undefined && cloud !== null && cloud.proxy === cloud.original) paths.push(cachePath(cache, cloud.original));
  }
  const last = lastChunks(cache, chunks)?.output;
  const reused = last === undefined ? [] : [last];
  return { media: filePins.pin(paths), reuse: filePins.pin(reused), reusable: reused.some((path) => isFile(path)) };
}

/**
 * The edit an export was taken of, with each effect's render whose file has
 * gone since (swapped into the cache once it went up, an older snapshot carried
 * on after a restart) read from where the edit has that same render now: the
 * same effect at the same key, or one made again for this export (`remade`).
 * The edit itself is unchanged: only where its renders are read from.
 */
export function located(snapshot: Project, live: Project | null, remade: ReadonlySet<string> = new Set(), here: (path: string) => boolean = isFile): Project {
  if (live === null) return snapshot;
  let out: Project | null = null;
  snapshot.media.forEach((media, index) => {
    const name = media.effect;
    if (typeof name !== "string" || typeof media.effect_key !== "string") return;
    const cloud = media.cloud !== undefined && media.cloud !== null;
    if (!remade.has(name) && (cloud || here(media.path))) return;
    const now = live.media.find((one) => one.id === media.id && one.effect === name && (remade.has(name) || one.effect_key === media.effect_key));
    if (now === undefined || typeof now.effect_key !== "string") return;
    out ??= structuredClone(snapshot);
    const into = out.media[index]!;
    into.path = now.path;
    into.effect_key = now.effect_key;
    if (now.cloud !== undefined && now.cloud !== null) into.cloud = structuredClone(now.cloud);
    else delete into.cloud;
  });
  return out ?? snapshot;
}

/** The effect whose render (as the engine was handed it, `exported`) an export's error names, and whether its file is there (unreadable) or gone. */
export function effectIn(error: string, exported: Project): { name: string; key: string; path: string; unreadable: boolean } | null {
  for (const media of exported.media) {
    if (typeof media.effect !== "string" || typeof media.effect_key !== "string" || media.path === "" || !error.includes(media.path)) continue;
    return { name: media.effect, key: media.effect_key, path: media.path, unreadable: isFile(media.path) };
  }
  return null;
}

/** Effects' renders an export makes again or fetches again for itself before it gives up (each once). */
const REMAKES = 3;

/**
 * The project as an export running for it was asked for, kept while it runs
 * so an export a restart cut short carries on with that timeline, not edits
 * made since (`resumeSnapshot`).
 */
function snapshotFile(home: string, id: string): string {
  return join(home, "jobs", `export-${id}.json`);
}

/**
 * A kept timeline the last run left for an export its share carries on (the
 * share keeps its own): removed. One this run wrote (that share's export,
 * started again under the same name) is newer than this process, and stays.
 */
export function dropLeftSnapshot(home: string, id: string, args: Record<string, unknown>): void {
  const path = args.snapshot;
  if (typeof path !== "string" || path !== snapshotFile(home, id)) return;
  try {
    if (fs.statSync(path).mtimeMs < performance.timeOrigin) fs.rmSync(path, { force: true });
  } catch {
    // Gone already.
  }
}

/** The project an export a restart cut short was started with, if it was kept. */
export function resumeSnapshot(home: string, id: string, args: Record<string, unknown>): Project | null {
  const path = args.snapshot;
  // Only the file Edit keeps for it: jobs.json names nothing else to read.
  if (typeof path !== "string" || path !== snapshotFile(home, id)) return null;
  try {
    return JSON.parse(fs.readFileSync(path, "utf8")) as Project;
  } catch {
    return null;
  }
}

function recordsFile(home: string): string {
  return join(home, "exports.json");
}

function readRecords(home: string): Record<string, ExportRecord[]> {
  try {
    const value = JSON.parse(fs.readFileSync(recordsFile(home), "utf8")) as unknown;
    return typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, ExportRecord[]>) : {};
  } catch {
    return {};
  }
}

function writeRecords(home: string, records: Record<string, ExportRecord[]>): void {
  writeAtomic(recordsFile(home), JSON.stringify(records, null, 1));
}

/**
 * Told a project's export list changed (one listed, archived or deleted; a share made a review version of one): the
 * server says `{type: "exports", id}` to every page and phone listening (serve.ts), so an exports sheet follows live.
 */
export const exportsChanged = { hear: (_id: string): void => {} };

/** The record of `path` among any project's exports, and whose it is. */
export function recordOf(home: string, path: string): { project: string; record: ExportRecord } | null {
  for (const [project, own] of Object.entries(readRecords(home))) {
    const record = own.find((one) => one.path === path);
    if (record !== undefined) return { project, record };
  }
  return null;
}

/** Project `id`'s exports, newest first, each saying whether its file is still there. */
export function listExports(home: string, id: string): (ExportRecord & { missing: boolean })[] {
  return [...(readRecords(home)[id] ?? [])]
    .reverse()
    .map((record) => ({ ...record, missing: drives.answering(record.path) && !fs.existsSync(record.path) && record.cloudKey === undefined }));
}

function remember(home: string, id: string, record: ExportRecord): void {
  const records = readRecords(home);
  const own = (records[id] ?? []).filter((one) => one.path !== record.path);
  own.push(record);
  // A record from before `whole` was kept counts as whole.
  const whole = own.filter((one) => one.whole !== false);
  const parts = own.filter((one) => one.whole === false);
  const kept = new Set([...whole.slice(Math.max(whole.length - KEEP_LISTED, 0)), ...parts.slice(Math.max(parts.length - KEEP_PARTS, 0))]);
  records[id] = own.filter((one) => kept.has(one));
  writeRecords(home, records);
  exportsChanged.hear(id);
}

/** Lists a file made of exports (marked stretches joined, ranges.ts), so it's downloaded and shown as one. */
export function listMade(home: string, id: string, record: ExportRecord): void {
  remember(home, id, record);
}

/** Takes files off project `id`'s list (the parts of one joined), leaving the files as they are. */
export function unlist(home: string, id: string, paths: string[]): void {
  const records = readRecords(home);
  const own = records[id];
  if (own === undefined) return;
  records[id] = own.filter((one) => !paths.includes(one.path));
  writeRecords(home, records);
}

/**
 * An export's exact file is in the cloud already as a review's full-quality
 * download (`key`, `size` bytes): its own archive would be a second copy of
 * the same bytes (Sphe, Nov 11: 111 GB of exports were stored twice). The
 * archive under `edit/exports/` goes (the relay lets a project's people
 * delete its own exports) and the export points at the review's copy, which
 * it's restored from; one still to go up is never sent (`archiveFinished`).
 * A newer export written to the same path since (another size) is left as it
 * is. A delete the cloud refuses (an older relay) leaves both: nothing lost.
 */
export async function heldByReview(home: string, id: string, path: string, key: string, size: number): Promise<void> {
  const records = readRecords(home);
  const record = (records[id] ?? []).find((one) => one.path === path);
  if (record === undefined || (record.bytes !== null && record.bytes !== size)) return;
  const archive = record.cloudKey;
  if (archive === key) return;
  if (archive !== undefined && archive.startsWith(`edit/exports/${id}/`)) {
    try {
      await cloud.remove([archive]);
    } catch (error) {
      diag.warn("export", `${id}: ${archive} is the same file as the review's ${key}, and stays: ${diag.messageOf(error)}`);
      return;
    }
  }
  const now = readRecords(home);
  const fresh = (now[id] ?? []).find((one) => one.path === path);
  if (fresh === undefined) return;
  fresh.cloudKey = key;
  writeRecords(home, now);
  diag.info("export", `${id}: ${path} is kept in the cloud once, as the review's ${key}${archive !== undefined && archive !== key ? ` (${archive} removed)` : ""}`);
}

/** Project `id`'s exports whose one copy in the cloud is a file under `prefix` (a review link's download: `heldByReview`). */
export function heldUnder(home: string, id: string, prefix: string): ExportRecord[] {
  return (readRecords(home)[id] ?? []).filter((record) => record.cloudKey?.startsWith(prefix) === true);
}

/**
 * An export kept in the cloud only as a review link's download, the link being deleted (reviews.ts `removeLink`):
 * its record lets go of that copy, and its file, still here, goes up again as its own archive (`edit/exports/`, an
 * `archive` row as after its export, so a restart carries it on). Its key, or null when it isn't listed or isn't here.
 */
export function archiveAgain(home: string, id: string, path: string, send: (output: string, key: string, record: ExportRecord) => Promise<Archived>): string | null {
  const records = readRecords(home);
  const record = (records[id] ?? []).find((one) => one.path === path);
  if (record === undefined || !isFile(path)) return null;
  delete record.cloudKey;
  writeRecords(home, records);
  const key = exportCloudKey(id, fileName(path) ?? "export.mp4");
  const listedAs: ExportRecord = { ...record, cloudKey: key };
  const job = jobs.begin(home, "archive", id, { output: path, key, record: listedAs }, path, "uploading");
  void archiveJob(home, job, () => send(path, key, listedAs));
  return key;
}

/**
 * Project `id`'s exports kept in the cloud only as a review link's download (under `prefix`), the link deleted on another
 * computer: each record moves to its own archive, which the deleting computer copied there (reviews.ts
 * `rescueVersions`) when it's whole; else one still here goes up again (`archiveAgain`); else it's lost, and said.
 */
export async function repointHeld(home: string, id: string, prefix: string, send: (output: string, key: string, record: ExportRecord) => Promise<Archived>, head: (key: string) => Promise<{ size: number } | null> = cloud.head): Promise<void> {
  for (const record of heldUnder(home, id, prefix)) {
    const key = exportCloudKey(id, fileName(record.path) ?? "export.mp4");
    const there = await head(key);
    if (there !== null && (record.bytes === null || there.size === record.bytes)) {
      const now = readRecords(home);
      const fresh = (now[id] ?? []).find((one) => one.path === record.path);
      if (fresh === undefined) continue;
      fresh.cloudKey = key;
      writeRecords(home, now);
      diag.info("export", `${id}: ${record.path} was kept in the cloud only as a deleted link's download: now its own ${key}`);
    } else if (archiveAgain(home, id, record.path, send) === null) {
      diag.warn("export", `${id}: ${record.path} was kept in the cloud only as ${record.cloudKey}, deleted with its link elsewhere, and isn't here: lost`);
    }
  }
}

/**
 * Project `id`'s export at `path` as its own archive in the cloud (`edit/exports/<id>/…`), once an upload of it going
 * now has ended (`moving` heard meanwhile, every 20 s): what a share's full-quality file is copied from inside the
 * cloud instead of being sent from here again (Nov 22: a share that followed a plain export sent the same gigabytes
 * up beside its archive, and one of an export archived earlier sent them a second time). Null when it has none.
 */
export async function ownArchive(home: string, id: string, path: string, moving?: () => void): Promise<{ key: string; bytes: number | null } | null> {
  const going = archiving.get(path);
  if (going !== undefined) {
    diag.info("export", `${id}: ${path} is going up to the cloud now: its review's copy waits for it and is copied there`);
    const beat = setInterval(() => moving?.(), 20_000);
    try {
      await going.done;
    } finally {
      clearInterval(beat);
    }
  }
  const record = (readRecords(home)[id] ?? []).find((one) => one.path === path);
  return record?.cloudKey?.startsWith(`edit/exports/${id}/`) === true ? { key: record.cloudKey, bytes: record.bytes } : null;
}

/**
 * Project `id`'s export at `path`, kept in the cloud only as a review link's download, copied back inside the cloud to
 * its own archive (a link being deleted, reviews.ts `removeLink`): its record names that copy, nothing sent from here.
 * The archive's key, or null when the relay can't copy (older than Nov 22) and the caller does as before.
 */
export async function copiedBack(home: string, id: string, path: string, copy: (from: string, to: string) => Promise<number | null> = cloud.copy): Promise<string | null> {
  const record = (readRecords(home)[id] ?? []).find((one) => one.path === path);
  if (record?.cloudKey === undefined) return null;
  const key = exportCloudKey(id, fileName(path) ?? "export.mp4");
  const size = await copy(record.cloudKey, key);
  if (size === null || (record.bytes !== null && size !== record.bytes)) return null;
  const now = readRecords(home);
  const fresh = (now[id] ?? []).find((one) => one.path === path);
  if (fresh === undefined) return null;
  fresh.cloudKey = key;
  writeRecords(home, now);
  return key;
}

/** The review's copy an export's file already is in the cloud, when it is (`heldByReview`). */
function reviewCopyOf(home: string, id: string, path: string, size: number): string | null {
  const record = (readRecords(home)[id] ?? []).find((one) => one.path === path);
  return record?.cloudKey !== undefined && record.cloudKey.startsWith(`edit/reviews/${id}/`) && (record.bytes === null || record.bytes === size) ? record.cloudKey : null;
}

/** The fewest frames a speed sample has: a short export is mostly its fixed start and finish. */
const SPEED_FRAMES = 1800;
/** Whether nothing of `project`'s earlier exports is kept to reuse: an export now renders every frame. */
function nothingToReuse(cache: string, project: string): boolean {
  try {
    return fs.readdirSync(chunkFolder(cache, project)).length === 0;
  } catch {
    return true;
  }
}

/** Whether `path` is one of the listed exports (of any project). */
export function listed(home: string, path: string): boolean {
  return Object.values(readRecords(home)).some((own) => own.some((record) => record.path === path));
}

/**
 * Deletes one of project `id`'s listed exports: its file and its place on
 * the list. Only a listed export's file is ever deleted.
 */
export function deleteExport(home: string, id: string, path: string): void {
  const records = readRecords(home);
  const own = records[id] ?? [];
  if (!own.some((record) => record.path === path)) throw new Error("not one of this project's exports");
  if (!drives.answering(path)) throw new Error(`${path}: its drive isn't answering; unplug it and plug it back in, then try again`);
  // On an external drive the delete goes off the thread (drives.ts `remove`, #74); one that doesn't come back is said there.
  if (drives.driveOf(path) !== null) void drives.remove(path);
  else {
    try {
      fs.rmSync(path, { force: true });
    } catch (error) {
      throw new Error(`${path}: ${ioMessage(error)}`);
    }
  }
  records[id] = own.filter((record) => record.path !== path);
  writeRecords(home, records);
  exportsChanged.hear(id);
  diag.info("export", `${id}: deleted the export ${path}`);
}

/** An export's options key with its watermark (a channel's picture id), so a share follows only an export with the same one. */
export function withWatermarkKey(key: string, watermark: string | undefined): string {
  return watermark === undefined ? key : `${key}|watermark:${watermark}`;
}

/** Export options as JSON with sorted keys: two asks for the same export compare equal. */
export function optionsKey(options: ExportOptions): string {
  const sorted = (value: unknown): unknown =>
    Array.isArray(value) ? value.map(sorted) : value !== null && typeof value === "object" ? Object.fromEntries(Object.entries(value).sort(([a], [b]) => a.localeCompare(b)).map(([key, one]) => [key, sorted(one)])) : value;
  return JSON.stringify(sorted(options));
}

/** What `native().exportPlan` answers. */
export type Planned = { plan: Plan; fps: number; chunks?: string | null };

/** Plans kept, by project: the revision they're of, and each by its options' text (`planExport`). */
const plans = new Map<string, { rev: number; byOptions: Map<string, Planned> }>();
/** Projects, and plans of one revision, kept at most (a plan is a few numbers). */
const PLANS_KEPT = 32;

/**
 * `native().exportPlan` of `project` as `options` ask, on the server's one thread (Nov 21: on a 2-hour edit one kept
 * it 716 ms; measured on 4,000 clips, 190 ms of a plan sent as JSON is the native side reading the project again, and
 * 2 ms is the plan). `rev` is the store's revision `project` is (`revOf`), or null when it isn't one (a clone, a kept
 * snapshot, an edit with its watermark over it): then it's sent as JSON as before. With one, it's planned by reference
 * to what native already holds of that revision, and kept by the options' text while that revision is the one
 * planned, so the same plan asked again (the same edit exported again, a stretch of a batch again)
 * costs nothing. A plan is of the project and the options alone (render.rs `export_plan`, `chunk_name`).
 */
export function planExport(project: Project, options: ExportOptions, rev: number | null): Planned {
  if (rev === null) return native().exportPlan({ json: jsonForSerde(project) }, options);
  let kept = plans.get(project.id);
  if (kept === undefined || kept.rev !== rev) {
    kept = { rev, byOptions: new Map() };
    plans.delete(project.id);
    plans.set(project.id, kept);
    for (const old of plans.keys()) {
      if (plans.size <= PLANS_KEPT) break;
      plans.delete(old);
    }
  }
  const text = optionsKey(options);
  const found = kept.byOptions.get(text);
  if (found !== undefined) return structuredClone(found);
  const made = withProject(project.id, rev, () => jsonForSerde(project), (input) => native().exportPlan(input, options));
  if (kept.byOptions.size >= PLANS_KEPT) kept.byOptions.delete(kept.byOptions.keys().next().value!);
  kept.byOptions.set(text, structuredClone(made));
  return made;
}

/** The revision `project` is in `store`: the very object the store holds for it (a revision's object is frozen), else null. */
export function revOf(store: Pick<Store, "get">, project: Project): number | null {
  const live = store.get(project.id);
  return live !== null && live.project === project ? live.rev : null;
}

/** For tests: no plan kept. */
export function forgetPlans(): void {
  plans.clear();
}

export class ExportRegistry implements seams.Exports {
  private jobs = new Map<string, Running>();
  /** Exports rendering on this Mac now: as many at once as it has room for (export_capacity.ts). */
  private localActive = 0;
  /** Of those, the places smooth playback's render holds (`takeTurn`): not exports, so nothing waits on them as on one. */
  private lent = 0;
  /** Smooth playback's renders waiting for a place: served before the exports in line (Sphe, Nov 3: "cut the line"). */
  private ahead: (((release: () => void) => void) & { giveWay?: (() => void) | undefined })[] = [];
  private localQueue: { running: Running; start: () => void; notify: () => void }[] = [];
  /** A look again at the line when an export waits for room (memory, the CPU) rather than for one to end. */
  private recheck: ReturnType<typeof setTimeout> | null = null;
  private recent = new Map<string, ExportActivity>();
  /** How an export was started, kept after it fails or is cancelled so it can be run again. Gone when it succeeds, or when the outcome leaves the recent list. */
  private held = new Map<string, { options: ExportOptions; output: string; extra: StartExtra }>();
  /** Files exported since the server started, newest last: the only ones it hands out or reveals. */
  private finished: string[] = [];

  /** Finished exports of this registry's going up to the cloud now. */
  private sending = 0;

  /** The data folder whose exports list this keeps (`<home>/exports.json`); none in some tests. */
  constructor(private readonly home: string | null = null) {
    // Its share-made exports waiting behind their share, from before a restart too, are looked at from the start.
    if (home !== null) watchBehind(home);
    // Its line looks again when a play stops (exports run one fewer at once while one is watched) and when the encoder
    // is let go (smooth playback's render waits for a share's review copy).
    if (home !== null) {
      playing.onChange((now) => {
        if (!now) this.drain();
      });
      encoder.onRelease(() => {
        if (this.ahead.length > 0) this.drain();
      });
    }
  }

  /** Whether `path` is a file this server exported, now or before a restart (and so may be downloaded or revealed). */
  exported(path: string): boolean {
    return this.finished.includes(path) || (this.home !== null && listed(this.home, path));
  }

  /** Whether an export is under way. */
  running(): boolean {
    return this.jobs.size > 0;
  }

  /** Whether a finished export is going up to the cloud (its project is free to export or share again meanwhile). */
  archiving(): boolean {
    return this.sending > 0;
  }

  /** Sends a finished export to the cloud (`archiveGoing`), counted as this Mac's work while it goes: after its export, or as the `archive` job a restart carries on. */
  async sendUp(home: string, id: string, output: string, key: string, record: ExportRecord): Promise<Archived> {
    this.sending += 1;
    try {
      return await archiveGoing(home, id, output, key, record);
    } finally {
      this.sending -= 1;
    }
  }

  /** Project `id`'s export under way: what it writes, its timeline (`timelineHash`) and options (`optionsKey`). */
  runningFor(id: string): { output: string; timeline: string; options: string } | null {
    const running = this.jobs.get(id);
    return running === undefined || running.cancelled ? null : { output: running.output, timeline: running.timeline, options: running.options };
  }

  /** Whether an export is rendering here (smooth playback's render isn't one). */
  localRunning(): boolean {
    return this.localActive - this.lent > 0;
  }

  /**
   * A place for smooth playback's render, as an export has: now when the Mac
   * has room (`release` given back at once), else `ready` is called with it
   * once there is, before the exports waiting in line. With three exports
   * queued, the edit open on this Mac got no smooth playback for hours; now it
   * waits only for the export rendering, and on a Max or an Ultra it renders
   * beside them. `cancel` drops a wait.
   */
  takeTurn(ready: (release: () => void) => void, giveWay?: () => void): { release: (() => void) | null; cancel: () => void } {
    if (this.ahead.length === 0 && this.localQueue.length === 0 && capacity.noRoom(this.localActive) === null && !this.copyHolds()) return { release: this.lend(giveWay), cancel: () => {} };
    const turn = (release: () => void) => ready(release);
    this.ahead.push(Object.assign(turn, { giveWay }));
    this.drain();
    return { release: null, cancel: () => { this.ahead = this.ahead.filter((one) => one !== turn); } };
  }

  /** Smooth playback's places now, each with how it gives way to an export someone asked for (`takeTurn`'s `giveWay`). */
  private lentTo = new Set<{ giveWay: (() => void) | undefined; asked: boolean }>();

  /** Whether a share's review copy holds the encoder (encoder.ts): smooth playback's render, below it, waits and gives way. */
  private copyHolds(): boolean {
    return encoder.holding("share").length > 0;
  }

  /** Takes a place for smooth playback; its release gives it back (once). Held on the encoder below a share's review copy, which asks it to give way. */
  private lend(giveWay?: () => void): () => void {
    this.localActive++;
    this.lent++;
    const place = { giveWay, asked: false };
    this.lentTo.add(place);
    const lease = encoder.hold("smooth playback's render", "playback", () => {
      if (place.asked || place.giveWay === undefined) return;
      place.asked = true;
      place.giveWay();
    });
    let held = true;
    return () => {
      if (!held) return;
      held = false;
      this.lentTo.delete(place);
      this.lent = Math.max(0, this.lent - 1);
      lease.release();
      this.releaseOne();
    };
  }

  /**
   * Progress heard of `running` notes its row as moving, and every export waiting in line here, whose wait moves with
   * it (Nov 21: an export's row was noted only between its steps, so a 2-hour edit's 30-minute render, and each export
   * queued behind it, read as still in the log and the Mac's report). `jobs.beat` writes a row at most every 30 s.
   */
  private beatRows(running: Running): void {
    if (this.home === null) return;
    try {
      if (running.beats !== undefined) jobs.beat(this.home, running.beats);
      for (const one of this.localQueue) if (one.running.beats !== undefined && !one.running.cancelled) jobs.beat(this.home, one.running.beats);
    } catch (error) {
      diag.warn("export", `noting an export as moving: ${diag.messageOf(error)}`);
    }
  }

  /** The export line ordered shortest-first after what's already running; equal work keeps the order it was asked in. */
  private sortQueue(): void {
    this.localQueue.sort((a, b) => (a.running.cost ?? 0) - (b.running.cost ?? 0) || (a.running.started_ms ?? 0) - (b.running.started_ms ?? 0));
  }

  /** The exports rendering now, oldest first. */
  private activeExports(): Running[] {
    return [...this.jobs.values()].filter((one) => !one.queued && !one.cancelled).sort((a, b) => (a.run_started_ms ?? 0) - (b.run_started_ms ?? 0));
  }

  /** This export's whole time from this computer's measured pace, or from its own once that's clear; null before either. */
  private totalMs(running: Running, now: number): number | null {
    const spf = this.home === null ? undefined : speeds.read(this.home).export_spf;
    if (spf !== undefined && running.frames !== undefined && running.frames > 0) return running.frames * spf * 1000;
    if (running.run_started_ms !== undefined && (running.current ?? 0) >= 0.03) {
      const elapsed = Math.max(1, now - running.run_started_ms);
      return elapsed / running.current!;
    }
    return null;
  }

  /** A time left smoothed as export_steps.ts's is: counting down between looks, moving toward a new pace gradually. */
  private smoothEta(running: Running, raw: number | null, now: number): number | null {
    if (raw === null || !Number.isFinite(raw)) {
      running.eta = undefined;
      return null;
    }
    let value = Math.max(1000, raw);
    const was = running.eta;
    if (was !== undefined) {
      const dt = Math.max(0, now - was.at);
      const expected = Math.max(0, was.value - dt);
      const pull = 1 - Math.exp(-(dt / 1000) / 8);
      value = expected + (value - expected) * pull;
      if (value > expected && raw < expected * 1.25 + 15_000) value = expected;
    }
    running.eta = { value, at: now };
    return value;
  }

  /** A running export's time left at its own pace once real progress has moved; before that only this computer's measured pace, never a fixed guess. */
  private remainingMs(running: Running, now = nowMs()): number | null {
    if (running.run_started_ms === undefined) return null;
    const elapsed = Math.max(0, now - running.run_started_ms);
    const done = Math.min(0.999, Math.max(0, running.current ?? 0));
    let raw: number | null = null;
    if (done >= 0.03 && elapsed >= 5_000) raw = (elapsed * (1 - done)) / done;
    else {
      const total = this.totalMs(running, now);
      if (total !== null) raw = Math.max(1000, total - elapsed);
    }
    return this.smoothEta(running, raw, now);
  }

  /**
   * A queued export's place and time left. The place counts the running export as #1 (two running as #1 and #2), so
   * the first one waiting is the next number. Its time is the work before it plus its own at this computer's measured
   * pace; with nothing measured yet no time is said rather than a fixed "15 s" (#116).
   */
  private queueInfo(running: Running, now = nowMs()): { position: number; behind?: string; length: number; etaMs: number | null } | null {
    const at = this.localQueue.findIndex((one) => one.running === running);
    if (at < 0) return null;
    const active = this.activeExports();
    const ahead = this.localQueue.slice(0, at).map((one) => one.running);
    const predecessor = ahead.at(-1) ?? active.at(-1);
    const position = active.length + ahead.length + 1;
    const length = active.length + this.localQueue.length;
    if (active.length === 0) return { position, ...(predecessor === undefined ? {} : { behind: predecessor.name }), length, etaMs: null };
    const lanes: number[] = [];
    for (const one of active) {
      const left = this.remainingMs(one, now);
      if (left === null) return { position, ...(predecessor === undefined ? {} : { behind: predecessor.name }), length, etaMs: null };
      lanes.push(left);
    }
    let etaMs: number | null = null;
    for (const one of [...ahead, running]) {
      const whole = this.totalMs(one, now);
      if (whole === null) return { position, ...(predecessor === undefined ? {} : { behind: predecessor.name }), length, etaMs: null };
      const lane = lanes.indexOf(Math.min(...lanes));
      lanes[lane]! += whole;
      if (one === running) etaMs = lanes[lane]!;
    }
    return { position, ...(predecessor === undefined ? {} : { behind: predecessor.name }), length, etaMs: etaMs === null ? null : this.smoothEta(running, etaMs, now) };
  }

  /** What a queued export waits as, wherever its line is shown: its place, what export is ahead, then the capacity reason. */
  private queueText(running: Running): string {
    const info = this.queueInfo(running);
    const place = info === null ? "in line" : `#${info.position}${info.behind === undefined ? "" : ` behind ${info.behind} export`}`;
    return `${place}${running.waiting === undefined || running.waiting === "" ? "" : ` · ${running.waiting}`}`;
  }

  /** The queued export's jobs.json row kept honest: queued, with its place and what it waits behind, never running at 0%. */
  private noteQueued(running: Running): boolean {
    const line = this.queueText(running);
    if (running.queueLine === line) return false;
    running.queueLine = line;
    jobs.queued(this.home, running.key, line);
    return true;
  }

  activity(): ExportActivity[] {
    return [...this.recent.values()].map((one) => this.withPlace(one)).sort((a, b) => b.updated_ms - a.updated_ms);
  }

  /** A finished export says whether its file is still on this Mac, and where. Checked on each read, not stored: the archive may delete it after this was marked done. */
  private withPlace(job: ExportActivity): ExportActivity {
    if (job.state !== "done" || job.path === "") return { ...job };
    if (!isFile(job.path)) return { ...job, onDisk: false };
    return { ...job, onDisk: true, saved: homePath(job.path) };
  }

  private publish(store: Store, project: Project, running: Running, state: ExportActivity["state"], progress: number, extra: Record<string, unknown> = {}): void {
    const phase = typeof extra.phase === "string" && extra.phase !== "" ? extra.phase : undefined;
    const waiting = state === "queued" ? this.queueText(running) : undefined;
    if (state === "running") running.current = progress;
    const queue = state === "queued" ? this.queueInfo(running) : null;
    const etaMs = state === "running" ? this.remainingMs(running) : (queue?.etaMs ?? null);
    const eta = etaMs === null ? {} : { eta_s: Math.max(1, Math.round(etaMs / 1000)) };
    const place = queue === null ? {} : { queue_position: queue.position, queue_length: queue.length, ...(queue.behind === undefined ? {} : { queue_behind: queue.behind }) };
    const rest = { ...extra };
    delete rest.phase;
    this.recent.set(project.id, { id: project.id, name: project.name, path: running.output, state, progress, updated_ms: nowMs(), ...(typeof extra.error === "string" ? { error: extra.error } : {}), ...(running.note === undefined ? {} : { note: running.note }), ...(waiting !== undefined ? { waiting } : {}), ...(phase !== undefined ? { phase } : {}), ...(running.seconds === undefined ? {} : { seconds: running.seconds }), ...(running.started_ms === undefined ? {} : { started_ms: running.started_ms }), ...(running.share === true ? { share: true } : {}), ...(state === "running" && running.made !== undefined ? { made: running.made } : {}), ...eta, ...place });
    // Keep every active job and only the latest completed outcomes.
    const ended = [...this.recent.values()].filter(one => one.state !== "queued" && one.state !== "running").sort((a, b) => b.updated_ms - a.updated_ms);
    for (const old of ended.slice(20)) {
      this.recent.delete(old.id);
      this.held.delete(old.id);
    }
    // `waiting` rides the event too: the share chip reads it, and a queued publish used to leave it off.
    store.emit({ type: "export", id: project.id, state, progress, path: running.output, ...rest, ...(phase !== undefined ? { phase } : {}), ...(waiting !== undefined ? { waiting } : {}), ...eta, ...place });
  }

  /** Starts what waits in line while this Mac has room for another (export_capacity.ts). */
  private drain(): void {
    this.localQueue = this.localQueue.filter((one) => !one.running.cancelled);
    this.sortQueue();
    while (this.ahead.length > 0 || this.localQueue.length > 0) {
      const room = capacity.noRoom(this.localActive);
      if (room !== null && this.localQueue.length > 0 && this.lentTo.size > 0) {
        // Smooth playback's render holds a place an export someone asked for wants: it gives way (Nov 20: Export sat at
        // 0% for minutes behind it on a one-encoder Mac, for ever when it hung), and carries on from its chunks after.
        // Its release drains again; a render that won't stop is given up on within `abandon.ms` (EngineWatch).
        const why = "waiting for smooth playback's render to stop";
        for (const one of this.localQueue) {
          if (one.running.waiting === why) continue;
          one.running.waiting = why;
          waitsFor(one.running, why);
          one.notify();
        }
        for (const place of this.lentTo) {
          if (place.asked || place.giveWay === undefined) continue;
          place.asked = true;
          try {
            place.giveWay();
          } catch (error) {
            diag.warn("export", `smooth playback giving way: ${diag.messageOf(error)}`);
          }
        }
        if ([...this.lentTo].some((place) => place.giveWay !== undefined)) return;
      }
      if (room !== null) {
        // Only smooth playback's render holds the Mac: it's that they wait for.
        const why = this.lent > 0 && this.localActive === this.lent ? "waiting for smooth playback's render to finish" : room;
        // Said again as it changes (memory freed, the CPU less busy), not only when it was queued.
        for (const one of this.localQueue) {
          if (one.running.waiting === why) continue;
          one.running.waiting = why;
          waitsFor(one.running, why);
          one.notify();
        }
        // Waiting on room rather than on an export to end: looked at again in a while.
        if (this.localActive < capacity.mostAtOnce() && this.recheck === null) {
          this.recheck = setTimeout(() => {
            this.recheck = null;
            this.drain();
          }, 20_000);
          this.recheck.unref?.();
        }
        return;
      }
      // An export someone asked for goes before smooth playback's render: given the place first, the render would only
      // be told to give way to it at once (Nov 20). With nothing in line, the render goes, once no share's review copy
      // holds the encoder (it looks again when that's let go).
      if (this.localQueue.length === 0) {
        if (this.copyHolds()) return;
        const turn = this.ahead.shift()!;
        turn(this.lend(turn.giveWay));
        continue;
      }
      // One export fewer at once while a play is watched (Nov 22), so the play keeps an engine: the next waits for one
      // to end, or for the play to stop. Never none: the first always goes.
      const exporting = this.localActive - this.lent;
      if (exporting > 0 && exporting >= encoder.exportsAtOnce(capacity.mostAtOnce())) {
        const why = capacity.noRoom(capacity.mostAtOnce()) ?? "waiting for the encoder";
        for (const one of this.localQueue) {
          if (one.running.waiting === why) continue;
          one.running.waiting = why;
          waitsFor(one.running, why);
          one.notify();
        }
        // The play's own smooth render isn't held back with them.
        if (this.ahead.length > 0 && !this.copyHolds()) {
          const turn = this.ahead.shift()!;
          turn(this.lend(turn.giveWay));
          continue;
        }
        return;
      }
      const next = this.localQueue.shift()!;
      if (this.localActive > 0) diag.info("export", `starting another export beside ${this.localActive} running (${capacity.standing()})`);
      this.localActive++;
      next.running.queued = false;
      next.running.waiting = undefined;
      next.running.run_started_ms = nowMs();
      next.running.eta = undefined;
      jobs.step(this.home, next.running.key, "exporting");
      next.start();
      // Every place behind it moved up one.
      for (const one of this.localQueue) one.notify();
    }
  }

  /** An export here let go of its place: the next in line may start. */
  private releaseOne(): void {
    this.localActive = Math.max(0, this.localActive - 1);
    this.drain();
  }

  cancel(project: string): boolean {
    const running = this.jobs.get(project);
    if (running === undefined) return false;
    running.cancelled = true;
    running.stop.abort();
    if (running.queued) running.cancelQueued?.();
    running.job?.cancel();
    return true;
  }

  /** How `id`'s export was started, when that export failed or was cancelled and can be run again. */
  replay(id: string): { options: ExportOptions; output: string; extra: StartExtra } | null {
    const outcome = this.recent.get(id);
    const held = this.held.get(id);
    if (held === undefined || outcome === undefined || (outcome.state !== "failed" && outcome.state !== "cancelled")) return null;
    return { options: structuredClone(held.options), output: held.output, extra: { ...held.extra } };
  }

  /**
   * Starts exporting `project` as `options` ask; returns the file it will
   * write (`output` with the format's extension), rendered on this Mac. A
   * whole subtitled video is then uploaded to the team's Drive unless
   * `drive` is false; any whole video export is when it's true.
   */
  async start(
    store: Store,
    library: seams.Library,
    project: Project,
    options: ExportOptions,
    output: string,
    extra: StartExtra = {},
  ): Promise<string> {
    // The edit in that language from here on: its snapshot, hash and clip map are of that edit (a restart carries on
    // from the snapshot, already in it). Same clip ids, so a note on any language's export finds its clip.
    if (extra.language !== undefined) project = inLanguage(project, extra.language);
    // Its job in the timings, from the first step: under the share or task that asked for it (trace.ts).
    const span = trace.job("export", extra.share === true ? "share's export" : extra.stretch === true ? "stretch's export" : "export", {
      key: jobs.keyOf("export", project.id),
      subject: project.id,
      title: project.name,
      attrs: { format: options.format },
      parent: trace.current() ?? trace.find("share", project.id) ?? trace.find("task", project.id),
    });
    try {
      return await trace.within(span, () => this.startTimed(store, library, project, options, output, extra, span));
    } catch (error) {
      span.fail(error);
      throw error;
    }
  }

  /** `start`, its steps timed under `span`. */
  private async startTimed(store: Store, library: seams.Library, project: Project, options: ExportOptions, output: string, extra: StartExtra, span: trace.Span): Promise<string> {
    // Nothing final while footage is missing (missing_media.ts): the button's, a share's, the agent's and a retry's export wait alike.
    const missing = await trace.step("footage check", () => missingMedia.held(store.home, project));
    if (missing !== null) throw new Error(missing);
    const projectRev = revOf(store, project);
    const { plan, fps, chunks } = trace.step("plan", () => planExport(project, options, projectRev));
    span.set({ frames: Math.max(plan.end - plan.start, 0) });
    // The edit it's handed, whoever asked: a coded effect not rendered from its code, or a map shot still its first
    // frame, would go out as its stand-in (a Retry, a retry after an update and a stretch never waited for them).
    let notReady: string | null = null;
    try {
      notReady = seams.broll.exportReady?.(store, project, plan.start, plan.end) ?? null;
    } catch (error) {
      if (!seams.isUnavailable(error)) throw error;
    }
    if (notReady !== null) throw new Error(notReady);
    // Held from here (before any room is made for it) until its render ends: nothing deletes what it reads meanwhile.
    const held = holdFiles(store.cacheDir(), project, chunks ?? project.id);
    const unpin = () => {
      held.media();
      held.reuse();
    };
    try {
      return await this.begin(store, library, project, options, output, { ...extra, rev: projectRev ?? extra.rev }, plan, fps, chunks ?? null, unpin, held.reusable ? held.reuse : null, span);
    } catch (error) {
      unpin();
      throw error;
    }
  }

  /** `start`'s work once what the export reads is held (`unpin` lets go of it, `letReuseGo` of the export it'd copy from, when there is one). */
  private async begin(
    store: Store,
    library: seams.Library,
    project: Project,
    options: ExportOptions,
    output: string,
    extra: StartExtra,
    plan: Plan,
    fps: number,
    chunks: string | null,
    unpin: () => void,
    letReuseGo: (() => void) | null,
    span: trace.Span,
  ): Promise<string> {
    const addon = native();
    // The edit as it is, before a watermark goes over it: what this export is of (its hash and clip map).
    const edit = project;
    if (extra.watermark !== undefined) {
      const watermark = extra.watermark;
      project = await trace.step("watermark", () => seams.channelMarks.addWatermark({ library }, store.cacheDir(), project, plan, watermark));
    }
    let path = addon.withExtension(output, options.format);
    const above = parent(path);
    const folder = above === null || above === "" ? "." : above;
    // A folder on a drive or in Desktop: macOS may ask first, which the sync calls below would wait on, holding the server.
    await trace.wait("the export folder's access", () => folderAccess.reach([folder]));
    try {
      fs.mkdirSync(folder, { recursive: true });
    } catch (error) {
      throw new Error(ioMessage(error));
    }
    const name = fileName(path);
    if (name === null) throw new Error("export needs a file name");
    let real: string;
    try {
      real = fs.realpathSync(folder);
    } catch (error) {
      throw new Error(ioMessage(error));
    }
    path = join(real, name);
    if (fs.existsSync(path)) {
      const existing = canonical(path);
      if (project.media.some((media) => fs.existsSync(media.path) && canonical(media.path) === existing)) {
        throw new Error("export would overwrite source footage; choose another file");
      }
    }
    // Rendered here: refused up front when the disks can't hold it, never halfway (TODO, Oct 18: a 2h35m export
    // needed ~8 GB with 2.8 GB free).
    // What it writes, counted once and asked for alike here, as it starts and when the disk runs out under it
    // (`exportNeed`; #37, kenobi Dec 1: asked 7.4 GB here, then 8.6 as it started, a share's review copy counted only
    // there, so at 7.9 GB free it failed three times in seconds with "free about 1 GB").
    const last = lastChunks(store.cacheDir(), chunks ?? project.id);
    const sizes: ExportSizes = {
      bytes: expectedBytes(options, plan, options.fps ?? fps, last),
      review: extra.share === true ? reviewBytes(Math.max(plan.end - plan.start, 0) / Math.max(options.fps ?? fps, 1)) : 0,
      restore: last !== null && !isFile(last.output) ? last.size : 0,
    };
    const size = sizes.bytes;
    let short = roomFor(sizes, store.cacheDir(), folder);
    // Short of room: what Edit's own cache holds can be fetched again, so its least recently used copies go
    // first, and it's refused only if that isn't enough (JJ's Mac, Nov 10: a share refused twice for 3 GB,
    // until he cleared the disk by hand).
    // The last export it copies its chunks from is kept while anything else can go; taken last, when it's that or
    // no export (Sphe's M4, Nov 17: Retry's room took the file it copied from, 7.3 GB, and all 88 chunks were rendered again).
    const make = async () => {
      if (room.make === null) return;
      try {
        // As far as what Edit keeps free on the disk, from projects not in work (cache_cleanup.ts `makeRoomAsync`).
        const make = room.make;
        await trace.step("make room", () => make(roomWanted(sizes, store.cacheDir(), folder) + storage.keepFreeBytes(store.cacheDir())));
      } catch (error) {
        diag.warn("export", `making room for ${project.name}'s export: ${diag.messageOf(error)}`);
      }
      short = roomFor(sizes, store.cacheDir(), folder);
    };
    if (short !== null) await make();
    if (short !== null && room.make !== null && letReuseGo !== null) {
      letReuseGo();
      await make();
    }
    if (short !== null) throw new Error(short);
    const whole = ["h264", "hevc", "prores"].includes(options.format) && plan.start === 0 && plan.end >= duration(project) && plan.end > 0;
    if (extra.drive === true && !whole) throw new Error("only a whole video export (MP4 or MOV) uploads to Drive");
    const refuse = () => {
      const already = this.jobs.get(project.id);
      if (already !== undefined) throw new Error(`this project already has an export running (into ${already.output.split("/").pop()}): wait for it (wait {for: ["export"]}) or cancel it`);
      if ([...this.jobs.values()].some(job => job.output === path)) throw new Error("another export is writing this output path");
    };
    refuse();
    // The last export of this file still going up to the cloud: this one writes the file again, so that upload stops
    // (this one goes up in its place). Looked at again after: another export may have begun while it stopped.
    const going = archiving.get(path);
    if (going !== undefined) {
      going.stop.abort();
      await trace.wait("the last upload of this file to stop", () => going.done);
      refuse();
    }
    let snapshot: string | null = null;
    if (this.home !== null) {
      snapshot = snapshotFile(this.home, project.id);
      try {
        fs.mkdirSync(join(this.home, "jobs"), { recursive: true });
        // The edit, not the watermark over it: a restart puts that on again
        // (`watermark` below), so the export carried on is of the same edit,
        // with the same keys, and the share that asked for it follows it.
        writeAtomic(snapshot, jsonForSerde(edit));
      } catch (error) {
        throw new Error(`couldn't keep this export's timeline for a restart: ${ioMessage(error)}`);
      }
    }
    // Everything it was started with, so a restart carries it on as it was:
    // a share's export once came back without its share, and its next Share
    // exported the edit again (the audit, Nov 3).
    const args = {
      options, output: path,
      ...(extra.drive === undefined ? {} : { drive: extra.drive }), ...(snapshot === null ? {} : { snapshot }),
      ...(extra.keepLocal === true ? { keepLocal: true } : {}), ...(extra.share === true ? { share: true } : {}),
      ...(extra.note === undefined ? {} : { note: extra.note }), ...(extra.watermark === undefined ? {} : { watermark: extra.watermark }),
      ...(extra.language === undefined ? {} : { language: extra.language }),
      ...(extra.replace === true ? { replace: true } : {}),
    };
    // A stretch's key is never written, so settling or ending it changes nothing in jobs.json.
    const key = extra.stretch === true ? jobs.keyOf("export", project.id, "stretch") : jobs.begin(this.home, "export", project.id, args);
    // Own the snapshot in memory too: a caller changing its draft or options
    // after enqueueing must never change the export that was accepted.
    project = structuredClone(project);
    options = structuredClone(options);
    const review = sizes.review;
    const beats = extra.stretch === true ? extra.beats : key;
    const note = extra.note || undefined;
    span.set({ bytes_expected: size });
    const running: Running = { span, output: path, name: project.name, ...(chunks ? { chunks } : {}), key, ...(beats === undefined ? {} : { beats }), cancelled: false, stop: new AbortController(), job: null, snapshot, timeline: timelineHash(edit), ...(extra.rev === undefined ? {} : { rev: extra.rev }), options: withWatermarkKey(optionsKey(options), extra.watermark), clips: clipMap(edit), ...(extra.language === undefined || extra.language === ORIGINAL ? {} : { language: extra.language }), keepLocal: extra.keepLocal === true, queued: true, ...(extra.share === true ? { share: true } : {}), ...(note === undefined ? {} : { note }), ...(extra.stretch === true ? { stretch: true } : {}), ...(extra.stitch === true ? { stitch: true } : {}), bytes: size, review, restore: sizes.restore, seconds: Math.max(plan.end - plan.start, 0) / Math.max(options.fps ?? fps, 1), frames: Math.max(plan.end - plan.start, 0), cost: Math.max(plan.end - plan.start, 1) * Math.max(plan.width, 1) * Math.max(plan.height, 1), started_ms: nowMs(), unpin, ...(letReuseGo === null ? {} : { letReuseGo }) };
    this.jobs.set(project.id, running);
    let upload = false;
    try {
      upload = extra.drive ?? seams.drive.wanted(project, options, plan);
    } catch (error) {
      if (!seams.isUnavailable(error)) {
        this.jobs.delete(project.id);
        jobs.end(this.home, key);
        if (snapshot !== null) fs.rmSync(snapshot, { force: true });
        throw error;
      }
    }
    running.cancelQueued = () => {
      waitsFor(running, null);
      span.end("cancelled", "cancelled while it waited its turn");
      unpin();
      this.localQueue = this.localQueue.filter(one => one.running !== running);
      this.publish(store, project, running, "cancelled", 0);
      this.jobs.delete(project.id);
      jobs.end(this.home, running.key);
      if (snapshot !== null) fs.rmSync(snapshot, { force: true });
    };
    this.held.set(project.id, {
      options,
      output: path,
      extra: {
        ...(extra.drive === undefined ? {} : { drive: extra.drive }),
        ...(extra.keepLocal === true ? { keepLocal: true } : {}),
        ...(extra.share === true ? { share: true } : {}),
        ...(extra.note === undefined ? {} : { note: extra.note }),
        ...(extra.watermark === undefined ? {} : { watermark: extra.watermark }),
        ...(extra.replace === true ? { replace: true } : {}),
        ...(extra.stretch === true ? { stretch: true } : {}),
        ...(extra.beats === undefined ? {} : { beats: extra.beats }),
      },
    });
    // Waiting its turn here until the line starts it (what it waits on said as `drain` says it).
    waitsFor(running, "its turn");
    this.localQueue.push({ running, start: () => {
      waitsFor(running, null);
      // Started from whichever caller freed the place: its own job, not that one's (trace.ts).
      void trace.within(span, () => this.run(store, library, project, options, plan, path, running, upload, () => this.releaseOne())).catch((error: unknown) => {
        // Whatever went wrong after the render, the project is free to export again.
        diag.error("export", `${project.name}: ${diag.messageOf(error)}`);
        span.fail(error);
        if (this.jobs.get(project.id) === running) this.jobs.delete(project.id);
        jobs.end(this.home, running.key);
      }).finally(unpin);
    }, notify: () => {
      if (running.queued && !running.cancelled) {
        this.noteQueued(running);
        this.publish(store, project, running, "queued", 0);
      }
    } });
    this.sortQueue();
    for (const one of this.localQueue) one.notify();
    this.drain();
    if (running.queued) {
      this.noteQueued(running);
      this.publish(store, project, running, "queued", 0);
    }
    return path;
  }

  private async run(
    store: Store,
    library: seams.Library,
    project: Project,
    options: ExportOptions,
    plan: import("./model.ts").Plan,
    output: string,
    running: Running,
    upload: boolean,
    releaseLocal?: () => void,
  ): Promise<void> {
    const id = project.id;
    // The bar never goes back within an export (`ExportBar`): its prep said again on a stall's restart, the engine's
    // second try at its chunks, a fresh engine job carrying on.
    let best = 0;
    const emit = (state: ExportActivity["state"], progress: number, extra: Record<string, unknown> = {}) => {
      if (state === "running") progress = best = Math.max(best, progress);
      this.publish(store, project, running, state, progress, extra);
    };
    // Real progress heard (the prep's line, the last export's bytes, the engine's frames) is its row's beat (`beatRows`).
    const moving = () => this.beatRows(running);
    // Cutting excerpts, copying sound, and fetching the last export fill the first slice of the bar.
    // "preparing the footage" alone does not count: a local export, and a stills fetch, stay on the 0–1 bar.
    let prepared = false;
    let prepRatio = 0;
    const tell = (phase: string, ratio: number) => {
      moving();
      prepared = true;
      prepRatio = Math.max(prepRatio, ratio);
      emit("running", shownProgress(prepRatio, null), { phase });
    };
    const onPrep = (phase: string, ratio: number) => {
      if (phase === "preparing the footage") {
        moving();
        emit("running", shownProgress(prepared ? prepRatio : null, null), { phase });
        return;
      }
      // The last export's download, when there is one, takes the rest of the prep slice.
      tell(phase, ratio * 0.85);
    };
    const chunkDir = chunkFolder(store.cacheDir(), running.chunks ?? id);
    const bar = new ExportBar(chunkDir, plan.audio === true, () => lastChunks(store.cacheDir(), running.chunks ?? id));
    // Chunks left by a run cut short (a restart, a stall) are done from its first line, prep and all: the bar never
    // reads as started over while the footage is prepared again. Looked at only where an engine has planned (a few
    // stats, off the thread); the engine's own plan says it exactly as it starts.
    if (isFile(join(chunkDir, "plan-v1.json"))) {
      const read = await madeShare(chunkDir, null, null).catch(() => null);
      if (read !== null && read.made > 0) {
        running.made = read.made;
        best = shownProgress(null, (1 - JOIN_SHARE) * (plan.audio === true ? 1 - SOUND_SHARE : 1) * read.made);
      }
    }
    emit("running", 0, { phase: "preparing the footage" });
    const started = performance.now();
    const folder = parent(output) ?? ".";
    /** Room for it now, as it starts (it may have waited in line a long while since it was asked for), and once the excerpts it reads are cut. */
    const roomNow = () => trace.step("room", async () => {
      if (running.bytes === undefined) return;
      // The chunks a run cut short left (by the disk, a restart) are written already: only the rest is asked for.
      const sizes: ExportSizes = { bytes: running.bytes, review: running.review ?? 0, restore: running.restore ?? 0, made: running.made ?? 0 };
      let short = roomShort(sizes, 0, store.cacheDir(), folder);
      const make = async () => {
        if (room.make === null) return;
        try {
          await room.make(roomWanted(sizes, store.cacheDir(), folder) + storage.keepFreeBytes(store.cacheDir()));
        } catch (error) {
          diag.warn("export", `making room for ${project.name}'s export: ${diag.messageOf(error)}`);
        }
        short = roomShort(sizes, 0, store.cacheDir(), folder);
      };
      if (short > 0) await make();
      // The export it copies from goes last, as at its start.
      if (short > 0 && room.make !== null && running.letReuseGo !== undefined) {
        running.letReuseGo();
        await make();
      }
      // Room it needs, known as room (failure.ts `NoRoom`): it waits for it and goes by itself (Nov 22: Retry to press),
      // said in the same words, with the same numbers, as at its start (`roomFor`).
      if (short > 0) throw new failure.NoRoom(short, roomFor(sizes, store.cacheDir(), folder) ?? diskFull(short));
    });
    // A speed sample (`fresh_fps`): rendered here from the start, every frame new, never restarted.
    let fresh = options.format === "h264" && nothingToReuse(store.cacheDir(), running.chunks ?? id);
    let result: { ok: true } | { ok: false; error: string };
    /** What it failed on: an engine job given up on waits and is tried again by itself (`EngineAbandoned`). */
    let failedWith: unknown = null;
    try {
      await catchBugsAsync("the export", async () => {
        // Fetched back to reuse its chunks; gone again after if this export writes elsewhere.
        let restored: string | null = null;
        await roomNow();
        try {
          // Effects' renders made again (or fetched again) for this export: Edit's own files, never the person's to fix.
          const remade = new Set<string>();
          let remakes = 0;
          const remake = async (effect: { name: string; key: string; path: string; unreadable: boolean }) => {
            if (remakes >= REMAKES || seams.broll.remakeEffect === undefined) throw new Error(`the ${effect.name} effect's render couldn't be read, even after Edit made it again`);
            remakes += 1;
            fresh = false;
            diag.warn("export", `${project.name}: the ${effect.name} effect's render ${effect.unreadable ? "couldn't be read" : "isn't there"} (${effect.path}); making it again and carrying on from the chunks made`);
            // Never for ever, and never past a Cancel (Nov 20: an export that met a missing render waited at its prep for
            // as long as the render took, its Cancel too). The render goes on by itself either way: the edit plays it.
            const making = seams.broll.remakeEffect(id, effect.name, effect.key, effect.unreadable);
            making.catch(() => {});
            await trace.wait(`the ${effect.name} effect's render`, () => untilDone(making, running.stop.signal, REMAKE_MS.value, () => new RemakeTimedOut(`making the ${effect.name} effect's render again`, REMAKE_MS.value, false)), { attrs: { key: effect.key } });
            remade.add(effect.name);
          };
          // Its first start of the engine: room asked for again and the last export fetched back, once.
          let begun = false;
          // A stalled render (a read from the cloud that never answers: card 1's
          // export sat at 28% for seven minutes, Oct 29) is stopped and started
          // again by itself; the chunks it made are kept, so it carries on.
          let attempt = 0;
          // The engine's last progress, for the line said as a stalled render starts again.
          let engineAt = 0;
          for (;;) {
            let stalled = false;
            // Its renders read from where the edit has them now, should one have moved since it was taken (file_pins.ts
            // holds them from then on; a snapshot carried on after a restart, an export waiting in line).
            // Footage the person went on without plays nothing, its time kept (missing_media.playable): never a file it can't read.
            const reading = missingMedia.playable(store.home, located(project, store.get(id)?.project ?? null, remade));
            // Footage only the cloud has, signed out: nothing reads it (the relay refuses, the previews answer 503), so it
            // waits for a sign-in and goes by itself then, never failing through its chunks, the chunks again and the
            // whole export first (Dec 1, #23: kenobi restarted signed out and ran its resumed export into all three).
            const needsSignIn = signedOutFor(reading, plan.start, plan.end);
            if (needsSignIn !== null) {
              running.span?.set({ waits_for: "a sign-in" });
              throw new failure.SignedOut(needsSignIn);
            }
            // Cloud footage: the originals, not the proxies (read from R2 for the export), signed afresh each try.
            let exported = reading;
            let originals: seams.Originals | null = null;
            const footage = await trace.step("prepare footage", async () => {
              try {
                return await seams.cloudMedia.forExport(reading, plan.start, plan.end, store.cacheDir(), () => running.cancelled, onPrep, running.stop.signal, { picture: running.stitch !== true, audio: plan.audio !== false });
              } catch (error) {
                if (!seams.isUnavailable(error)) throw error;
                return null;
              }
            });
            if (footage !== null) [exported, originals] = footage;
            // A render it shows that isn't here any more: made again (or brought back) before the engine starts, never found
            // missing minutes in.
            const shown = new Set(exported.clips.map((clip) => (clip as { media?: unknown }).media).filter((media): media is string => typeof media === "string"));
            const gone = exported.media.find((media) => shown.has(media.id) && typeof media.effect === "string" && typeof media.effect_key === "string" && !media.path.includes("://") && !isFile(media.path));
            if (gone !== undefined) {
              originals?.release();
              if (running.cancelled) throw new Error("cancelled");
              await remake({ name: gone.effect!, key: gone.effect_key!, path: gone.path, unreadable: false });
              continue;
            }
            let unread: ReturnType<typeof effectIn> = null;
            try {
              let pending: string[] = [];
              try {
                pending = seams.broll.smoothingPending(exported.id);
              } catch (error) {
                if (!seams.isUnavailable(error)) throw error;
              }
              if (pending.length > 0) {
                diag.info(
                  "export",
                  `exporting current timeline snapshot; ${pending.length} optional optical-flow renders still pending`,
                );
              }
              if (running.cancelled) throw new Error("cancelled");
              if (!begun) await roomNow();
              if (!begun) {
                begun = true;
                let fetched = -1;
                const home = this.home;
                restored = home === null ? null : await trace.step("fetch the last export", () => restorePrevious(store.cacheDir(), home, running.chunks ?? project.id, (key, dest) => cloud.download(key, dest, (got, size) => {
                  const ratio = size > 0 ? Math.min(1, Math.max(0, got / size)) : 0;
                  const pct = Math.round(ratio * 100);
                  if (pct === fetched) return;
                  fetched = pct;
                  tell(`fetching the last export, ${pct}%`, 0.85 + 0.15 * ratio);
                }, running.stop.signal), running.stop.signal));
                if (running.cancelled) throw new Error("cancelled");
              }
              // Prep is over. The encode fills from there to 1; leaving the ratio at the footage's 0.85 would end the bar at 97%.
              if (prepared) {
                prepRatio = 1;
                emit("running", shownProgress(1, null), { phase: "starting the export" });
              } else emit("running", 0, { phase: "starting the export" });
              const watch = new EngineWatch(project.name, () => running.cancelled);
              let last = -1;
              // The bar from the engine's fraction and what it writes (`ExportBar`), said as it reports and as it's looked at.
              let engineOn = true;
              const say = () => {
                if (!engineOn || !bar.ready) return;
                if (bar.made !== null) {
                  if (bar.made > 0) running.made = bar.made;
                  else delete running.made;
                }
                const phase = bar.phase;
                try {
                  // No phase while it renders: the line goes back to the percent, and a stale "cutting the footage" doesn't stick.
                  emit("running", shownProgress(prepared ? 1 : null, bar.encode), phase === undefined ? {} : { phase });
                } catch (error) {
                  diag.warn("export", `progress: ${diag.messageOf(error)}`);
                }
              };
              const looked = () => {
                if (!engineOn) return;
                void bar.look().then(say, (error: unknown) => diag.warn("export", `looking at the export's progress: ${diag.messageOf(error)}`));
              };
              bar.engineBegins(Date.now(), partialOf(output, exported.id, options.format));
              // The engine's render, its own stages (chunks made, sound, join) under it as the engine times them (trace.ts).
              const rendering = running.span?.child("render", { attrs: { attempt: attempt + 1 } }) ?? null;
              const intoRender = rendering === null ? () => {} : trace.engineInto(exported.id, rendering);
              const job = native().ExportJob.start(
                { project: { json: jsonForSerde(exported) }, options, plan, output, cacheDir: store.cacheDir(), sounds: originals?.sounds ?? {}, excerpts: originals?.excerpts ?? [], ...(originals === null ? {} : { contents: contentsOf(exported) }) },
                (progress) => {
                  // Any change is movement: the engine trying its chunks again reports from lower down (Nov 2:
                  // Kroger's retry rendered 11 chunks yet "nothing new for 8 minutes", and was started over).
                  if (progress !== last) {
                    last = progress;
                    engineAt = progress;
                    watch.move();
                    // Where EngineWatch knows the render moves, the job table hears it too (Nov 21): a 2-hour edit's
                    // 30-minute render was noted only as it began, and read as still for most of it.
                    moving();
                  }
                  bar.hear(progress);
                  // Its plan is looked at once it has reported (it's written before the first frame), and said from then on.
                  if (!bar.ready) looked();
                  else say();
                },
              );
              running.job = job;
              if (running.cancelled) job.cancel();
              const looks = setInterval(looked, barLooks.everyMs);
              // What it took, for the next export's estimate here (memory_record.ts): the engine renders in the server.
              const measured = trackMemory("export");
              let how: "ended" | "abandoned" = "ended";
              let failedHow: unknown = null;
              try {
                how = await watch.wait(job);
              } catch (error) {
                failedHow = error;
                if (running.cancelled) throw error;
                if (!watch.stalled) {
                  // An effect's render it couldn't read is Edit's own file: made again, and the export carries on.
                  unread = effectIn(diag.messageOf(error), exported);
                  if (unread === null) throw error;
                }
              } finally {
                stalled = watch.stalled;
                engineOn = false;
                clearInterval(looks);
                measured();
                intoRender();
                if (failedHow !== null) rendering?.fail(failedHow);
                else if (watch.stalled) rendering?.end("failed", `nothing new for ${Math.round(stall.ms / 60_000)} minutes`);
                else if (how === "abandoned") rendering?.end("failed", "the engine never ended a job it was told to stop");
                else rendering?.end();
              }
              if (running.cancelled) throw new Error("cancelled");
              // Stopped and never ended (Nov 20): the export ends here, from the server's side, its place given back and
              // the work behind it free to go on. A fresh engine job may well go (a stuck VideoToolbox session is the
              // old job's), so it waits and is tried again by itself; twice in a run and it's the engine: quit Edit.
              if (how === "abandoned") throw engineStuck() ? new Error(STUCK_ENGINE) : new EngineAbandoned("the video's render", stall.ms);
              if (!stalled && unread === null) break;
            } finally {
              originals?.release();
            }
            if (unread !== null) {
              await remake(unread);
              continue;
            }
            fresh = false;
            attempt += 1;
            running.span?.add("restarts", 1);
            if (attempt >= stall.tries) throw new Error(`the export stopped moving ${stall.tries} times (nothing new for ${Math.round(stall.ms / 60_000)} minutes each)`);
            diag.warn("export", `${project.name}: nothing new for ${Math.round(stall.ms / 60_000)} minutes; starting it again (the chunks made are kept)`);
            // Said, so the bar's line isn't the percent it stood still at (Nov 20).
            emit("running", shownProgress(prepared ? 1 : null, Math.max(0, engineAt)), { phase: "starting the render again" });
          }
        } finally {
          if (restored !== null && restored !== output) fs.rmSync(restored, { force: true });
        }
      });
      this.finished = this.finished.filter((done) => done !== output);
      this.finished.push(output);
      this.finished.splice(0, Math.max(this.finished.length - KEEP_FINISHED, 0));
      result = { ok: true };
    } catch (error) {
      // The disk ran out under it: said as what to free (the room it needed less what's free now).
      const sizes: ExportSizes = { bytes: running.bytes ?? 0, review: running.review ?? 0, restore: running.restore ?? 0 };
      const short = roomShort(sizes, 0, store.cacheDir(), parent(output) ?? ".");
      // Said as the room it needs, in the words its start uses (`roomFor`): a NoRoom keeps its own.
      const said = diag.messageOf(error);
      result = { ok: false, error: outOfSpace(error) && !running.cancelled && !(error instanceof failure.NoRoom) && !said.startsWith("Your disk is full") ? (roomFor(sizes, store.cacheDir(), parent(output) ?? ".") ?? diskFull(Math.max(short, 0))) : said };
      failedWith = error;
    } finally {
      // Archiving/uploading a completed file doesn't occupy the renderer, nor hold what it read.
      running.unpin?.();
      releaseLocal?.();
    }
    const frames = Math.max(plan.end - plan.start, 0);
    const took = performance.now() - started;
    /** The finished file's upload to the cloud, started once the project is free again. */
    let upFromHere: (() => Promise<void>) | null = null;
    if (result.ok) {
      diag.info(
        "export",
        `${project.name} exported ${frames} frames in ${diag.human(took)} (${fixed(frames / Math.max(took / 1000, 1e-3), 1)} frames/s) to ${output}${running.span === undefined ? "" : ` (${running.span.id})`}`,
      );
      // This computer's pace, for the next export's time (export_speeds.ts): from the frames this run rendered alone.
      // Counted whole, an export that reused its chunks (2,400 frames "in 1.6 s") taught it a pace three times too
      // fast, and the next export's time and percent were wrong from its first second (Nov 22, a MacBook Air). One
      // that rendered under half says too little of rendering (its time is mostly the join) and isn't counted.
      const before = Math.min(1, Math.max(0, running.made ?? 0));
      if (this.home !== null && running.stretch !== true && before <= 0.5) speeds.noteExport(this.home, Math.round(frames * (1 - before)), took / 1000);
      let bytes: number | null = null;
      try {
        bytes = fs.statSync(output).size;
      } catch {
        // Gone already.
      }
      emit("done", 1, { seconds: (performance.now() - started) / 1000, bytes, drive: upload });
      running.span?.set({ ...(bytes === null ? {} : { bytes }), fps: Math.round((frames / Math.max(took / 1000, 1e-3)) * 10) / 10, ...(running.made === undefined ? {} : { reused: Math.round(running.made * 100) / 100 }) });
      this.held.delete(id);
      // Listed (exports.json, its clip map): written whole and synced, a stage of its own in its timings.
      const listing = running.span?.child("list the file") ?? null;
      try {
        remember(this.home ?? store.home, id, {
          path: output,
          name: fileName(output) ?? output,
          finished_ms: nowMs(),
          seconds: took / 1000,
          bytes,
          frames,
          whole: plan.start === 0 && plan.end >= duration(project),
          start: plan.start,
          format: options.format,
          ...(fresh && frames >= SPEED_FRAMES
            ? { fresh_fps: Math.round((frames / (took / 1000)) * 10) / 10, subtitles: subtitleVideo(project) }
            : {}),
          timeline: running.timeline,
          ...(running.rev === undefined ? {} : { rev: running.rev }),
          ...(running.language === undefined ? {} : { language: running.language }),
        });
        fs.mkdirSync(join(this.home ?? store.home, "export-maps"), { recursive: true });
        writeAtomic(mapFile(this.home ?? store.home, running.timeline), JSON.stringify(running.clips ?? clipMap(project)));
        listing?.end();
      } catch (error) {
        listing?.fail(error);
        diag.warn("export", `couldn't list ${output}: ${diag.messageOf(error)}`);
      }
      // Cloud is canonical: upload, verify by size, then delete the local
      // file. Skipped when Drive will read the file next, or on request.
      if (!upload && !running.keepLocal && exportCloud.enabled()) {
        const key = exportCloudKey(id, fileName(output) ?? "export.mp4");
        const record: ExportRecord = {
          path: output, name: fileName(output) ?? output, finished_ms: nowMs(), seconds: took / 1000, bytes,
          frames, whole: plan.start === 0 && plan.end >= duration(project), start: plan.start, format: options.format, timeline: running.timeline, ...(running.rev === undefined ? {} : { rev: running.rev }), cloudKey: key,
        };
        // The export is done: its file is whole and listed. The archive is a job of its own, so a restart
        // meanwhile sends the file again instead of exporting it again (Nov 3: Kroger, 77 minutes, started
        // over from nothing by a restart during its upload); handed over in one write, so no crash falls between.
        // A share's export goes up once, as its review's `full.mp4` (`BEHIND_SHARE`): its row waits behind the share,
        // and is its own (keyed by its file), so a plain export of the project ending meanwhile never crosses it off.
        const share = running.share === true;
        const archive = jobs.handOff(this.home, running.key, { kind: "archive", project: id, args: { output, key, record, ...(share ? { share: true } : {}) }, ...(share ? { part: output } : {}), step: "uploading" });
        // It goes up once the project is free again (below): while it was awaited here the project stayed
        // "exporting" for the whole upload, so a share of it waited (or, before nightly-69, was refused: JJ's Mac,
        // Nov 9, "this project already has an export running" 15 times in the 17 minutes one took), other work
        // took the encoder for busy, and background work stayed paused.
        // Its cloud copy a job of its own, under this export (trace.ts): it may wait an hour or a day to go up.
        const exported = running.span ?? null;
        upFromHere = async () => {
          const copy = trace.job("upload", "export's cloud copy", { key: archive, subject: id, title: project.name, parent: exported, ...(bytes === null ? {} : { attrs: { bytes } }) });
          let went: Archived | null = null;
          await trace.within(copy, () => this.archive(store.home, id, output, key, record, archive, (one) => (went = one)));
          const how = went as Archived | null;
          if (how === "up" || how === "behind") copy.end("ok", how === "behind" ? "goes up with its share" : undefined);
          else if (how === "stopped") copy.end("cancelled", "a newer export of it is being made");
          else copy.end("failed", "it didn't go up: tried again by itself");
        };
      }
    } else if (running.cancelled) {
      diag.info("export", `${project.name} export cancelled`);
      emit("cancelled", 0, { error: result.error });
    } else {
      // Said by its job's line as it ends (trace.ts), below.
      // The engine never ended a job it was told to stop, or an effect's render took too long to make again: it waits
      // and goes again by itself, a fresh job (jobs.ts `wait`, the export resumer), as trouble that passes.
      // Signed out meanwhile (or refused the sign-in) under a read from the cloud: it waits for a sign-in, not the passing
      // schedule's next try into the same refusal (#23).
      // Only where the sign-out is what it ran into: footage only the cloud has, or the relay's or previews' own refusal.
      // Footage on this computer keeps its own failure (an engine given up on or a render's remake timing out still goes
      // again by itself, below), never waiting for a sign-in it doesn't need (the Dec 1 review of #23).
      if (!cloud.enabled() && failure.surely(failedWith ?? result.error) === "passing" && (signedOutFor(project, plan.start, plan.end) !== null || REFUSED_SIGNED_OUT.test(result.error))) failedWith = new failure.SignedOut(SIGN_IN_TO_EXPORT);
      if (failedWith instanceof EngineAbandoned || failedWith instanceof RemakeTimedOut) jobs.wait(this.home, running.key, failedWith);
      // The line dropped while it read its footage from the cloud (failure.ts knows the words: nothing it doesn't
      // recognise waits here, an export's own refusals are plain errors): it waits and goes again by itself, at once
      // when the cloud answers again, with the chunks it made (Nov 21, bad-day cold-export-drop: three tries in 25
      // seconds of a two-minute drop, then "failed" and a Retry to press; in Sphe's log on mandalorian the same
      // "could not decode <url> failed to fill whole buffer" ended exports 26 times in two days).
      else if (failure.surely(failedWith ?? result.error) === "passing") {
        diag.warn("export", `${project.name}: the connection dropped under the export (${result.error.slice(0, 160)}); it waits and goes again by itself`);
        jobs.wait(this.home, running.key, new Error(`could not reach the footage in the cloud: the connection dropped while ${project.name} was exporting`));
      }
      // Trouble that passes with time or by itself, said as it waits (its row, the page's line): room (it goes once the
      // disk has it), the cloud's allowance, Drive's limit, a sign-in, the encoder (Nov 22: these ended failed, a Retry
      // to press). What nothing recognises still fails with Retry (`waitsOn`).
      else if (waitsOn(failure.surely(failedWith ?? result.error))) {
        diag.warn("export", `${project.name}: ${result.error.slice(0, 160)}; it waits and goes again by itself`);
        jobs.wait(this.home, running.key, failedWith ?? result.error);
      }
      // Kept, failed, for the next build to try again (retry_after_update.ts).
      else jobs.settle(this.home, running.key, "failed", { error: result.error, build: BUILD, args: { name: project.name, ...(upload ? { drive: true } : {}) } });
      // Said as it stands: one that waits to go again by itself is in line, not failed with a Retry to press (the Nov 21
      // audit: the page was told "failed" while its row waited). A share's export says it failed: the share waits itself.
      const listed = jobs.get(this.home, running.key);
      if (running.share !== true && listed?.state === "waiting") {
        // The disk full: what to free, and that it goes by itself once there's room (failure.ts `waitLine`).
        const kind = failure.surely(failedWith ?? result.error);
        running.waiting =
          kind === "room" ? failure.waitLine("room", result.error, null) : `waiting to start again by itself${listed.why ? ` (${listed.why.replace(/\.$/u, "")})` : ""}`;
        emit("queued", 0);
      } else emit("failed", 0, { error: result.error });
    }
    // Its job ends as it went (trace.ts): one that waits to go again by itself says so; its cloud copy is a job of its own.
    if (result.ok) running.span?.end();
    else if (running.cancelled) running.span?.end("cancelled", result.error);
    else running.span?.end("failed", jobs.get(this.home, running.key)?.state === "waiting" ? `waits and goes again by itself: ${result.error}` : result.error);
    this.jobs.delete(id);
    if (!(result.ok === false && !running.cancelled)) jobs.end(this.home, running.key);
    // The timeline it was started with stays for an export that waits to go again (it's made from that, not from
    // edits made meanwhile, and never "as the edit is now" for want of it).
    const waits = result.ok === false && !running.cancelled && jobs.get(this.home, running.key)?.state === "waiting";
    if (running.snapshot !== null && !waits) fs.rmSync(running.snapshot, { force: true });
    if (upload && result.ok) {
      try {
        seams.drive.start(store, library, project, output);
      } catch (error) {
        diag.warn("drive", `${project.name}: ${diag.messageOf(error)}`);
      }
    }
    await upFromHere?.();
  }

  /** Sends a finished export to the cloud as its `archive` job: crossed off once it's up (or stopped, or its file gone), put off and tried again by itself when it isn't. `heard`: how it went. */
  private async archive(home: string, id: string, output: string, key: string, record: ExportRecord, job: string, heard: (went: Archived) => void = () => {}): Promise<void> {
    await archiveJob(this.home, job, async () => {
      const went = await this.sendUp(this.home ?? home, id, output, key, record);
      heard(went);
      return went;
    });
  }
}


/**
 * About how many bytes an export's file is, by the engine's own rate
 * (export.rs `video_bitrate`: pixels × fps × bits a pixel for the quality,
 * HEVC 60%, a target size as given; ProRes ~2.5 bits a pixel) and its sound.
 * Audio and stills are small: 0.
 */
export function exportBytes(options: ExportOptions, plan: Plan, fps: number): number {
  if (!["h264", "hevc", "prores"].includes(options.format)) return 0;
  const seconds = Math.max((plan.end - plan.start) / Math.max(fps, 1), 0);
  const pixels = plan.width * plan.height * fps;
  const bits = { high: 0.14, balanced: 0.08, small: 0.045 }[options.quality];
  const video =
    options.format === "prores" ? pixels * 2.5 : options.target_mb != null ? (options.target_mb * 8_000_000) / Math.max(seconds, 1) : pixels * bits * (options.format === "hevc" ? 0.6 : 1);
  const audio = plan.audio ? 256_000 : 0;
  return Math.ceil(((video + audio) / 8) * seconds);
}

const GB = 1e9;

/** Frees room on the cache's disk until `wanted` bytes are free, as far as the cache can give (cache_cleanup.ts `makeRoom`, set by serve.ts; none in tests). */
export const room = {
  /** Awaited (Nov 21): the cleaner's pass gives the server's thread back as it goes (cache_cleanup.ts `makeRoomAsync`); it held it for seconds. */
  make: null as ((wanted: number) => void | Promise<void>) | null,
  /** The bytes free on the disk holding a path (statfs; tests stand in for it). */
  free: (path: string): number => freeAt(path),
};

/**
 * What an export writes, for the room it needs (#37): its file (and its chunks before they're joined), a share's
 * review copy beside its chunks, and the last export fetched back from the cloud so its unchanged chunks are copied
 * (`restorePrevious`), in the export folder; `made`, the share of its chunks already written (a run cut short, by the
 * disk or a restart, carries on from them: only the rest is asked for again).
 */
export interface ExportSizes {
  bytes: number;
  review: number;
  restore: number;
  made?: number;
}

const sizesOf = (bytes: number | ExportSizes, review = 0): ExportSizes => (typeof bytes === "number" ? { bytes, review, restore: 0 } : bytes);

/**
 * The room an export needs on each disk it writes to, the one sum every check reads (its start's `roomFor`, the
 * render's `roomShort`, the room asked of the cache, `roomWanted`; and the farm's before it takes one): its chunks still
 * to write and a share's review copy in `cacheDir`, its joined file and the last export fetched back in `outputDir`,
 * with a margin of a tenth or a gigabyte. Both on one disk, one sum.
 */
export function exportNeed(given: number | ExportSizes, cacheDir: string, outputDir: string, device: (path: string) => number = deviceOf): { path: string; bytes: number }[] {
  const sizes = sizesOf(given);
  const margin = Math.max(sizes.bytes * 0.1, GB);
  const chunks = sizes.bytes * (1 - Math.min(1, Math.max(0, sizes.made ?? 0)));
  const need = new Map<number, { path: string; bytes: number }>();
  for (const [path, more] of [[cacheDir, chunks + sizes.review], [outputDir, sizes.bytes + sizes.restore]] as const) {
    const disk = device(path);
    const had = need.get(disk);
    need.set(disk, { path: had?.path ?? path, bytes: (had?.bytes ?? margin) + more });
  }
  return [...need.values()];
}

/** The free bytes an export needs on the cache's disk (`exportNeed`'s sum there). */
export function roomWanted(bytes: number | ExportSizes, cacheDir: string, outputDir: string, device: (path: string) => number = deviceOf): number {
  const disk = device(cacheDir);
  return exportNeed(bytes, cacheDir, outputDir, device).find((one) => device(one.path) === disk)?.bytes ?? 0;
}

/** About how big a share's review copy of `seconds` is (reviews.ts `reviewCopy`: 720p at 3 Mbit/s, the sound at 128k). */
export function reviewBytes(seconds: number): number {
  return Math.ceil(seconds * ((3_000_000 + 128_000) / 8) * 1.1);
}

/**
 * About how big an export's file is: the last export of the same project here as it came out (`last`, its manifest:
 * its file's size over its frames), for this one's length and a quarter more, when that's less than `exportBytes`'
 * reckoning by its pixels (#37: a 47-minute edit at high quality was reckoned 3.2 GB whatever its last export came to);
 * else that. Only for an export like the last: a size asked for (`target_mb`) is the size, and a file of another kind
 * (a ProRes .mov after an MP4) says nothing of this one's.
 */
export function expectedBytes(options: ExportOptions, plan: Plan, fps: number, last: { output?: string; size: number; fps: number; chunks: { frames: number }[] } | null): number {
  const estimate = exportBytes(options, plan, fps);
  if (estimate <= 0 || last === null || !(last.size > 0) || !(last.fps > 0) || options.target_mb != null) return estimate;
  if (last.output !== undefined && extension(last.output)?.toLowerCase() !== (options.format === "prores" ? "mov" : "mp4")) return estimate;
  const frames = last.chunks.reduce((sum, one) => sum + Math.max(0, one.frames), 0);
  if (frames <= 0) return estimate;
  const perSecond = last.size / (frames / last.fps);
  const seconds = Math.max(plan.end - plan.start, 0) / Math.max(fps, 1);
  return Math.min(estimate, Math.ceil(perSecond * seconds * 1.25));
}

/**
 * How many bytes the disks are short of for an export (0: there's room), by `exportNeed` (`review`: a share's copy,
 * when `bytes` is a plain count).
 */
export function roomShort(bytes: number | ExportSizes, review: number, cacheDir: string, outputDir: string, free: (path: string) => number = room.free, device: (path: string) => number = deviceOf): number {
  const sizes = sizesOf(bytes, review);
  if (sizes.bytes <= 0 && sizes.review <= 0 && sizes.restore <= 0) return 0;
  let short = 0;
  for (const { path, bytes: wanted } of exportNeed(sizes, cacheDir, outputDir, device)) short = Math.max(short, wanted - free(path));
  return short;
}

/** Why the disks can't hold an export, or null, by `exportNeed`: in one line with the numbers, before anything is written. */
export function roomFor(bytes: number | ExportSizes, cacheDir: string, outputDir: string, free: (path: string) => number = room.free, device: (path: string) => number = deviceOf): string | null {
  const sizes = sizesOf(bytes);
  if (sizes.bytes <= 0 && sizes.review <= 0 && sizes.restore <= 0) return null;
  for (const { path, bytes: wanted } of exportNeed(sizes, cacheDir, outputDir, device)) {
    const has = free(path);
    if (has < wanted) {
      // In one line with the numbers (storage.ts `roomLine`); an export folder on another disk is named.
      const what = path === cacheDir || device(path) === device(cacheDir) ? "This export" : `This export (into ${path})`;
      return storage.roomLine(what, wanted, has, "export it again, or export a shorter span, a smaller size or a lower quality");
    }
  }
  return null;
}

function freeAt(path: string): number {
  if (!drives.answering(path)) return Number.MAX_SAFE_INTEGER;
  try {
    const stats = fs.statfsSync(path);
    return stats.bavail * stats.bsize;
  } catch {
    return Number.MAX_SAFE_INTEGER;
  }
}

function deviceOf(path: string): number {
  if (!drives.answering(path)) return -1;
  try {
    return fs.statSync(path).dev;
  } catch {
    return -1;
  }
}
