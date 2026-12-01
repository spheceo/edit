// Imports, built to bounce back. Every stage keeps what it finished on disk
// (the download, each Drive recording, the preview, each transcribed piece),
// so Retry carries on from where an import stopped. What only the producer
// can decide (some recordings failed, a folder holds too much, nothing was
// heard) pauses the import with a question instead of failing it, as Repack
// does. A YouTube video comes down into Edit's media folder, so Edit mode
// cuts from the same file.

import * as fs from "node:fs";

import { Cause, Effect, Fiber, Schema } from "effect";

import type { Choice, Decision, ImportProgress, Kind, Label, Research, Reuse, Script, VideoCheck } from "@edit/types/writer";

import * as addons from "../addons.ts";
import type { App } from "../app.ts";
import { creator } from "../accounts.ts";
import * as diag from "../diag.ts";
import * as failure from "../failure.ts";
import * as folderAccess from "../folder_access.ts";
import { inArea, runPromise, runtime } from "../effect/runtime.ts";
import * as notices from "../notices.ts";
import * as service from "../effect/service.ts";
import { BUILD } from "../version.ts";
import * as durableJobs from "../jobs.ts";
import * as steps from "../import_steps.ts";
import { isFile, join } from "../paths.ts";
import { isUrl } from "../tools.ts";
import * as can from "./can.ts";
import * as casefiles from "./casefiles.ts";
import * as claude from "./claude.ts";
import * as planLimit from "../plan_limit.ts";
import { fix as fixSpills } from "./spills.ts";
import * as drive from "./drive.ts";
import * as handoff from "./handoff.ts";
import * as jobs from "./jobs.ts";
import * as media from "./media.ts";
import * as missingFootage from "./missing.ts";
import { caseNames } from "./names.ts";
import * as parts from "./parts.ts";
import * as research from "./research.ts";
import * as scripting from "./scripting.ts";
import * as reuse from "./reuse.ts";
import * as storage from "./storage.ts";
import * as room from "../storage.ts";
import * as streamed from "./streamed.ts";
import * as store from "./store.ts";
import * as transcription from "./transcription.ts";
import * as trello from "./trello.ts";
import * as caption_turns from "./caption_turns.ts";
import * as versions from "./versions.ts";
import * as watch from "./watch.ts";
import * as edit from "../youtube.ts";
import * as youtube from "./youtube.ts";

/** Drive recordings (or compilation videos) downloaded at once. */
const DOWNLOADS = 3;
/** Imports run side by side, up to three, each on its own script. */
const MAX_IMPORTS = 3;

const running = new Set<string>();
/**
 * An import as the page follows it: `movedAt`, when it last moved (a byte, a frame, a step: the page eases its number
 * only while it moves, and says since when once it hasn't for five minutes); `retryAt`, when one waiting by itself goes
 * again (Nov 20: Home's "Importing 37%" crept to 99 through an hour's wait, the owner's "freeze out of nowhere").
 */
export type Followed = ImportProgress & { movedAt?: number; retryAt?: number };
const latest = new Map<string, Followed>();
/** When each running import began. */
const started = new Map<string, number>();
/** Each running import's fiber, so a delete can stop it (`stop`). */
const fibers = new Map<string, Fiber.Fiber<unknown, unknown>>();

/** Whether this script is importing right now. */
export const importing = (id: string): boolean => running.has(id);
/** Whether any script is importing (a restart would cut it off). */
export const anyImporting = (): boolean => running.size > 0;

/**
 * Stops script `id`'s import, if one runs here, and waits for it to end: its
 * downloads and FFmpegs ended, nothing more written. False when none ran.
 * Deleting a script stops its import first: Delete only said "This import is
 * still running", and an import has no other stop (JJ, Nov 10: a 23-recording
 * Drive import he no longer wanted held off nightly-70's update).
 */
export async function stop(id: string, why = "as its script is deleted"): Promise<boolean> {
  const fiber = fibers.get(id);
  if (fiber === undefined) return false;
  const ends = endsOf.get(id);
  if (ends !== undefined) ends.stopped = true;
  await runtime.runPromise(Fiber.interrupt(fiber));
  // Its slot, let go as it ended (run's caller lets it go a step later): gone now, so nothing waits on it.
  running.delete(id);
  latest.delete(id);
  started.delete(id);
  stages.delete(id);
  diag.info("writer", `${id.slice(0, 8)}: its import stopped, ${why}`);
  return true;
}

/**
 * Every import here stopped before Edit restarts itself (an update): each is
 * interrupted, so it says nothing of how it ended and stays importing on
 * disk, and the next start carries it on from what it kept (index.ts
 * `carryOn`). Left to the restart, its FFmpeg was killed under it and it
 * stopped as failed, which nothing carries on.
 */
export async function stopAll(): Promise<number> {
  const ids = [...fibers.keys()];
  await Promise.all(ids.map((id) => stop(id, "for Edit to update; it carries on once Edit is back")));
  return ids.length;
}

/**
 * Every import running now, and every one waiting in the job table to go on by itself, so the page can follow them. A
 * wait is read from its row (what it waits on, when it goes again), never from memory alone: a restart during a wait
 * emptied the map that held it, and Home showed the import creeping with no line until its next try, up to half an
 * hour (Nov 20). `home`: Edit's, where the table is (streamed.ts learns it at start).
 */
export function progress(home: string | null = streamed.homeNow() ?? seenHome, now = Date.now()): Followed[] {
  const out: Followed[] = [...latest.values()];
  for (const row of home === null ? [] : scriptRows(home, now)) {
    if (row.state !== "waiting" || row.key !== durableJobs.keyOf("script", row.project) || latest.has(row.project)) continue;
    const args = row.args;
    if (args.waiting_on === "exact") continue;
    const kind: failure.Kind = args.waiting_on === "drive" ? "limit" : typeof args.waiting_on === "string" && KINDS.has(args.waiting_on) ? (args.waiting_on as failure.Kind) : failure.kindOf(row.why ?? "");
    const at = row.retry_at ?? null;
    out.push({
      id: row.project,
      title: typeof args.title === "string" ? args.title : "",
      stage: typeof args.stage === "string" ? args.stage : "",
      percent: typeof args.percent === "number" ? args.percent : 0,
      detail: waitLine(kind, row.why ?? "", at, now),
      ...(typeof args.moved_ms === "number" ? { movedAt: args.moved_ms } : {}),
      ...(at === null ? {} : { retryAt: at }),
    });
  }
  return out;
}

/** The table's Script rows, read at most every two seconds (the page asks every second or so). */
let rowsRead: { home: string; at: number; rows: durableJobs.Job[] } | null = null;
function scriptRows(home: string, now: number): durableJobs.Job[] {
  if (rowsRead === null || rowsRead.home !== home || Math.abs(now - rowsRead.at) >= 2_000) rowsRead = { home, at: now, rows: durableJobs.list(home, "script") };
  return rowsRead.rows;
}

/** Edit's home as the last import here saw it, should Script mode's start not have said (tests, a trial server). */
let seenHome: string | null = null;

/** The kinds a row's `waiting_on` may name as they are. */
const KINDS = new Set<string>(["passing", "quota", "limit", "encoder", "room", "signin"]);

function busy(id: string): () => void {
  if (jobs.running(id)) throw new Error("Wait for this project's current job to finish before retrying its import.");
  if (running.has(id)) throw new Error("This import is already running.");
  if (running.size >= MAX_IMPORTS) throw new Error(`${MAX_IMPORTS} imports are already running. Try again when one finishes.`);
  running.add(id);
  started.set(id, Date.now());
  return () => {
    running.delete(id);
    latest.delete(id);
    started.delete(id);
  };
}

/**
 * When an import's request is answered: once its script exists ("started":
 * the routes; the import carries on as a fiber of the server's runtime), or
 * once the import has finished ("finished": tests, Edit's own resumes). The
 * routes answered only when the whole import ended, often 40 minutes and more,
 * so New project guessed with a 1.5 s timer and a busy Mac's refusal after it
 * was lost (JJ, Nov 1: a compilation started twice, no row and no error).
 */
export type Answer = "started" | "finished";

/**
 * The rest of an import, on its own: `importScript` records how it ends on the
 * script (ready, a question, stopped and why), then its first build starts.
 * Its slot (`done`) is let go however it ends, an interruption included.
 */
function carryOnAlone(app: App, data: string, dir: string, script: Script, done: () => void): void {
  const fiber = runtime.runFork(
    importScript(app, dir, script).pipe(
      // Its slot let go first: the build refuses a script still importing, so every first build
      // started here was refused ("This import is still running") and never ran (JJ's Mac, Nov 3–6:
      // 16 of 16 New projects' scripts waited for Build to be pressed).
      Effect.ensuring(Effect.sync(done)),
      Effect.tap((result) => Effect.sync(() => buildWhenReady(app, data, result))),
      // A stop is already on the script, with its reason, and in the log (importScript says it).
      Effect.catch(() => Effect.void),
      Effect.catchCause((cause) => (Cause.hasInterruptsOnly(cause) ? Effect.void : Effect.logError(`${jobs.named(script.id, script.title)}: its import ended unexpectedly: ${diag.messageOf(Cause.squash(cause))}`))),
      inArea("writer"),
    ),
  );
  held(script.id, fiber);
}

/** `fiber` kept as script `id`'s import until it ends. */
function held(id: string, fiber: Fiber.Fiber<unknown, unknown>): void {
  fibers.set(id, fiber);
  const ends: Ends = { controller: new AbortController(), stopped: false };
  endsOf.set(id, ends);
  fiber.addObserver(() => {
    if (fibers.get(id) === fiber) fibers.delete(id);
    ends.controller.abort();
    // A stopped one's stays, aborted, for the steps its abandoned work still starts (`importSignal`).
    if (!ends.stopped && endsOf.get(id) === ends) endsOf.delete(id);
  });
}

/** An import's end, as its steps see it (`importSignal`): aborted as it ends; `stopped` when `stop` ended it. */
interface Ends {
  controller: AbortController;
  stopped: boolean;
}
/** Each import's end by script id: while it runs, and for good once it's stopped. */
const endsOf = new Map<string, Ends>();

/** Tests' seam: an import's fiber held as `carryOnAlone` holds it, and what its steps see (`importSignal`). */
export const lifecycle = { held: (id: string, fiber: Fiber.Fiber<unknown, unknown>): void => held(id, fiber), signalIn: (dir: string): AbortSignal | undefined => importSignal(dir) };

/**
 * Where each running import's time went, by stage, as `say` hears them: the
 * import's last line breaks it down (the user, Oct 30: "logging how long things
 * take ... breaking down everything").
 */
const stages = new Map<string, { stage: string; since: number; spent: Map<string, number> }>();

function noteStage(id: string, stage: string): void {
  const now = Date.now();
  const at = stages.get(id);
  if (at === undefined) return void stages.set(id, { stage, since: now, spent: new Map() });
  if (at.stage === stage) return;
  at.spent.set(at.stage, (at.spent.get(at.stage) ?? 0) + now - at.since);
  at.stage = stage;
  at.since = now;
}

/** "downloading 52 min, processing 1 h 35 min, transcribing 26 min": the import's time by stage, then forgotten. */
function stageTimes(id: string): string {
  const at = stages.get(id);
  stages.delete(id);
  if (at === undefined) return "";
  at.spent.set(at.stage, (at.spent.get(at.stage) ?? 0) + Date.now() - at.since);
  const took = (ms: number) => (ms >= 3_600_000 ? `${Math.floor(ms / 3_600_000)} h ${Math.round((ms % 3_600_000) / 60_000)} min` : ms >= 60_000 ? `${Math.round(ms / 60_000)} min` : `${Math.round(ms / 1000)} s`);
  return [...at.spent.entries()].filter(([, ms]) => ms >= 1000).map(([stage, ms]) => `${stage || "starting"} ${took(ms)}`).join(", ");
}

/** Each running import's Edit home, for its row in the job table (`say` writes its steps there), and the step last written. */
const homes = new Map<string, string>();
const stepped = new Map<string, string>();

function say(script: Script, detail: string, stage = script.stage, percent = script.progress): void {
  if (running.has(script.id)) noteStage(script.id, stage);
  // Its row says each stage it reaches: getting further forgives its waits so far (verify.md finding 3).
  const home = homes.get(script.id);
  if (home !== undefined && running.has(script.id) && stepped.get(script.id) !== stage) {
    stepped.set(script.id, stage);
    durableJobs.step(home, durableJobs.keyOf("script", script.id), stage);
  }
  if (!running.has(script.id)) return;
  // Moved when what it says changed (a byte's percent, a recording's count, a step); the same words again aren't a move.
  const before = latest.get(script.id);
  const moved = before === undefined || before.detail !== detail || before.percent !== percent || before.stage !== stage;
  const movedAt = moved ? Date.now() : (before.movedAt ?? Date.now());
  if (moved && home !== undefined) durableJobs.beat(home, durableJobs.keyOf("script", script.id));
  latest.set(script.id, { id: script.id, title: script.title, stage, percent, detail, movedAt, ...(started.has(script.id) ? { startedAt: started.get(script.id)! } : {}) });
}

/**
 * While the video at `url` waits out YouTube turning Edit away (youtube.ts
 * `park`), the script says so and when it goes again; nothing for the person
 * to do. Returns how to stop.
 */
function sayWhileParked(script: Script, url: string): () => void {
  const id = edit.videoId(url);
  if (id === null) return () => {};
  return edit.onWaiting((key, at) => {
    if (key === id && at !== null) say(script, `YouTube turned Edit away · trying again at ${steps.clock(at)}.`);
  });
}

