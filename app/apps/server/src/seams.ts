// Server module bindings, tool registration and the services injected by App.
// Static bindings use each module's own signatures. Lazy bindings keep their
// initialization order, and service contracts let tests provide only the
// capabilities their callers need.

import type { App } from "./app.ts";
import type { Attached } from "./chat_attachments.ts";
import type { Router } from "./http/router.ts";
import * as brollModule from "./broll.ts";
import * as captionsModule from "./captions.ts";
import * as channelMarksModule from "./channel_marks.ts";
import * as cloudModule from "./cloud.ts";
import * as cloudMediaModule from "./cloud_media.ts";
import type { StartExtra } from "./exports.ts";
import * as cloudProjectsModule from "./cloud_projects.ts";
import * as driveModule from "./drive.ts";
import * as editReviewModule from "./edit_review.ts";
import * as footageSearchModule from "./footage_search.ts";
import * as facesModule from "./faces.ts";
import * as peopleModule from "./people.ts";
import * as speakersModule from "./speakers.ts";
import * as subtitlesModule from "./subtitles.ts";
import * as voiceModule from "./voice.ts";
import * as voiceoverModule from "./voiceover.ts";
import * as watchModule from "./watch.ts";
import type {
  Clip,
  ExportOptions,
  Marker,
  Media,
  Mute,
  Probe,
  Project,
  ScriptBlock,
  ScriptJob,
  Style,
} from "./model.ts";
import * as libraryModule from "./library.ts";
import * as markersModule from "./markers.ts";
import type { Box, ExportExcerpt } from "./native/index.ts";
import * as researchModule from "./research.ts";
import * as scriptModule from "./script_tools.ts";
import "./commentary_sources.ts";
import "./links.ts";
import "./music_removal.ts";
import "./clean_tools.ts";
import "./ranges.ts";
import "./commentary_effects.ts";
import "./reframe.ts";
import "./shorts.ts";
import "./languages.ts";
import "./motion_review.ts";
import * as sfxModule from "./sfx.ts";
import type { Store } from "./store.ts";

/** What a seam does until its package lands. */
export function unavailable(what: string): never {
  throw new Error(`${what} is not available`);
}

/**
 * A stub object whose every function throws "not available" naming it; its
 * constants (`known`) are there already.
 */
function stub<T extends object>(module: string, known: Partial<T> = {}): T {
  return new Proxy(known as T, {
    get(target, name) {
      if (typeof name !== "string" || name === "then") return undefined;
      if (name in target) return (target as Record<string, unknown>)[name];
      return (..._args: unknown[]) => unavailable(`${module}.${name}`);
    },
  });
}

type Json = unknown;

/** A package's REST routes, registered on the router. */
export type Routes = (router: Router<App>) => void;

/** Whether `error` is a seam's "not available" (callers with a sensible fallback use it meanwhile). */
export function isUnavailable(error: unknown): boolean {
  return error instanceof Error && error.message.endsWith(" is not available");
}

// ---------------------------------------------------------------------------
// Shell, server core, shipping

/** Multiple project jobs; local renders are queued to preserve editing resources. */
export interface Exports {
  /** Starts exporting `project` to `path` (or its default); returns where it goes. */
  start(store: Store, library: Library, project: Project, options: ExportOptions, path: string | null, extra?: StartExtra): Promise<string>;
  /** Cancels project `id`'s export; whether one was running. */
  cancel(id: string): boolean;
  /** How an export that failed or was cancelled was started, so it can be run again. */
  replay?(id: string): { options: ExportOptions; output: string; extra: StartExtra } | null;
  /** Whether any export is running (an update waits for it). */
  running(): boolean;
  /** Whether a finished export is going up to the cloud (an update and the Mac's sleep wait for it; its project is free meanwhile). */
  archiving?(): boolean;
  /** Sends a finished export's file to the cloud, as its `archive` job after a restart does. */
  sendUp?(home: string, id: string, output: string, key: string, record: import("./exports.ts").ExportRecord): Promise<import("./exports.ts").Archived>;
  /** Project `id`'s export under way, if any: what it writes, its timeline hash and options key. */
  runningFor?(id: string): { output: string; timeline: string; options: string } | null;
  /** Whether an export is rendering on this Mac (smooth playback's render isn't one). */
  localRunning?(): boolean;
  /**
   * A place for smooth playback's render, ahead of the exports in line (ExportRegistry.takeTurn). `giveWay`: called when
   * an Export someone asked for wants the encoder, so the render lets go and carries on from its chunks after.
   */
  takeTurn?(ready: (release: () => void) => void, giveWay?: () => void): { release: (() => void) | null; cancel: () => void };
  /** Whether `path` is a file exported since the server started (only those are handed out). */
  exported(path: string): boolean;
  /** All active jobs and recent outcomes on this Mac. */
  activity?(): import("./exports.ts").ExportActivity[];
}