const clock = (ms: number): string => {
  const seconds = Math.floor(ms / 1000);
  return seconds >= 3600 ? `${Math.floor(seconds / 3600)}:${String(Math.floor(seconds / 60) % 60).padStart(2, "0")}:${String(seconds % 60).padStart(2, "0")}` : `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
};

function note(script: Script, text: string): void {
  script.notes ??= [];
  if (!script.notes.includes(text)) script.notes.push(text);
}

/** The article given with footage, read before the import starts. */
const article = async (link: string | null | undefined): Promise<Research | null> => (link?.trim() ? research.provided(link.trim()) : null);

/** A title typed for an import, trimmed and cut to a title's length; null when blank, so the footage names the script. */
const givenTitle = (title: string | null | undefined): string | null => {
  const given = [...(title ?? "").trim()].slice(0, 180).join("");
  return given === "" ? null : given;
};

function newScript(title: string, sourceKind: string, sourceUrl: string, originalPath: string): Script {
  const now = Date.now();
  const who = creator();
  return {
    id: crypto.randomUUID(),
    title,
    sourceKind,
    sourceUrl,
    originalPath,
    status: "processing",
    stage: "reading",
    progress: 5,
    error: null,
    durationMs: 0,
    words: [],
    clips: [],
    overview: [],
    parts: [],
    notes: [],
    kind: "interrogation",
    ...(who ? { createdBy: who } : {}),
    revision: 1,
    createdAt: now,
    updatedAt: now,
    proxyPath: null,
  };
}

export async function fromFile(app: App, data: string, source: string, link: string | null, title: string | null, kind: Kind | null, then: Script["firstBuild"] | null = null, answer: Answer = "finished", made: Made = {}): Promise<Script> {
  let path: string;
  // A recording on a drive or in Downloads: macOS may ask first, which a sync look would wait on, holding the server.
  await folderAccess.reach([source]);
  try {
    path = fs.realpathSync(source);
  } catch {
    throw new Error("That file can't be opened.");
  }
  if (!isFile(path)) throw new Error("That file can't be opened.");
  const name = givenTitle(title) ?? [...(path.split("/").pop() ?? "Untitled").replace(/\.[^.]+$/, "")].slice(0, 180).join("");
  return start(app, data, newScript(name, "file", path, path), await article(link), kind, then, answer, made);
}

/** A title given is kept in place of the video's own, which is looked up otherwise. */
export async function fromYoutube(app: App, data: string, url: string, link: string | null, title: string | null, kind: Kind | null, then: Script["firstBuild"] | null = null, answer: Answer = "finished", made: Made = {}): Promise<Script> {
  url = youtube.secure(url.trim());
  youtube.checkUrl(url);
  return start(app, data, newScript(givenTitle(title) ?? "YouTube video", "youtube", url, ""), await article(link), kind, then, answer, made);
}

/** A Drive file, or a folder of recordings joined in name order, as Repack takes them; a title given is kept in place of the folder's name. */
export async function fromDrive(app: App, data: string, url: string, link: string | null, title: string | null, kind: Kind | null, then: Script["firstBuild"] | null = null, answer: Answer = "finished", made: Made = {}): Promise<Script> {
  drive.parse(url);
  return start(app, data, newScript(givenTitle(title) ?? "Google Drive footage", "drive", url.trim(), ""), await article(link), kind, then, answer, made);
}

/** A compilation's lines: each a video link, or "REUSE" and a link for a case the channel already covered, as Repack takes them. */
export const compilationLines = (given: string[]): [string[], Reuse[]] => linesFor(given, false);

/** The same lines for one Courtroom case across several videos: no reuses, and two videos are enough. */
export function linesFor(given: string[], oneCase: boolean): [string[], Reuse[]] {
  const [urls, reuses] = linesIn(given);
  if (oneCase && reuses.length > 0) throw new Error("A reused case belongs in a compilation, not one Courtroom case.");
  if (urls.length === 0 || urls.length > 20 || urls.length + reuses.length < 2) {
    throw new Error(oneCase ? "One case across videos takes 2 to 20 links; for one video, use YouTube." : "A compilation takes at least two cases, including at least one new footage source (up to 20 new and 20 reused).");
  }
  if (reuses.length > 20) throw new Error("A compilation takes at most 20 reused cases.");
  return [urls, reuses];
}

/** The lines' videos and reused cases, however many: what New project checks, one video or twenty. */
function linesIn(given: string[]): [string[], Reuse[]] {
  const urls: string[] = [];
  const reuses: Reuse[] = [];
  const text = youtube.secure(given.join("\n"));
  // Never silently drop a malformed source among otherwise valid cases.
  for (const url of trello.urls(text).map(trello.unwrapRedirect)) {
    if (!trello.isDoc(url) && !drive.isDrive(url) && !youtube.isYoutube(url) && trello.cardId(url) === null) throw new Error(`Unsupported compilation source: ${url}`);
  }
  for (const link of trello.linksIn(text)) {
    if (link.reuse) reuses.push({ url: link.url, title: "", after: urls.length, ...(link.earlier ? { earlier: link.earlier } : {}) });
    else urls.push(link.url);
  }
  return [urls, reuses];
}

/**
 * Each line checked before anything downloads: what the video is, or why it can't be imported. Four are asked about at once.
 * One video is checked as well as a compilation's twenty: New project checks whatever is pasted (Oct 31, the scripting
 * run-through: a single YouTube video was refused with "A compilation takes at least two cases", so no script could start).
 */
export async function checkVideos(app: App, given: string[]): Promise<VideoCheck[]> {
  const [urls, reuses] = linesIn(given);
  const wanted: [string, boolean, string | null][] = [];
  let next = 0;
  for (const [index, url] of urls.entries()) {
    while (next < reuses.length && reuses[next]!.after === index) {
      wanted.push([reuses[next]!.url, true, reuses[next]!.earlier ?? null]);
      next++;
    }
    wanted.push([url, false, null]);
  }
  for (const rest of reuses.slice(next)) wanted.push([rest.url, true, rest.earlier ?? null]);
  const checks: (VideoCheck | null)[] = wanted.map(() => null);
  let at = 0;
  const lane = async () => {
    for (let index = at++; index < wanted.length; index = at++) {
      const [url, reused, earlier] = wanted[index]!;
      let probe: youtube.Probe;
      if (trello.isDoc(url)) {
        try {
          const doc = await reuse.readDoc(url);
          probe = { title: doc.title, channel: "Google Doc", durationMs: null, problem: doc.narration.trim() === "" ? "That Doc holds no script to reuse." : null, warning: doc.footage === null ? "Lists no footage, so its video can't be brought in for intro clips." : null };
        } catch (error) {
          probe = { title: "", channel: "", problem: diag.messageOf(error) };
        }
      } else if (url.includes("drive.google.com")) {
        try {
          const [title, recordings] = await drive.recordings(await drive.hooks.accessToken(), drive.parse(url));
          probe = { title, channel: "Google Drive", durationMs: recordings.reduce((sum, one) => sum + (one.claimedMs ?? 0), 0), problem: recordings.length === 0 ? "That Drive link has no recordings." : null, warning: null };
        } catch (error) {
          probe = { title: "", channel: "", problem: diag.messageOf(error) };
        }
      } else probe = await youtube.probe(app, url);
      let earlierFound: string | null = null;
      if (earlier !== null) {
        try {
          const found = await reuse.readEarlier(earlier, url);
          const number = reuse.earlierLink(earlier)?.[1] ?? null;
          earlierFound = number !== null ? `Its script is case ${number} of “${found.title}”, read for its transition.` : `Its script is “${found.title}”, read for its transition.`;
        } catch (error) {
          earlierFound = `Its earlier script wasn't found: ${diag.messageOf(error)}`;
        }
      }
      checks[index] = { url, reuse: reused, ...(earlier !== null ? { earlier } : {}), ...(earlierFound !== null ? { earlierFound } : {}), title: probe.title, channel: probe.channel, durationMs: probe.durationMs ?? null, problem: probe.problem ?? null, warning: probe.warning ?? null };
    }
  };
  await Promise.all(Array.from({ length: Math.min(4, wanted.length) }, lane));
  return checks.filter((check): check is VideoCheck => check !== null);
}

/** Several videos joined in order: a compilation, one case each, or (`oneCase`) one Courtroom case whose hearing runs across them. A link's `t` is a hint to where the case starts in that video. */
export function fromCompilation(app: App, data: string, title: string, urls: string[], oneCase: boolean, kind: Kind | null, then: Script["firstBuild"] | null = null, answer: Answer = "finished", made: Made = {}): Promise<Script> {
  return compilationWith(app, data, title, urls, oneCase, kind, null, [], then, answer, made);
}

async function compilationWith(app: App, data: string, title: string, given: string[], oneCase: boolean, kind: Kind | null, found: Research | null, labels: Label[], then: Script["firstBuild"] | null = null, answer: Answer = "finished", made: Made = {}): Promise<Script> {
  const name = title.trim();
  if (name === "" || [...name].length > 180) throw new Error("Give it a title (up to 180 characters).");
  const [urls, reuses] = linesFor(given, oneCase);
  const script = newScript(name, "compilation", urls.join("\n"), "");
  script.compilation = !oneCase;
  if (oneCase) script.kind = "courtroom";
  script.reuses = reuses;
  script.labels = labels;
  return start(app, data, script, found, kind, then, answer, made);
}

/**
 * Who a script is made by and for: `test`, not a person's (routes.ts: hidden
 * on Home from the start); `channel`, the YouTube channel it's for (its
 * agent is taught that channel's Script lane, lanes.ts).
 */
export type Made = { test?: boolean; channel?: string };

async function start(app: App, data: string, script: Script, found: Research | null, kind: Kind | null, then: Script["firstBuild"] | null = null, answer: Answer = "finished", made: Made = {}): Promise<Script> {
  if (then !== null) script.firstBuild = then;
  if (made.channel) script.channel = made.channel;
  // A channel's script has no kind: it's written from what the channel was taught (formats.ts `taught`), one case or a
  // compilation. Unless the channel's add-on makes its scripts courtroom cases (`court-script`, Nov 21): then its kind
  // is "courtroom", for the code a courtroom script runs (formats.ts), its words still its lane's alone. Decided once,
  // as it's made: one made before the add-on keeps its kind.
  if (can.isChannelScript(script)) {
    await addons.ready(undefined, `a new script for ${script.title}`);
    if (addons.courtScripts(script.channel!)) script.kind = "courtroom";
    else delete script.kind;
    can.requireShape(script.compilation);
  } else if (script.sourceKind === "compilation" && !script.compilation) {
    if (kind !== null && kind !== "courtroom") throw new Error("Videos of one Courtroom case must use the Courtroom format.");
    script.kind = "courtroom";
    can.requireKind(script, script.kind);
  } else {
    script.kind = kind ?? (script.compilation ? can.firstCompilationKind() : can.firstSingleKind());
    can.requireKind(script, script.kind);
  }
  const done = busy(script.id);
  let result: Script;
  try {
    const dir = store.scriptDir(data, script.id);
    fs.mkdirSync(dir, { recursive: true });
    store.write(dir, script);
    // Not a person's (`test`, routes.ts): hidden on Home from the start, before the import runs.
    if (made.test) store.writeTest(dir, true);
    // The producer's article is the case's research: no search runs.
    if (found !== null) research.keep(dir, found);
  } catch (error) {
    done();
    throw error;
  }
  // Answered now: the script exists and shows as importing; the rest runs on its own.
  if (answer === "started") {
    carryOnAlone(app, data, store.scriptDir(data, script.id), script, done);
    return script;
  }
  try {
    result = await run(app, store.scriptDir(data, script.id), script);
  } finally {
    done();
  }
  buildWhenReady(app, data, result);
  return result;
}

/** Where the build a script was made with is started (routes.ts: a job like the Build button's). */
export const hooks = { build: (_app: App, _id: string, _note: string): void => {} };

/**
 * A script made with a first build (New project's first message, or none:
 * "start the script workflow") is built as soon as its import is ready, from
 * whichever way it got there (straight through, or resumed after a pause).
 */
function buildWhenReady(app: App, data: string, script: Script): void {
  if (script.status !== "ready" || script.firstBuild === undefined) return;
  // Writing waits for footage still on its way, never for one that won't come by itself (missing.ts `holding`).
  const holding = missingFootage.holding(script);
  if (holding.length > 0) {
    diag.info("writer", `${jobs.named(script.id, script.title)}: its import is ready, but writing waits for ${holding.map((one) => one.title).join(", ")}`);
    return;
  }
  if ((script.missing ?? []).length > 0) diag.info("writer", `${jobs.named(script.id, script.title)}: writing starts without ${script.missing!.map((one) => one.title).join(", ")}, told it's missing; each is still tried by itself`);
  void buildOnceReady(app, data, script, script.firstBuild.note);
}

async function buildOnceReady(app: App, data: string, script: Script, note: string): Promise<void> {
  const dir = store.scriptDir(data, script.id);
  // A channel taught nothing and told nothing waits, ready to script, for the person to say what to write.
  const waits = await scripting.needsTeaching(script, note).catch(() => scripting.UNREAD);
  try {
    const now = store.read(dir);
    delete now.firstBuild;
    store.write(dir, now);
    delete script.firstBuild;
    if (waits !== null) {
      diag.info("writer", `${jobs.named(script.id, script.title)}: its import is ready; no build started (${waits})`);
      return;
    }
    hooks.build(app, script.id, note);
    diag.info("writer", `${jobs.named(script.id, script.title)}: its import is ready, so its build started${note ? " with the note given" : ""}`);
  } catch (error) {
    diag.warn("writer", `${jobs.named(script.id, script.title)}: starting its build after the import: ${diag.messageOf(error)}`);
  }
}

/** The build a script waits to start (`firstBuild`), started now when it's ready and nothing is missing. */
export const buildIfWaiting = (app: App, data: string, script: Script): void => buildWhenReady(app, data, script);