/** Self-update. */
export interface Updater {
  status(): Promise<Json>;
  install(canRestart?: () => boolean): Promise<Json>;
  /** "nightly" or "stable". */
  setChannel(channel: string): Promise<Json>;
}

// ---------------------------------------------------------------------------
// Cloud

/** A file Edit adds as media, and where it is on R2 when it's a cloud media. */
export interface Made {
  path: string;
  name: string;
  probe: Probe;
  cloud: NonNullable<Media["cloud"]> | null;
}

/** A Drive file put on R2. */
export interface Original {
  file: string;
  source: string;
  key: string;
  name: string;
  size: number;
}

/** The temporary originals an export reads (removed when the export is done). */
export interface Originals {
  release(): void;
  /** Media id → a local copy of its sound, mixed instead of the original (cloud_media `soundCopy`). */
  sounds?: Record<string, string>;
  /** Stretches of the originals cut to this Mac, read instead of their URLs (export_excerpts.ts). */
  excerpts?: ExportExcerpt[];
}

export interface CloudProjectsSeam {
  /** Whether there was a project to delete in the cloud (its lock goes either way). */
  delete(app: App, id: string): Promise<boolean>;
  /** A project only the cloud has, brought here as opening it does (none when the cloud is off or hasn't it). */
  fetch(app: App, id: string): Promise<void>;
  /** The cloud's projects (id, name, rev), every kind: null with the cloud off; thrown when it can't be read. */
  listed(app: App): Promise<{ id: string; name: string; rev: number }[] | null>;
  /** This machine's record of a cloud project: the rev its copy is based on and whether it has changes not pushed (null: not a cloud project here). */
  synced(app: App, id: string): { rev: number; dirty: boolean } | null;
  /** The cloud routes (`/api/projects/{id}/cloud`, `/api/projects/{id}/cloud/*`, `/api/cloud/projects`), registered on the router. */
  routes(router: import("./http/router.ts").Router<App>): void;
  /** On the way out: pushes what's left and lets every lock go. */
  shutdown(): Promise<void>;
  /**
   * The server's cloud projects: attaches the store's hook and starts the push loop.
   */
  start(app: App): void;
}

export interface CloudSeam {
  /**
   * `edit cloud [url | put | get | head | ls | rm | convex] …` prints what the relay answered; a failure is thrown with the
   * text `edit: <text>` shows (exit 2).
   */
  runCli(args: string[]): Promise<void>;
  /**
   * `edit cloud backfill <id> [--port N]`: asks the
   * running Edit to backfill a cloud project and prints its answer; the exit
   * code (1 when Edit refused); a failure to reach it is thrown (exit 2).
   */
  backfillCli(id: string | undefined, port: number, headers?: Record<string, string>): Promise<number>;
}

// cloud.ts, cloud_projects.ts and cloud_media.ts.
export const cloudMedia = cloudMediaModule;
export const channelMarks = channelMarksModule;
export const cloudProjects: CloudProjectsSeam = {
  delete: (app, id) => cloudProjectsModule.remove(app, id),
  fetch: (app, id) => cloudProjectsModule.fetchHere(app, id),
  listed: (app) => cloudProjectsModule.listed(app),
  synced: (app, id) => cloudProjectsModule.synced(app, id),
  routes: (router) => cloudProjectsModule.routes(router),
  shutdown: () => cloudProjectsModule.shutdown(),
  start: (app) => {
    cloudProjectsModule.start(app);
  },
};
export const cloud: CloudSeam = {
  runCli: (args) => cloudModule.runCli(args),
  backfillCli: (id, port, headers) => cloudModule.backfillCli(id, port, undefined, headers),
};