/** Answers a paused import, or retries a failed one, then carries on. Footage that didn't come in is answered by missing.ts. */
export async function resume(app: App, data: string, id: string, choice: Choice, answer: Answer = "finished"): Promise<Script> {
  if (choice.kind === "retry_missing" || choice.kind === "skip_missing") return missingFootage.answer(app, data, id, choice);
  const done = busy(id);
  let result: Script;
  let alone = false;
  try {
    const dir = store.scriptDir(data, id);
    const script = store.read(dir);
    const wordsMissing = script.status === "ready" && script.words.length === 0 && !script.noSpeech;
    // Still importing on disk with none running here (`busy` said so): one a restart cut off, carried on (index.ts `carryOn`).
    const cut = script.status === "processing";
    if (!(script.status === "error" || script.status === "needs_choice" || wordsMissing || cut)) throw new Error("This import isn't waiting on anything.");
    const decision = script.decision;
    if (choice.kind === "dismiss") {
      script.dismissedAt = Date.now();
      script.updatedAt = Date.now();
      store.write(dir, script);
      return script;
    }
    if (choice.kind === "cancel") {
      delete script.decision;
      script.status = "error";
      script.error = "Import cancelled. Retry starts it again from what it kept.";
      script.updatedAt = Date.now();
      store.write(dir, script);
      return script;
    }
    if (choice.kind === "skip_failed" && decision?.kind === "failed_recordings") {
      if (script.sourceKind === "compilation") {
        const videos = parts.readVideos(dir);
        if (videos === null) throw new Error("This compilation has lost its list of videos. Retry it.");
        for (const item of decision.failed) {
          if (!videos.skipped.includes(item.id)) videos.skipped.push(item.id);
          note(script, `Left out ${item.title}: ${item.error}`);
        }
        parts.writeVideos(dir, videos);
      } else {
        const manifest = parts.readManifest(dir);
        if (manifest === null) throw new Error("This import has lost its list of recordings. Retry it.");
        for (const item of decision.failed) {
          if (!manifest.skipped.includes(item.id)) manifest.skipped.push(item.id);
          note(script, `Left out ${item.title}: ${item.error}`);
        }
        parts.writeManifest(dir, manifest);
      }
    } else if (choice.kind === "select" && decision?.kind === "too_much") {
      // Asked only by an Edit from before Nov 18, when a case had limits: Retry brings every recording in, and this the ones chosen.
      const manifest = parts.readManifest(dir);
      if (manifest === null) throw new Error("This import has lost its list of recordings. Retry it.");
      const chosen = manifest.recordings.filter((recording) => choice.ids.includes(recording.id));
      if (chosen.length === 0 || chosen.length !== choice.ids.length) throw new Error("Choose at least one recording from this folder.");
      manifest.chosen = choice.ids;
      parts.writeManifest(dir, manifest);
    } else if (choice.kind === "no_transcript" && decision?.kind === "no_speech") script.noSpeech = true;
    else if (choice.kind === "replace") replaceSource(dir, script, choice.id ?? null, choice.url.trim());
    else if (choice.kind !== "retry") throw new Error("That answer doesn't fit what this import asked.");
    delete script.decision;
    delete script.dismissedAt;
    delete script.stuckOn;
    script.status = "processing";
    script.error = null;
    script.updatedAt = Date.now();
    store.write(dir, script);
    // Answered now, as an import's start is: it carries on as importing.
    if (answer === "started") {
      alone = true;
      carryOnAlone(app, data, dir, script, done);
      return script;
    }
    result = await run(app, dir, script);
  } finally {
    if (!alone) done();
  }
  buildWhenReady(app, data, result);
  return result;
}

/**
 * A video that failed, given another link: a compilation's video `id` (its
 * index), or the script's own video. A YouTube video that won't download is
 * often on the team's Drive (the user, Oct 30: "if it's a YouTube video, you
 * can then enter a Google Drive video as a replacement, or you can then retry").
 */
function replaceSource(dir: string, script: Script, id: string | null, url: string): void {
  const kind = drive.isDrive(url) ? "drive" : youtube.isYoutube(url) ? "youtube" : null;
  if (kind === null) throw new Error("Give a YouTube or Google Drive link to the video.");
  if (kind === "drive") drive.parse(url);
  else youtube.checkUrl(url);
  if (script.sourceKind === "compilation") {
    const videos = parts.readVideos(dir);
    const index = Number(id);
    if (videos === null || !Number.isInteger(index) || videos.videos[index] === undefined) throw new Error("That video isn't one of this compilation's.");
    note(script, `${videos.videos[index]!.title || videos.videos[index]!.url} replaced by ${url}`);
    videos.videos[index] = { ...videos.videos[index]!, url };
    videos.skipped = videos.skipped.filter((one) => one !== String(index));
    parts.writeVideos(dir, videos);
    return;
  }
  if (script.sourceKind !== "youtube" && script.sourceKind !== "drive") throw new Error("Only a video link can be replaced.");
  note(script, `${script.sourceUrl} replaced by ${url}`);
  script.sourceKind = kind;
  script.sourceUrl = url;
}

/** Runs the pipeline. A failure, or even a bug, ends as a failed import that says so and can be retried; it never leaves the script stuck importing. */
const importScript = Effect.fn("writer.import")(function* (app: App, dir: string, script: Script) {
  const began = Date.now();
  const name = jobs.named(script.id, script.title);
  const from = script.sourceKind === "file" ? `the file ${script.originalPath.split("/").pop()}` : script.sourceKind === "compilation" ? `${script.sourceUrl.split("\n").length} videos` : `${script.sourceKind} ${script.sourceUrl.split("\n")[0]}`;
  yield* Effect.logInfo(`${name}: importing from ${from}`);
  // One row in the job table from its start to "ready" (honest council change 7c): a restart carries it on from it,
  // and a wait sits in it, never on a timer in memory.
  durableJobs.begin(app.store.home, "script", script.id, { waiting_on: "import", title: script.title }, "", "importing");
  homes.set(script.id, app.store.home);
  seenHome = app.store.home;
  stepped.delete(script.id);
  say(script, "Starting.");
  let ran = yield* pipeline(app, dir, script).pipe(Effect.scoped, Effect.result);
  // Footage Edit made or fetched itself whose sound can't be read is made again, once (Nov 1, Mathias's "Mom
  // Secretly": its preview held damaged packets at the right length, and every retry read the same file, while the
  // recording itself, in the cloud, reads whole).
  if (ran._tag === "Failure" && unreadable(ran.failure) && remakeFootage(dir, script)) {
    yield* Effect.logWarning(`${jobs.named(script.id, script.title)}: its footage couldn't be read for its sound (${diag.gist(diag.messageOf(ran.failure))}); made again from the recording`);
    ran = yield* pipeline(app, dir, script).pipe(Effect.scoped, Effect.result);
  }
  if (ran._tag === "Success") {
    // Waited on the plan's credit before: over.
    durableJobs.end(app.store.home, durableJobs.keyOf("script", script.id));
    const step = ran.success;
    const seconds = `${Math.round((Date.now() - began) / 1000)} s`;
    // Its recordings and words, shared with Edit mode in the background.
    if (step === "done") handoff.shareSoon(store.dataDir(app.store.home), script.id);
    const spent = stageTimes(script.id);
    if (step === "done") yield* Effect.logInfo(`${jobs.named(script.id, script.title)}: imported in ${seconds}: ${clock(script.durationMs)} of footage, ${script.words.length} words, ${new Set(script.words.map((word) => word.speaker).filter(Boolean)).size} voices${spent ? ` (${spent})` : ""}`);
    else yield* Effect.logWarning(`${jobs.named(script.id, script.title)}: paused after ${seconds}${spent ? ` (${spent})` : ""} for a choice: ${script.decision?.summary ?? ""}`);
    // Its first build, when it was made with one, says so itself once written; late footage joined in says nothing.
    if (!rejoining.has(script.id)) {
      if (step !== "done") notices.notify({ key: `import:${script.id}:${began}`, title: "The import needs you", body: `${script.title || "Untitled script"}: ${notices.line(script.decision?.summary ?? "a choice to make")}`, path: `/scripts/${script.id}` });
      else if (script.firstBuild === undefined) notices.notify({ key: `import:${script.id}:${began}`, title: "Ready to script", body: script.title || "Untitled script", path: `/scripts/${script.id}` });
    }
    return script;
  }
  const error = ran.failure;
  // What nothing recognises is waited out as passing, as the editor's import does (failure.ts `kindOf`); the same
  // failure four times in a row then stops it as Edit's to fix. Until Nov 22 it stopped at once as the person's, with
  // "The import stopped" for a cause nobody had named. The import's own refusals the person answers say so
  // (`NeedsPerson`: "A compilation needs new footage").
  const known = failure.surely(error);
  const kind: failure.Kind = known ?? "passing";
  const key = durableJobs.keyOf("script", script.id);
  const spent = stageTimes(script.id);
  // Trouble that passes (a dropped line, the relay busy, a full disk, the plan out of credit, Drive's day): the
  // script stays importing with one line saying when Edit tries again, the row waits in the job table, and no "The
  // import stopped" goes out. Before, Script mode read an error it didn't know as the person's and stopped (JJ's
  // imports on the night of Nov 18, the same dropped line the editor's import waited out).
  // The same failure four times in a row is Edit's to fix (jobs.ts `postpone`): its row is failed, and the import stops.
  const repeated = failure.waitsByItself(kind) && (durableJobs.wait(app.store.home, key, error), durableJobs.get(app.store.home, key)?.state === "failed");
  if (failure.waitsByItself(kind) && !repeated) {
    // What it waits on, in the words the diagnostics and the waking read (`waiting_on`), and where it had got to and
    // when it last moved: the page reads its wait from this row (`progress`), so a restart doesn't lose it.
    const last = latest.get(script.id);
    durableJobs.patch(app.store.home, key, { waiting_on: kind === "limit" ? "drive" : kind, title: script.title, stage: last?.stage ?? script.stage, percent: last?.percent ?? script.progress, moved_ms: last?.movedAt ?? Date.now() });
    yield* Effect.logWarning(`${jobs.named(script.id, script.title)}: waiting by itself after ${Math.round((Date.now() - began) / 1000)} s${spent ? ` (${spent})` : ""} (${kind}): ${diag.messageOf(error)}`);
    script.status = "processing";
    script.error = null;
    delete script.stuckOn;
    delete script.decision;
    script.updatedAt = Date.now();
    try {
      store.write(dir, script);
    } catch {
      // Said either way.
    }
    return script;
  }
  const message = diag.messageOf(error);
  durableJobs.end(app.store.home, key);
  yield* Effect.logError(`${jobs.named(script.id, script.title)}: stopped after ${Math.round((Date.now() - began) / 1000)} s${spent ? ` (${spent})` : ""} (${kind}): ${message}`);
  script.status = "error";
  script.error = message;
  // Edit's own bug: Try again isn't offered until a new build (`Script.stuckOn`); Replace and Dismiss still are.
  if (known === "broken" || repeated) script.stuckOn = BUILD;
  else delete script.stuckOn;
  delete script.decision;
  script.updatedAt = Date.now();
  try {
    store.write(dir, script);
  } catch {
    // The failure is said either way.
  }
  say(script, message);
  notices.notify({ key: `import:${script.id}:${began}`, title: "The import stopped", body: `${script.title || "Untitled script"}: ${notices.line(message)}`, path: `/scripts/${script.id}` });
  return yield* new ImportStopped({ message, kind: service.kindOf(error) });
});