// ---------------------------------------------------------------------------
// Script, voice, research (script.ts, voice.ts, voiceover.ts, research.ts;
// their routes are `script.routes`, their tools register as script_tools.ts
// loads, which this file does)

/** A stretch of a Drive file a script plays, as a file here. */
export interface Excerpt {
  /** The file (in cloud mode, the local proxy). */
  path: string;
  /** Seconds of the Drive file it covers: `from` is a keyframe. */
  from: number;
  to: number;
  /** In cloud mode: `path` is the local proxy, and this is the media to make. */
  cloud: Made | null;
}

/** A script Doc read into blocks. */
export interface Parsed {
  title: string;
  blocks: ScriptBlock[];
  /** A compilation's other case scripts (`script.joinCases` reads them in): each Doc goes after block `after`. */
  cases?: { after: number; doc: string }[];
  /** The reused scripts read in, at any depth (said before the import, so the person sees what's in it). */
  reused?: { doc: string; title?: string; footage: number }[];
  /** Linked Docs left out, and why (no footage ranges, or one linking back). */
  skipped?: { doc: string; title?: string; why: string }[];
  /** The kind of video its heading names ("COURT …"), when it says. */
  style?: Style;
  /** Its first line, as written (its name when the Doc's own title is missing). */
  heading?: string;
  /** A Trello card's own script, followed: its name, and how many of the card's cases it covers. */
  /** The card's own script: its title, the cases it covers, and its Doc (url). */
  cardScript?: { title: string; covered: number; cases: number; url?: string };
}

/** What Drive serves for a file: the last response's headers after redirects. */
export interface DriveHead {
  /** HTTP status (0: no answer). */
  status: number;
  /** Drive sent a page (text/html) instead of the file. */
  html: boolean;
  /** Its name (content-disposition). */
  name: string | null;
  /** Its size in bytes, when Drive says. */
  total: number | null;
}

/** Script imports, per project (script.ts `Jobs`: kept in the job table as they change). */
export interface ScriptJobs {
  get(project: string): ScriptJob | null;
  /** Starts a job for `project` unless one is working here; whether it did (says so as a `script` event). */
  claim(app: App, project: string, job: ScriptJob, request?: string): boolean;
  /** Changes `project`'s job and says so (a `script` event). */
  set(app: App, project: string, edit: (job: ScriptJob) => void): void;
  /** Whether any project's import is downloading or laying out here (an update waits for it). */
  running(): boolean;
  /** Whether `project`'s import is working in this process now (one read back after a restart isn't, until it's resumed). */
  working(project: string): boolean;
  /** The import ended here: kept in the job table as `settled` says (`end` crosses it off). */
  finish(project: string, settled: { state: "done" | "failed" | "waiting" | "end"; on?: "quota" | "encoder" | "voice" | "drive" | "passing" | "room"; error?: string; step?: string; retry_at?: number; until?: "encoder" | "person"; args?: Record<string, unknown> }): void;
  keepMade(project: string, file: string, ranges: [number, number][], excerpts: Excerpt[]): void;
  keptMade(project: string, file: string, ranges: [number, number][]): Excerpt[] | null;
}

/** Voice-over projects, `<home>/voice/<id>/`. */
export interface Voices {
  list(): Json[];
  get(id: string): VoiceProject;
  /** `voiceId`: the narrator (the video's style's, `styles.voiceFor`); null for the house voice. */
  create(name: string, source: string | null, lines: [string, string | null][], voiceId?: string | null): VoiceProject;
  forProject(name: string, source: string, lines: [string, string | null][], voiceId?: string | null): VoiceProject;
  save(project: VoiceProject): void;
  /** The UI's changes (`Changes`, as JSON; refused in serde's words). */
  update(id: string, changes: Json): VoiceProject;
  delete(id: string): void;
  deleteTake(id: string, line: string, take: string): VoiceProject;
  generate(id: string, line: string): Promise<VoiceProject>;
  takePath(id: string, take: string): string;
  chosenTakes(id: string): [number, string | null, string][];
  voices(refresh: boolean): Promise<Json>;
  full(id: string): Promise<string>;
}

export type VoiceProject = import("./voice.ts").VoiceProject;

/** A found image awaiting review. */
export interface ResearchItem {
  /** The first 16 hex digits of the file's SHA-256. */
  id: string;
  file: string;
  width: number;
  height: number;
  title: string;
  page: string;
  image: string;
  query: string;
  /** new | kept | rejected. */
  status: string;
  /** The media it became once kept. */
  media?: string;
}

export interface Article {
  id: string;
  url: string;
  title: string;
  outlet: string;
  published?: string;
  summary: string;
  text: string;
}

export interface WebResult {
  title: string;
  url: string;
  snippet: string;
}

// Filled. Their modules import this file too; a namespace is there (if not
// yet filled) whichever loads first, and nothing reads it before the first call.
export const script = scriptModule;
export const voice = voiceModule;
export const voiceover = voiceoverModule;
export const research = researchModule;

// ---------------------------------------------------------------------------
// Subtitles, speakers, people, seats, faces

/** A transcript word in ms of its clip's source. */
export interface TimedWord {
  text: string;
  start_ms: number;
  end_ms: number;
  speaker: string | null;
  /** Its end was cut back to when it could have been said (`longestMs`): the transcriber stretched it over a silence. */
  stretched?: true;
}

/** A subtitle: words [from, to) of the clip's list. */
export interface Cue {
  words: [number, number];
  start_ms: number;
  end_ms: number;
  text: string;
  speaker: string | null;
}

export interface Line {
  start_ms: number;
  end_ms: number;
  text: string;
  /** Who says it (a key into the speakers). */
  speaker: string;
  /**
   * Its words' times are doubtful: the word before it was stretched over the
   * silence where these were most likely said (`uncram` may move it back).
   */
  doubtful?: boolean;
  /** The footage audio it came from, in source seconds, where a subtitle run knows it. */
  media?: string;
  source_start?: number;
  source_end?: number;
}

/** A house word to mute and star. */
export interface Suggestion {
  term: string;
  display: string | null;
  word: number;
  at_ms: number;
  start_ms: number;
  end_ms: number;
}

/** A house word found in the footage's sound. */
export interface Found {
  clip: string;
  suggestion: Suggestion;
  timeline_ms: [number, number];
}

/** Per audio clip: the stretch looked at (source seconds) and its mutes there. */
export type ClipMutes = Map<string, [from: number, to: number, mutes: Mute[]]>;

export interface HouseWords {
  mutes: ClipMutes;
  found: Found[];
  listed: Json[];
  /** Words left unmuted on purpose ("not muted" media markers): the term and when it's said (timeline ms). */
  kept: Kept[];
}

/** A house word said where it isn't what the list is for ("it hit her" as realising): never muted or starred there. */
export interface Kept {
  term: string;
  /** When the word starts (timeline ms). */
  at_ms: number;
  timeline_ms: [number, number];
}

export interface SubtitleOptions {
  from: number;
  to: number;
  neglect: boolean;
  hold_ms: number;
  overlap: boolean;
  faces: boolean;
  /**
   * Faces found frame by frame (moving_seats.ts) rather than per camera
   * angle: questioning on a moving camera (bodycam at a cruiser).
   */
  moving?: boolean;
  /** Legacy flag accepted for compatibility; use `clean_footage` to remove burned-in subtitles. */
  burned_in?: "leave_off" | "cover";
}

/** One person on screen across the whole video, for `distinct`. */
export interface Person {
  role: string;
  lines: number;
  color: string;
  /** Their label or name ("Female Sergeant"): a woman officer may be pink. */
  name?: string;
}

/**
 * Where a face is: [x0, y0, x1, y1], corners as shares of the picture from
 * its top left (the engine's faces.rs), or, once `inFrame` has placed it,
 * project pixels from the frame's centre.
 */
export type Face = Box;

// subtitles.ts, speakers.ts, people.ts and faces.ts (seats.ts is behind
// subtitles). They import this file too; a module namespace is
// there (if not yet filled) whichever of the two loads first, and nothing
// reads it before the first call.
export const subtitles = subtitlesModule;
export const speakers = speakersModule;
export const people = peopleModule;
export const faces = facesModule;

// ---------------------------------------------------------------------------
// Captions, watching, review

/** Where place_captions puts a caption. */
export type Under = { kind: "auto" } | { kind: "bottom" } | { kind: "at"; x: number; y: number } | { kind: "side"; side: "left" | "right" };