/** The one line a waiting import shows: what it waits on, and when Edit tries again (a time gone by reads "now"). */
function waitLine(kind: failure.Kind, error: unknown, at: number | null, now = Date.now()): string {
  const when = at === null ? "" : at <= now ? " now" : ` at ${steps.clock(at)}`;
  if (kind === "quota") return steps.hearingWaits(error, at ?? now, now);
  if (kind === "limit") return `Google Drive's download limit is used up for today for a recording: Edit tries again by itself${when}.`;
  if (kind === "room") return `${diag.messageOf(error).replace(/\s*Retry[^.]*\.?\s*$/u, "").replace(/\.?\s*$/u, ".")} Edit goes on by itself once there's room${when === "" ? "" : ` (it looks again${when})`}.`;
  if (kind === "encoder") return "The hardware encoder is busy with an export: the import goes on once it's free.";
  if (kind === "signin") return "Sign in to Edit, and the import goes on by itself.";
  if (/^cut short by/u.test(typeof error === "string" ? error : "")) return `Edit was closed part-way through this import: it goes on by itself${when}.`;
  const words = typeof error === "string" ? error : diag.messageOf(error);
  if (/^The preview's piece of /u.test(words)) return `${words.replace(/; Edit tries again by itself$/u, "")}: Edit tries again by itself${when}.`;
  return `Waiting for the connection: Edit tries again by itself${when}.`;
}

/** The sound couldn't be taken from the footage: a damaged file, not a passing failure. */
export function unreadable(error: unknown): boolean {
  const tag = (error as { _tag?: unknown } | null)?._tag;
  return tag === "AudioUnreadable" || /^could not (extract|cut) (the )?audio/u.test(diag.messageOf(error));
}

/**
 * Takes away the footage Edit made or fetched for this script (its preview and
 * the preview's pieces, its Drive and YouTube downloads in the script's folder),
 * so the import makes it again; false when there's none (a person's own file is
 * theirs, never removed).
 */
export function remakeFootage(dir: string, script: Script): boolean {
  if (script.sourceKind !== "drive" && script.sourceKind !== "youtube" && script.sourceKind !== "compilation") return false;
  const gone: string[] = [];
  const remove = (path: string) => {
    if (!fs.existsSync(path)) return;
    fs.rmSync(path, { recursive: true, force: true });
    gone.push(path);
  };
  remove(store.proxyPath(dir));
  remove(join(dir, "pieces"));
  // Downloaded recordings (and the proof each was Drive's), never the manifest that says which they are.
  for (const sub of ["drive", "compilation"]) {
    const folder = join(dir, sub);
    if (!fs.existsSync(folder)) continue;
    for (const name of fs.readdirSync(folder)) if (name !== "manifest.json" && name !== "videos.json") remove(join(folder, name));
  }
  if (script.originalPath !== "" && script.originalPath.startsWith(`${dir}/`)) remove(script.originalPath);
  return gone.length > 0;
}

/** `importScript` for the code that isn't Effect yet: its failure an Error with the same words. */
function run(app: App, dir: string, script: Script): Promise<Script> {
  const fiber = runtime.runFork(importScript(app, dir, script).pipe(inArea("writer")));
  held(script.id, fiber);
  return runPromise(Fiber.join(fiber));
}

/** An import that stopped: what it said, and the kind of what stopped it (so Try again reads it). */
export class ImportStopped extends Schema.TaggedError<ImportStopped>()("ImportStopped", { message: Schema.String, kind: Schema.Literals(["temporary", "later", "permanent"]) }) {}

/** The footage it was imported from isn't where it was: someone puts it back. */
export class FootageMissing extends Schema.TaggedError<FootageMissing>()("FootageMissing", { message: Schema.String }) {}
/** The footage can't be read, has no length, or is longer than an import takes. */
export class FootageUnusable extends Schema.TaggedError<FootageUnusable>()("FootageUnusable", { message: Schema.String }) {}

service.kinds({ ImportStopped: (error) => (error as ImportStopped).kind, FootageMissing: "later", FootageUnusable: "permanent" });

/** Saves a question and ends the import without failing it. */
function pause(dir: string, script: Script, decision: Decision): "paused" {
  script.status = "needs_choice";
  script.stage = "waiting";
  script.error = null;
  script.decision = decision;
  script.updatedAt = Date.now();
  store.write(dir, script);
  say(script, "Waiting for your choice.");
  return "paused";
}

/** A preview still to make, made beside the words. */
/** Makes the preview, saying how far it is (0–100). */
type Build = (onPercent: (percent: number) => void, signal?: AbortSignal) => Promise<void>;
type Fetched = "paused" | "one" | { joined: Build | null };

/**
 * The import's steps (round 3: in Effect). The footage, then its length and
 * sound, then its words heard while its preview is made: the preview is a
 * fiber of the import's scope, so a failure in the words (or a stop) ends
 * its FFmpeg too, where it used to run on to the end; the progress said
 * while it waits is a fiber too, gone with it.
 */
const pipeline = Effect.fn("writer.import.pipeline")(function* (app: App, dir: string, script: Script) {
  // The footage.
  let build: Build | null = null;
  let joined = false;
  if (script.sourceKind === "youtube" || script.sourceKind === "drive" || script.sourceKind === "compilation") {
    const fetched = yield* Effect.tryPromise({
      try: () => (script.sourceKind === "youtube" ? fetchYoutube(app, dir, script) : script.sourceKind === "drive" ? fetchDrive(dir, script) : fetchCompilation(app, dir, script)),
      catch: (error) => error as Error,
    });
    if (fetched === "paused") return "paused" as const;
    if (fetched !== "one") {
      build = fetched.joined;
      joined = true;
    }
  } else if (!isFile(script.originalPath)) return yield* new FootageMissing({ message: `The video is no longer at ${script.originalPath}. Put it back, then retry.` });

  // Its length and sound.
  script.stage = "processing";
  script.progress = Math.max(script.progress, 20);
  say(script, "Reading the footage.");
  const found: media.Streams =
    build !== null
      ? // A joined preview still to make: as long as its recordings, with picture and sound.
        { durationMs: (script.parts ?? []).reduce((sum, part) => sum + part.durationMs, 0), video: true, audio: true }
      : yield* Effect.tryPromise({ try: () => media.streams(script.originalPath), catch: () => new FootageUnusable({ message: "This file can't be read as video or audio." }) });
  if (found.durationMs === 0) return yield* new FootageUnusable({ message: "This file has no length to play." });
  const duration = joined ? found.durationMs : yield* Effect.tryPromise({ try: () => media.playableMs(script.originalPath, found.durationMs), catch: (error) => error as Error });
  if (duration + 2_000 < found.durationMs) note(script, `The file is cut short: it claims ${clock(found.durationMs)} but holds ${clock(duration)}. Edit imported what it holds.`);
  script.durationMs = duration;
  store.write(dir, script);
  if (!found.audio && !script.noSpeech) {
    return pause(dir, script, { kind: "no_speech", summary: "This video has no sound, so there is nothing to transcribe. Open it without a transcript to cut it by time, or cancel.", reason: "no_audio" });
  }
  // The preview, made beside the words: transcription reads the recordings themselves. Sound with no picture plays over black.
  if (!found.video && !joined) {
    build = yield* Effect.tryPromise({ try: () => audioPreview(dir, script, found), catch: (error) => error as Error });
    joined = true;
  }
  if (!joined) build = yield* Effect.tryPromise({ try: () => singlePreview(dir, script), catch: (error) => error as Error });
  // How far the preview is, said while the import waits on it (the user, Oct 30: it sat at 60% through a long join).
  let previewPercent = 0;
  const making = build;
  const preview = yield* (making === null
    ? Effect.void
    : Effect.tryPromise({ try: (signal) => making((percent) => (previewPercent = percent), signal), catch: (error) => error as Error })
  ).pipe(Effect.forkScoped);
  const waitOn = (words: string) =>
    Effect.gen(function* () {
      // From where the import is toward 59 (transcription starts at 60); past that already, it holds.
      const from = script.progress;
      const to = Math.max(from, 59);
      const tell = Effect.sync(() => say(script, `${words}: ${previewPercent}%.`, script.stage, from + Math.floor(((to - from) * previewPercent) / 100)));
      yield* tell;
      yield* Fiber.join(preview).pipe(Effect.raceFirst(Effect.forever(Effect.sleep(2000).pipe(Effect.andThen(tell))).pipe(Effect.andThen(Effect.never))));
    });
  // Its signal ends with the import: a stopped one (deleted, or Edit updating) asks the transcriber for nothing more.
  const said = yield* Effect.tryPromise({ try: (signal) => words(app, dir, script, (text) => runPromise(waitOn(text)), signal), catch: (error) => error as Error });
  if (said === "paused") return "paused" as const;
  // Ready once its preview is: the words were heard beside it.
  if (preview.pollUnsafe() === undefined) {
    script.stage = "processing";
    yield* waitOn("Finishing the preview");
  }
  yield* Fiber.join(preview);
  // A joined preview made beside the words gives the overview after them.
  if (script.overview.length === 0) {
    const peaks = yield* Effect.tryPromise(() => media.peaks(script.originalPath)).pipe(Effect.orElseSucceed(() => new Float32Array()));
    if (peaks.length > 0) script.overview = media.overview(peaks, 800);
  }
  script.status = "ready";
  script.stage = "ready";
  script.progress = 100;
  script.error = null;
  delete script.decision;
  script.updatedAt = Date.now();
  store.write(dir, script);
  say(script, "Ready.");
  return "done" as const;
});

/** The case's PDFs, the words and who says them, while `preview` is made. */
async function words(app: App, dir: string, script: Script, waitOn: (words: string) => Promise<void>, signal?: AbortSignal): Promise<"done" | "paused"> {
  // A Drive case folder's PDFs (reports, court papers), read for the case's facts before the footage is heard: their names are what the transcriber listens for.
  if (script.sourceKind === "drive") {
    const link = drive.parse(script.sourceUrl);
    if (link.kind === "folder") {
      const fresh = !casefiles.load(dir)?.complete;
      const began = Date.now();
      const documents = await casefiles.run(
        dir,
        async () => drive.pdfs(await drive.hooks.accessToken(), link.id),
        async (pdf, dest) => drive.download(await drive.hooks.accessToken(), { ...pdf, audio: false }, dest),
        (done, count) => say(script, `Reading the case's PDFs: ${done} of ${count}.`, "researching", 58),
      );
      diag.info("writer", `${jobs.named(script.id, script.title)}: case PDFs read in ${Math.round((Date.now() - began) / 1000)} s: ${documents.read.length} read, ${documents.skipped.length} passed over`);
      if (fresh && documents.skipped.length > 0) {
        const more = documents.skipped.length - 3;
        note(script, `${documents.skipped.length} of the folder's PDFs ${documents.skipped.length === 1 ? "was" : "were"} passed over: ${documents.skipped.slice(0, 3).join("; ")}${more > 0 ? `; and ${more} more.` : ""}`);
      }
    }
  }
  if (script.noSpeech) {
    script.words = [];
    if (script.clips.length === 0) script.clips = [{ id: crypto.randomUUID(), startMs: 0, endMs: script.durationMs }];
    return "done";
  }
  // A recording heard only from the preview (none of its own here) waits for it.
  if (transcription.recordings(dir, script).some((recording) => !isFile(recording.file))) {
    await waitOn("Making the preview");
  }
  script.stage = "transcribing";
  script.progress = 60;
  say(script, "Transcribing.");
  store.write(dir, script);
  const began = Date.now();
  diag.info("writer", `${jobs.named(script.id, script.title)}: transcribing ${clock(script.durationMs)} of footage`);
  try {
    await transcription.transcribe(
      app,
      script,
      dir,
      (done, count) => say(script, `Transcribing: ${Math.floor((done * 100) / Math.max(count, 1))}%.`, "transcribing", 60 + Math.floor((done * 30) / Math.max(count, 1))),
      signal,
      // Apple's model coming down on a Mac's first import, named rather than waited through.
      (text) => say(script, text, "transcribing"),
    );
    diag.info("writer", `${jobs.named(script.id, script.title)}: transcribed in ${Math.round((Date.now() - began) / 1000)} s: ${script.words.length} words`);
  } catch (error) {
    if (diag.messageOf(error) === transcription.NO_WORDS) return pause(dir, script, { kind: "no_speech", summary: "Speech to text heard no words in this footage. Open it without a transcript to cut it by time, or cancel.", reason: "no_words" });
    throw error;
  }
  signal?.throwIfAborted();
  // The transcript is kept before the optional visual check, so a stopped import has its words on disk too.
  store.write(dir, script);
  // Who says each line, read from the conversation by Opus (caption_turns.ts), for every import: the voices
  // transcription heard and YouTube's caption turns alike. Not watched: Gemini watching every minute of the
  // footage cost about $0.70 an hour of it, $17 on Oct 30 for scripts that use well under an hour each (the
  // user: "we can still replace this with just opus"). A failure is a note: the voices stay as heard.
  await readTurns(script, dir, (detail, percent) => say(script, detail, "transcribing", percent), signal, true);
  signal?.throwIfAborted();
  // Words that spilled across a change of speaker go back to who said them.
  say(script, "Putting each word with its speaker.");
  await fixSpills(script, dir).catch((error: unknown) => diag.warn("writer", `${script.title}: spilled words weren't fixed: ${diag.messageOf(error)}`));
  return "done";
}

/** The case's notes for the turns pass: the research's articles, briefly. */
const notesOf = (dir: string): string => (research.load(dir)?.articles ?? []).map((one) => `${one.title}: ${[...one.summary].slice(0, 1_500).join("")}`).join("\n\n");

/**
 * Who says each line of words from YouTube's captions (caption_turns.ts). A
 * failure is a note: the turns stay unnamed, and Retry unfinished speaker
 * checks reads them again, paying only for what wasn't answered.
 */
export async function readTurns(script: Script, dir: string, onStep: ((detail: string, percent: number) => void) | null, signal?: AbortSignal, passOver = false): Promise<boolean> {
  // An import's own pass is an extra it can finish without: one that would wait for the Claude plan's reset is passed
  // over at once and said, never held for hours on "Reading who says each line" (Nov 20). Retry unfinished speaker
  // checks waits for the plan as Claude's other work does.
  const plan = passOver ? claude.passingOverLimit(signal) : null;
  const planNote = (until: number) => `Who says each line waits for your Claude plan (back at ${planLimit.when(until)}): the turns stay unnamed for now. Retry unfinished speaker checks reads them once it's back.`;
  if (plan?.held() != null) {
    plan.end();
    note(script, planNote(plan.held()!));
    diag.info("writer", `${jobs.named(script.id, script.title)}: who says each line passed over: the Claude plan is used up until ${new Date(plan.held()!).toLocaleString()}`);
    return false;
  }
  onStep?.("Reading who says each line.", 90);
  const names = await caseNames(dir, script).catch(() => []);
  // Caption turns replace visual speaker checks, including warnings left by an earlier audio import.
  watch.clearNotes(script);
  script.notes = (script.notes ?? []).filter((one) => !one.startsWith("Who says each line"));
  const before = structuredClone(script);
  const began = Date.now();
  try {
    const read = () => caption_turns.run(script, dir, names, notesOf(dir), (done, count) => onStep?.(`Reading who says each line: ${done} of ${count} stretches.`, 90 + Math.floor((done * 8) / Math.max(count, 1))), plan?.signal ?? signal);
    const report = plan === null ? await read() : await plan.run(read);
    const held = plan?.held() ?? null;
    if (held !== null) {
      note(script, planNote(held));
      diag.info("writer", `${jobs.named(script.id, script.title)}: who says each line passed over part-way: the Claude plan is used up until ${new Date(held).toLocaleString()}`);
      return false;
    }
    diag.info("writer", `${jobs.named(script.id, script.title)}: who says each line read in ${Math.round((Date.now() - began) / 1000)} s: ${report.lines} lines, ${report.windows} stretches (${report.cached} kept, ${report.failed} unfinished), ${report.people} people`);
    if (report.failed > 0) note(script, `Who says each line couldn't be read for ${report.failed} of ${report.windows} stretches; their lines keep the speaker before them. Retry unfinished speaker checks to read them again.`);
    return true;
  } catch (error) {
    if (signal?.aborted) throw error;
    Object.assign(script, before);
    const held = plan?.held() ?? null;
    if (held !== null) {
      note(script, planNote(held));
      diag.info("writer", `${jobs.named(script.id, script.title)}: who says each line passed over: the Claude plan is used up until ${new Date(held).toLocaleString()}`);
      return false;
    }
    diag.warn("writer", `${jobs.named(script.id, script.title)}: who says each line couldn't be read: ${diag.messageOf(error)}`);
    note(script, `Who says each line couldn't be read (${diag.messageOf(error)}): the transcript is YouTube's captions, its turns unnamed. Retry unfinished speaker checks to read them again.`);
    return false;
  } finally {
    plan?.end();
  }
}

/**
 * Where a preview is written until it's whole, so nothing reads half of it:
 * a name of its own for each build, so a build that stops (and removes its
 * file) never removes another's. With one name, a stopped import's build
 * deleted its retry's file as the retry wrote it ("Error writing trailer: No
 * such file or directory", Linux, Nov 7).
 */
const making = (proxy: string): string => join(proxy.slice(0, proxy.lastIndexOf("/")), `.proxy-making-${crypto.randomUUID().slice(0, 8)}.mp4`);

async function previewFits(proxy: string, durationMs: number): Promise<boolean> {
  if (!isFile(proxy)) return false;
  return media.streams(proxy).then((found) => found.video && Math.abs(found.durationMs - durationMs) <= 1_500, () => false);
}

/** Keeps a preview that matches the footage; otherwise what encodes it again (VideoToolbox first). */
async function singlePreview(dir: string, script: Script): Promise<Build | null> {
  const proxy = store.proxyPath(dir);
  if (await previewFits(proxy, script.durationMs)) return null;
  const [source, duration, label] = [script.originalPath, script.durationMs, jobs.named(script.id, script.title)];
  return async (onPercent, signal) => {
    fs.rmSync(proxy, { force: true });
    const partial = making(proxy);
    const began = Date.now();
    try {
      await media.encodeProxy(source, partial, duration, onPercent, signal);
      fs.renameSync(partial, proxy);
      diag.info("writer", `${label}: 480p preview made: ${clock(duration)} of footage in ${Math.round((Date.now() - began) / 1000)} s`);
    } catch (error) {
      fs.rmSync(partial, { force: true });
      diag.error("writer", `${label}: the preview couldn't be made: ${diag.messageOf(error)}`);
      throw error;
    }
  };
}

/** An audio file's preview: its sound over black. */
async function audioPreview(dir: string, script: Script, found: media.Streams): Promise<Build | null> {
  const proxy = store.proxyPath(dir);
  if (await previewFits(proxy, script.durationMs)) return null;
  const [source, streams] = [script.originalPath, { ...found, durationMs: script.durationMs }];
  return async (onPercent, signal) => {
    const partial = making(proxy);
    try {
      await media.join([{ path: source, streams }], partial, onPercent, signal);
      fs.renameSync(partial, proxy);
    } catch (error) {
      fs.rmSync(partial, { force: true });
      throw error;
    }
  };
}

/**
 * YouTube: streamed to Edit's originals in the cloud and only its 480p
 * preview made here (streamed.ts), a case of one recording; else (streaming
 * off, or a download kept from before) once into Edit's media folder, the
 * script's folder holding it as `original.mp4`.
 */
async function fetchYoutube(app: App, dir: string, script: Script): Promise<Fetched> {
  const dest = join(dir, "original.mp4");
  if (await media.readable(dest)) {
    script.originalPath = dest;
    return "one";
  }
  script.stage = "downloading";
  if (script.title === "YouTube video") {
    say(script, "Looking up the video.");
    script.title = await youtube.title(app, script.sourceUrl);
    store.write(dir, script);
  }
  if (streamed.on()) {
    const proxy = store.proxyPath(dir);
    const one = script.parts?.length === 1 ? script.parts[0]! : null;
    if (one !== null && (await previewFits(proxy, one.durationMs))) {
      script.originalPath = proxy;
      return { joined: null };
    }
    const began = Date.now();
    const stop = sayWhileParked(script, script.sourceUrl);
    // What it's doing from the first moment, and the download's share as it comes (Nov 22: "5% Starting." for the whole
    // of it, then a count of MB at a fixed 10%).
    say(script, "Downloading from YouTube.", "downloading", 5);
    const inCloud = await streamed
      .fromYoutube(app, dir, script.sourceUrl, (bytes, total) => {
        const share = total !== null && total !== undefined && total > 0 ? Math.min(bytes / total, 1) : null;
        say(script, share === null ? `Downloading from YouTube: ${Math.round(bytes / 1e6)} MB.` : `Downloading from YouTube: ${Math.floor(share * 100)}%.`, "downloading", share === null ? 10 : 5 + Math.floor(share * 10));
      })
      .finally(stop);
    diag.info("writer", `${jobs.named(script.id, script.title)}: YouTube video downloaded in ${Math.round((Date.now() - began) / 1000)} s`);
    say(script, "Making the preview.", "downloading", 15);
    try {
      await encodePiece(dir, inCloud.here ?? inCloud.url, jobs.named(script.id, script.title), inCloud.url);
      return { joined: await joinPreview(dir, script, [{ title: script.title, path: inCloud.url, url: script.sourceUrl }], "video") };
    } finally {
      streamed.done(dir, inCloud);
    }
  }
  const began = Date.now();
  const shared = await youtube.fetch(app, script.sourceUrl, (percent) => say(script, `Downloading from YouTube: ${Math.floor(percent)}%.`, "downloading", 5 + Math.floor((percent * 14) / 100)));
  script.originalPath = youtube.place(shared, dest);
  diag.info("writer", `${jobs.named(script.id, script.title)}: YouTube video downloaded in ${Math.round((Date.now() - began) / 1000)} s`);
  store.write(dir, script);
  return "one";
}

/** One video, from YouTube or a Drive file or folder link, to `dest`: a compilation's, or a reused case's brought in later. One already downloaded is kept. */
export async function fetchVideo(app: App, url: string, dest: string, onPercent: (percent: number, said: string | null) => void = () => {}, signal?: AbortSignal, onLeftOut: (names: string[]) => void = () => {}): Promise<void> {
  if (await media.readable(dest)) return;
  if (!url.includes("drive.google.com")) {
    // A compilation's videos are joined from the script's folder: linked there, or copied across disks.
    const shared = await youtube.fetch(app, url, (percent) => onPercent(percent, null));
    if (youtube.place(shared, dest) !== dest) fs.copyFileSync(shared, dest);
    return;
  }
  const token = await drive.hooks.accessToken();
  const link = drive.parse(url);
  const folder = dest.replace(/\.[^./]+$/, ".recordings");
  const manifest = join(folder, "manifest.json");
  const recordings: drive.Recording[] = link.kind === "folder" && isFile(manifest) ? (JSON.parse(fs.readFileSync(manifest, "utf8")) as drive.Recording[]) : (await drive.recordings(token, link))[1];
  if (recordings.length === 0) throw new failure.NeedsPerson("That Drive link has no recordings.");
  if (link.kind === "file") {
    const size = Math.max(recordings[0]!.size, 1);
    return drive.download(token, recordings[0]!, dest, (bytes) => onPercent(Math.floor((Math.min(bytes, size) * 100) / size), null), signal);
  }
  // One folder is one case: its name-ordered recordings share one case clock. Every original and its manifest stay for retries.
  fs.mkdirSync(folder, { recursive: true });
  fs.writeFileSync(manifest, JSON.stringify(recordings, null, 2));
  const paths: string[] = [];
  for (const [index, recording] of recordings.entries()) {
    const path = parts.driveFile(folder, index, recording);
    if (!(await downloaded(path, recording))) {
      await drive.download(token, recording, path, (bytes) => onPercent(Math.floor(((index * 100 + Math.floor((Math.min(bytes, Math.max(recording.size, 1)) * 100) / Math.max(recording.size, 1))) * 70) / (recordings.length * 100)), null), signal);
    }
    paths.push(path);
  }
  // A recording that came down whole (`downloaded`: Drive's own size and MD5) but can't be read is damaged at its
  // source, the same on every try: the case is joined without it, not lost whole for one file (JJ's "745) Killer Mom",
  // Nov 22: its ninth recording "Invalid data", the whole case tried every 30 minutes for three days).
  const read = await Promise.all(paths.map(async (path) => ({ path, streams: await media.streams(path).catch((error: unknown) => error as Error) })));
  const joinParts = read.flatMap((one) => (one.streams instanceof Error || !(one.streams.video || one.streams.audio) ? [] : [{ path: one.path, streams: one.streams }]));
  const unreadable = read.flatMap((one, index) => (joinParts.some((part) => part.path === one.path) ? [] : [{ name: recordings[index]!.name, error: one.streams instanceof Error ? one.streams : new Error("no picture or sound") }]));
  // A read that ran out of time says nothing of the file: the case waits for its next try, whole.
  const slow = unreadable.find((one) => one.error instanceof failure.StepTimedOut || /took too long|timed out|took more than/i.test(one.error.message));
  if (slow !== undefined || joinParts.length === 0) throw (slow ?? unreadable[0]!).error;
  if (unreadable.length > 0) onLeftOut(unreadable.map((one) => one.name));
  const partial = dest.replace(/\.[^./]+$/, ".joining.mp4");
  try {
    await media.joinOriginal(joinParts, partial, (percent) => onPercent(70 + Math.floor((percent * 3) / 10), "Joining the case's recordings."), signal);
  } catch (error) {
    fs.rmSync(partial, { force: true });
    throw error;
  }
  fs.renameSync(partial, dest);
}

/** Whether `path` is already the whole recording, exactly as Drive holds it (drive.intact: its size and MD5, proven once); a damaged copy of the right size is fetched again. */
async function downloaded(path: string, recording: drive.Recording): Promise<boolean> {
  if (!isFile(path)) return false;
  try {
    return await drive.intact(await drive.hooks.accessToken(), recording, path);
  } catch {
    const size = fs.statSync(path).size;
    return recording.size > 0 ? size === recording.size : size > 0;
  }
}

/**
 * Stops before a download this Mac has no room for: projects not in work make room first (oldest first, whole), and
 * only then is it refused, in one line with the numbers (storage.ts `admit`).
 */
function checkSpace(dir: string, needed: number): void {
  const short = room.admit(dir, needed, "This import", "retry");
  // A wait of its own (failure.ts `room`): the import goes on by itself once there's room, never stopped for a Retry.
  if (short !== null) throw new failure.NoRoom(needed, short);
}

/** The bytes of every file under `path` (none: 0). */
function bytesIn(path: string): number {
  let total = 0;
  try {
    for (const entry of fs.readdirSync(path, { withFileTypes: true, recursive: true })) if (entry.isFile()) total += fs.statSync(join(entry.parentPath, entry.name)).size;
  } catch {
    // Not there.
  }
  return total;
}

/** A 480p preview's bytes a millisecond of footage (~450 MB an hour; Nov 18's 26-hour case made 0.93 Mbit/s). */
const PREVIEW_BYTES_PER_MS = 125;
/** A stretch's bytes a millisecond while its piece is made: its picture and its sound kept as samples until joined (~1.1 GB an hour). */
const STRETCH_BYTES_PER_MS = 310;

/**
 * What a case's preview takes here at most while it's made, by its recordings'
 * lengths (a fifth of the size where Drive gives none): its pieces and the
 * preview they're copied into, both on the disk until it's whole, or before
 * that its pieces and the stretches of the longest recordings being made
 * (`DOWNLOADS` at once), whichever is more. A fifth of the footage's size
 * counted only the preview: a long case of small files, or a long recording,
 * needs several times that. Nov 18's 26-hour case (one recording of 12 hours,
 * seven of 2) peaked at 25.4 GB besides its recordings; this says 29.6.
 */
export function previewRoom(recordings: { size: number; claimedMs?: number | null }[]): number {
  const pieces = recordings.reduce((sum, one) => sum + (one.claimedMs ? one.claimedMs * PREVIEW_BYTES_PER_MS : one.size / 5), 0);
  const longest = recordings
    .map((one) => one.claimedMs ?? 0)
    .filter((ms) => ms > media.STRETCHED_OVER_MS)
    .sort((a, b) => b - a)
    .slice(0, DOWNLOADS);
  return pieces + Math.max(pieces, longest.reduce((sum, ms) => sum + ms * STRETCH_BYTES_PER_MS, 0));
}

/** Runs `work` on each item, `lanes` at a time. */
/** `work` over `items`, `count` at a time; one failing stops the rest (round 3: Effect.forEach, not hand-made workers). */
function lanes<T>(items: T[], count: number, work: (item: T, index: number) => Promise<void>): Promise<void> {
  return runPromise(Effect.forEach(items, (item, index) => Effect.tryPromise({ try: () => work(item, index), catch: (error) => error as Error }), { concurrency: Math.max(1, count), discard: true }));
}

async function fetchDrive(dir: string, script: Script): Promise<Fetched> {
  const folder = join(dir, "drive");
  fs.mkdirSync(folder, { recursive: true });
  script.stage = "downloading";
  let manifest = parts.readManifest(dir);
  if (manifest === null) {
    say(script, "Signing in to Google Drive.");
    const [title, recordings] = await drive.recordings(await drive.hooks.accessToken(), drive.parse(script.sourceUrl));
    if (script.title === "Google Drive footage") script.title = title;
    manifest = { recordings, skipped: [] };
    parts.writeManifest(dir, manifest);
    store.write(dir, script);
  }
  // A joined case whose preview is already made needs nothing more.
  const proxy = store.proxyPath(dir);
  if ((script.parts ?? []).length > 1 && (await previewFits(proxy, (script.parts ?? []).reduce((sum, part) => sum + part.durationMs, 0)))) {
    script.originalPath = proxy;
    return { joined: null };
  }
  // Every recording, those still missing too: each run tries them again.
  const wanted = parts.wanted(manifest, true);
  if (wanted.length === 0) throw new failure.NeedsPerson("No recordings are left to import from this folder.");
  // Streamed, only the preview takes room here; downloaded, the recordings too.
  const stream = streamed.on();
  const needed = wanted.reduce((sum, [index, recording]) => {
    const path = parts.driveFile(folder, index, recording);
    return sum + Math.max(recording.size - (isFile(path) ? fs.statSync(path).size : 0), 0);
  }, 0);
  // What a run cut short already made of the preview (pieces, stretches) is counted as there.
  // Streamed, an AVI still comes down to be read here, one a lane at a time (`streamed.readHere`).
  const readHere = wanted.map(([, recording]) => (media.isAvi(recording.name) ? recording.size : 0)).sort((a, b) => b - a).slice(0, DOWNLOADS).reduce((sum, size) => sum + size, 0);
  const previewNeeds = Math.max(previewRoom(wanted.map(([, recording]) => recording)) - bytesIn(join(dir, "pieces")), 0) + 1_000_000_000;
  checkSpace(dir, (stream ? readHere : needed) + previewNeeds);
  // Streamed, each recording comes down here first when it fits beside the copies kept already, with what Edit keeps
  // free still free (streamed.ts): its piece is made from that copy and it goes up behind the import. One that doesn't
  // fit goes to the cloud first and is read back from there, as before. The preview's room is claimed meanwhile, so the
  // copies never take it.
  const reserved = stream ? room.claim(previewNeeds) : null;
  let cameHere = 0;
  // Each recording's original in the cloud, by its place among the wanted (streamed).
  const inCloud: (string | null)[] = wanted.map(() => null);
  // Three recordings come down at once; the progress shown is their sum.
  const totalBytes = Math.max(wanted.reduce((sum, [, recording]) => sum + recording.size, 0), 1);
  const pulled = wanted.map(() => 0);
  let finished = 0;
  const report = () => {
    const bytes = pulled.reduce((sum, value) => sum + value, 0);
    const share = `${Math.min(100, Math.floor((bytes * 100) / Math.max(totalBytes, 1)))}%`;
    say(script, wanted.length === 1 ? `Downloading from Google Drive: ${share}.` : `Downloading recordings from Google Drive: ${share} (${finished} of ${wanted.length} done).`, "downloading", 5 + Math.min(Math.floor((bytes * 33) / totalBytes), 33));
  };
  const failed: [number, { id: string; title: string; error: string }][] = [];
  // What each recording's fetch read of it (its length, picture and sound), handed to the join so it isn't read again.
  const readOf = new Map<string, media.Streams>();
  await lanes(wanted, DOWNLOADS, async ([index, recording], step) => {
    const began = Date.now();
    // Its piece made already (a run a restart cut off), its copy here is read again if it's kept: nothing comes down.
    const made = pieceMade(dir, recording);
    const here = stream && (made || room.roomFor(dir, recording.size));
    // Claimed while it comes down, so the lanes beside it don't count the same room.
    const coming = here && !made ? room.claim(recording.size) : null;
    if (here) cameHere++;
    const got = await fetchRecording(dir, script, folder, index, recording, stream, wanted.length > 1, (bytes) => {
      pulled[step] = Math.min(bytes, recording.size);
      report();
    }, here).finally(() => coming?.release());
    inCloud[step] = got.inCloud;
    if (got.streams !== null) readOf.set(recording.id, got.streams);
    pulled[step] = recording.size;
    finished++;
    if (got.problem === null) diag.info("writer", `${jobs.named(script.id, script.title)}: Drive recording ${finished} of ${wanted.length} ready: ${recording.name} in ${Math.round((Date.now() - began) / 1000)} s`);
    else {
      diag.error("writer", `${jobs.named(script.id, script.title)}: Drive recording ${recording.name} didn't come through: ${got.problem}`);
      failed.push([step, { id: recording.id, title: recording.name, error: got.problem }]);
    }
    report();
  }).finally(() => reserved?.release());
  if (stream) diag.info("writer", `${jobs.named(script.id, script.title)}: ${cameHere} of ${wanted.length} recordings came down here first, their originals going up behind the import${cameHere < wanted.length ? `; ${wanted.length - cameHere} went to the cloud first, with no room to keep them here` : ""}`);
  // What didn't come in is left out of the case for now and tried again by itself (missing.ts); the import carries on with the rest.
  if (failed.length === wanted.length) throw new Error(`None of the recordings came through. ${failed[0]![1].title}: ${failed[0]![1].error}`);
  const gone = new Set(failed.map(([step]) => step));
  stillMissing(dir, script, failed.sort((a, b) => a[0] - b[0]).map(([, item]) => item));
  const came = wanted.flatMap((one, step): [[number, drive.Recording], string | null][] => (gone.has(step) ? [] : [[one, inCloud[step] ?? null]]));
  const [[[firstIndex, first], firstInCloud]] = came as [[[number, drive.Recording], string | null]];
  if (came.length === 1 && !first.audio && firstInCloud === null) {
    script.originalPath = parts.driveFile(folder, firstIndex, first);
    script.parts = [];
    store.write(dir, script);
    return "one";
  }
  // Joined, each recording at the length it actually holds. The recordings stay: each is heard from its own file, and they're the full-quality footage Edit cuts from.
  const items: JoinItem[] = came.map(([[index, recording], cloudUrl]) => ({ title: drive.stem(recording.name), path: cloudUrl ?? parts.driveFile(folder, index, recording), url: drive.fileLink(recording.id), id: recording.id, streams: readOf.get(recording.id) ?? null }));
  return { joined: await joinPreview(dir, script, items, "recordings") };
}

/**
 * One Drive recording of a case brought here or to the cloud, read, and its
 * piece of the preview made (`many`: the case has other recordings, so it
 * needs one): what went wrong, if it didn't come in, and its cloud address
 * when it went there. The import's lanes run it for each recording, and
 * missing.ts for one that didn't come in.
 */
export async function fetchRecording(dir: string, script: Script, folder: string, index: number, recording: drive.Recording, stream: boolean, many: boolean, onBytes: (bytes: number) => void = () => {}, here = false): Promise<{ problem: string | null; inCloud: string | null; streams: media.Streams | null }> {
  const dest = parts.driveFile(folder, index, recording);
  let problem: string | null = null;
  let inCloud: string | null = null;
  let streams: media.Streams | null = null;
  // Ends with the import (its script deleted, Edit updating): the download stops with it rather than running on (Nov 21 audit).
  const signal = importSignal(dir);
  signal?.throwIfAborted();
  if (stream && !(await downloaded(dest, recording))) {
    try {
      // `here`: room to keep it on this Mac until it's up, so it comes down first and its piece is made from that copy (streamed.ts).
      const put = await streamed.drive(dir, recording, onBytes, here, signal);
      const label = `${jobs.named(script.id, script.title)} · ${recording.name}`;
      let source = put.here ?? put.url;
      let found: media.Streams | null;
      let readHere = false;
      if (put.here !== null) {
        found = await media.streams(source).catch((error: unknown) => {
          diag.warn("writer", `${label}: didn't read: ${diag.messageOf(error)}`);
          return null;
        });
      } else {
        // Looked at in the cloud; read here when that fails (never dropped for it), and an AVI's piece made here (`streamed.readHere`).
        found = await media.streams(put.url).catch((error: unknown) => {
          diag.warn("writer", `${label}: didn't read from the cloud (${diag.messageOf(error)}), so it's read here`);
          return null;
        });
        if (found !== null && !fits(found)) diag.warn("writer", `${label}: no length, picture or sound read from the cloud, so it's read here`);
        // In the cloud already (an earlier run's, or another import's) and its piece still to make: brought here first when there's room, as a new one comes down.
        if (!fits(found) || ((here || media.isAvi(recording.name)) && !(await previewFits(piecePath(dir, put.url), found.durationMs)))) {
          readHere = true;
          source = await streamed.readHere(dir, put);
          found = await media.streams(source).catch((error: unknown) => {
            diag.warn("writer", `${label}: didn't read here either: ${diag.messageOf(error)}`);
            return null;
          });
        }
      }
      try {
        if (!fits(found)) problem = "Couldn't be read as video or audio, so it was dropped.";
        else {
          inCloud = put.url;
          streams = found;
          await encodePiece(dir, source, label, put.url);
        }
      } finally {
        if (readHere) fs.rmSync(source, { force: true });
        streamed.done(dir, put);
      }
    } catch (error) {
      problem = diag.scrub(diag.messageOf(error));
    }
  } else if (!(await downloaded(dest, recording))) {
    // One that comes down short is fetched again once, from where it stopped; short twice, it is dropped so a retry starts it clean.
    try {
      await drive.download(await drive.hooks.accessToken(), recording, dest, onBytes, signal);
    } catch (error) {
      problem = diag.messageOf(error);
      if (error instanceof drive.DownloadShort) {
        try {
          await drive.download(await drive.hooks.accessToken(), recording, dest, onBytes, signal);
          problem = null;
        } catch (again) {
          fs.rmSync(dest, { force: true });
          problem = diag.messageOf(again);
        }
      }
    }
  }
  // Stopped: not a recording that didn't come in (noted as missing, tried again), the import is over.
  signal?.throwIfAborted();
  if (problem === null && inCloud === null) {
    const found = await media.streams(dest).catch(() => null);
    if (!fits(found)) {
      fs.rmSync(dest, { force: true });
      problem = "Couldn't be read as video or audio, so it was dropped.";
    } else streams = found;
  }
  // Its piece of the preview, while the other recordings still come down; one recording alone is the footage itself.
  if (problem === null && inCloud === null && many) await encodePiece(dir, dest, `${jobs.named(script.id, script.title)} · ${recording.name}`);
  return { problem, inCloud, streams };
}

/**
 * After a fetch: the recordings that didn't come in (`failed`, by the
 * manifest's id or a compilation video's index) are noted on the script and
 * its list as missing, each keeping its tries so far, and tried again by
 * itself (missing.ts); every other one is in the case.
 */
function stillMissing(dir: string, script: Script, failed: { id: string; title: string; error: string }[]): void {
  const ids = failed.map((one) => one.id);
  if (script.sourceKind === "compilation") {
    const videos = parts.readVideos(dir);
    if (videos !== null) parts.writeVideos(dir, { ...videos, missing: ids });
  } else {
    const manifest = parts.readManifest(dir);
    if (manifest !== null) parts.writeManifest(dir, { ...manifest, missing: ids });
  }
  const before = new Map((script.missing ?? []).map((one) => [one.id, one]));
  const now = Date.now();
  const missing = failed.map((one) => {
    const known = before.get(one.id);
    const asked = !failure.waitsByItself(failure.kindOf(one.error)) ? { asked: true } : {};
    return known !== undefined ? { ...known, title: one.title, error: one.error, ...asked } : { ...one, tries: 0, nextAt: missingFootage.nextAt(1, one.error, now), ...asked };
  });
  if (missing.length > 0) script.missing = missing;
  else delete script.missing;
  store.write(dir, script);
  if (missing.length > 0) {
    missingFootage.schedule(script.id, Math.min(...missing.map((one) => one.nextAt)));
    diag.warn("writer", `${jobs.named(script.id, script.title)}: carrying on without ${missing.length} recording${missing.length === 1 ? "" : "s"} for now (${missing.map((one) => one.title).join(", ")}); each is tried again by itself`);
  }
}

/**
 * A recording that didn't come in (`id`: the manifest's, or a compilation
 * video's index), tried again on its own, its piece of the preview made:
 * throws why when it still doesn't come.
 */
export async function fetchMissing(app: App, dir: string, script: Script, id: string): Promise<void> {
  if (script.sourceKind === "compilation") {
    const videos = parts.readVideos(dir);
    const index = Number(id);
    const video = videos?.videos[index];
    if (video === undefined || !Number.isInteger(index)) throw new Error("It's no longer in this compilation's list.");
    await fetchCompilationVideo(app, dir, script, join(dir, "compilation"), index, video.url);
    return;
  }
  const manifest = parts.readManifest(dir);
  const index = manifest?.recordings.findIndex((recording) => recording.id === id) ?? -1;
  const recording = manifest?.recordings[index];
  if (recording === undefined) throw new Error("It's no longer in this folder's list.");
  const stream = streamed.on();
  const here = stream && room.roomFor(dir, recording.size + previewRoom([recording]) + 1_000_000_000);
  if (!here) checkSpace(dir, (stream ? (media.isAvi(recording.name) ? recording.size : 0) : recording.size) + previewRoom([recording]) + 1_000_000_000);
  const got = await fetchRecording(dir, script, join(dir, "drive"), index, recording, stream, true, () => {}, here);
  if (got.problem !== null) throw new Error(got.problem);
}

/** The case's recordings in play order, by the manifest's id or a compilation video's index. */
function caseOrder(dir: string, script: Script): string[] {
  if (script.sourceKind === "compilation") return parts.keptVideos(parts.readVideos(dir) ?? { videos: [], skipped: [] }).map(([index]) => String(index));
  const manifest = parts.readManifest(dir);
  return manifest === null ? [] : parts.wanted(manifest).map(([, recording]) => recording.id);
}

/** Where a recording's hearing is kept by its place among `order` (transcription.ts `recordings`): "whole" alone, else part-NN. */
const hearingKey = (order: string[], index: number): string => (order.length < 2 ? "whole" : `part-${String(index + 1).padStart(2, "0")}`);

/**
 * Each recording's kept hearing moved to the key its new place gives it, so
 * none is heard (or paid for) again and none is read as another's: a
 * recording joining between two moves every one after it along. A folder
 * left at a place nobody kept is another recording's old one, and goes.
 */
export function moveHearings(dir: string, before: string[], after: string[]): void {
  const root = join(dir, "transcript");
  if (!fs.existsSync(root)) return;
  const moved: [string, string][] = [];
  for (const [index, id] of before.entries()) {
    const at = after.indexOf(id);
    const from = join(root, hearingKey(before, index));
    if (at < 0 || !fs.existsSync(from)) continue;
    const held = join(root, `.moving-${moved.length}`);
    fs.rmSync(held, { recursive: true, force: true });
    fs.renameSync(from, held);
    moved.push([held, join(root, hearingKey(after, at))]);
  }
  for (const name of fs.readdirSync(root)) if (name === "whole" || /^part-\d+$/u.test(name)) fs.rmSync(join(root, name), { recursive: true, force: true });
  for (const [held, to] of moved) fs.renameSync(held, to);
}

/** Scripts whose late footage is being joined in now: their import says nothing when it ends (it's not a new import). */
const rejoining = new Set<string>();

/**
 * Recordings that came in after the import (`arrived`) joined into the case
 * in their place (missing.ts): out of the missing, the hearings moved to
 * their new places, and the import run again over what it kept, so only
 * the new recording is downloaded, its piece copied in with the others and
 * heard, and the voices read again. Only before anything is written: the
 * clips' times would move under a script.
 */
export function rejoin(app: App, data: string, id: string, arrived: string[]): Script {
  const dir = store.scriptDir(data, id);
  const done = busy(id);
  let script: Script;
  try {
    script = store.read(dir);
    if (script.clips.some((clip) => clip.kind === "cut-in" || (clip.narration ?? "") !== "")) throw new Error("This script is written already, so its footage isn't joined again.");
    const before = caseOrder(dir, script);
    if (script.sourceKind === "compilation") {
      const videos = parts.readVideos(dir);
      if (videos !== null) parts.writeVideos(dir, { ...videos, missing: (videos.missing ?? []).filter((one) => !arrived.includes(one)) });
    } else {
      const manifest = parts.readManifest(dir);
      if (manifest !== null) parts.writeManifest(dir, { ...manifest, missing: (manifest.missing ?? []).filter((one) => !arrived.includes(one)) });
    }
    const left = (script.missing ?? []).filter((one) => !arrived.includes(one.id));
    if (left.length > 0) script.missing = left;
    else delete script.missing;
    moveHearings(dir, before, caseOrder(dir, script));
    // Heard again from what's kept, on the case's new clock.
    for (const field of ["speakers", "suspects", "exact", "exactKeyterms", "captions", "rough", "corrections", "speakerCheck"] as const) delete script[field];
    Object.assign(script, { words: [], clips: [], parts: [], overview: [], status: "processing", stage: "downloading", progress: 5, error: null, updatedAt: Date.now() });
    store.write(dir, script);
  } catch (error) {
    done();
    throw error;
  }
  diag.info("writer", `${jobs.named(id, script.title)}: joining ${arrived.length} recording${arrived.length === 1 ? "" : "s"} that came in late into the case`);
  rejoining.add(id);
  carryOnAlone(app, data, dir, script, () => {
    rejoining.delete(id);
    done();
  });
  return script;
}

/** Footage with a length, and picture or sound. */
const fits = (found: media.Streams | null): found is media.Streams => found !== null && found.durationMs > 0 && (found.video || found.audio);

/** A recording's own 480p piece of the preview, encoded as soon as it lands, so the preview is copied together at the end. */
const piecePath = (dir: string, source: string): string =>
  join(dir, "pieces", isUrl(source) ? new URL(source).pathname.split("/").slice(-2).map(decodeURIComponent).join("-").replace(/[^\w. -]+/g, "_") : (source.split("/").pop() ?? "piece.mp4"));

/** Whether a Drive recording's piece of the preview is made (named by its original's key, `<file id>-<name>`, as `piecePath` names it). */
function pieceMade(dir: string, recording: drive.Recording): boolean {
  try {
    return fs.readdirSync(join(dir, "pieces")).some((name) => name.startsWith(`${recording.id}-`) && name.endsWith(".mp4") && !name.includes(".partial") && !name.includes(".stretches-"));
  } catch {
    return false;
  }
}

/**
 * Encodes one recording's piece as `joinPreview` would encode it in the whole; a piece that fails is only logged, and the preview is then encoded whole.
 * `named`: the footage it's the piece of, when it's read from elsewhere (a cloud original's copy here), so the join finds it.
 */
async function encodePiece(dir: string, source: string, label: string, named = source): Promise<void> {
  // Nothing more for a stopped import (`importSignal`).
  if (importSignal(dir)?.aborted === true) return;
  const found = await media.streams(source).catch(() => null);
  if (found === null) return;
  const held = await media.playableMs(source, found.durationMs);
  const piece = piecePath(dir, named);
  if (await previewFits(piece, held)) return;
  const began = Date.now();
  // A long recording's piece is made in stretches kept in a folder of its own (`media.joinStretched`), so
  // a restart redoes one stretch, not the piece (JJ's Mac, Nov 10: two updates each threw away 20-30 minutes
  // of a 1 h 43 min interview's piece). The folder is named by the length, so a recording replaced by another
  // isn't joined from the first one's stretches. A partial is named by its run, so no two runs write one file;
  // what a cut run left (its partial, another length's stretches) is removed.
  const stem = piece.slice(piece.lastIndexOf("/") + 1).replace(/\.[^./]+$/, "");
  const stretches = join(dir, "pieces", `${stem}.stretches-${held}`);
  const partial = join(dir, "pieces", `${stem}.${crypto.randomUUID().slice(0, 8)}.partial.mp4`);
  const leftover = (name: string) => name.startsWith(`${stem}.`) && /^(\.[0-9a-f]{8})?\.partial\.mp4$/.test(name.slice(stem.length));
  const signal = importSignal(dir);
  try {
    fs.mkdirSync(join(dir, "pieces"), { recursive: true });
    for (const name of fs.readdirSync(join(dir, "pieces"))) {
      if (leftover(name) || (name.startsWith(`${stem}.stretches-`) && join(dir, "pieces", name) !== stretches)) fs.rmSync(join(dir, "pieces", name), { recursive: true, force: true });
    }
    const part = { path: source, streams: { ...found, durationMs: held } };
    const made = found.video && held > media.STRETCHED_OVER_MS ? await media.joinStretched(part, partial, stretches, () => {}, signal) : { encoder: await media.join([part], partial, () => {}, signal), stretches: 1, kept: 0 };
    fs.renameSync(partial, piece);
    fs.rmSync(stretches, { recursive: true, force: true });
    const took = Math.max(1, Date.now() - began);
    const kept = made.kept > 0 ? `, ${made.kept} of its ${made.stretches} stretches kept from before` : "";
    // Which encoder and how fast: a piece at a few times real time is libx264, or a slow read from the cloud.
    diag.info("writer", `${label}: its preview piece (${clock(held)}) encoded in ${Math.round(took / 1000)} s on ${made.encoder}, ${(held / took).toFixed(1)}× real time${media.isRemote(source) ? ", read from the cloud" : ""}${kept}`);
  } catch (error) {
    fs.rmSync(partial, { force: true });
    if (signal?.aborted) diag.info("writer", `${label}: its preview piece stopped with the import; its whole stretches are kept for when it carries on`);
    else diag.warn("writer", `${label}: its preview piece couldn't be encoded, so the preview is encoded whole: ${diag.messageOf(error)}`);
  }
}

/**
 * Aborted once the import running in `dir` ends, so a stopped import (a
 * deleted script, Edit restarting for an update) starts no more of its
 * piece's FFmpegs: an interrupted import's fiber ends at once while its
 * piece's encode ran on, and the next stretch could start after the restart's
 * sweep of FFmpegs (serve.ts `stopChildren`), a second writer beside the new
 * run's. A stopped import's stays aborted: its downloads and pieces run in
 * lanes of their own, which the fiber's interruption doesn't reach, and each
 * next one used to find no import and run with no signal at all (Nov 29, the
 * Air: three compilations deleted mid-import went on downloading and encoding
 * for two hours beside the three made again in their place, FFmpeg killed by
 * hand starting the next stretch at once). None when no import holds `dir`
 * (missing.ts trying a video again by itself).
 */
function importSignal(dir: string): AbortSignal | undefined {
  return endsOf.get(dir.slice(dir.lastIndexOf("/") + 1))?.controller.signal;
}

/**
 * Records where each recording, or compilation video, sits in the case, at
 * the length it actually holds, and gives what joins them into one preview
 * (null: it's joined). Pieces encoded while the downloads ran are copied end
 * to end; without them all, the preview is encoded whole.
 */
/** One recording or video to join into the preview: its title, file (or cloud address), source link, its id in the case (for one left out), and what was read of it already. */
export interface JoinItem {
  title: string;
  path: string;
  url: string | null;
  id?: string;
  streams?: media.Streams | null;
}

export async function joinPreview(dir: string, script: Script, given: JoinItem[], what: string): Promise<Build | null> {
  const made: NonNullable<Script["parts"]> = [];
  const toJoin: media.JoinPart[] = [];
  const items: JoinItem[] = [];
  const unreadable: { id: string | undefined; title: string; error: string }[] = [];
  let startMs = 0;
  for (const item of given) {
    const { title, path: named, url } = item;
    // A cloud original still on its way up is read from its copy here (streamed.ts).
    const path = (isUrl(named) ? streamed.localOf(dir, named) : null) ?? named;
    // What fetching it read already is used, not read again (often over the network). One that can't be read now is
    // left out with why, and tried again by itself: one recording never stops the case (JJ's Mom Of 4 on nightly-90,
    // "its import stopped (Could not read BenjaminCunningham_…)", the reason hidden).
    let found: media.Streams;
    let held: number;
    try {
      found = fits(item.streams ?? null) ? item.streams! : await media.streams(path);
      if (!fits(found)) throw new Error("no length, picture or sound could be read from it");
      held = await media.playableMs(path, found.durationMs);
    } catch (error) {
      const why = diag.scrub(diag.messageOf(error));
      diag.warn("writer", `${jobs.named(script.id, script.title)}: ${title} couldn't be read for the preview: ${why}`);
      unreadable.push({ id: item.id, title, error: why });
      continue;
    }
    if (held < found.durationMs) note(script, `${title} is cut short: it claims ${clock(found.durationMs)} but holds ${clock(held)}. Edit joined what it holds.`);
    made.push({ title, startMs, durationMs: held, audio: !found.video, ...(held < found.durationMs ? { claimedMs: found.durationMs } : {}), ...(url !== null ? { url } : {}) });
    startMs += held;
    toJoin.push({ path, streams: { ...found, durationMs: held } });
    items.push(item);
  }
  if (unreadable.length > 0) {
    const first = unreadable[0]!;
    if (items.length === 0) throw new Error(given.length === 1 ? `${first.title} couldn't be read: ${first.error}` : `None of the ${what} could be read. ${first.title}: ${first.error}`);
    const lost = unreadable.find((one) => one.id === undefined);
    if (lost !== undefined) throw new Error(`${lost.title} couldn't be read: ${lost.error}`);
    // Left out for now with the others that didn't come in, each keeping its tries (missing.ts).
    stillMissing(dir, script, [...(script.missing ?? []).map((one) => ({ id: one.id, title: one.title, error: one.error })), ...unreadable.map((one) => ({ id: one.id!, title: one.title, error: one.error }))]);
  }
  const proxy = store.proxyPath(dir);
  script.parts = made;
  script.originalPath = proxy;
  store.write(dir, script);
  // A recording still missing keeps the pieces: when it comes, the preview is copied together again with its own (missing.ts).
  const keepPieces = (script.missing ?? []).length > 0;
  if (await previewFits(proxy, startMs)) {
    if (!keepPieces) fs.rmSync(join(dir, "pieces"), { recursive: true, force: true });
    return null;
  }
  const pieces = items.map((item) => piecePath(dir, item.path));
  const label = jobs.named(script.id, script.title);
  return async (onPercent, signal) => {
    const partial = making(proxy);
    const began = Date.now();
    try {
      let whole = await Promise.all(pieces.map((piece, index) => previewFits(piece, made[index]!.durationMs)));
      diag.info("writer", `${label}: joining ${items.length} ${what} into the preview (${clock(startMs)}), ${whole.filter(Boolean).length} of ${pieces.length} already encoded as pieces`);
      // Some pieces made and some not (one stopped, a lid closed under it): only those missing are encoded, each as
      // its own piece, never every recording again because one failed (Nov 20: a two-hour lid close at 40% made
      // "Finishing the preview" encode the whole case again, the cloud recordings over the network). One that still
      // won't make waits by itself and is tried again, the rest kept.
      if (pieces.length > 1 && whole.some(Boolean) && !whole.every(Boolean)) {
        for (const [index, fits] of whole.entries()) {
          if (fits) continue;
          signal?.throwIfAborted();
          await encodePiece(dir, toJoin[index]!.path, `${label} · ${made[index]!.title}`, items[index]!.path);
        }
        whole = await Promise.all(pieces.map((piece, index) => previewFits(piece, made[index]!.durationMs)));
        const still = whole.flatMap((fits, index) => (fits ? [] : [made[index]!.title]));
        if (still.length > 0) throw new Error(`The preview's piece of ${still[0]}${still.length > 1 ? ` and ${still.length - 1} more` : ""} couldn't be made yet; Edit tries again by itself`, { cause: new failure.StoodStill("Making the preview", 0) });
      }
      const copied =
        pieces.length > 1 && whole.every(Boolean)
          ? await media.append(pieces[0]!, pieces.slice(1), partial, onPercent, signal, false, label)
          : pieces.length === 1 && whole[0] === true
            ? (keepPieces ? fs.copyFileSync(pieces[0]!, partial) : fs.renameSync(pieces[0]!, partial), true)
            : (await media.join(toJoin, partial, onPercent, signal), false);
      fs.renameSync(partial, proxy);
      diag.info("writer", `${label}: ${items.length} ${what} joined into the preview (${clock(startMs)}) in ${Math.round((Date.now() - began) / 1000)} s${copied ? ", copied from the pieces encoded as they came down" : ""}`);
      if (!keepPieces) fs.rmSync(join(dir, "pieces"), { recursive: true, force: true });
    } catch (error) {
      fs.rmSync(partial, { force: true });
      diag.error("writer", `${label}: the preview couldn't be joined: ${diag.messageOf(error)}`);
      throw error;
    }
  };
}

/**
 * Stops before a compilation this Mac has no room for, as a Drive folder
 * case does (`checkSpace`): its Drive videos by Drive's sizes and lengths,
 * a Drive folder's recordings with the full-size master they're joined into
 * (about their own size again). A YouTube video's size isn't known until it
 * comes down. One already here counts nothing.
 */
async function compilationRoom(dir: string, folder: string, wanted: [number, { url: string }][]): Promise<void> {
  let needed = 0;
  const previews: { size: number; claimedMs: number | null }[] = [];
  for (const [index, video] of wanted) {
    const dest = join(folder, `${String(index).padStart(2, "0")}.mp4`);
    if (!video.url.includes("drive.google.com") || (await media.readable(dest))) continue;
    const link = drive.parse(video.url);
    // Not listed (no sign-in, Drive refusing): its own download says why, as before.
    const recordings = await drive.hooks
      .accessToken()
      .then((token) => drive.recordings(token, link))
      .then(([, found]) => found, (): drive.Recording[] => []);
    if (recordings.length === 0) continue;
    const size = recordings.reduce((sum, one) => sum + one.size, 0);
    const lengths = recordings.map((one) => one.claimedMs);
    previews.push({ size, claimedMs: lengths.every((ms) => ms != null) ? lengths.reduce<number>((sum, ms) => sum + ms!, 0) : null });
    // A file goes straight to the cloud when streaming is on; a folder always comes down, and is joined.
    if (link.kind === "folder") needed += Math.max(size - bytesIn(dest.replace(/\.[^./]+$/, ".recordings")), 0) + size;
    else if (!streamed.on()) needed += size;
  }
  if (previews.length > 0) checkSpace(dir, needed + Math.max(previewRoom(previews) - bytesIn(join(dir, "pieces")), 0) + 1_000_000_000);
}

/** A compilation: several videos, each its own case, from YouTube or Drive links, joined in the order given. One that fails is left out for now and tried again by itself, as a Drive folder's recording is. */
async function fetchCompilation(app: App, dir: string, script: Script): Promise<Fetched> {
  const folder = join(dir, "compilation");
  fs.mkdirSync(folder, { recursive: true });
  script.stage = "downloading";
  let videos = parts.readVideos(dir);
  if (videos === null) {
    say(script, "Looking up the videos.");
    const listed: parts.Videos["videos"] = [];
    for (const url of script.sourceUrl.split("\n").map((one) => one.trim()).filter((one) => one !== "")) {
      const title = url.includes("drive.google.com") ? await drive.recordings(await drive.hooks.accessToken(), drive.parse(url)).then(([name]) => name, () => "Drive video") : await youtube.title(app, url);
      listed.push({ url, title });
    }
    videos = { videos: listed, skipped: [] };
    parts.writeVideos(dir, videos);
  }
  // A reused case is never downloaded; its title is what its transition is written from.
  const reuses = script.reuses ?? [];
  const unread = (one: Reuse) => one.title === "" || (one.scriptText === undefined && (trello.isDoc(one.url) || one.earlier !== undefined));
  if (reuses.some(unread)) {
    for (const one of reuses.filter(unread)) {
      // An earlier script's Doc: its title, footage and narration, read once.
      if (trello.isDoc(one.url)) {
        const doc = await reuse.readDoc(one.url).catch((error: unknown) => {
          throw new Error(`The reused case's Doc couldn't be read: ${diag.messageOf(error)}`);
        });
        Object.assign(one, { title: doc.title === "" ? "Reused case" : doc.title, script: one.url, scriptTitle: doc.title === "" ? "Reused case" : doc.title, scriptText: doc.scriptText });
        if (doc.footage !== null) one.footage = doc.footage;
        if (doc.narration.trim() !== "") one.narration = doc.narration;
        continue;
      }
      one.title = one.url.includes("drive.google.com") ? await drive.recordings(await drive.hooks.accessToken(), drive.parse(one.url)).then(([name]) => name, () => "Reused case") : await youtube.title(app, one.url);
      // The card named the earlier compilation it was a case of: its own part of that script, read once.
      if (one.earlier !== undefined) {
        try {
          const found = await reuse.readEarlier(one.earlier, one.url);
          Object.assign(one, { scriptText: found.scriptText, script: found.doc, scriptTitle: found.title, narration: found.narration });
          diag.info("writer", `${jobs.named(script.id, script.title)}: reused case ${one.url}'s script read from “${found.title}” (${found.narration.length} characters)`);
        } catch (error) {
          diag.warn("writer", `${jobs.named(script.id, script.title)}: reused case ${one.url}'s earlier script (${one.earlier}) couldn't be read: ${diag.messageOf(error)}`);
        }
      }
    }
    store.write(dir, script);
  }
  const proxy = store.proxyPath(dir);
  if ((script.parts ?? []).length > 1 && (await previewFits(proxy, (script.parts ?? []).reduce((sum, part) => sum + part.durationMs, 0)))) {
    script.originalPath = proxy;
    return { joined: null };
  }
  // Every video, those still missing too: each run tries them again.
  const wanted = parts.keptVideos(videos, true);
  if (wanted.length === 0 || (!script.compilation && wanted.length < 2)) throw new failure.NeedsPerson(script.compilation ? "A compilation needs new footage." : "A case across videos needs at least two of them.");
  await compilationRoom(dir, folder, wanted);
  // Up to three come down together, each tied to its place in the order.
  const percents = wanted.map(() => 0);
  const results: (string | Error)[] = wanted.map(() => new Error("The download stopped."));
  const tell = (said: string | null) => {
    const done = percents.filter((value) => value === 100).length;
    say(script, `Downloading videos: ${done} of ${wanted.length} ready.${said === null ? "" : ` ${said}`}`, "downloading", 5 + Math.floor((percents.reduce((sum, value) => sum + value, 0) * 33) / (wanted.length * 100)));
  };
  await lanes(wanted, DOWNLOADS, async ([index, video], step) => {
    try {
      results[step] = await fetchCompilationVideo(app, dir, script, folder, index, video.url, (percent, said) => {
        percents[step] = Math.max(percents[step]!, percent);
        tell(said);
      });
    } catch (error) {
      results[step] = error instanceof Error ? error : new Error(String(error));
    }
  });
  const failed: { id: string; title: string; error: string }[] = [];
  const items: JoinItem[] = [];
  wanted.forEach(([index, video], step) => {
    const result = results[step]!;
    if (typeof result === "string") items.push({ title: video.title, path: result, url: video.url, id: String(index) });
    else {
      diag.error("writer", `${jobs.named(script.id, script.title)}: video ${index + 1} (${video.title || video.url}) didn't come through: ${result.message}`);
      failed.push({ id: String(index), title: video.title || video.url, error: result.message });
    }
  });
  // What didn't come in is left out for now and tried again by itself (missing.ts); the import carries on with the rest.
  if (items.length === 0) throw new Error(`None of the videos came through. ${failed[0]!.title}: ${failed[0]!.error}`);
  if (!script.compilation && items.length < 2) throw new Error(`A case across videos needs at least two of them. ${failed[0]!.title}: ${failed[0]!.error}`);
  stillMissing(dir, script, failed);
  // The videos stay: each is heard from its own file, and they're the full-quality footage Edit cuts from.
  return { joined: await joinPreview(dir, script, items, "videos") };
}

/**
 * One video of a compilation, `index` in its list, brought in with its piece
 * of the preview: where it is (a file here, or its cloud address), or an
 * error when it didn't come. The import's lanes run it for each video, and
 * missing.ts for one that didn't come in.
 */
export async function fetchCompilationVideo(app: App, dir: string, script: Script, folder: string, index: number, url: string, onPercent: (percent: number, said: string | null) => void = () => {}): Promise<string> {
  const dest = join(folder, `${String(index).padStart(2, "0")}.mp4`);
  // A YouTube video or one Drive file goes to the cloud without a copy here; a Drive folder (one case, joined into a master) comes down as before.
  const link = url.includes("drive.google.com") ? drive.parse(url) : null;
  // Ends with the import, as a folder case's recordings do (`fetchRecording`).
  const signal = importSignal(dir);
  signal?.throwIfAborted();
  if (streamed.on() && !(await media.readable(dest)) && (link === null || link.kind === "file")) {
    const stop = link === null ? sayWhileParked(script, url) : () => {};
    const fromDrive = async (): Promise<streamed.InCloud> => {
      const recording = (await drive.recordings(await drive.hooks.accessToken(), link!))[1][0]!;
      // Down here first when there's room to keep it until it's up (streamed.ts), as a folder case's recordings are.
      return streamed.drive(dir, recording, () => onPercent(0, null), room.roomFor(dir, recording.size + previewRoom([recording]) + 1_000_000_000), signal);
    };
    const put = await (link !== null ? fromDrive() : streamed.fromYoutube(app, dir, url, () => onPercent(0, null))).finally(stop);
    try {
      if (!(await media.readable(put.here ?? put.url))) throw new Error("Couldn't be read as video, so it was dropped.");
      onPercent(100, null);
      await encodePiece(dir, put.here ?? put.url, `${jobs.named(script.id, script.title)} · video ${index + 1}`, put.url);
    } finally {
      streamed.done(dir, put);
    }
    return put.url;
  }
  await fetchVideo(app, url, dest, onPercent, signal, (names) => {
    const video = parts.readVideos(dir)?.videos[index];
    const caseTitle = video?.title || `video ${index + 1}`;
    script.notes ??= [];
    for (const name of names) {
      const said = missingFootage.damagedNote(name, caseTitle);
      if (!script.notes.includes(said)) script.notes.push(said);
    }
    diag.warn("writer", `${jobs.named(script.id, script.title)} · ${caseTitle}: joined without ${names.join(", ")}, which came down whole but can't be played`);
  });
  if (!(await media.readable(dest))) throw new Error("Couldn't be read as video, so it was dropped.");
  // Its piece of the preview, while the other videos still come down.
  await encodePiece(dir, dest, `${jobs.named(script.id, script.title)} · video ${index + 1}`);
  return dest;
}

/**
 * Completes an existing project's transcription, including one with only some
 * words, as a job: each recording is kept, and only transcript fields are
 * applied to the script as it is now; cuts, narration and corrections stay.
 */
export async function complete(app: App, data: string, id: string, job: jobs.Job): Promise<jobs.Outcome> {
  const dir = store.scriptDir(data, id);
  const script = store.read(dir);
  if (script.status !== "ready" || script.commentary) throw new Error("Finish or retry the import before completing its transcription.");
  if (script.noSpeech) throw new Error("This project was opened without speech. It has no transcription to complete.");
  const revision = script.revision;
  const before = script.words.length;
  // Hearing needs the footage: back from the cloud if it was left there.
  await storage.bringBack(app, data, id, job);
  await transcription.transcribe(app, script, dir, (done, total) => job.stage(`Completing transcription: ${Math.floor((done * 100) / Math.max(total, 1))}%`), job.signal);
  jobs.checkStopped(job);
  // Who says each line, read again by Opus over the words now complete (as the import does).
  job.stage("Reading who says each line");
  await readTurns(script, dir, null, job.signal);
  jobs.checkStopped(job);
  const fresh = store.read(dir);
  if (fresh.revision !== revision) throw new Error("The project changed during transcription. The transcripts are saved; complete transcription again to apply them.");
  const kept = structuredClone(fresh);
  // Newly recovered speech needs exact timing before it's used in a cut, even where a region had been checked before.
  const known = new Set(fresh.words.map((word) => word.id));
  fresh.exact = (fresh.exact ?? []).filter(([from, to]) => !script.words.some((word) => !known.has(word.id) && word.startMs < to && word.endMs > from));
  Object.assign(fresh, { words: script.words, speakers: script.speakers ?? {}, captions: script.captions ?? false, notes: script.notes ?? [] });
  if (script.suspects) fresh.suspects = script.suspects;
  fresh.revision++;
  fresh.updatedAt = Date.now();
  store.write(dir, fresh);
  versions.keep(dir, "claude", kept, fresh);
  return [`Transcription completed: ${Math.max(fresh.words.length - before, 0)} words added; ${fresh.words.length} words in total. Existing cuts, narration and spelling corrections kept.`, 0];
}

/** Retry unfinished speaker checks, as a job: completed answers are reused; only unfinished checks ask again. */
export async function retrySpeakers(_app: App, data: string, id: string, job: jobs.Job): Promise<jobs.Outcome> {
  const dir = store.scriptDir(data, id);
  const script = store.read(dir);
  const revision = script.revision;
  let said: string;
  let cost = 0;
  {
    // Read, not watched, for every script (as the import does).
    const names = await caseNames(dir, script).catch(() => []);
    const report = await caption_turns.run(script, dir, names, notesOf(dir), (done, total) => job.stage(`Reading who says each line: ${done} of ${total}`), job.signal);
    script.notes = (script.notes ?? []).filter((one) => !one.startsWith("Who says each line"));
    if (report.failed > 0) script.notes.push(`Who says each line couldn't be read for ${report.failed} of ${report.windows} stretches; their lines keep the speaker before them. Retry unfinished speaker checks to read them again.`);
    said = `Read who says each line in ${report.windows - report.failed} of ${report.windows} stretches (${report.cached} kept); ${report.people} people.`;
  }
  jobs.checkStopped(job);
  job.stage("Putting each word with its speaker");
  await fixSpills(script, dir).catch(() => 0);
  const fresh = store.read(dir);
  if (fresh.revision !== revision) throw new Error("The script changed while checking speakers. The check results are saved; retry to apply them.");
  const before = structuredClone(fresh);
  Object.assign(fresh, { words: script.words, speakers: script.speakers ?? {}, notes: script.notes ?? [] });
  if (script.suspects) fresh.suspects = script.suspects;
  fresh.revision++;
  fresh.updatedAt = Date.now();
  store.write(dir, fresh);
  watch.applied(dir);
  versions.keep(dir, "claude", before, fresh);
  return [said, cost];
}