/** A stretch of footage the watcher sends at once. */
export interface Window {
  lines: [number, number];
  start: number;
  end: number;
}

export interface WatchOptions {
  force: boolean;
  segments: boolean | null;
  /** Started by Edit on its own (an import, the workflow's start): never pays for Scribe, so footage with rough words only waits for its cut (kept_hearing.ts). */
  background?: boolean;
}

// captions.ts (with captions_core.ts for `hex`,
// `transcriptOf`, `subtitleName` and `captionSize`), edit_review.ts,
// footage_search.ts and watch.ts; captions_tools.ts has their tools and routes.
export const captions = captionsModule;
export const editReview = editReviewModule;
export const footageSearch = footageSearchModule;
export const watch = watchModule;

// ---------------------------------------------------------------------------
// Editing tools and plans

/** How a sound is placed. */
export interface PlacedSound {
  volume_db: number;
  /** Plays at most this long: for a sound with a hit, the stretch around it, `lead` seconds before it (default half). */
  seconds: number | null;
  lead: number | null;
  /** Seconds of fade at the end. */
  fade_out: number;
  color: Clip["color"];
}

/** The editing tools' helpers other packages' tools use (add_from_library places its sounds with them). */
export interface EditingSeam {
  /** Where a sound goes: its `times` (timeline seconds) and every place each of its `markers` (names) is. */
  soundTimes(store: Store, id: string, args: Record<string, unknown>): number[];
  /**
   * Places a sound already in the project's media at timeline times on a free
   * audio track (never A1), its "hit" marker (else its start) on each time; the
   * same sound within 0.5 s of a time gives way. `markers` go to the media if it
   * has none. Says what it placed ("placed … at 1.00s (replacing 0 …)").
   */
  placeSound(
    store: Store,
    id: string,
    mediaId: string,
    name: string,
    markers: Marker[],
    times: number[],
    sound: PlacedSound,
  ): Promise<string>;
  /** Timeline seconds for each marker name; an unknown name is an error listing the names there are. */
  markerTimes(project: Project, names: string[]): number[];
  /** Words heard on the timeline as phrases with timeline times (read_transcript's answer). */
  timelineTranscript(app: App, project: Project): string;
}

export const sfx = sfxModule;
// Required when first called: edit_tools.ts reaches the other seams itself.
export const editing: EditingSeam = {
  soundTimes: (...args) => (require("./edit_tools.ts") as typeof import("./edit_tools.ts")).soundTimes(...args),
  placeSound: (...args) => (require("./edit_tools.ts") as typeof import("./edit_tools.ts")).placeSound(...args),
  markerTimes: (...args) => markersModule.times(...args),
  timelineTranscript: (...args) => (require("./edit_tools.ts") as typeof import("./edit_tools.ts")).timelineTranscript(...args),
};

// ---------------------------------------------------------------------------
// Media sources, sound, agent

/** The agent behind the panel: the user's Claude Code (agent.ts). */
export interface Agents {
  status(): Promise<Json>;
  /**
   * One question to a Claude model through the user's Claude Code, outside
   * any chat: `instructions` its system prompt, `input` its text and images,
   * the answer held to `schema` when given; the answer's text, or a thrown
   * Error after `timeoutMs`. speakers.ts names voices with it.
   */
  ask(model: string, effort: string, instructions: string, input: Json[], schema: Json | null, timeoutMs: number): Promise<string>;
  /** Edit is quitting: running turns end and say so (and are noted to carry on), and the agents' processes are stopped. */
  shutdown?(said?: string): void;
  /** Edit is back: the turns its last quit cut short carry on, when that was a restart (minutes ago). */
  resumeInterrupted?(): Promise<void>;
  /** One turn the last run left running, carried on (jobs.ts's resumer for `turn`). */
  resumeTurn?(job: import("./jobs.ts").Job): void;
  /** Pause/resume a project's agent work (#134); pause keeps the conversation and queue. */
  pause?(project: string): Promise<void>;
  resume?(project: string): Promise<void>;
}

/**
 * The agent panel's side of the bridge, which `App.agents`
 * is in the server (agent.ts): `agentPanel(app)` for it. Tests' agents may
 * answer only `status` and `ask`.
 */
export interface AgentPanel extends Agents {
  /** Told each time a project's chat is saved (its mirror to the cloud). */
  onChatSaved?: ((project: string) => void) | null;
  /** Whether a project's chat has been loaded here. */
  chatLoaded?(project: string): boolean;
  /** Local Claude maintenance, diagnosis and browser sign-in (no credential data). */
  claudeSetup?(action?: import("./claude_support.ts").SupportAction | "cancel"): import("./claude_support.ts").SupportStatus;
  /** Resumes an older authentication failure in the open conversation once verified. */
  claudeSupport?: { afterNightly(build: string): void; settled(): Promise<void> };
  /** The models the user's Claude Code offers (cached a day; `refresh` asks now). */
  models(refresh: boolean): Promise<Json>;
  /** Why a turn can't run on that model at that effort, with the names it takes; null when it can (agent_models.ts). */
  checkTurn?(model: string | null, effort: string | null, project?: string): Promise<string | null>;
  /** At Edit's start: the model list asked again in the background once it's a day old. */
  freshenModels?(): void;
  /** What a chat's latest turn ran on: its model, effort, budget and spend (agent_models.ts). */
  turnUse?(chat: string): import("./agent_models.ts").TurnUse | null;
  /** A project's chat: its entries, whether a turn is running, its model and effort. */
  chat(project: string): Json;
  /** Whether a project's turn is running and its entries, read without building its chat (agent.ts `turn`). */
  turn?(project: string): { running: boolean; entries: readonly { kind?: string; tool?: string; text?: string; at?: number }[] };
  /** Sends the user's (or Edit's: the script's research) message to a project's chat, starting its turn. */
  send(project: string, text: string, model: string | null, effort: string | null, context?: string, attached?: Attached[]): Promise<void>;
  /** The person's message from the chat: sent as `send` sends it, or queued (returned) in an Edit V2 chat whose turn is running (agent.ts `message`). */
  message?(project: string, text: string, model: string | null, effort: string | null, context: string, attached: Attached[], playhead: number | null, sendId?: string | null, budget?: number | null): Promise<import("./agent.ts").Queued | null>;
  /** Takes a queued message out of an Edit V2 chat: whether it was there. */
  cancelQueued?(project: string, id: string): boolean;
  /** Stops the running turn and sends the queued message in its place, in the same conversation. */
  steer?(project: string, id: string): Promise<void>;
  /** Stops a project's running turn; how many queued messages went with it. */
  stop(project: string): Promise<number>;
  /** Forgets a project's chat (and its conversation). */
  reset(project: string): void;
  /** Its next turn a new conversation, the chat's entries kept (agent.ts `newConversation`). */
  newConversation?(project: string): void;
  /** One plain line of Edit's own at the end of a project's chat, the person's alone (agent.ts `note`). */
  note?(project: string, text: string): void;
  /** Forgets it once the turn now running ends (the agent's `new_chat`), so its last words are seen. */
  resetAfterTurn?(project: string): void;  /** The person changed the model menu (model_choice.ts): open chats show who answers next. */
  choiceChanged?(): void;
}

/** The app's agents as the panel (and the script's research turn) use them. */
export function agentPanel(app: App): AgentPanel {
  return app.agents as AgentPanel;
}

/** The team's sound library on Drive. */
export interface Library {
  /** A Google access token for Drive calls (the library's sign-in, shared by drive.ts). */
  accessToken(): Promise<string>;
}

/** A library sound. */
export interface Sound {
  id: string;
  name: string;
  kind: "music" | "sfx";
  category: string;
  note?: string;
  bytes: number;
}

// broll.ts, drive.ts and library.ts (and agent.ts, which
// App carries as `agents`, with library.ts's Library as `library`).
export const broll = brollModule;
export const drive = driveModule;
export const library = libraryModule;

/** The services App carries that other packages make: stubs for a test to replace, but the script jobs and voices. */
export function stubServices(home: string): {
  exports: Exports;
  updater: Updater;
  agents: Agents;
  scripts: ScriptJobs;
  library: Library;
  voices: Voices;
} {
  return {
    exports: stub("exports"),
    updater: stub("updater"),
    agents: stub("agents"),
    scripts: new scriptModule.Jobs(home),
    library: stub("library"),
    voices: new voiceModule.Voices(home),
  };
}
