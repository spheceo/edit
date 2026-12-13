// The editing tools : reading the edit
// (get_project, get_edit_context, review_edit), changing it (apply_edit_plan,
// add_text, add_clip, update_clip(s), delete_clips, set_keyframes, set_in_out,
// markers, remove_time, tidy_tracks, cover_cut_in), media (import_media,
// still_frame, add_sound_effect), looking (render_frame, contact_sheet,
// look_at_media), export, skills, and batch. Every mutation goes through the
// store, so the open UI updates live. Agents read their text: change it
// with care.

import { buildEditStage } from "./edit_stage.ts";
import { inLanguage, ORIGINAL } from "@edit/types/languages";
import { defaultExportPath } from "./export_folder.ts";
import * as fs from "node:fs";
import { cleanedInfo } from "./music_removed.ts";
import type { Measured } from "./graphics.ts";

import type { App } from "./app.ts";
import * as agentLibrary from "./agent_library.ts";
import * as channelMarks from "./channel_marks.ts";
import * as changes from "./changes.ts";
import * as channels from "./channels.ts";
import * as cloud from "./cloud.ts";
import * as editNotes from "./edit_notes.ts";
import * as houseWordsPass from "./house_words_pass.ts";
import * as stereoPass from "./stereo_pass.ts";
import { clipFrom, keyframesFrom } from "./clips.ts";
import * as cutin from "./cutin.ts";
import * as commentaryAudit from "./commentary_audit.ts";
import * as contentAudit from "./content_audit.ts";
import * as musicAudit from "./music_audit.ts";
import { unusedNoteLinks } from "./note_links.ts";
import { FRAME_SCALE, frameKey as screenFrameKey } from "./desktop_screen.ts";
import * as diag from "./diag.ts";
import * as houseEffects from "./house_effects.ts";
import * as librarySounds from "./library_sounds.ts";
import * as transitions from "./transitions.ts";
import * as effectRenders from "./effects.ts";
import * as uploads from "./uploads.ts";
import { footageLabel, unansweredFiles } from "./script.ts";
import * as editPlan from "./edit_plan.ts";
import * as footageLevels from "./footage_levels.ts";
import * as framing from "./framing.ts";
import * as tools from "./tools.ts";
import * as clean from "./clean.ts";
import * as stills from "./stills.ts";
import * as onscreen from "./onscreen.ts";
import { twoLineSubtitles } from "./one_line.ts";
import { blurSizeIssues } from "./blur_size.ts";
import { firstCut, pointerIssues } from "./pointers.ts";
import * as typing from "./typing_sounds.ts";
import { isBug } from "./guard.ts";
import type { Entry } from "./agent.ts";
import { personSaid, squash } from "./map_source.ts";
import { houseMedia, houseMediaSaved, importPaths } from "./import.ts";
import * as ears from "./ears.ts";
import * as horrorLook from "./horror_look.ts";
import * as markers from "./markers.ts";
import * as takeVoice from "./take_voice.ts";
import { agentRunning, call, ORIGIN } from "./mcp/index.ts";
import { whileWaiting } from "./turn_status.ts";
import { handlerFor, image, Refused, registerTool, text, type Caller, type Content, type ToolCall } from "./mcp/registry.ts";
import type { AudioClip, Clip, ExportOptions, Marker, Media, Project } from "./model.ts";
import * as addons from "./addons.ts";
import { closeMarks } from "@edit/types/marks";
import * as localFirst from "./local_first.ts";
import { probe as mediaProbe } from "./media.ts";
import * as localPreviews from "./local_previews.ts";
import * as effectFrames from "./effect_frames.ts";
import { native, withProject, withProjectAsync, type EncodedImage, type ProjectInput, type SheetSpec } from "./native/index.ts";
import { basename, dirname, resolve as resolvePath } from "node:path";

import { listExports } from "./exports.ts";
import { expandHome, isFile, join } from "./paths.ts";
import { shortId } from "./short_id.ts";
import {
  addTrack,
  bindBlurs,
  clipEnd,
  clipOf,
  cutTime,
  duration as durationOf,
  footageMedia,
  fps as fpsOf,
  freeTrack,
  freeTrackFrom,
  freshId,
  inOut,
  insertTime,
  mergeClip,
  tidyTracks,
  trackAbove,
  reusedMedia,
  sourceStretch,
  asksColour,
  touchesPeople,
  trackLabel,
  trackOf,
  trackLevel,
} from "./project.ts";
import { asInt, byteLength, debugInts, debugStr, debugStrings, f32Saved as f32, fixed, jsonForSerde, round, serdeParse, signed32, takeChars, trim } from "./rust.ts";
import { APART_IN_TIME, personKey, QUOTE_PREFIX, SUBTITLE_PREFIX } from "./people.ts";
import * as reviewGuard from "./review_guard.ts";
import * as seams from "./seams.ts";
import { reservedNameRefusal } from "./clean_strips.ts";
import { read, readStruct, SerdeError, type Field, type Struct } from "./serde.ts";
import * as scriptComments from "./script_comments.ts";
import * as sfx from "./sfx.ts";
import { silentNote, silentSounds } from "./silent_sounds.ts";
import { compoundedSlowdown } from "./slowed_media.ts";
import { compareKeys, stableStringify } from "./stable.ts";
import { agentView, isSubtitled, revisionConflict, UpdateError, type Live, type Store } from "./store.ts";
import * as patches from "@edit/types/patch";
import * as framePicks from "./frame_picks.ts";
import * as frameCompare from "./frame_compare.ts";
import * as pictureScan from "./picture_scan.ts";
import * as jobs from "./jobs.ts";
import * as trace from "./trace.ts";
import * as progress from "./progress.ts";
import * as thread from "./thread.ts";
import { asKept } from "./kept_hearing.ts";
import type { Transcript } from "./transcribe.ts";

type Args = Record<string, unknown>;
type Json = unknown;

/**
 * What these tools reach in other packages, through their seams (the
 * exports path, people, review, B-roll and library, the watcher). Tests put
 * their own in.
 */
export const hooks = {
  peopleSummary: (project: Project): Record<string, string> => seams.people.summary(project),
  calloutTiming: (project: Project, transcripts: Map<string, Transcript>): Json[] =>
    seams.editReview.calloutTiming(project, transcripts),
  cutMidWord: (project: Project, transcripts: Map<string, Transcript>): Json[] => seams.editReview.cutMidWord(project, transcripts),
  narrationCutOff: (project: Project, transcripts: Map<string, Transcript>): Json[] => seams.editReview.narrationCutOff(project, transcripts),
  deadAir: (project: Project, transcripts: Map<string, Transcript>, spans: [number, number][]): Json[] =>
    seams.editReview.deadAir(project, transcripts, spans),
  offScript: (project: Project, transcripts: Map<string, Transcript>): Json[] => [...seams.editReview.offScript(project, transcripts), ...seams.editReview.scriptOrder(project)],
  narrationInFootage: (project: Project, transcripts?: Map<string, Transcript>): Json[] => seams.editReview.narrationInFootage(project, transcripts),
  footageAhead: (project: Project, introEnd: number): Json[] => seams.editReview.footageAhead(project, introEnd),
  textNotSaid: (project: Project, transcripts: Map<string, Transcript>): Json[] => seams.editReview.textNotSaid(project, transcripts),
  textLate: (project: Project, transcripts: Map<string, Transcript>): Json[] => seams.editReview.textLate(project, transcripts) as Json[],
  unsubtitledSpeech: (project: Project, transcripts: Map<string, Transcript>): Json[] => seams.editReview.unsubtitledSpeech(project, transcripts),
  subtitleCoverage: (project: Project, transcripts: Map<string, Transcript>): Json =>
    seams.editReview.subtitleCoverage(project, transcripts),
  smoothingPending: (projectId: string, project?: Project): string[] => seams.broll.smoothingPending(projectId, project),
  // Nothing to smooth starts nothing, so a plan or cover without slowed
  // shots never reaches for B-roll after it saved.
  smoothInBackground: (app: App, projectId: string, clipIds: string[]): string[] =>
    clipIds.length === 0 ? [] : seams.broll.smoothInBackground(app, projectId, clipIds),
  waitForSmoothing: (projectId: string, limitMs: number): Promise<boolean> =>
    seams.broll.waitForSmoothing(projectId, limitMs),
  waitForMaps: (app: App, projectId: string, limitMs: number, range?: readonly [number, number] | null): Promise<void> =>
    seams.broll.waitForMaps(app, projectId, limitMs, undefined, range),
  mapExportWait: (): number => seams.broll.MAP_EXPORT_WAIT,
  defaultExportPath: (store: Store, project: Project): string => defaultExportPath(store, project),
  /** Whether `path` is one of `projectId`'s own exports (Edit made it), so writing it again is fine. */
  ownExport: (app: App, projectId: string, path: string): boolean => listExports(app.store.home, projectId).some((one) => resolvePath(one.path) === path),
  footageLoudness: (project: Project): Promise<number> => seams.library.footageLoudness(project),
  loudness: (path: string, from: number, seconds: number): Promise<number> => seams.library.loudness(path, from, seconds),
};

// ---------------------------------------------------------------------------
// Small readers of the arguments (serde_json's `as_*`)

const str = (value: unknown): string | null => (typeof value === "string" ? value : null);
const num = (value: unknown): number | null => (typeof value === "number" ? value : null);
const int = (value: unknown): number | null => (typeof value === "number" && Number.isInteger(value) ? value : null);
const uint = (value: unknown): number | null => {
  const given = int(value);
  return given !== null && given >= 0 ? given : null;
};
const bool = (value: unknown): boolean | null => (typeof value === "boolean" ? value : null);
const isNull = (value: unknown) => value === undefined || value === null;
const clamp = (x: number, low: number, high: number) => Math.min(Math.max(x, low), high);

/** `serde_json::from_value::<Vec<String>>`, its error as serde words it. */
function strings(value: unknown, prefix = ""): string[] {
  try {
    return read({ vec: "string" }, value ?? null) as string[];
  } catch (error) {
    if (error instanceof SerdeError) throw new Error(`${prefix}${error.message}`);
    throw error;
  }
}

function serde<T>(prefix: string, work: () => T): T {
  try {
    return work();
  } catch (error) {
    if (error instanceof SerdeError) throw new Error(`${prefix}${error.message}`);
    throw error;
  }
}

function live(app: App, id: string, missing = "project vanished"): Live {
  const found = app.store.get(id);
  if (found === null) throw new Error(missing);
  return found;
}

/** Native work on a live project, by reference (re-sent as JSON when the addon no longer holds it). */
function onLive<T>(found: Live, work: (input: ProjectInput) => T): T {
  return withProject(found.project.id, found.rev, () => JSON.stringify(found.project), work);
}

/** A render of the live project; the cloud stills it reads are fetched first if the cache dropped them. */
async function onLiveAsync<T>(app: App, found: Live, work: (input: ProjectInput) => Promise<T>): Promise<T> {
  await seams.cloudMedia.restoreStills(app, found.project);
  // Cloud previews read from their whole copies here, once they've come (local_previews.ts).
  const local = localPreviews.localized(app.store.cacheDir(), found.project);
  if (local !== null) return work({ json: JSON.stringify(local) });
  return withProjectAsync(found.project.id, found.rev, () => JSON.stringify(found.project), work);
}

/** What's still running in the background and how long it has left (progress.ts), when anything is. */
function background(projectId: string): { background?: string } {
  const said = progress.lookAgain(projectId).trim();
  return said === "" ? {} : { background: said };
}

const WORK: readonly progress.Work[] = ["smooth", "map", "watch", "export", "import", "link", "clean"];
/**
 * Work the wait tool waits on that keeps its own state, not progress.ts's: effects' renders under way (#98). A clean
 * clean_footage started is progress.ts's `clean` (#90); one it didn't (`edit clean`, a clean carried on after a
 * restart) is read from its job row (`cleaningLine`).
 */
const ALSO = ["render"] as const;
type Also = (typeof ALSO)[number];

/** A project's removal of burned-in text under way (its `clean:` job, clean.ts) in words with how far it's got, or null. */
function cleaningLine(app: App, projectId: string): string | null {
  const row = jobs.get(app.store.home, jobs.keyOf("clean", projectId));
  if (row === undefined || !jobs.live(row)) return null;
  const now = jobs.chunkProgress(row);
  const share = typeof row.args.percent === "number" ? row.args.percent / 100 : now?.fraction;
  return `removing burned-in text${row.step ? ` (${row.step})` : ""}${share === undefined ? "" : ` ${Math.round(share * 100)}%`}${now?.eta_s === undefined ? "" : `, ${progress.about(now.eta_s * 1000)} left`}`;
}

/**
 * Waits once for background work (smoothing, map shots, the watcher, an
 * export) for as long as it says it has left, instead of the agent reading
 * the project again and again to see (Sphe's Nov 2 list, item 4). Effects'
 * renders under way and removal of burned-in text are waited on too (Dec 4,
 * #98: "Edit doesn't let me wait on renders, the removal or the scan, so I'll
 * pick this up from your next message", and the turn ended needing a nudge).
 */
async function waitTool({ app, args, projectId }: ToolCall): Promise<Content[]> {
  live(app, projectId);
  const named = Array.isArray(args.for) ? args.for.filter((kind): kind is string => typeof kind === "string") : [];
  const given = named.filter((kind): kind is progress.Work => WORK.includes(kind as progress.Work));
  const also = named.filter((kind): kind is Also => (ALSO as readonly string[]).includes(kind));
  const kinds = named.length === 0 ? WORK : given;
  const others: readonly Also[] = named.length === 0 ? ALSO : also;
  // Each looked at again while the wait runs only when it was under way as it began: the removal's state is a read of the job table.
  const rendersOn = others.includes("render") && effectRenders.renderingLine(projectId) !== null;
  const cleanOn = kinds.includes("clean") && progress.summary(projectId, ["clean"]) === null && cleaningLine(app, projectId) !== null;
  const rendering = () => (rendersOn ? effectRenders.renderingLine(projectId) : null);
  const cleaning = () => (cleanOn ? cleaningLine(app, projectId) : null);
  // An export the registry holds that progress never heard of (one carried on after a restart, Nov 8: the agent was told
  // nothing was running, then "this project already has an export running" every time it asked for one): waited on too.
  const exporting = () => {
    if (!kinds.includes("export")) return false;
    try {
      return app.exports.runningFor?.(projectId) != null;
    } catch {
      // No export registry here (a test's app): nothing of it to wait on.
      return false;
    }
  };
  const running = () => [progress.summary(projectId, kinds) ?? (exporting() ? "the export into its file" : null), rendering(), cleaning()].filter((one): one is string => one !== null).join("; ") || null;
  const busy = () => exporting() || rendering() !== null || cleaning() !== null;
  const before = running();
  if (before === null) return text("nothing of that is running: go on");
  // A removal measures its own pace (jobs.ts chunkProgress); an effect's render says none yet, so its wait is the longest one.
  const cleanLeft = cleanOn ? jobs.chunkProgress(jobs.get(app.store.home, jobs.keyOf("clean", projectId)) ?? { state: "", args: {} })?.eta_s : undefined;
  const estimate = rendering() !== null ? 0 : Math.max(progress.remainingMs(projectId, kinds) ?? 0, (cleanLeft ?? 0) * 1000);
  // A link coming in is waited on a minute at most, so the person hears how far it is in between (progress.LINK_WAIT).
  const linking = progress.linking(projectId, kinds);
  // Nothing measured yet (a script's footage before its first file is in): the longest one wait, never five seconds at a time.
  // Capped at 240 s (below Anthropic's 5-minute prompt-cache TTL: a 300 s wait expired the cache and forced a full re-read).
  const asked = uint(args.at_most) ?? (linking ? progress.LINK_WAIT_S : estimate > 0 ? Math.ceil(estimate / 1000) + 5 : 240);
  const most = clamp(linking ? Math.min(asked, progress.LINK_WAIT_S) : asked, 1, 240);
  const started = progress.timing.now();
  // Its turn's agent slot lent meanwhile (agent_slots.ts, #48).
  const done = await whileWaiting(projectId, () => progress.waitFor(projectId, kinds, most * 1000, busy), [...kinds, ...others].join(", ") || "its work");
  const waited = `${Math.round((progress.timing.now() - started) / 1000)} s`;
  // A clean's results come with its end (clean_footage answers with its job when it runs long, #90).
  const cleaned = kinds.includes("clean") && before.includes("footage cleaning") ? clean.cleanOutcome(app.store.home, projectId) : null;
  if (done) return text(`done (waited ${waited}; it was ${before})${cleaned === null ? "" : `; ${cleaned}`}`);
  const still = running();
  if (progress.linking(projectId, kinds)) return text(`still running after ${waited}: ${still ?? before}. ${progress.LINK_WAIT}`);
  return text(`still running after ${waited}: ${still ?? before}. Go on with other work, or wait once more for that long.`);
}

/** An image as MCP content: the picture, then its caption. */
function imageContent(picture: EncodedImage, caption: string): Content[] {
  return image(picture.data, caption, picture.mime);
}

// ---------------------------------------------------------------------------
// Registration

const TOOLS: [string, (call: ToolCall) => Promise<Content[]> | Content[]][] = [
  ["get_project_brief", getProjectBrief],
  ["finish_edit", finishEdit],
  ["build_edit_stage", buildEditStage],
  ["get_edit_context", getEditContext],
  ["apply_edit_plan", applyEditPlan],
  ["review_edit", reviewEdit],
  ["get_project", getProject],
  ["add_clip", addClip],
  ["update_clip", updateClip],
  ["update_clips", updateClips],
  ["batch", ({ app, args, scope, caller }) => runBatch(app, args, scope, caller)],
  ["cover_cut_in", coverCutIn],
  ["set_in_out", setInOut],
  ["delete_clips", deleteClips],
  ["close_gaps", closeGapsTool],
  ["set_keyframes", setKeyframes],
  ["import_media", importMedia],
  ["remove_media", removeMedia],
  ["still_frame", stillFrame],
  ["markers", markersTool],
  ["add_sound_effect", addSoundEffect],
  ["remove_time", removeTime],
  ["extend_clip", extendClip],
  ["tidy_tracks", tidyTracksTool],
  ["render_frame", renderFrame],
  ["contact_sheet", contactSheet],
  ["check_shots", checkShots],
  ["look_at_media", lookAtMedia],
  ["export", exportTool],
  ["wait", waitTool],
];

/** Registers the editing tools with the MCP server (once; later calls do nothing). */
export function registerEditingTools(): void {
  for (const [name, handler] of TOOLS) {
    if (handlerFor(name)?.handler === handler) continue;
    registerTool(name, handler);
  }
}

/** The names of the tools this package answers. */
export const EDITING_TOOLS = TOOLS.map(([name]) => name);

// ---------------------------------------------------------------------------
// The tools

export interface ProjectBrief {
  project: {
    id: string;
    short_id: string;
    name: string;
    style: string;
    settings: Project["settings"];
    rev: number;
  };
  channel: {
    key: string;
    name: string;
    group: string | null;
  } | null;
  effects_dir: string;
  addons: { name: addons.Name; title: string; description: string }[];
  memories: { name: string; scope: "global" | "channel" | "group"; text: string }[];
  skills: { name: string; scope: "global" | "channel" | "group"; note: string; text?: string }[];
  required_intro_sounds: librarySounds.RequiredSound[];
  open_notes: {
    id: string;
    status: string;
    frame: number;
    end_frame: number | null;
    text: string;
    by: string | null;
  }[];
  instructions: string;
  workflow: string[];
}

/**
 * Assembles the full operating brief for an external MCP or CLI agent working
 * directly on `projectId`: channel edit style, active add-ons, memories, skills,
 * open in-app notes, the watched `effects_dir`, and the same operating
 * instructions Edit's built-in agent receives.
 */
export async function buildProjectBrief(app: App, projectId: string, includeSkills = false): Promise<ProjectBrief> {
  await addons.ready(undefined, projectId);
  const current = live(app, projectId);
  const { project } = current;
  const effectsDir = effectRenders.workshop(app.store, projectId);
  const channelKey = typeof project.channel === "string" && project.channel !== "" ? project.channel : null;
  const foundChannel = channelKey === null ? null : channels.channelOf(project);
  const group = channelKey === null ? null : channels.groupOf(channelKey);
  const channel =
    channelKey === null
      ? null
      : {
          key: channelKey,
          name: foundChannel === null ? channelKey : foundChannel.title,
          group: group?.key ?? null,
        };
  const places = channels.placesOfProject(project);
  const known = agentLibrary.memories(places);
  const scopeOf = (one: agentLibrary.Skill): "global" | "channel" | "group" => {
    if (one.name === agentLibrary.GLOBAL) return "global";
    if (places === null) return "global";
    if (places.length > 1) return agentLibrary.ownPlaceOf(one.key ?? "") === places[0] ? "channel" : "group";
    return "channel";
  };
  const memories = known
    .filter((one) => one.note === undefined)
    .map((one) => ({ name: one.name, scope: scopeOf(one), text: one.text }));
  const skills = known
    .filter((one) => one.note !== undefined)
    .map((one) => ({
      name: one.name,
      scope: scopeOf(one),
      note: one.note!,
      ...(includeSkills ? { text: one.text } : {}),
    }));
  const activeAddons = addons.NAMES.filter((name) => addons.has(project, name)).map((name) => ({
    name,
    title: addons.CATALOGUE[name].title,
    description: addons.CATALOGUE[name].description,
  }));
  let openNotes: ProjectBrief["open_notes"] = [];
  if (cloud.enabled()) {
    try {
      const listed = await editNotes.list(app, projectId);
      openNotes = listed
        .filter((note) => note.status !== "done")
        .map((note) => ({
          id: `${editNotes.PREFIX}${note.id}`,
          status: note.status,
          frame: note.now,
          end_frame: note.nowEnd,
          text: note.text,
          by: note.by?.name ?? null,
        }));
    } catch (error) {
      diag.warn("brief", `${projectId}: couldn't read open notes: ${diag.messageOf(error)}`);
    }
  }
  let requiredIntroSounds: librarySounds.RequiredSound[] = [];
  try {
    requiredIntroSounds = await librarySounds.requiredIntroSounds(project);
  } catch (error) {
    diag.warn("brief", `${projectId}: couldn't read required intro sounds: ${diag.messageOf(error)}`);
  }
  const { externalAgentInstructions } = await import("./agent.ts");
  return {
    project: {
      id: project.id,
      short_id: shortId(project.id),
      name: project.name,
      style: project.style,
      settings: project.settings,
      rev: current.rev,
    },
    channel,
    effects_dir: effectsDir,
    addons: activeAddons,
    memories,
    skills,
    required_intro_sounds: requiredIntroSounds,
    open_notes: openNotes,
    instructions: externalAgentInstructions(project, effectsDir),
    workflow: [
      "1. Call get_edit_context to inspect base_rev, tracks, media, script blocks, script comments, and current audit issues.",
      "2. Call read_skill for any channel skill relevant to the part of the edit you are about to work on (or pass include_skills: true to get_project_brief).",
      "3. Plan the full story. Register custom effects with add_effect, then use build_edit_stage for each stage with one focused context read and one plan. Use apply_edit_plan for individual revisions.",
      "4. Inspect the returned sheet across cuts, graphics and subtitle boundaries. Resolve audit findings and verify fixes, including audio and any pending checks.",
      "5. Use finish:true in the final stage or call finish_edit when done so Edit runs stereo speech routing, house-word muting/starring, local preview warming, and returns the final mechanical audit.",
    ],
  };
}

/** Human- and agent-readable markdown rendering of a `ProjectBrief` (used by MCP `prompts/get` and `edit brief`). */
export function formatProjectBrief(brief: ProjectBrief): string {
  const lines: string[] = [
    `# Edit Project Brief: ${brief.project.name}`,
    `Project: ${brief.project.id} (${brief.project.short_id}) · rev ${brief.project.rev} · ${brief.project.settings.width}x${brief.project.settings.height}`,
    ...(brief.channel === null
      ? ["Channel: none (unassigned project)"]
      : [`Channel: ${brief.channel.name} (${brief.channel.key}${brief.channel.group ? `, group ${brief.channel.group}` : ""})`]),
    `Effects directory: ${brief.effects_dir}`,
  ];
  if (brief.required_intro_sounds.length > 0) {
    lines.push("", "## Required Intro Sounds");
    for (const sound of brief.required_intro_sounds) lines.push(`- ${librarySounds.soundLine(sound)} (from ${sound.lesson})`);
  }
  if (brief.open_notes.length > 0) {
    lines.push("", "## Open In-App Notes");
    for (const note of brief.open_notes) {
      const span = note.end_frame !== null ? `${note.frame}–${note.end_frame}f` : `${note.frame}f`;
      lines.push(`- [${note.id}] (${note.status}, ${span}${note.by ? `, ${note.by}` : ""}): ${note.text}`);
    }
  }
  lines.push("", brief.instructions);
  const fullSkills = brief.skills.filter((skill) => typeof skill.text === "string" && skill.text !== "");
  if (fullSkills.length > 0) {
    lines.push("", "## Channel Skills (full text)");
    for (const skill of fullSkills) {
      lines.push("", `### ${skill.name} (${skill.scope})`, skill.text!);
    }
  }
  lines.push("", "## Workflow", ...brief.workflow);
  return lines.join("\n");
}

async function getProjectBrief({ app, args, projectId, caller }: ToolCall): Promise<Content[]> {
  const includeSkills = args.include_skills === true;
  const brief = await buildProjectBrief(app, projectId, includeSkills);
  const running = caller?.inApp === false ? agentRunning(app, projectId) : null;
  return text(stableStringify(running === null ? brief : { agent_running: running, ...brief }));
}

async function finishEdit({ app, projectId }: ToolCall): Promise<Content[]> {
  const current = live(app, projectId);
  await addons.ready(current.project, projectId);
  const stereoClipsFixed = await stereoPass.fix(app, projectId);
  const passed = await houseWordsPass.pass(app, projectId);
  const latest = live(app, projectId);
  localPreviews.fetchAll(app.store.cacheDir(), latest.project);
  const audit = await auditedGently(app, latest.project, latest.rev);
  return text(
    stableStringify({
      rev: latest.rev,
      stereo_clips_fixed: stereoClipsFixed,
      house_words: passed === null ? null : { ...passed, line: houseWordsPass.line(passed) },
      audit,
    }),
  );
}

/** Projects whose edit context an agent has asked for since the server started. */

async function getEditContext({ app, args, projectId, caller }: ToolCall): Promise<Content[]> {
  // What only the agent's work needs of the footage starts now, not when the project opened (media.ts `warmForAgent`).
  const first = live(app, projectId).project;
  const ours = reusedMedia(first);
  app.media.warmForAgent(first.media.filter((one) => one.effect_key === undefined && !ours.has(one.id)));
  // Its narration takes' voices, looked for once where none was kept (take_voice.ts, #45).
  await takeVoice.fill(app, projectId);
  const shown = showAgent(live(app, projectId), true);
  const audit = await auditedGently(app, shown.project, shown.rev);
  const context = editContext(app, shown, args, audit);
  const requiredIntroSounds = await librarySounds.requiredIntroSounds(shown.project).catch(() => []);
  if (requiredIntroSounds.length > 0) {
    context.required_intro_sounds = requiredIntroSounds;
    context.required_intro_sounds_note = "these sounds are required in the intro by channel/group lessons; place each media id in the intro at its default source_in/volume_db, or use_from_library any without a media id first";
  }
  // An outside client is told when Edit's own agent is working on the project, so its plan doesn't race it (#28).
  const running = caller?.inApp === false ? agentRunning(app, projectId) : null;
  return text(stableStringify(running === null ? context : { agent_running: running, ...context }));
}

/**
 * The revisions the agent was last shown, per project (a few), so a plan
 * based on one still saves when only background work wrote since: a cloud
 * upload, a preview or a smoothed shot swapped in changes `media` alone, and
 * each of those turned the agent's plan into a "revision conflict" it had to
 * read the whole context again for (19 in two days of full edits).
 */
const seen = new Map<string, (Live & { read?: boolean })[]>();
const SEEN_KEPT = 3;

// Every agent tool's write is checked against the last of these (store.ts
// agentCalls): what the agent read, with its own changes on top.
agentView.known = (id) => seen.get(id)?.at(-1) ?? null;
agentView.learned = (_id, rev, project) => void showAgent({ rev, project });
agentView.background = (id, before, after) => {
  const kept = seen.get(id);
  if (kept === undefined) return;
  let change: patches.Patch | null = null;
  seen.set(
    id,
    kept.map((one) => {
      if (one.project === before) return { ...one, project: after };
      try {
        return { ...one, project: patches.apply(one.project, (change ??= patches.diff(before, after))) };
      } catch {
        // It doesn't fit what the agent read (a list reordered since): left as it was, and checked as before.
        return one;
      }
    }),
  );
};

/** `found`, noted as shown to the agent. */
function showAgent(found: Live, read = false): Live {
  const id = found.project.id;
  const kept = (seen.get(id) ?? []).filter((one) => one.rev !== found.rev);
  // A batch may save dozens of times without telling the agent any of
  // those revisions. Keep its latest explicit read for conflict checking.
  kept.push({ ...found, read });
  if (kept.length > SEEN_KEPT) kept.splice(kept.findLastIndex((one) => one.read) === 0 ? 1 : 0, 1);
  seen.set(id, kept);
  return found;
}

/** Whether `now` is `before` with only its media's files (and the Drive link) changed: no clip, track or setting, and no media gone. */
export function onlyMediaChanged(before: Project, now: Project): boolean {
  const ignored = new Set(["media", "drive"]);
  const keys = new Set([...Object.keys(before), ...Object.keys(now)]);
  for (const key of keys) {
    if (ignored.has(key)) continue;
    const a = (before as unknown as Record<string, unknown>)[key];
    const b = (now as unknown as Record<string, unknown>)[key];
    if (JSON.stringify(a ?? null) !== JSON.stringify(b ?? null)) return false;
  }
  const still = new Set(now.media.map((media) => media.id));
  return before.media.every((media) => still.has(media.id));
}

/**
 * Whether everything that changed between two versions is what goes on in
 * the background or the agent's own batch of sound tools does between its
 * get_edit_context and its plan: sounds placed, moved or muted
 * (add_sound_effect, add_from_library, mute_house_words), audio tracks
 * added, words starred in a text, a slowed shot swapped for its smoothed
 * render, markers, media, and highlight_evidence's marks on a card, each on a
 * track of its own (the horror run of Nov 9: a plan, a highlight, then the
 * next plan on the first's revision, refused three times in 20 minutes).
 * The plan still holds on the newer version.
 */
export function onlySoundChanged(before: Project, now: Project): boolean {
  const ignored = new Set(["media", "drive", "clips", "tracks", "markers", "next_id"]);
  const keys = new Set([...Object.keys(before), ...Object.keys(now)]);
  for (const key of keys) {
    if (ignored.has(key)) continue;
    const a = (before as unknown as Record<string, unknown>)[key];
    const b = (now as unknown as Record<string, unknown>)[key];
    if (JSON.stringify(a ?? null) !== JSON.stringify(b ?? null)) return false;
  }
  const was = new Map(before.clips.map((clip) => [clip.id, clip]));
  const is = new Map(now.clips.map((clip) => [clip.id, clip]));
  const marker = (clip: Clip | undefined) => clip !== undefined && /^(Horror · marker|Janitor · evidence marker)$/u.test(clip.name ?? "");
  // A highlight's own tracks: new, holding only its new marks.
  const marks = new Set(now.clips.filter((clip) => !was.has(clip.id) && marker(clip)).map((clip) => clip.track));
  for (const clip of now.clips) if (marks.has(clip.track) && !(marker(clip) && !was.has(clip.id))) marks.delete(clip.track);
  const videoTracks = (project: Project) =>
    JSON.stringify(project.tracks.filter((track) => track.kind === "video" && !(marks.has(track.id) && !before.tracks.some((own) => own.id === track.id))));
  if (videoTracks(before) !== videoTracks(now)) return false;
  for (const id of new Set([...was.keys(), ...is.keys()])) {
    const a = was.get(id);
    const b = is.get(id);
    if (JSON.stringify(a ?? null) === JSON.stringify(b ?? null)) continue;
    if ((a === undefined || a.type === "audio") && (b === undefined || b.type === "audio")) continue;
    if (a === undefined && marker(b) && marks.has(b!.track)) continue;
    // Background smoothing swapping a slowed shot for its smoothed render.
    if (a !== undefined && b !== undefined && a.type === "video" && b.type === "video" && a.speed < 1 && b.speed === 1) {
      const { media: _ma, source_in: _sa, speed: _pa, ...restA } = a;
      const { media: _mb, source_in: _sb, speed: _pb, ...restB } = b;
      if (JSON.stringify(restA) === JSON.stringify(restB)) continue;
    }
    if (a !== undefined && b !== undefined && a.type === "text" && b.type === "text") {
      const { text: _a, ...restA } = a as Clip & { text?: string };
      const { text: _b, ...restB } = b as Clip & { text?: string };
      if (JSON.stringify(restA) === JSON.stringify(restB)) continue;
    }
    return false;
  }
  const still = new Set(now.media.map((media) => media.id));
  return before.media.every((media) => still.has(media.id));
}

/** The re-clean a change newly asks for, said before it starts with a rough time (#148). */
function recleaningNote(before: Project | null, after: Project): Record<string, string> {
  const had = new Set(before === null ? [] : clean.playedUncleaned(before));
  const now = clean.playedUncleaned(after).filter((media) => !had.has(media));
  if (now.length === 0) return {};
  const seconds = now.reduce((sum, mediaId) => sum + (after.media.find((media) => media.id === mediaId)?.duration ?? 0), 0);
  return { cleaning_again: `${now.length === 1 ? "1 footage" : `${now.length} pieces of footage`} played past where ${now.length === 1 ? "it was" : "they were"} cleaned. Cleaning starts again by itself in about a minute, a rough ${progress.about(Math.max(60_000, seconds * 1000))} once it starts; effects using it render again when the cleaned media lands.` };
}

async function applyEditPlan({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const base = uint(args.base_rev);
  if (base === null) throw new Error("base_rev is required");
  if (!Array.isArray(args.operations)) throw new Error("operations must be a list");
  const operations = args.operations as Json[];
  const frames = reviewFrames(args.review_frames);
  const current = app.store.checkout(projectId);
  if (current === null) throw new Error("project vanished");
  // What the agent read at `base` (its own writes since included); the project as it is now, before the plan.
  const was = seen.get(projectId)?.find((one) => one.rev === base);
  /** Set when changes it hasn't read went in between: what it knows after is what it read with its plan on top. */
  let unread: Project | null = null;
  const before = app.store.get(projectId)?.project ?? null;
  if (current.rev !== base && was === undefined) {
    throw new Error(`revision conflict: expected ${base}, current ${current.rev}; nothing saved; refresh get_edit_context`);
  }
  const project = current.project;
  timeProfileLines(app, project, operations);
  hearWords(app, project, operations);
  await Promise.all(
    operations.map(async (operation) => {
      if (typeof operation !== "object" || operation === null) return;
      const given = operation as { op?: unknown; shots?: unknown };
      if (given.op === "cover_cut_in" && Array.isArray(given.shots)) await cutin.trimOpeningGlimpses(project, given.shots);
    }),
  );
  const [assets, house] = await planAssets(app, project, operations);
  const spans = clipSpans(project);
  const applied = diag.timeOn("agent", "plan: apply and validate", projectId, () =>
    editPlan.applyWith(project, operations, assets),
  );
  // Changed since the agent read it (by hand, by another tool, in the background): the plan goes on the newer
  // version unless it changes something that changed (media and sound changes never stop it).
  if (was !== undefined && before !== null && was.project !== before) {
    const background = onlyMediaChanged(was.project, before) || onlySoundChanged(was.project, before);
    const clash = background ? [] : patches.overlap(patches.diff(was.project, before), patches.diff(before, project));
    if (!background) unread = was.project;
    if (clash.length > 0) throw new Error(revisionConflict(base, current.rev, clash));
    if (current.rev !== base) diag.info("agent", `${projectId}: the plan on rev ${base} goes on rev ${current.rev} (${background ? "only media files or sounds" : "nothing it changes"} changed between)`);
  }
  const dryRun = bool(args.dry_run) ?? false;
  // Refused in a dry run as the save would refuse it (store.ts: the agent's clips never take a cleaned strip's name).
  const reserved = reservedNameRefusal(before, project);
  if (reserved !== null) throw new Error(`${reserved} Nothing saved.`);
  const audit = scopedAudit(await auditedGently(app, project, null), changedSpan(spans, clipSpans(project)), fpsOf(project));
  let saved: { rev: number; project: Project };
  if (dryRun) {
    saved = { rev: current.rev, project };
  } else {
    try {
      const { landed, on, knows } = await savePlan(app, projectId, { rev: current.rev, project: before ?? project }, unread, project, base);
      saved = landed;
      try {
        showAgent(knows === on ? landed : { rev: landed.rev, project: patches.apply(knows, patches.diff(on, landed.project)) });
      } catch (error) {
        // The plan is saved; it only doesn't fit over what the agent read (tracks or clips reordered by hand since):
        // never a failed plan for a saved one, which the agent would send again.
        diag.warn("agent", `${projectId}: noting the plan over what the agent read: ${diag.messageOf(error)}`);
      }
    } catch (error) {
      if (!(error instanceof UpdateError)) throw error;
      switch (error.kind) {
        case "not_found":
          throw new Error("project was deleted; nothing saved");
        case "conflict":
          throw new Error(`revision conflict: current ${error.live?.rev ?? "?"}; nothing saved`);
        default:
          throw new Error(error.message);
      }
    }
  }
  let smoothing: string[] = [];
  if (!dryRun) {
    houseMediaSaved(app, house);
    smoothing = hooks.smoothInBackground(app, projectId, applied.smooth);
  }
  // Footage this plan moved past where it was cleaned is cleaned again once the edit settles (clean.ts `follow`, a
  // minute). Said now, never silently left showing the pre-clean pixels (#148).
  const recleaning = dryRun ? {} : recleaningNote(before, saved.project);
  const report = {
    rev: saved.rev,
    saved: !dryRun,
    results: applied.results,
    ...(applied.separated.length > 0
      ? { moved_to_own_track: `${applied.separated.join(", ")} overlapped another clip on its track, so each went onto a track of its own just above` }
      : {}),
    ...(applied.bound.length > 0
      ? { moving_with_picture: `${applied.bound.join(", ")} blur part of a picture that moves, so each now moves with it (parent) and stops at its edges` }
      : {}),
    ...(applied.zoomCapped.length > 0
      ? { zoom_capped: applied.zoomCapped.map((one) => `${one.clip} ×${one.from} → ×${one.to} (its source's resolution holds no closer)`) }
      : {}),
    audit,
    smoothing_started: smoothing,
    ...recleaning,
    ...background(projectId),
  };
  const input: ProjectInput = dryRun ? { json: jsonForSerde(saved.project) } : { ref: { id: projectId, rev: saved.rev } };
  return withReview(app, saved.project, input, frames, report);
}

/** How many times a plan's save goes on over Edit's own saves landing while it's made, before it's said as a conflict. */
export const PLAN_SAVE_TRIES = 8;

/**
 * A plan's save, made on `read` (the project as it was when the plan was applied to it): when another save landed in
 * between, the plan goes on the newer version as long as it changes nothing that one changed, again as often as one
 * lands, up to `PLAN_SAVE_TRIES`. Dec 5, #76: a plan is applied, its pictures made and the edit audited between its read
 * and its save, seconds in which effect renders and removal pieces landing every few seconds saved the project, so the
 * save at the read's revision lost ("the background saves keep winning the race") and the agents placed their blurs
 * with batched add_clip instead. Answers the save, the project it went on (`on`) and what the agent knows of that one
 * (`knows`: Edit's own work it takes along as `agentView.background` does; a person's change stays unread, from
 * `unread`, what it read when a person had changed things before the plan).
 */
async function savePlan(app: App, projectId: string, read: { rev: number; project: Project }, unread: Project | null, planned: Project, base: number): Promise<{ landed: Live; on: Project; knows: Project }> {
  let on = read;
  let project = planned;
  let knows = unread ?? read.project;
  for (let tries = 1; ; tries++) {
    try {
      return { landed: await app.store.replace(projectId, on.rev, project, ORIGIN), on: on.project, knows };
    } catch (error) {
      if (!(error instanceof UpdateError) || error.kind !== "conflict" || tries >= PLAN_SAVE_TRIES) throw error;
      const now = app.store.get(projectId);
      if (now === null) throw error;
      const between = patches.diff(on.project, now.project);
      const mine = patches.diff(on.project, project);
      const background = onlyMediaChanged(on.project, now.project) || onlySoundChanged(on.project, now.project);
      const clash = background ? [] : patches.overlap(between, mine);
      if (clash.length > 0) throw new Error(revisionConflict(base, now.rev, clash));
      // Its own copy: what's saved is held frozen, and saving lays the house rules on it in place.
      const next = structuredClone(patches.apply(now.project, mine)) as Project;
      // Ids handed out on both sides: the next is past either's.
      next.next_id = Math.max(now.project.next_id, project.next_id);
      // Edit's own work, the agent takes along; anything else it hasn't read stays unread.
      if (background) knows = knows === on.project ? now.project : patches.apply(knows, between);
      diag.info("agent", `${projectId}: the plan on rev ${base} goes on rev ${now.rev}, saved meanwhile (${background ? "only media files or sounds" : "nothing it changes"})`);
      on = now;
      project = next;
    }
  }
}

/** Each clip's place and contents, to see what a plan changed. */
export function clipSpans(project: Project): Map<string, [number, number, string]> {
  return new Map(project.clips.map((clip) => [clip.id, [clip.start, clip.start + clip.duration, JSON.stringify(clip)]]));
}

/** The frames a plan touched: every clip added, removed or changed, where it was and where it is. */
export function changedSpan(before: Map<string, [number, number, string]>, after: Map<string, [number, number, string]>): [number, number] | null {
  let from = Infinity;
  let to = -Infinity;
  const take = (span: [number, number, string] | undefined) => {
    if (span === undefined) return;
    from = Math.min(from, span[0]);
    to = Math.max(to, span[1]);
  };
  for (const [id, was] of before) if (after.get(id)?.[2] !== was[2]) { take(was); take(after.get(id)); }
  for (const [id, now] of after) if (!before.has(id)) take(now);
  return from === Infinity ? null : [from, to];
}

/**
 * A plan's audit: the issues where it worked in full, the rest counted by
 * kind. The whole audit after every plan (44 KB on the horror run of Nov 9:
 * 26 unused note links, 19 uncovered stretches, 18 strips…) filled the
 * agent's context: it was compacted 40 times in two hours, every minute by
 * the end, and stopped with the edit half done. review_edit has them all.
 */
export function scopedAudit(audit: Args, span: [number, number] | null, fps: number): Args {
  const issues = Array.isArray(audit.issues) ? (audit.issues as Args[]) : [];
  const margin = Math.round(fps * 2);
  const near = (issue: Args): boolean => {
    if (span === null) return false;
    const points = ["at", "start", "end", "frame"].map((key) => issue[key]).filter((one): one is number => typeof one === "number");
    if (points.length === 0) return false;
    const from = Math.min(...points);
    const to = Math.max(...points);
    return from <= span[1] + margin && to >= span[0] - margin;
  };
  const here = issues.filter(near);
  const elsewhere: Record<string, number> = {};
  for (const issue of issues) if (!near(issue)) elsewhere[String(issue.kind)] = (elsewhere[String(issue.kind)] ?? 0) + 1;
  return {
    ...audit,
    issues: here,
    ...(Object.keys(elsewhere).length > 0 ? { elsewhere, elsewhere_note: "issues away from what this plan changed, counted by kind: review_edit lists each" } : {}),
  };
}

async function reviewEdit({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const frames = reviewFrames(args.frames);
  const found = showAgent(live(app, projectId), true);
  const report = {
    rev: found.rev,
    audit: await auditedGently(app, found.project, found.rev),
    subtitle_coverage: hooks.subtitleCoverage(found.project, cachedTranscripts(app, found.project, true)),
    smoothing: hooks.smoothingPending(projectId, found.project),
    ...background(projectId),
  };
  return withReview(app, found.project, { ref: { id: projectId, rev: found.rev } }, frames, report);
}

/**
 * The project as JSON, compact and within the context budget: a project too
 * big to send whole (1–2 MB on a long edit, cut off by the model's client
 * long before the end) gives its clips in timeline order up to the budget and
 * says where to carry on. `start` / `end` (seconds) narrow the clips to a span.
 */
function getProject({ app, args, projectId }: ToolCall): Content[] {
  const found = showAgent(live(app, projectId), true);
  const project = found.project;
  const labels: Record<string, string | null> = {};
  for (const track of project.tracks) labels[track.id] = trackLabel(project, track.id);
  const total = durationOf(project);
  const fps = fpsOf(project);
  const from = num(args.start);
  const to = num(args.end);
  const first = from === null ? -Infinity : round(from * fps);
  const last = to === null ? Infinity : round(to * fps);
  const clips = project.clips.filter((clip) => clip.start < last && clip.start + clip.duration > first);
  const head: Record<string, unknown> = {
    rev: found.rev,
    duration_frames: total,
    duration_seconds: total / fps,
    track_labels: labels,
    sections: onLive(found, (input) => native().sections(input)),
    smoothing: hooks.smoothingPending(projectId, project),
    ...background(projectId),
  };
  const whole = stableStringify({ ...head, project: { ...project, clips } });
  if (whole.length <= BUDGET) return text(whole);
  // Clips in timeline order while they fit beside everything else.
  let room = BUDGET - stableStringify({ ...head, project: { ...project, clips: [] } }).length;
  const ordered = [...clips].sort((a, b) => a.start - b.start);
  const shown: typeof clips = [];
  for (const clip of ordered) {
    room -= stableStringify(clip).length + 1;
    if (room < 0 && shown.length > 0) break;
    shown.push(clip);
  }
  const next = ordered[shown.length];
  head.clips_shown = {
    shown: shown.length,
    of: clips.length,
    next_start_seconds: next === undefined ? null : next.start / fps,
    note: "The project is too big to send whole: call again with start (seconds) for the clips after these, or use get_edit_context.",
  };
  return text(stableStringify({ ...head, project: { ...project, clips: shown } }));
}

async function addClip({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const given = args.clip;
  if (typeof given !== "object" || given === null || Array.isArray(given)) throw new Error("clip must be an object");
  const [, clipId] = await app.store.update(projectId, ORIGIN, (project) => {
    const fields = { ...(given as Args) };
    const id = freshId(project, "c");
    fields.id = id;
    const kind = fields.type === "audio" ? "audio" : "video";
    const number = (key: string, fallback: number) => int(fields[key]) ?? fallback;
    // Left out (the M1 trial, Nov 22: "missing field `duration`", right on the agent's retry): footage or sound runs
    // to its media's end; anything else is told what to give.
    if (fields.duration === undefined) {
      const media = project.media.find((one) => one.id === fields.media);
      const speed = typeof fields.speed === "number" && fields.speed > 0 ? fields.speed : 1;
      const from = typeof fields.source_in === "number" ? fields.source_in : 0;
      const frames = media !== undefined && media.kind !== "image" && media.duration > from ? Math.floor(((media.duration - from) / speed) * fpsOf(project) + 1e-4) : 0;
      if (frames < 1) throw new Error("duration is required here: the clip's length in frames at the edit's fps (only a clip of footage or sound can leave it out, to run to its media's end)");
      fields.duration = frames;
    }
    const track = str(fields.track);
    if (track === "new") {
      fields.track = addTrack(project, kind);
    } else if (track === null) {
      const start = number("start", 0);
      const parent = kind === "video" && typeof fields.parent === "string" ? project.clips.find((clip) => clip.id === fields.parent) : undefined;
      // Laid over a shot (a blur bound to it): just above that shot, wherever it is, not the lowest free track (#77).
      fields.track = parent !== undefined && parent.type === "video" ? trackAbove(project, parent, start, start + number("duration", 1)) : freeTrack(project, kind, start, start + number("duration", 1));
    }
    // `sound: true`: its sound comes with it, linked (edit_plan.ts `withSound`); the sound a picture already carries is that one, not a second copy.
    const asked = fields.sound === true;
    delete fields.sound;
    const carried = fields.type === "audio" ? editPlan.soundOf(project, fields) : undefined;
    if (carried !== undefined) return [carried.id, false, null, true, null] as const;
    const adding = serde("clip: ", () => clipFrom(fields));
    const compounded = compoundedSlowdown(project, adding);
    if (compounded !== null) throw new Error(compounded);
    project.clips.push(adding);
    const capped = framing.capZoom(project, project.clips.at(-1)!);
    const sound = asked ? editPlan.withSound(project, project.clips.at(-1)!) : null;
    return [id, bindBlurs(project, [id]).length > 0, sound, false, capped] as const;
  });
  const [id, bound, sound, already, capped] = clipId;
  if (already) return text(`clip ${id} is already that picture's sound (it came with it), so nothing was added`);
  const silent = await silentNote(app, app.store.get(projectId)?.project ?? null, sound === null ? [id] : [id, sound.id]);
  const zoom = capped === null ? "" : ` (zoom capped at ×${capped.to}, what its source's resolution holds)`;
  return text(`added clip ${id}${sound === null ? "" : ` with its sound, clip ${sound.id} on ${sound.track}, linked to it`}${bound ? " (it blurs part of a picture that moves, so it moves with it and stops at its edges)" : ""}${zoom}${silent}`);
}

async function updateClip({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const clipId = str(args.clip_id);
  if (clipId === null) throw new Error("clip_id is required");
  const patch = args.patch ?? null;
  const zoomCapped: { current: framing.ZoomCap | null } = { current: null };
  await app.store.update(projectId, ORIGIN, (project) => {
    const index = project.clips.findIndex((clip) => clip.id === clipId);
    if (index < 0) throw new Error(`no clip ${clipId}`);
    const before = new Map([[clipId, editPlan.playKey(project.clips[index]!)]]);
    // {"track": "new"}: a track of its own (as add_clip's), what an overlap refusal says when no track is free there.
    const asked = objectOf(patch).track === "new" ? { ...objectOf(patch), track: addTrack(project, project.clips[index]!.type === "audio" ? "audio" : "video") } : patch;
    const value = mergeClip(structuredClone(project.clips[index]!) as unknown as Args, structuredClone(asked));
    if (typeof value === "object" && value !== null && !Array.isArray(value)) value.id = clipId;
    const next = serde("patched clip is invalid: ", () => clipFrom(value));
    const compounded = compoundedSlowdown(project, next, project.clips[index]);
    if (compounded !== null) throw new Error(compounded);
    project.clips[index] = next;
    zoomCapped.current = framing.capZoom(project, project.clips[index]!);
    const short = editPlan.runsOut({ ...project, clips: [project.clips[index]!] }, before);
    if (short !== null) throw new Error(short);
    if (touchesPeople(objectOf(patch))) editPlan.hooks.oneColourPerPerson(project);
    bindBlurs(project, [clipId]);
  });
  const after = app.store.get(projectId)?.project ?? null;
  const clip = after?.clips.find((own) => own.id === clipId) ?? null;
  // A raw patch moves only this clip, so a J- or L-cut can be made: said when its linked picture or sound stayed
  // where it was (the Mac's check, Nov 11: a kept clip lengthened in picture left its sound, which is what's heard).
  const timing = ["start", "duration", "source_in", "speed"].filter((field) => field in objectOf(patch));
  const partners = after === null || timing.length === 0 ? [] : linkedWith(after, clipId);
  const note = partners.length === 0 ? "" : ` (its linked ${partners.join(", ")} kept its own ${timing.join(", ")}: patch it too, or use set_in_out or extend_clip, which move both)`;
  const silent = await silentNote(app, after, [clipId]);
  // serde_json::to_string of the clip: its fields in their own order.
  const zoom = zoomCapped.current === null ? "" : ` (zoom capped at ×${zoomCapped.current.to}, what its source's resolution holds)`;
  return text(`updated ${clipId}: ${JSON.stringify(clip)}${note}${zoom}${silent}`);
}

const objectOf = (value: unknown): Args =>
  typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Args) : {};

/** The person key a text clip now belongs to (its label, or a Repack subtitle/quote name). */
function clipWordsKey(clip: Clip): string | null {
  if (clip.type !== "text") return null;
  if (typeof clip.style?.label?.text === "string" && clip.style.label.text.trim() !== "") return personKey(clip.style.label.text);
  const name = clip.name ?? "";
  if (name.startsWith(SUBTITLE_PREFIX)) return personKey(name.slice(SUBTITLE_PREFIX.length));
  if (name.startsWith(QUOTE_PREFIX)) return personKey(name.slice(QUOTE_PREFIX.length));
  return null;
}

/** The person key a patch would relabel clips to, when it relabels them. */
function relabelKeyOf(patch: Args): string | null {
  const style = objectOf(patch.style);
  const label = objectOf(style.label);
  if (typeof label.text === "string" && label.text.trim() !== "") return personKey(label.text);
  if (typeof patch.name === "string") {
    if (patch.name.startsWith(SUBTITLE_PREFIX)) return personKey(patch.name.slice(SUBTITLE_PREFIX.length));
    if (patch.name.startsWith(QUOTE_PREFIX)) return personKey(patch.name.slice(QUOTE_PREFIX.length));
  }
  return null;
}

/** Every key a cast person answers to (label, transcript name, full name or id). */
function castKeys(person: NonNullable<Project["people"]>[number]): string[] {
  return [person.id, person.name, person.label ?? "", ...(person.names ?? [])].map((one) => personKey(one)).filter((one) => one !== "");
}

async function updateClips({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const beforeClips = app.store.get(projectId)?.project ?? null;
  // A person's role (the team's colour code goes by it): with person, the patch may be left out.
  const role = str(args.role);
  if (role !== null && !PERSON_ROLES.includes(role)) throw new Error(`role is one of ${PERSON_ROLES.join(", ")}`);
  if (role !== null && isNull(args.person)) throw new Error("role needs person: whose role it is");
  const patch = role !== null && args.patch === undefined ? {} : args.patch;
  if (typeof patch !== "object" || patch === null || Array.isArray(patch)) throw new Error("patch must be an object");
  const ids = isNull(args.clip_ids) ? null : strings(args.clip_ids);
  const label = str(args.label);
  const track = str(args.track);
  const who = str(args.person);
  if (ids === null && label === null && track === null && who === null) throw new Error("pick the clips: clip_ids, label, person or track");
  const zoomCapped: framing.ZoomCap[] = [];
  const [, [changed, people]] = await app.store.update(projectId, ORIGIN, (project) => {
    const before = new Map(project.clips.map((clip) => [clip.id, editPlan.playKey(clip)]));
    // A person of the cast, by id, name or label ("Officer:" or "Officer").
    let personId: string | null = null;
    if (who !== null) {
      const wanted = who.toLowerCase().replace(/:$/, "");
      const found = (project.people ?? []).find((one) =>
        [one.id, one.name, one.label ?? "", ...(one.names ?? [])].some((name) => name.toLowerCase().replace(/:$/, "") === wanted),
      );
      if (found === undefined) {
        const cast = (project.people ?? []).map((one) => one.label ?? one.name).join(", ");
        throw new Error(`no person ${who} in the cast${cast === "" ? "" : ` (${cast})`}`);
      }
      personId = found.id;
      if (role !== null) found.role = role;
    }
    const fps = fpsOf(project);
    const fromGiven = num(args.start);
    const toGiven = num(args.end);
    const from = fromGiven === null ? null : asInt(round(fromGiven * fps));
    const to = toGiven === null ? null : asInt(round(toGiven * fps));
    if (ids !== null) {
      const missing = ids.find((id) => clipOf(project, id) === undefined);
      if (missing !== undefined) throw new Error(`no clip ${missing}`);
    }
    const pickedBefore = project.clips.filter((clip) =>
      (ids === null || ids.includes(clip.id)) &&
      (track === null || clip.track === track) &&
      (from === null || clip.start >= from) &&
      (to === null || clip.start < to) &&
      (label === null || (clip.type === "text" && clip.style?.label?.text === label)) &&
      (personId === null || clip.person === personId),
    );
    const relabelled = relabelKeyOf(patch as Args);
    if (relabelled !== null && args.merge !== true) {
      const target = (project.people ?? []).find((person) => castKeys(person).includes(relabelled));
      if (target !== undefined) {
        const merging = new Map<string, string>();
        for (const clip of pickedBefore) {
          const key = clipWordsKey(clip);
          if (key === null || key === "" || key === relabelled) continue;
          const own = typeof clip.person === "string" ? (project.people ?? []).find((person) => person.id === clip.person) : undefined;
          if ((own !== undefined && own.id === target.id) || castKeys(target).includes(key)) continue;
          merging.set(key, own?.label ?? own?.name ?? key);
        }
        if (merging.size > 0) {
          const fromWho = [...merging.values()].slice(0, 4).join(", ");
          throw new Error(`relabel would merge ${fromWho} into ${target.label ?? target.name}; nothing changed. If they are the same person, call update_clips again with merge: true`);
        }
      }
    }
    const changed: string[] = [];
    const pickedNow = new Set(pickedBefore.map((clip) => clip.id));
    project.clips = project.clips.map((clip) => {
      const picked = pickedNow.has(clip.id);
      if (!picked) return clip;
      const value = mergeClip(structuredClone(clip) as unknown as Args, structuredClone(patch));
      value.id = clip.id;
      const next = serde(`patched ${clip.id} is invalid: `, () => clipFrom(value));
      const compounded = compoundedSlowdown(project, next, clip);
      if (compounded !== null) throw new Error(compounded);
      const capped = framing.capZoom(project, next);
      if (capped !== null) zoomCapped.push(capped);
      changed.push(clip.id);
      return next;
    });
    // A relabel or recolour: one colour per person, everywhere.
    const short = editPlan.runsOut(project, before);
    if (short !== null) throw new Error(short);
    const people = (touchesPeople(patch as Args) || role !== null) && changed.length > 0 ? editPlan.hooks.oneColourPerPerson(project) : null;
    return [changed, people] as const;
  });
  if (changed.length === 0) return text("no clips matched; nothing changed");
  // What the colour code is, said as it is: "one colour each, kept apart" had the agent recolouring people who share
  // a role's colour minutes apart, and each try put back (Woman Swears, Nov 30: reported as a bug, twice).
  const said =
    people === null
      ? ""
      : `\npeople (each in their role's colour everywhere; two share one only when their lines are never within ${PEOPLE_APART_MINUTES} minutes of each other, so never on screen near each other): ${stableStringify(people)}` +
        (asksColour(patch as Args) && Array.isArray(people) && people.some((one) => ((one as { recoloured?: number }).recoloured ?? 0) > 0)
          ? `\nA colour set by hand that isn't the person's role's goes back to it: that's the team's colour code, not a fault. For another colour, give the person another role (person + role).`
          : "");
  const after = app.store.get(projectId)?.project ?? null;
  const silent = await silentNote(app, after, changed);
  const recleaning = after === null ? {} : recleaningNote(beforeClips, after);
  const zoom = zoomCapped.length === 0 ? "" : ` (zoom capped on ${zoomCapped.map((one) => `${one.clip} at ×${one.to}`).join(", ")}, what each source's resolution holds)`;
  return text(`updated ${changed.length} clip(s): ${changed.join(", ")}${said}${zoom}${silent}${recleaning.cleaning_again === undefined ? "" : `
${recleaning.cleaning_again}`}`);
}

/** How far apart two people's lines must be to share a colour (people.ts), in minutes. */
const PEOPLE_APART_MINUTES = APART_IN_TIME / 60;

/** The roles a person can have (speakers.ts's, which the colour code goes by). */
const PERSON_ROLES = ["officer", "leader", "suspect", "victim", "witness", "medic", "bystander", "other"];

async function coverCutIn(call: ToolCall): Promise<Content[]> {
  const { app, args, projectId } = call;
  // A desktop (or a picture, which goes on one) needs its pictures drawn and
  // brought in first: the plan does that, as one plan of this one operation.
  const project = live(app, projectId).project;
  const shots = Array.isArray(args.shots) ? args.shots : [];
  await cutin.trimOpeningGlimpses(project, shots);
  const screens = shots.some((shot) => {
    const given = typeof shot === "object" && shot !== null ? (shot as Record<string, unknown>) : {};
    return (typeof given.desktop === "object" && given.desktop !== null) || (typeof given.media === "string" && project.media.find((media) => media.id === given.media)?.kind === "image");
  });
  if (screens) {
    const { project_id: _id, ...operation } = args;
    void _id;
    return applyEditPlan({ ...call, args: { base_rev: live(app, projectId).rev, operations: [{ op: "cover_cut_in", ...operation }] } });
  }
  const [, [report, smooth]] = await app.store.update(projectId, ORIGIN, (project) => {
    const covered = cutin.cover(project, args);
    // Horror: tall reels over their own blurred copy, as after a plan.
    horrorLook.fillReels(project);
    horrorLook.mosaicCensors(project);
    horrorLook.textOnTop(project);
    horrorLook.soundEdges(project);
    horrorLook.groundsWithCards(project);
    // A lesson's shot scale never takes footage past what its source holds, as in a plan (#161: 1.3–2× on soft re-uploads).
    const capped = framing.capZooms(project);
    if (capped.length > 0) (covered[0] as Record<string, unknown>).zoom_capped = capped.map((one) => `${one.clip} ×${one.from} → ×${one.to} (its source's resolution holds no closer)`);
    return covered;
  });
  report.smoothing_started = hooks.smoothInBackground(app, projectId, smooth);
  Object.assign(report, background(projectId));
  return text(stableStringify(report, 2));
}

async function setInOut({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const fps = fpsOf(live(app, projectId).project);
  // Absent: left as it is; given but not a number (null): cleared.
  const frame = (key: string): number | null | undefined => {
    if (!(key in args)) return undefined;
    const seconds = num(args[key]);
    return seconds === null ? null : asInt(Math.max(round(seconds * fps), 0));
  };
  const [start, end] = [frame("in"), frame("out")];
  const [, span] = await app.store.update(projectId, ORIGIN, (project) => {
    if (start !== undefined) {
      if (start === null) delete project.mark_in;
      else project.mark_in = start;
    }
    if (end !== undefined) {
      if (end === null) delete project.mark_out;
      else project.mark_out = end;
    }
    return inOut(project);
  });
  if (span === null) return text("in and out points cleared");
  const [from, to] = span;
  const others = (live(app, projectId).project.ranges ?? []).length;
  return text(`in/out: ${fixed(from / fps, 2)}s to ${fixed(to / fps, 2)}s (${to - from} frames), marked to export as "In–out"${others > 0 ? `, with ${others} other marked stretch${others === 1 ? "" : "es"} (set_ranges [] clears those and this; set_ranges with only the ones to keep)` : ""}`);
}

async function deleteClips({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const ids = strings(args.clip_ids);
  const closeGap = bool(args.close_gap) ?? false;
  const dropFromScript = bool(args.drop_from_script) ?? false;
  const [, [removed, closed]] = await app.store.update(projectId, ORIGIN, (project) => {
    const gone = project.clips.filter((clip) => ids.includes(clip.id));
    project.clips = project.clips.filter((clip) => !ids.includes(clip.id));
    if (dropFromScript && project.script !== undefined && project.script !== null) {
      project.script.blocks = project.script.blocks.filter(
        (block) => !(block.kind === "narration" && typeof block.clip === "string" && ids.includes(block.clip)),
      );
    }
    return [gone.length, closeGap ? closeGaps(project, gone) : 0] as const;
  });
  return text(closed > 0 ? `deleted ${removed} clip(s); closed ${closed} frame(s) of gap` : `deleted ${removed} clip(s)`);
}

async function setKeyframes({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const clipId = str(args.clip_id);
  if (clipId === null) throw new Error("clip_id is required");
  const param = str(args.param);
  if (param === null) throw new Error("param is required");
  const keys = serde("keyframes: ", () => keyframesFrom(args.keyframes ?? null)).sort((a, b) => a.frame - b.frame);
  const params = native().animatableParams();
  const zoomCapped: { current: framing.ZoomCap | null } = { current: null };
  await app.store.update(projectId, ORIGIN, (project) => {
    const clip = clipOf(project, clipId);
    if (clip === undefined) throw new Error(`no clip ${clipId}`);
    const allowed = params[clip.type] ?? [];
    if (!allowed.includes(param)) throw new Error(`${param} is not animatable here; use one of ${allowed.join(", ")}`);
    const own = { ...(clip.keyframes ?? {}) };
    if (keys.length === 0) delete own[param];
    else own[param] = keys;
    editPlan.setKeyframes(clip, own);
    zoomCapped.current = framing.capZoom(project, clip);
  });
  return text(`set ${param} keyframes on ${clipId}${zoomCapped.current === null ? "" : ` (capped at ×${zoomCapped.current.to}, what its source's resolution holds)`}`);
}

async function importMedia({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const paths = strings(args.paths);
  const place = bool(args.place) ?? false;
  const [, added, errors] = await importPaths(app, projectId, paths, place, ORIGIN);
  return text(`imported media ${debugStrings(added)}${errors.length === 0 ? "" : `; errors: ${debugStrings(errors)}`}`);
}

async function removeMedia({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const ids = strings(args.media_ids);
  if (ids.length === 0) throw new Error("media_ids must list at least one media id");
  const [, removed] = await app.store.update(projectId, ORIGIN, (project) => {
    const missing = ids.filter((id) => !project.media.some((one) => one.id === id));
    if (missing.length > 0) throw new Error(`no media ${missing.join(", ")}`);
    const inUse = new Map<string, string[]>();
    for (const clip of project.clips) {
      if (!("media" in clip) || typeof clip.media !== "string" || !ids.includes(clip.media)) continue;
      const list = inUse.get(clip.media) ?? [];
      list.push(clip.id);
      inUse.set(clip.media, list);
    }
    // A language's voice-over take (languages.ts) plays in that language's edit.
    for (const [code, language] of Object.entries(project.languages ?? {})) {
      for (const [clip, entry] of Object.entries(language.clips)) {
        if (entry.media === undefined || !ids.includes(entry.media)) continue;
        inUse.set(entry.media, [...(inUse.get(entry.media) ?? []), `${clip} in ${code}`]);
      }
    }
    if (inUse.size > 0) {
      const detail = [...inUse.entries()].map(([id, clips]) => `${id} (clips: ${clips.slice(0, 5).join(", ")}${clips.length > 5 ? ", …" : ""})`).join("; ");
      throw new Error(`cannot remove media still used on the timeline: ${detail}. Delete those clips first.`);
    }
    const gone = new Set(ids);
    project.media = project.media.filter((one) => !gone.has(one.id));
    return ids;
  });
  return text(`removed ${removed.length} unused media item(s): ${removed.join(", ")}`);
}

async function stillFrame({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const mediaId = str(args.media_id);
  if (mediaId === null) throw new Error("media_id is required");
  const time = num(args.time);
  if (time === null) throw new Error("time is required");
  const found = live(app, projectId, "no such project");
  const media = found.project.media.find((own) => own.id === mediaId);
  if (media === undefined) throw new Error(`no media ${mediaId}`);
  if (!(time >= 0 && time <= media.duration)) throw new Error(`time must be 0 to ${fixed(media.duration, 2)} s`);
  // A region of the frame (a screenshot's thumbnail, avatar or post), in the media's own pixels.
  const crop = args.crop as { x?: unknown; y?: unknown; width?: unknown; height?: unknown } | undefined;
  let region: stills.Crop | null = null;
  if (crop !== undefined && crop !== null) {
    const [x, y, w, h] = [crop.x, crop.y, crop.width, crop.height].map((v) => (typeof v === "number" && Number.isFinite(v) ? Math.round(v) : NaN));
    if ([x, y, w, h].some((v) => Number.isNaN(v)) || x! < 0 || y! < 0 || w! < 8 || h! < 8 || x! + w! > (media.width || Infinity) + 1 || y! + h! > (media.height || Infinity) + 1) throw new Error("crop is {x,y,width,height} in the media's own pixels, inside the frame");
    region = { x: x!, y: y!, width: w!, height: h! };
  }
  // Named with where it's from, so a clean of that footage grabs it again from the cleaned copy (stills.ts).
  const still = await stills.grabStill(app, projectId, media, time, stills.stillLabel(str(args.name) ?? "still"), region, ORIGIN);
  return text(`saved the frame at ${fixed(time, 2)} s as image media ${still}`);
}

async function markersTool({ app, args, projectId }: ToolCall): Promise<Content[]> {
  if (isNull(args.add) && isNull(args.remove)) {
    return text(stableStringify({ markers: markers.listing(live(app, projectId).project, null) }));
  }
  const [, report] = await app.store.update(projectId, ORIGIN, (project) => markers.edit(project, args));
  return text(stableStringify(report));
}

async function addSoundEffect({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const name = str(args.sound);
  if (name === null) throw new Error("sound is required");
  const sound = sfx.find(name);
  if (sound === undefined) throw new Error(`no sound ${name}; use one of ${sfx.names().join(", ")}`);
  const times = soundTimes(app.store, projectId, args);
  const volumeDb = f32(num(args.volume_db) ?? 0);
  const path = sfx.path(app.store.home, sound);
  const [, added, errors] = await importPaths(app, projectId, [path], false, ORIGIN);
  const mediaId = added[0];
  if (mediaId === undefined) throw new Error(`couldn't import ${name}: ${debugStrings(errors)}`);
  const placed = await placeSound(app.store, projectId, mediaId, name, sfx.markers(sound), times, {
    volume_db: volumeDb,
    seconds: null,
    lead: null,
    fade_out: 0,
    color: "yellow",
  });
  return text(placed);
}

/**
 * When a project was first refused a cut of most of its edit (bigCut), and
 * so from when the person's answer counts: their words from before it are
 * the ones it was refused on.
 */
const bigCutAsked = new Map<string, number>();
/** How long a refusal stands: an answer an hour on is to something else. */
const BIG_CUT_ASK_MS = 60 * 60_000;

/**
 * Refuses taking out more than half the edit in one go until the person has
 * said so after being asked (Sphe, Nov 13: "Just have those in and out
 * points that I said, and then remove the rest on this timeline" meant the
 * other marked stretches; the agent deleted 34 of the edit's 34.5 minutes
 * without asking). `asked`, the person's answer quoted, must be in a message
 * of theirs sent after the first refusal.
 */
function bigCut(app: ToolCall["app"], projectId: string, project: Project, frames: number, asked: unknown): void {
  // A Short starts as its whole source and is cut down to a minute: its workflow takes out most of it at once.
  if (addons.has(project, "short-form")) return;
  const length = durationOf(project);
  if (length <= 0 || frames * 2 <= length) return;
  const fps = fpsOf(project);
  const now = Date.now();
  const since = bigCutAsked.get(projectId);
  const from = since !== undefined && now - since < BIG_CUT_ASK_MS ? since : now;
  bigCutAsked.set(projectId, from);
  const entries = (seams.agentPanel(app).turn?.(projectId).entries ?? []) as readonly Entry[];
  const theirs = entries.filter((entry) => entry.at >= from);
  // Their answer may be a word ("yes", "do it"): as a whole message of theirs, it counts.
  const whole = (entry: Entry) => entry.kind === "user" && typeof asked === "string" && squash(entry.text) !== "" && squash(entry.text) === squash(asked);
  if (typeof asked === "string" && (personSaid(theirs, asked) || theirs.some(whole))) return;
  throw new Error(
    `This takes out ${fixed(frames / fps / 60, 1)} of the edit's ${fixed(length / fps / 60, 1)} minutes. Ask the person first, in plain words, what would go (and what the request might mean instead), and end your turn; ` +
      `once they've answered, call again with asked: their answer, quoted from their message.` +
      (typeof asked === "string" ? ` ("${asked}" isn't in a message of theirs since you were first refused.)` : ""),
  );
}

async function removeTime({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const fps = fpsOf(live(app, projectId).project);
  const frame = (key: string) => {
    const seconds = num(args[key]);
    if (seconds === null || !Number.isFinite(seconds) || seconds < 0) throw new Error(`${key} is required (seconds)`);
    return asInt(round(seconds * fps));
  };
  const [start, end] = [frame("start"), frame("end")];
  if (end <= start) throw new Error("end must come after start");
  {
    const project = live(app, projectId).project;
    bigCut(app, projectId, project, Math.min(end, durationOf(project)) - start, args.asked);
  }
  const [, done] = await app.store.update(projectId, ORIGIN, (project) => cutTime(project, start, end));
  return text(
    `removed ${fixed(done.frames / fps, 2)}s at ${fixed(start / fps, 2)}s: ${done.cut} clip(s) cut, ${done.deleted} deleted, ${done.moved} moved`,
  );
}

/** The most a word's cut is lengthened by: past it, the transcriber's word times are wrong, not the cut. */
const MOST_ADDED = 1.0;
/** The most put back before or after a voice-over for the narrator's words it cut off (a phrase). */
const MOST_NARRATION = 2.5;

/**
 * Lengthens footage cut inside a word (the audit's cut_mid_word) by putting
 * time into the timeline there (insertTime): an out point plays on to the end
 * of the word, an in point starts before it, its linked picture or sound with
 * it, and everything after moves on (subtitles, B-roll, the narration, the
 * music). The agent could only cut time: "the editing tools have no way to
 * insert time", and the holdout kept 7 clipped words.
 */
async function extendClip({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const found = live(app, projectId);
  const fps = fpsOf(found.project);
  const given = Array.isArray(args.clips) ? args.clips.filter((one): one is string => typeof one === "string") : str(args.clip) !== null ? [str(args.clip)!] : null;
  const side = str(args.side);
  if (side !== null && side !== "in" && side !== "out") throw new Error("side is in or out");
  const seconds = num(args.seconds);
  if (seconds !== null && !(seconds > 0 && seconds <= MOST_ADDED)) throw new Error(`seconds: more than 0, at most ${MOST_ADDED}`);
  const heard = cachedTranscripts(app, found.project, false);
  // Each cut to lengthen: the clip, its side and the source second to reach.
  const wordCuts = (project: Project) => [...(hooks.cutMidWord(project, heard) as Args[]), ...(hooks.narrationCutOff(project, heard) as Args[])];
  const flagged = wordCuts(found.project).filter((issue) => typeof issue.clip === "string");
  // Narration cut off a whole phrase can need more than a clipped word does.
  const narrationCut = new Set(flagged.filter((issue) => issue.kind === "narration_cut_off").map((issue) => `${String(issue.clip)}|${issue.side === "in" ? "in" : "out"}`));
  const wanted = new Map<string, { clip: string; side: "in" | "out"; to: number | null }>();
  for (const issue of flagged) {
    const clip = issue.clip as string;
    const own = issue.side === "in" ? "in" : "out";
    if (given !== null && !given.includes(clip) && !given.some((id) => linkedWith(found.project, id).includes(clip))) continue;
    if (side !== null && side !== own) continue;
    const to = own === "out" ? num(issue.word_ends) : num(issue.word_starts);
    const key = `${clip}|${own}`;
    const was = wanted.get(key);
    const reach = to === null ? null : own === "out" ? Math.max(to, was?.to ?? to) : Math.min(to, was?.to ?? to);
    wanted.set(key, { clip, side: own, to: reach });
  }
  for (const id of given ?? []) {
    const clip = clipOf(found.project, id);
    if (clip === undefined) throw new Error(`no clip ${id}`);
    const sound = clip.type === "audio" ? clip : linkedWith(found.project, id).map((other) => clipOf(found.project, other)).find((other) => other?.type === "audio");
    const own = side ?? "out";
    if (sound !== undefined && seconds !== null && !wanted.has(`${sound.id}|${own}`)) wanted.set(`${sound.id}|${own}`, { clip: sound.id, side: own, to: null });
  }
  if (wanted.size === 0) return text(given === null ? "no cut clips a word" : "no cut of those clips clips a word (give seconds to lengthen one anyway)");
  const [, report] = await app.store.update(projectId, ORIGIN, (project) => {
    const done: Args[] = [];
    // Latest first: putting time in later never moves an earlier cut.
    const cuts = [...wanted.values()]
      .map((want) => ({ ...want, own: clipOf(project, want.clip) }))
      .filter((want): want is typeof want & { own: Extract<Clip, { type: "audio" }> } => want.own?.type === "audio")
      .sort((a, b) => (b.side === "out" ? clipEnd(b.own) : b.own.start) - (a.side === "out" ? clipEnd(a.own) : a.own.start));
    for (const cut of cuts) {
      const clip = cut.own;
      const media = project.media.find((one) => one.id === clip.media);
      const at = cut.side === "out" ? clipEnd(clip) : clip.start;
      const pair = new Set([clip.id, ...linkedWith(project, clip.id)]);
      let added = 0;
      let moved = 0;
      let lengthened = 0;
      let skipped: string | null = null;
      // A beat past the word's last sound (or before its first); then, while
      // the next word is already under way there (talk running on), on to
      // its end, so the cut lands in a pause.
      let reach = cut.to;
      for (let pass = 0; pass < 4; pass++) {
        const sourceEnd = clip.source_in + (clip.duration / fps) * clip.speed;
        const needed = pass === 0 && seconds !== null ? seconds : reach === null ? 0 : cut.side === "out" ? reach + 0.05 - sourceEnd : clip.source_in - (reach - 0.05);
        const room = cut.side === "out" ? (media?.duration ?? Number.POSITIVE_INFINITY) - sourceEnd : clip.source_in;
        if (added + needed > (narrationCut.has(`${clip.id}|${cut.side}`) ? MOST_NARRATION : MOST_ADDED)) {
          skipped = added === 0 ? `the word runs ${fixed(needed, 2)}s past the cut: its times are off, not the cut` : null;
          break;
        }
        const frames = Math.ceil((Math.min(needed, room) / clip.speed) * fps);
        if (frames <= 0) {
          if (added === 0) skipped = "no source left past the cut";
          break;
        }
        const result = insertTime(project, cut.side === "out" ? clipEnd(clip) : clip.start, frames, cut.side === "out" ? pair : new Set(), cut.side === "in" ? pair : new Set());
        added += frames / fps;
        moved = Math.max(moved, result.moved);
        lengthened = Math.max(lengthened, result.lengthened);
        const still = wordCuts(project).filter((issue) => issue.clip === clip.id && issue.side === cut.side);
        if (still.length === 0) break;
        const times = still.map((issue) => num(cut.side === "out" ? issue.word_ends : issue.word_starts)).filter((time): time is number => time !== null);
        if (times.length === 0) break;
        reach = cut.side === "out" ? Math.max(...times) : Math.min(...times);
      }
      if (skipped !== null) done.push({ clip: clip.id, side: cut.side, skipped });
      else if (added > 0) done.push({ clip: clip.id, side: cut.side, at: fixed(at / fps, 2), added_seconds: fixed(added, 2), moved, lengthened });
    }
    return done;
  });
  const added = report.reduce((sum, one) => sum + (typeof one.added_seconds === "string" ? Number(one.added_seconds) : 0), 0);
  // The words now heard there need their subtitles and mutes (a house word among them).
  // Each cut's place now (the time put in before it moved it on), earliest first.
  const made = report.filter((one) => typeof one.at === "string").map((one) => [Number(one.at), Number(one.added_seconds)] as [number, number]);
  const spans = made
    .map(([at, more]) => [at + made.filter(([other]) => other < at).reduce((sum, [, longer]) => sum + longer, 0), more] as [number, number])
    .sort((a, b) => a[0] - b[0])
    .map(([at, more]) => `${fixed(Math.max(at - 3, 0), 2)}–${fixed(at + more + 3, 2)}s`);
  return text(
    stableStringify({
      cuts: report,
      timeline_longer_by_seconds: fixed(added, 2),
      ...(spans.length > 0 ? { then: `add_subtitles over each span (${spans.join(", ")}), then mute_house_words over the whole timeline` } : {}),
    }),
  );
}

/** The clips linked with `id` (its picture or sound), not itself. */
function linkedWith(project: Project, id: string): string[] {
  const link = clipOf(project, id)?.link;
  if (link === undefined || link === null) return [];
  return project.clips.filter((clip) => clip.link === link && clip.id !== id).map((clip) => clip.id);
}

/**
 * The clips and tracks this turn itself touched. Inside an agent turn, its trace span starts it; outside one
 * (`edit tool tidy_tracks`, a test), the contiguous latest run of agent changes is the closest scope there is.
 * Touched clips come from the patch ids, so a clip moved by hand counts even when its own content is unchanged.
 */
function tidyScope(app: App, projectId: string): { clips: Set<string>; tracks: Set<string> } {
  const all = changes.changesOf(app, projectId);
  const turn = trace.find("turn", projectId);
  let entries = all.filter((one) => one.by === "agent");
  if (turn !== null) {
    entries = entries.filter((one) => one.at >= turn.start - 1000);
  } else {
    let last = entries.length;
    for (let index = all.length - 1; index >= 0; index--) {
      if (all[index]!.by !== "agent") {
        last = index + 1;
        break;
      }
      if (index === 0) last = 0;
    }
    entries = all.slice(last).filter((one) => one.by === "agent");
  }
  const clips = new Set<string>();
  const tracks = new Set<string>();
  for (const entry of entries) {
    for (const touched of entry.touched) if (touched.startsWith("clips:")) clips.add(touched.slice("clips:".length));
    for (const track of entry.tracks ?? []) tracks.add(track);
  }
  return { clips, tracks };
}

async function tidyTracksTool({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const everything = args.move_others === true;
  const scope = tidyScope(app, projectId);
  const [, [moved, removed]] = await app.store.update(projectId, ORIGIN, (project) =>
    everything
      ? tidyTracks(project)
      : tidyTracks(
          project,
          (clip) => scope.clips.has(clip.id),
          (track) => scope.tracks.has(track.id),
        ),
  );
  const limited = everything ? "" : `; clips and empty tracks this turn didn't add or change were left where they were (move_others: true packs the whole edit)`;
  const nothing = !everything && moved === 0 && removed === 0 && scope.clips.size === 0 && scope.tracks.size === 0 ? " — no clips or tracks from this turn to tidy" : "";
  return text(`moved ${moved} clip(s) down, removed ${removed} empty track(s)${limited}${nothing}`);
}

/**
 * A contact sheet's layout from a tool's arguments: numbered cells with their
 * times, sized for the model's eyes by how many there are (the engine's
 * sheet.rs: 160 tokens and 140 a frame, at most 1,300; `detail: "fine"`,
 * twice that, for small text, plates and faces), the grid drawing the frames
 * largest unless `columns` is given.
 */
export function sheetSpec(args: Args, times: number[], count = times.length): SheetSpec {
  const columns = uint(args.columns);
  const fine = str(args.detail) === "fine";
  return {
    labels: times.map((_, index) => String(index + 1)),
    times,
    ...(fine ? { budget: native().sheetBudget(count, true) } : {}),
    ...(columns === null ? {} : { columns: clamp(columns, 1, 8) }),
  };
}

/** The longest render_frame or contact_sheet waits for the effects it shows (`wait_for_effects`) before drawing anyway. */
export const EFFECTS_WAIT = { ms: 10 * 60_000, briefMs: 20_000 };

/**
 * The effects shown at `frames` whose render isn't of their code yet: waited for first when asked (`wait_for_effects`:
 * those renders go ahead of every other, effects.ts `waitForRenders`), and said with the picture whatever is still not
 * drawn, with its progress and time left (Dec 1, #31: for 25 minutes the frames silently showed case-papers' cut-ins
 * without it).
 */
async function effectsShown(app: App, projectId: string, frames: readonly number[], wait: boolean, mostMs = EFFECTS_WAIT.ms): Promise<string | null> {
  if (frames.length === 0) return null;
  if (wait && effectRenders.pendingAt(app, projectId, frames).length > 0) {
    // One that fails or runs past the wait is said below, with the picture as it is.
    // Its turn's agent slot lent meanwhile (agent_slots.ts, #48).
    await whileWaiting(projectId, () => effectRenders.waitForRenders(app, projectId, mostMs, undefined, { frames }), "the effects' renders").catch(() => {});
  }
  return effectRenders.pendingLine(effectRenders.pendingAt(app, projectId, frames));
}


/** How long a look (render_frame, contact_sheet) reads footage that isn't on this machine from the cloud before it says so (#89). */
export const lookTiming = { awayMs: 60_000 };

/** The footage under `frames` that isn't on this machine: neither its file nor a whole copy of its preview here. */
export function footageAway(cache: string, project: Project, frames: readonly number[]): Media[] {
  const ids = new Set<string>();
  for (const clip of project.clips) {
    if (clip.type === "video" && frames.some((frame) => clip.start <= frame && frame < clipEnd(clip))) ids.add(clip.media);
  }
  return project.media.filter((media) => ids.has(media.id) && media.kind === "video" && !isFile(media.path) && !isFile(localPreviews.pathOf(cache, media)));
}

/**
 * A look at `frames`: as it comes when their footage is here; read from the cloud when it isn't, for `lookTiming`
 * at most, then said plainly with how to bring it here (the drawing goes on behind, warming what it read). Dec 4,
 * #89: `edit sheet` on a cloud project whose 88 originals were still coming down waited until its ten minutes ran out.
 */
export async function lookAt<T>(cache: string, project: Project, frames: readonly number[], work: () => Promise<T>): Promise<T> {
  const away = footageAway(cache, project, frames);
  if (away.length === 0) return work();
  const running = work();
  running.catch(() => undefined);
  let timer: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise<never>((_, reject) => {
    timer = setTimeout(() => {
      const names = away.slice(0, 3).map((media) => `“${media.name}”`).join(", ") + (away.length > 3 ? ` and ${away.length - 3} more` : "");
      reject(new Error(`the footage there (${names}) isn't on this machine yet, and reading it from the cloud took over ${Math.round(lookTiming.awayMs / 1000)} s: edit footage pull ${shortId(project.id)} --wait brings it here, then look again`));
    }, lookTiming.awayMs);
  });
  try {
    return await Promise.race([running, late]);
  } finally {
    clearTimeout(timer);
  }
}

async function renderFrame({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const base = live(app, projectId);
  const fps = fpsOf(base.project);
  const given = int(args.frame);
  const time = num(args.time);
  const frame = given ?? (time !== null ? asInt(Math.floor(time * fps)) : 0);
  const max = uint(args.max_size) ?? 960;
  // Their renders are waited for briefly first (the whole ten minutes when asked); an effect still not of its code is
  // then drawn live and the picture says so, never mistaken for the finished render (#150).
  await effectsShown(app, projectId, [frame], true, args.wait_for_effects === true ? EFFECTS_WAIT.ms : EFFECTS_WAIT.briefMs);
  const asked = { maxSide: max, priority: "agent", encode: "agent" } as const;
  let target = live(app, projectId);
  let markNote = "";
  let marked: Project | null = null;
  // The edit in another language (languages.ts), as its export draws it.
  const language = typeof args.language === "string" ? args.language.trim().toLowerCase() : "";
  if (language !== "" && language !== ORIGINAL) {
    if (target.project.languages?.[language] === undefined) throw new Error(`this edit isn't in "${language}" yet (translate_edit makes it)`);
    marked = inLanguage(target.project, language);
    target = { rev: target.rev, project: marked };
  }
  if (args.watermark === true) {
    if (typeof target.project.channel === "string" && target.project.channel !== "") await channels.refresh();
    const channel = channels.channelOf(target.project);
    const mark = channel === null ? undefined : channels.markFor(channel);
    if (mark === undefined) throw new Error("this project's channel has no watermark set (upload one with `edit channel <name> watermark <file>`)");
    const end = Math.max(frame + 1, durationOf(target.project), 1);
    marked = await channelMarks.addWatermark(app, app.store.cacheDir(), target.project, { start: 0, end }, mark);
    const shownHere = marked.clips.some((clip) => clip.track.startsWith(channelMarks.TRACK) && frame >= clip.start && frame < clip.start + clip.duration);
    target = { rev: target.rev, project: marked };
    markNote = shownHere ? " (with channel watermark)" : " (channel watermark: not shown at this frame — outside Story spans)";
  }
  const { drawn, images } = await lookAt(app.store.cacheDir(), target.project, [frame], async () => {
    const drawn = await effectFrames.render(app, target, [frame], asked);
    return {
      drawn,
      images:
        drawn?.images ??
        (marked !== null
          ? await native().renderFrames({ project: { json: jsonForSerde(marked) }, frames: [frame], ...asked })
          : await onLiveAsync(app, target, (project) => native().renderFrames({ project, frames: [frame], ...asked }))),
    };
  });
  const rendered = images[0];
  if (rendered === undefined) throw new Error("nothing was rendered");
  const said = effectFrames.note(drawn?.shown);
  return imageContent(rendered, `frame ${frame} (${fixed(frame / fps, 2)}s)${markNote}${said === null ? "" : `\n${said}`}`);
}

async function contactSheet({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const found = live(app, projectId);
  const fps = fpsOf(found.project);
  // Moments to set side by side, in the order given (before and after, two places a look repeats), or a stretch.
  const given = Array.isArray(args.times) ? (args.times as unknown[]).filter((one): one is number => typeof one === "number" && Number.isFinite(one) && one >= 0) : null;
  let frames: number[];
  if (given !== null && given.length > 0) {
    if (given.length > 24) throw new Error("times: at most 24 moments");
    frames = given.map((time) => asInt(Math.floor(time * fps)));
  } else {
    const start = num(args.start);
    if (start === null) throw new Error("start is required (or times, the moments to compare)");
    const endGiven = num(args.end);
    if (endGiven === null) throw new Error("end is required");
    const end = Math.max(endGiven, start);
    const count = clamp(uint(args.count) ?? 12, 1, 24);
    frames = Array.from({ length: count }, (_, index) => {
      const t = count === 1 ? start : start + ((end - start) * index) / (count - 1);
      return asInt(Math.floor(t * fps));
    });
  }
  const count = frames.length;
  // Their renders are waited for briefly first (the whole ten minutes when asked); an effect still not of its code is
  // then drawn live and the sheet says so, never mistaken for the finished render (#150).
  await effectsShown(app, projectId, frames, true, args.wait_for_effects === true ? EFFECTS_WAIT.ms : EFFECTS_WAIT.briefMs);
  const asked = { maxSide: native().SHEET_CELL, priority: "agent", encode: "agent", sheet: sheetSpec(args, frames.map((frame) => frame / fps)) } as const;
  const { drawn, sheet } = await lookAt(app.store.cacheDir(), live(app, projectId).project, frames, async () => {
    const drawn = await effectFrames.render(app, live(app, projectId), frames, asked);
    return { drawn, sheet: drawn?.images ?? (await onLiveAsync(app, live(app, projectId), (project) => native().renderFrames({ project, frames, ...asked }))) };
  });
  const rendered = sheet[0];
  if (rendered === undefined) throw new Error("nothing was rendered");
  const times = frames.map((frame) => `${fixed(frame / fps, 2)}s`);
  const said = effectFrames.note(drawn?.shown);
  return imageContent(rendered, `${count} frames, left-to-right then down: ${times.join(", ")}${said === null ? "" : `\n${said}`}`);
}

/**
 * One frame of every shot in a stretch, as the viewer sees it, with what's
 * said over it: so each picture can be judged against its line (the team,
 * N3on v1: "I'm not sure if the agent is able to verify its motion graphics
 * and B-roll here… There is no Houston highlights anything here").
 */
async function checkShots({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const found = live(app, projectId);
  const p = found.project; const fps = fpsOf(p);
  const start = num(args.start); const end = num(args.end);
  if (start === null || end === null || end <= start) throw new Error("start and end are required (timeline seconds)");
  if (end - start > 120) throw new Error("check at most 120 s at a time");
  const [from, to] = [Math.floor(start * fps), Math.ceil(end * fps)];
  const all = commentaryAudit.shots(p).filter((one) => one.to > from && one.from < to && one.to - one.from >= 4);
  if (all.length === 0) throw new Error("no pictures in that stretch");
  const picked = all.slice(0, 24);
  // The narration's words on the timeline, from the voice-overs' transcripts.
  const said: [number, string][] = [];
  const voices = new Set((p.script?.blocks ?? []).flatMap((b) => (b.kind === "narration" && b.voiceover ? [b.voiceover] : [])));
  for (const clip of p.clips) {
    if (clip.type !== "audio" || clip.start >= to || clipEnd(clip) <= from || !(voices.has(clip.id) || (clip.name ?? "").startsWith("Voice-over"))) continue;
    const media = p.media.find((own) => own.id === clip.media); if (media === undefined) continue;
    const heard = readTranscript(app.media.paths(media.path).transcript); if (heard === null) continue;
    const out = clip.source_in + (clip.duration / fps) * clip.speed;
    for (const word of heard.words) if (word.end > clip.source_in && word.start < out) said.push([clip.start + ((word.start - clip.source_in) / clip.speed) * fps, trim(word.text)]);
  }
  const middles = picked.map((one) => asInt(Math.floor((one.from + one.to) / 2)));
  const asked = { maxSide: native().SHEET_CELL, priority: "agent", encode: "agent", sheet: sheetSpec(args, middles.map((frame) => frame / fps)) } as const;
  // A graphic whose render isn't of its code yet drawn live in its shot (effect_frames.ts, #48).
  const drawn = await effectFrames.render(app, found, middles, asked);
  const sheet = drawn?.images ?? (await onLiveAsync(app, found, (project) => native().renderFrames({ project, frames: middles, ...asked })));
  const rendered = sheet[0]; if (rendered === undefined) throw new Error("nothing was rendered");
  const rows = picked.map((one, i) => {
    const c = p.clips.find((own) => own.id === one.id);
    const m = c?.type === "video" ? p.media.find((own) => own.id === c.media) : undefined;
    const words = said.filter(([at]) => at >= one.from && at < one.to).map(([, w]) => w).join(" ");
    return `${i + 1}. ${fixed(one.from / fps, 1)}–${fixed(one.to / fps, 1)}s ${one.id} ${c?.name ?? c?.type ?? ""}${m ? ` [${m.name}]` : ""}: ${words === "" ? "(no narration: its own sound or a pause)" : `"${words}"`}`;
  });
  const more = all.length > picked.length ? ` ${all.length - picked.length} more shots after these: check from ${fixed(picked[picked.length - 1]!.to / fps, 1)}s.` : "";
  return imageContent(rendered, `${picked.length} shots, left to right then down, each with what's said over it. For each: does the picture show the person, event or thing the words name? Replace any that don't (an empty place, the wrong person, a mark or caption that contradicts the line).${more}\n${rows.join("\n")}${effectFrames.note(drawn?.shown) === null ? "" : `\n${effectFrames.note(drawn?.shown)}`}`);
}

/**
 * Maps any timestamp inside frame `k` (`[k/fps, (k+1)/fps)`) to a seek time a quarter into frame `k`
 * so nearest-frame decoders (FFmpeg & AVFoundation) always return frame `k` rather than rounding to `k+1`.
 */
export function floorFrameTime(time: number, fps: number, duration = 0): number {
  if (!(fps > 0) || !Number.isFinite(time)) return Math.max(0, time);
  const clamped = Math.max(0, time);
  const maxFrame = duration > 0 ? Math.max(0, Math.ceil(duration * fps - 1e-6) - 1) : Number.POSITIVE_INFINITY;
  const k = Math.min(Math.floor(clamped * fps + 1e-6), maxFrame);
  return (k + 0.25) / fps;
}

async function lookAtMedia({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const found = live(app, projectId);
  const mediaId = str(args.media_id);
  const rawPath = str(args.path);
  let media: Media;
  let labelId: string;
  if (rawPath !== null && trim(rawPath) !== "") {
    if (reviewGuard.inReviewTurn(projectId)) {
      throw new Error("look_at_media with path isn't available while fixing review notes");
    }
    const file = resolvePath(expandHome(trim(rawPath)));
    if (!isFile(file)) throw new Error(`no file at ${file}`);
    const probed = await mediaProbe(file);
    media = {
      id: `file:${basename(file)}`,
      name: basename(file),
      path: file,
      kind: probed.kind,
      duration: probed.duration,
      width: probed.width,
      height: probed.height,
      fps: probed.fps,
      has_audio: probed.has_audio,
    };
    labelId = basename(file);
  } else {
    if (mediaId === null) throw new Error("media_id or path is required");
    const existing = found.project.media.find((own) => own.id === mediaId);
    if (existing === undefined) throw new Error(`no media ${mediaId}`);
    media = existing;
    labelId = mediaId;
  }
  const start = Math.max(num(args.start) ?? 0, 0);
  // Past the file's end, the decoder only said "failed to fill whole buffer" (Nov 9: 55–160 s asked of a
  // 53 s range imported from 0:27–1:20 of its video, timed by the video's own clock).
  const long = media.kind === "image" ? 0 : media.duration;
  if (long > 0 && start >= long) {
    throw new Error(`${labelId} is ${fixed(long, 2)} s long: start inside it (its seconds count from this file's own start; an imported range starts at 0, not at its place in the source video)`);
  }
  const end = long > 0 ? Math.min(num(args.end) ?? long, long) : num(args.end) ?? media.duration;
  const count = clamp(uint(args.count) ?? 12, 1, 24);
  if (args.zoom !== undefined && args.zoom !== null) return await zoomMedia(app, media, args, start, end);
  if (args.every_frame === true || str(args.detail) === "full" || Array.isArray(args.times)) return await studyMedia(media, args, start, end, count);
  const { budget, columns } = sheetSpec(args, [], count);
  // pick "auto": a frame each time the picture settles into a new state, at most count (frame_picks.ts).
  const auto = str(args.pick) === "auto" && media.kind === "video";
  const picked = auto ? framePicks.picks(await framePicks.grayOf(media.path, start, Math.min(end, media.duration || end)), start, count) : null;
  const fps = media.kind === "video" && media.fps > 0 ? media.fps : 0;
  const spanEnd = long > 0 ? Math.max(start, Math.min(end, long)) : Math.max(start, end);
  const rawTimes =
    picked !== null && picked.length > 0
      ? picked.map((one) => one.time)
      : Array.from({ length: count }, (_, index) => (count === 1 ? start : start + ((spanEnd - start) * index) / (count - 1)));
  const decodeTimes = fps > 0 ? rawTimes.map((time) => floorFrameTime(time, fps, long)) : rawTimes;
  const { image: sheet } = await native().mediaFrames({
    media: structuredClone(media),
    start,
    end,
    count: decodeTimes.length,
    times: decodeTimes,
    ...(budget === undefined ? {} : { budget }),
    ...(columns === undefined ? {} : { columns }),
    encode: "agent",
  });
  const said = rawTimes.map((time) => `${fixed(time, 2)}s`);
  if (picked !== null && picked.length > 0) {
    const states = picked.map((one, index) => `${index + 1} ${fixed(one.from, 1)}–${fixed(one.to, 1)}s`).join(", ");
    const still = picked.length === 1 ? " The picture hardly changes here (a fixed camera): count without pick gives evenly spaced frames." : "";
    return imageContent(sheet, `${labelId}: ${picked.length} frame${picked.length === 1 ? "" : "s"}, one per picture the footage settles into (left-to-right then down), at ${said.join(", ")}; each stands for ${states}.${still}`);
  }
  return imageContent(sheet, `${labelId}: ${said.length} frames, left-to-right then down, at ${said.join(", ")}`);
}

/** Every frame a look shows at most (4 s of 30 fps footage); the rest is the next look's, from where it stopped. */
export const EVERY_FRAME_MOST = 120;
/** Sheets a look at every frame answers at most (`count` is raised to keep to it). */
const EVERY_FRAME_SHEETS = 10;
/** Frames a look shows at full size, each a picture of its own. */
export const FULL_MOST = 8;
/** A full-size frame's tokens: the most a picture is read at (sheet.rs `MAX_TOKENS`), 1,988 px wide (`SHEET_EDGE`). */
const FULL_BUDGET = 4784;

/**
 * look_at_media studying a reference, frame by frame (Sphe, Nov 12: "it may
 * take time but we need to ensure it can see every tiny element, whether that
 * is having as many frames at once all in a glance or that is literally one
 * frame at a time"): `every_frame`, each of the file's frames between start
 * and end, `count` to a sheet, sheet after sheet; `times`, the moments asked
 * for; `detail: "full"`, each frame a picture of its own as the file has it
 * (decoded from the original, not the light preview).
 */
async function studyMedia(media: Media, args: Args, start: number, end: number, count: number): Promise<Content[]> {
  const full = str(args.detail) === "full";
  const most = full ? FULL_MOST : args.every_frame === true ? EVERY_FRAME_MOST : 24;
  const fps = media.fps > 0 ? media.fps : 30;
  let times: number[];
  let rest = "";
  if (args.every_frame === true) {
    if (media.kind !== "video") throw new Error(`${media.id} is a still: every_frame is for moving footage`);
    const first = Math.floor(start * fps + 1e-6);
    const last = Math.max(first, Math.floor(end * fps - 1e-6));
    const shown = Math.min(last - first + 1, most);
    // A quarter into each frame, so a seek never lands on the one before it.
    times = Array.from({ length: shown }, (_, index) => (first + index + 0.25) / fps);
    if (first + shown <= last) rest = ` Frames ${first + shown}–${last} are left: look again with start ${fixed((first + shown) / fps, 3)}.`;
  } else if (Array.isArray(args.times)) {
    times = (args.times as unknown[]).filter((one): one is number => typeof one === "number" && Number.isFinite(one) && one >= 0 && (media.duration <= 0 || one < media.duration));
    if (times.length === 0) throw new Error(`times: moments (seconds of the file) inside its ${fixed(media.duration, 2)} s`);
    if (times.length > most) throw new Error(`times: at most ${most} moments a look${full ? " at full size" : ""}`);
  } else {
    // detail "full" over a stretch: `count` evenly spaced, each at full size.
    const shown = Math.min(count, most);
    times = Array.from({ length: shown }, (_, index) => (shown === 1 ? start : start + ((end - start) * index) / (shown - 1)));
  }
  const frameOf = (time: number) => Math.floor(time * fps + 1e-6);
  const said = (time: number) => `frame ${frameOf(time)} (${fixed(time, 2)} s)`;
  const decodeAt = (time: number) => (media.kind === "video" ? floorFrameTime(time, fps, media.duration) : time);
  const out: Content[] = [];
  if (full) {
    for (const time of times) {
      const at = decodeAt(time);
      const { image: picture } = await native().mediaFrames({ media: structuredClone(media), start: at, end: at, count: 1, times: [at], budget: FULL_BUDGET, encode: "agent" });
      out.push(...imageContent(picture, `${media.id}: ${said(time)}, at full size`));
    }
  } else {
    const steady = args.every_frame === true;
    // A stretch at a few frames a sheet would be more pictures than one answer can carry: more to each.
    const per = steady && Math.ceil(times.length / count) > EVERY_FRAME_SHEETS ? Math.max(12, Math.ceil(times.length / EVERY_FRAME_SHEETS)) : count;
    if (per !== count) rest = ` ${per} frames to a sheet, not ${count}, so the look fits in ${Math.ceil(times.length / per)} sheets.${rest}`;
    const { budget, columns } = sheetSpec(args, [], Math.min(per, times.length));
    for (let at = 0; at < times.length; at += per) {
      const part = times.slice(at, at + per);
      const decoded = part.map(decodeAt);
      const { image: sheet } = await native().mediaFrames({
        media: structuredClone(media),
        // Every frame of a stretch is a run of evenly spaced ones: read in one pass.
        start: decoded[0]!,
        end: decoded[decoded.length - 1]!,
        count: decoded.length,
        ...(steady ? {} : { times: decoded }),
        ...(budget === undefined ? {} : { budget }),
        ...(columns === undefined ? {} : { columns }),
        encode: "agent",
      });
      const what = steady ? `every frame, ${frameOf(part[0]!)}–${frameOf(part[part.length - 1]!)} (${fixed(part[0]!, 2)}–${fixed(part[part.length - 1]!, 2)} s, ${fixed(fps, 2)} a second)` : part.map((time) => said(time)).join(", ");
      out.push(...imageContent(sheet, `${media.id}: ${what}, left-to-right then down`));
    }
  }
  if (rest !== "") out.push(...text(rest.trim()));
  return out;
}

/** A close-up of one region of a media's frames (`zoom`), at its own pixels: the moments asked, or every frame of a stretch (at most 24). */
async function zoomMedia(app: App, media: Media, args: Args, start: number, end: number): Promise<Content[]> {
  if (media.kind === "audio") throw new Error(`${media.id} is a sound: nothing to zoom into`);
  const width = media.width > 0 ? media.width : 1920;
  const height = media.height > 0 ? media.height : 1080;
  const zoom = frameCompare.regionOf(args.zoom, width, height)!;
  const fps = media.fps > 0 ? media.fps : 30;
  const dir = fs.mkdtempSync(join(app.store.cacheDir(), "media-zoom-"));
  const total = Math.max(1, Math.round((end - start) * fps));
  const moments = args.every_frame === true ? [] : (Array.isArray(args.times) ? (args.times as unknown[]) : [start]).filter((one): one is number => typeof one === "number" && Number.isFinite(one) && one >= 0).slice(0, 8);
  const few = (args.every_frame === true ? Math.min(total, 24) : moments.length) <= 2;
  const shown = few ? 960 : 480;
  const source = await zoomSource(app, media, zoom, width, shown);
  // Read at the file's own size, the region in its pixels.
  const scale = source.width / width;
  const region = scale === 1 ? zoom : frameCompare.regionOf({ x: zoom.x * scale, y: zoom.y * scale, width: Math.max(16, zoom.width * scale), height: Math.max(16, zoom.height * scale) }, source.width, source.height)!;
  const [w, h] = scale === 1 ? [width, height] : [source.width, source.height];
  try {
    let files: string[] = [];
    let times: number[] = [];
    let rest = "";
    if (args.every_frame === true) {
      const count = Math.min(total, 24);
      const first = Math.floor(start * fps + 1e-6);
      const from = media.kind === "video" ? first / fps : start;
      files = await frameCompare.framesOf(source.path, from, count, fps, w, h, dir, "z");
      times = files.map((_, index) => from + index / fps);
      if (count < total) rest = `Frames ${first + count}–${first + total - 1} are left: look again with start ${fixed((first + count) / fps, 3)}.`;
    } else {
      times = moments;
      for (const [index, time] of times.entries()) {
        const at = media.kind === "video" ? Math.floor(time * fps + 1e-6) / fps : time;
        files.push(...(await frameCompare.framesOf(source.path, at, 1, fps, w, h, dir, `z${index}-`)));
      }
    }
    const cells = files.map((file, index) => ({ files: [file], labels: [`${fixed(times[index] ?? start, 2)}s`] }));
    const pictures = await frameCompare.sheets(cells, region, shown, few ? 2 : 4, 4, dir, frameCompare.labelFont(app.store.cacheDir()));
    const out: Content[] = [];
    const from = scale === 1 ? "" : ` (from its ${source.width}×${source.height} preview, which holds this region at the size shown)`;
    pictures.forEach((picture, index) => out.push(...image(picture, `${media.id} zoomed to ${zoom.width}×${zoom.height} at ${zoom.x},${zoom.y}${from}: sheet ${index + 1} of ${pictures.length}, left-to-right then down`, "image/jpeg")));
    if (rest !== "") out.push(...text(rest));
    return out;
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

/**
 * The file a zoom reads: the lightest here whose picture holds the region at
 * least as wide as it's shown (`shown` px), else the original when it's here
 * (full detail), else the lightest there is. A whole frame of a look is a few
 * hundred pixels a side, and every zoom decoded the original at its own size
 * (the MacBook Air, Nov 22: at the sheet's size the 720p and full-size frames
 * look the same; zoomed 480×270 onto a badge only its lettering is softer, and
 * that zoom still reads the original). `width` is the media's, the zoom's.
 */
export async function zoomSource(app: App, media: Media, zoom: { width: number }, width: number, shown: number): Promise<{ path: string; width: number; height: number }> {
  const cache = app.store.cacheDir();
  const here = isFile(media.path);
  const paths = here ? app.media.paths(media.path) : null;
  // Lightest first: the light preview, the preview, a cloud media's whole copy here (a local-first project's 720p working copy).
  const copy = localPreviews.pathOf(cache, media);
  const previews = [paths?.light, paths !== null && isFile(paths.proxyDone) ? paths.proxy : undefined, copy === media.path ? undefined : copy].filter((one): one is string => one !== undefined && isFile(one));
  const original = here ? media.path : localFirst.originalHere(cache, media);
  const full = { path: original ?? copy, width: media.width > 0 ? media.width : 1920, height: media.height > 0 ? media.height : 1080 };
  let largest: { path: string; width: number; height: number } | null = null;
  for (const path of previews) {
    const probed = await mediaProbe(path).catch(() => null);
    if (probed === null || probed.width <= 0 || probed.height <= 0) continue;
    const one = { path, width: probed.width, height: probed.height };
    if (zoom.width * (one.width / width) >= shown) return one;
    largest = one;
  }
  // No original here: the largest preview, else its stream (a cloud media not here yet) at the media's size.
  return original !== null ? full : (largest ?? full);
}

/** The export dialog's options as `serde_json::from_value::<ExportOptions>` reads them (every field defaults). */
function exportOptions(value: unknown): ExportOptions {
  const defaults = native().exportDefaults() as unknown as Args;
  const option = (name: string, kind: Field["kind"]): Field => ({ name, kind: { option: kind }, default: () => defaults[name] ?? null });
  const choice = (name: string, rust: string, variants: string[]): Field => ({
    name,
    kind: { enum: rust, variants },
    default: () => defaults[name],
  });
  const flag = (name: string): Field => ({ name, kind: "bool", default: () => defaults[name] });
  const spec: Struct = {
    name: "ExportOptions",
    fields: [
      choice("format", "Format", ["h264", "hevc", "prores", "gif", "wav", "mp3", "png"]),
      option("range", { array: "i64", length: 2 }),
      choice("shape", "Shape", ["original", "vertical", "square", "portrait"]),
      choice("fill", "Fill", ["blur", "crop", "black"]),
      option("size", "u32"),
      option("fps", "u32"),
      choice("quality", "Quality", ["high", "balanced", "small"]),
      option("target_mb", "f64"),
      flag("hardware"),
      flag("wait_for_smoothing"),
      flag("audio"),
      option("loudness", "f64"),
      {
        name: "chapters",
        kind: {
          vec: {
            struct: {
              name: "Chapter",
              fields: [
                { name: "start", kind: "i64" },
                { name: "title", kind: "string" },
              ],
            },
          },
        },
        default: () => structuredClone(defaults.chapters ?? []),
      },
    ],
  };
  return serde("export options: ", () => readStruct(spec, value)) as unknown as ExportOptions;
}

async function exportTool({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const options = isNull(args.options) ? native().exportDefaults() : exportOptions(args.options);
  if (options.wait_for_smoothing && !(await hooks.waitForSmoothing(projectId, 120_000))) {
    throw new Error(
      "optional optical flow is still running; export the current timeline with wait_for_smoothing false or wait for it to finish",
    );
  }
  // A map shot still rendering would export as its first frame.
  await hooks.waitForMaps(app, projectId, hooks.mapExportWait(), options.range);
  const found = live(app, projectId);
  const given = str(args.path);
  const fallback = hooks.defaultExportPath(app.store, found.project);
  // The agent's export goes where Edit's exports go, never over a file Edit didn't make (the audit, Oct 23: it could write anywhere).
  const folder = dirname(fallback);
  const path = given === null || trim(given) === "" ? fallback : given.includes("/") ? expandHome(given) : join(folder, trim(given));
  const resolved = resolvePath(path);
  if (!resolved.startsWith(`${resolvePath(folder)}/`) && !resolved.startsWith(`${resolvePath(join(app.store.home, "exports"))}/`)) {
    throw new Error(`exports go in ${folder}: give a file name there (or no path for the default)`);
  }
  if (fs.existsSync(resolved) && !hooks.ownExport(app, projectId, resolved)) throw new Error(`${resolved} exists and isn't one of this project's exports: give another name`);
  const subtitled = isSubtitled(found.project);
  const drive = bool(args.drive);
  const exported = structuredClone(found.project) as Project;
  const started = await app.exports.start(
    app.store,
    app.library,
    exported,
    options,
    path,
    drive === null ? {} : { drive },
  );
  let said = `export started → ${started}`;
  if (drive === true || (drive === null && subtitled)) {
    said +=
      ". It's uploaded to the team's Drive when it's done (a subtitled video to Subtitles); the link is then the project's drive.url (get_edit_context).";
  } else if (drive === false) {
    said += ". It isn't uploaded to Drive (drive: false).";
  }
  // How long it has left, so it's looked at once (progress.ts).
  const eta = progress.lookAgain(projectId, ["export"]);
  if (eta !== "") said += `${said.endsWith(".") ? "" : "."}${eta}`;
  return text(said);
}

// ---------------------------------------------------------------------------
// Reviewing

function reviewFrames(value: unknown): number[] {
  const frames = isNull(value) ? [] : (serde("frames: ", () => read({ vec: "i64" }, value)) as number[]);
  if (frames.length > 24 || frames.some((frame) => frame < 0)) throw new Error("give at most 24 nonnegative integer frames");
  return frames;
}

/** The report as text, then (asked for) one sheet of the review frames; a render that fails says so in the report. */
async function withReview(app: App, project: Project, input: ProjectInput, frames: number[], report: Args): Promise<Content[]> {
  const content: Content[] = [];
  if (frames.length > 0) {
    try {
      await seams.cloudMedia.restoreStills(app, project);
      if (frames.some((frame) => frame >= durationOf(project))) throw new Error("a review frame is past the timeline's end");
      const fps = fpsOf(project);
      const work = (on: ProjectInput) =>
        native().renderFrames({
          project: on,
          frames,
          maxSide: native().SHEET_CELL,
          priority: "agent",
          encode: "agent",
          sheet: sheetSpec({}, frames.map((frame) => frame / fps)),
        });
      const local = localPreviews.localized(app.store.cacheDir(), project);
      const sheet =
        local !== null
          ? await work({ json: jsonForSerde(local) })
          : "ref" in input
            ? await withProjectAsync(input.ref.id, input.ref.rev, () => jsonForSerde(project), work)
            : await work(input);
      const rendered = sheet[0];
      if (rendered === undefined) throw new Error("nothing was rendered");
      content.push(...imageContent(rendered, `Review frames, left to right then down: ${debugInts(frames)}`));
    } catch (error) {
      if (isBug(error)) throw error;
      report.review_error = diag.messageOf(error);
    }
  }
  content.unshift({ type: "text", text: stableStringify(report) });
  return content;
}

/** A bodycam intro runs at most this long (s): about 30 s of the strongest moments. */
const LONGEST_INTRO = 40;

/**
 * A bodycam intro (its teasers and the cut-ins between them) longer than
 * LONGEST_INTRO (`intro_long`: the team wanted ~30 s of the strongest
 * emotional moments ending on the arrest, "change our intro clips… so they
 * look a bit more like this video", over our ~60 s with calm room shots).
 * An edit with a script plays its teasers as written ("please follow the
 * script strictly"), so only one without is told to cut them.
 */
/** Whether the edit's footage comes from a script's ranges (a Doc or Script mode), which then decide its teasers. */
const scripted = (project: Project): boolean => project.script?.blocks.some((block) => block.kind === "footage") ?? false;

export function introLong(project: Project, teasers: [number, number][]): Json[] {
  if (!addons.has(project, "bodycam-intro") || teasers.length === 0 || scripted(project)) return [];
  const fps = project.settings.fps;
  const [start, end] = [Math.min(...teasers.map(([from]) => from)), Math.max(...teasers.map(([, to]) => to))];
  // The teasers' footage, not the narration of a cut-in between them.
  const seconds = teasers.reduce((sum, [from, to]) => sum + (to - from), 0) / fps;
  if (seconds <= LONGEST_INTRO) return [];
  return [{ kind: "intro_long", start, end, teaser_seconds: Math.round(seconds), at_most: LONGEST_INTRO, fix: "keep ~30 s of the strongest emotional moments, mostly the suspect, ending on the arrest: cut calm lines, small talk and third parties from the teasers (remove_time)" }];
}

/** A bodycam edit has at least one Windows screen per this many cut-ins (the channel's `every`, else this). */
const CUT_INS_PER_SCREEN = 6;

/** An effect of the agent's own that is a Windows screen, by its name (`desktop-case1`, `windows-desktop-2`). */
const DESKTOP_EFFECT = /(^|[-_])(desktop|windows)([-_]|$)/iu;

/**
 * Too few Windows screens in a bodycam edit (`windows_underused`: the team
 * wants them used more: "better at utilizing these notepads", "have more
 * images pop up"); windows_overused is the other side. A channel whose
 * lessons ask for a desktop once or twice a video sets `least` (Dec 5, #103:
 * czs45 had none, its cut-ins too few for one in six to ask); a screen is
 * V1's `Desktop · ` clips, the library's v1-windows-desktop, or a desktop
 * effect of the agent's own.
 */
export function windowsUnderused(project: Project): Json[] {
  if (!addons.has(project, "windows-screens")) return [];
  const cutIns = (project.script?.blocks ?? []).filter((block) => block.kind === "narration").length;
  const every = addons.setting(project, "windows-screens", "every") ?? CUT_INS_PER_SCREEN;
  const wanted = Math.max(Math.floor(cutIns / every), addons.setting(project, "windows-screens", "least") ?? 0);
  // On a channel a screen is a clip of v1-windows-desktop (V1's desktop as an effect, its windows inside it), or the agent's own desktop.
  const screens =
    new Set(project.clips.map((clip) => /^(.*?)Desktop · /u.exec(clip.name ?? "")?.[1]).filter((prefix): prefix is string => prefix !== undefined)).size +
    project.clips.filter((clip) => houseEffects.shows(project, clip, ["windows-desktop"]) || DESKTOP_EFFECT.test(houseEffects.effectOf(project, clip) ?? "")).length;
  if (wanted === 0 || screens >= wanted) return [];
  const fix = houseEffects.onChannel(project)
    ? "make a cut-in whose narration lists findings or several people a Windows screen (v1-windows-desktop over it): Photo Viewers of who and what's named, a Notepad of the facts"
    : "make a cut-in whose narration lists findings or several people a Windows screen (a desktop shot in cover_cut_in): Photo Viewers of who and what's named, a Notepad of the facts";
  return [{ kind: "windows_underused", screens, at_least: wanted, cut_ins: cutIns, fix }];
}

/** A bodycam Windows screen holds at least this many windows. */
const FEWEST_WINDOWS = 3;

/**
 * A bodycam Windows screen with fewer than FEWEST_WINDOWS windows
 * (`desktop_sparse`: Mom & Teen's loop 3 screens were a lone Notepad each;
 * the team: "have more images pop up", "more different things pop up here
 * on this window screen").
 */
export function desktopsSparse(project: Project): Json[] {
  if (!addons.has(project, "windows-screens")) return [];
  const screens = new Map<string, { start: number; windows: number }>();
  for (const clip of project.clips) {
    const found = /^(.*?Desktop) · (Photo Viewer|Video Player|Notepad)( · |$)/u.exec(clip.name ?? "");
    if (found === null) continue;
    const screen = screens.get(found[1]!) ?? { start: clip.start, windows: 0 };
    screen.windows += 1;
    screen.start = Math.min(screen.start, clip.start);
    screens.set(found[1]!, screen);
  }
  return [...screens.entries()]
    .filter(([, screen]) => screen.windows < FEWEST_WINDOWS)
    .map(([name, screen]) => ({ kind: "desktop_sparse", desktop: name, start: screen.start, windows: screen.windows, at_least: FEWEST_WINDOWS, fix: "add windows that pop up as the narration names them: Photo Viewers of who and what's named, Video Players of the footage it describes" }));
}

/** A File Viewer holds at least this many seconds; an outro charges screen, CHARGES_HOLD. */
const VIEWER_HOLD = 4;
const CHARGES_HOLD = 5;

/**
 * A graphic gone before it's read (`graphic_short`): a File Viewer under
 * VIEWER_HOLD s, a charges screen in the outro (its only texts) under
 * CHARGES_HOLD s. Loop 5's Mom & Teen cut Basma's charges to 3.6 s to bring
 * Hanan's in sooner (JJ: "file viewers stay for a little longer each",
 * "people can barely read what it is").
 */
export function graphicsShort(project: Project, outro: [number, number] | null): Json[] {
  const fps = project.settings.fps;
  const seconds = (frames: number) => round((frames / fps) * 10) / 10;
  const out: Json[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "video" || !/(^|· )File Viewer$/u.test(clip.name ?? "") || clip.duration >= VIEWER_HOLD * fps) continue;
    out.push({ kind: "graphic_short", clip: clip.id, start: clip.start, seconds: seconds(clip.duration), at_least: VIEWER_HOLD, fix: `hold the File Viewer (its frame, photo and name) at least ${VIEWER_HOLD} s over one shot` });
  }
  if (outro === null) return out;
  // Each charges screen: the outro's texts on screen together (a crossfade into the next isn't together).
  const spans = project.clips
    .filter((clip) => clip.type === "text" && trackOf(project, clip.track)?.subtitles !== true && !(clip.name ?? "").startsWith("Subtitle") && clip.start < outro[1] && clipEnd(clip) > outro[0])
    .map((clip): [number, number] => [clip.start, clipEnd(clip)])
    .sort((a, b) => a[0] - b[0]);
  const screens: [number, number][] = [];
  for (const [from, to] of spans) {
    const last = screens[screens.length - 1];
    if (last !== undefined && from < last[1] - Math.round(fps / 2)) last[1] = Math.max(last[1], to);
    else screens.push([from, to]);
  }
  for (const [from, to] of screens) {
    if (to - from >= CHARGES_HOLD * fps) continue;
    out.push({ kind: "graphic_short", start: from, end: to, seconds: seconds(to - from), at_least: CHARGES_HOLD, fix: `hold each person's charges at least ${CHARGES_HOLD} s while the voice-over talks about them: lengthen this screen (its picture too), moving the next one later, never shortening another below ${CHARGES_HOLD} s` });
  }
  return out;
}

/** Seconds a viewer needs for a text on screen: a second and a half, then three words a second; never under QUOTE_HOLD. */
const QUOTE_HOLD = 4;
export const readingSeconds = (words: number): number => Math.max(QUOTE_HOLD, 1.5 + words / 3);

/**
 * Words on screen gone before they're read, or with the shot under them
 * changing (`text_short`): a red quote or a big line of text (not subtitles,
 * a window's parts or labels) held under `readingSeconds`, or over a cut in
 * the B-roll or footage beneath it. JJ, Nov 8, on Killer Pastor's quotes of
 * 8–15 words held 1.9–3.4 s: "This text right here doesn't stay there for
 * long enough. We can't even read it before it disappears again"; "when we
 * make the text sections longer, that we don't just make the text longer.
 * It's also the footage that the text is on that has to be longer… we don't
 * want to have this where we essentially change our B-roll while still
 * keeping the same text." And often the fix is fewer: "consider if we even
 * want to have it… some of the texts that we can remove that don't really
 * serve any place."
 */
export function textsShort(project: Project): Json[] {
  const fps = project.settings.fps;
  const level = (track: string) => trackLevel(project, track);
  const base = project.tracks.find((track) => track.kind === "video")?.id ?? null;
  const out: Json[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "text" || trackOf(project, clip.track)?.subtitles === true || trackOf(project, clip.track)?.hidden === true) continue;
    const name = clip.name ?? "";
    const words = (clip.text ?? "").split(/\s+/u).filter(Boolean).length;
    if (!(name === "Red quote" || (name === "" && words >= 4))) continue;
    const seconds = clip.duration / fps;
    const needs = readingSeconds(words);
    const own = level(clip.track);
    // A cut under it: B-roll or the footage beneath starting inside it (not on its first or last few frames).
    const cut = project.clips.find(
      (other) => other.type === "video" && level(other.track) < own && (other.track === base || (other.name ?? "").includes("B-roll")) && other.start > clip.start + 5 && other.start < clipEnd(clip) - 5,
    );
    if (seconds >= needs - 0.05 && cut === undefined) continue;
    const short = seconds < needs - 0.05;
    out.push({
      kind: "text_short",
      clip: clip.id,
      start: clip.start,
      seconds: round(seconds * 10) / 10,
      words,
      at_least: round(needs * 10) / 10,
      ...(cut !== undefined ? { cut_under: cut.start } : {}),
      fix: `${short ? `${words} words need ${round(needs * 10) / 10} s on screen: ` : ""}remove it if it only repeats what's heard and emphasises nothing; else ${short ? "hold it that long" : "keep it"} over ONE shot, the shot under it lengthened with it (no B-roll cut under the words), moving what follows later`,
    });
  }
  return out;
}

/**
 * A File Viewer over a cut in the footage under it (`viewer_over_cut`): it
 * sits over one shot (JJ: "We keep the file viewer even while changing
 * scenes"). Loop 5's Mom & Teen held one 4 s over three 2–3 s shots; the shot
 * under a viewer may run long (long_broll_shot doesn't count what it covers).
 */
export function viewersOverCuts(project: Project): Json[] {
  const out: Json[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "video" || !/(^|· )File Viewer$/u.test(clip.name ?? "")) continue;
    const cut = firstCut(project, clip);
    if (cut === null) continue;
    out.push({ kind: "viewer_over_cut", clip: clip.id, start: clip.start, cut, fix: "one shot under the whole File Viewer: lengthen the shot it opens on to its end (deleting or moving the shots after it), or start the viewer after the cut" });
  }
  return out;
}

/**
 * A one-moment sound effect playing on for seconds (`sfx_long`): a whoosh,
 * hit or boom longer than LONG_MOMENT. Judge EXPLODES' 22 s file of whooshes
 * played whole under every teaser and cut-in (Marius: "Really loud sound
 * effect for no reason… this does occur later on in the video as well").
 */
export function soundEffectsLong(project: Project): Json[] {
  const fps = project.settings.fps;
  const out: Json[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "audio" || clip.volume_db <= -40 || trackOf(project, clip.track)?.muted === true) continue;
    const media = project.media.find((one) => one.id === clip.media);
    // Footage's own sound, its music taken out or not, is no sound effect.
    if (media === undefined || media.kind !== "audio" || footageMedia(project, clip)?.kind === "video") continue;
    const name = `${clip.name ?? ""} ${media.name}`;
    if (!sfx.MOMENT.test(name) || /music|drone|ambien|bed\b|loop/iu.test(name)) continue;
    const seconds = (clip.duration / fps) * clip.speed;
    if (seconds <= sfx.LONG_MOMENT) continue;
    out.push({
      kind: "sfx_long",
      clip: clip.id,
      start: clip.start,
      seconds: round(seconds * 10) / 10,
      fix: `one hit, not the file: update its duration to ~${sfx.HIT_PLAY} s around the hit (source_in a second before the media's "hit" marker) with a short fade_out, or delete it if nothing on screen calls for it; add_from_library places only the hit by itself`,
    });
  }
  return out;
}

/**
 * A short, sharp sound played from the top of its file when its hit comes
 * later (`sfx_late_hit`): the Canon shutter's two focus beeps and 0.37 s of
 * near-silence played first, so the click landed 11 frames after the flash
 * it was for (the team, N3on v1: "It has two peaks at the start, which I
 * think is the focusing, and then the shutter begins"). A whoosh or riser
 * builds up to its hit on purpose and is left alone.
 */
export function soundEffectsLateHit(project: Project): Json[] {
  const fps = project.settings.fps;
  const out: Json[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "audio" || clip.volume_db <= -40 || trackOf(project, clip.track)?.muted === true) continue;
    const media = project.media.find((one) => one.id === clip.media);
    if (media === undefined || media.kind !== "audio" || footageMedia(project, clip)?.kind === "video" || !/shutter|camera|click|impact|\bhit\b|boom|thud|slam|stinger/iu.test(`${clip.name ?? ""} ${media.name}`) || /whoosh|swoosh|riser|build/iu.test(media.name)) continue;
    const hit = (media.markers ?? []).find((one) => one.name === sfx.HIT)?.time;
    if (hit === undefined || hit - clip.source_in <= LATE_HIT) continue;
    const late = Math.round(((hit - clip.source_in) / clip.speed) * fps);
    out.push({ kind: "sfx_late_hit", clip: clip.id, start: clip.start, frames_late: late,
      fix: `its hit lands ${late} frames after the clip starts, after a lead-in nobody wants: set source_in to ${round((hit - 0.1) * 100) / 100} and start it ${Math.round((0.1 / clip.speed) * fps)} frames before the moment it's for` });
  }
  return out;
}
/** Seconds of a sharp sound's file before its hit that may play first. */
const LATE_HIT = 0.2;

/**
 * A sound effect from a file of several hits playing more than one of them
 * (`sfx_several_hits`): the library's "Click… Variations" is three clicks, so
 * one picture got three (JJ, four videos, Oct 31–Nov 6: "we have this click
 * effect three times. This is a recurring issue that we need to fix
 * everywhere"). The file's hits are its markers (library.hitsOf).
 */
export function soundEffectsSeveralHits(project: Project): Json[] {
  const fps = project.settings.fps;
  const out: Json[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "audio" || clip.volume_db <= -40 || trackOf(project, clip.track)?.muted === true) continue;
    const media = project.media.find((one) => one.id === clip.media);
    const hits = (media?.markers ?? []).filter((one) => one.name === sfx.HIT || one.name === sfx.OTHER_HIT).map((one) => one.time).sort((a, b) => a - b);
    if (hits.length < 2) continue;
    const end = clip.source_in + (clip.duration / fps) * clip.speed;
    // A burst starting right at source_in is the one it's set to play.
    const heard = hits.filter((at) => at >= clip.source_in - 0.03 && at < end - 0.02);
    if (heard.length < 2) continue;
    const next = heard[1]!;
    out.push({ kind: "sfx_several_hits", clip: clip.id, start: clip.start, hits: heard.length,
      fix: `its file holds several hits and this clip plays ${heard.length}: shorten it to end before the next one (duration ${Math.max(1, Math.floor(((next - clip.source_in - 0.01) / clip.speed) * fps))} frames from its source_in), or place it again with add_from_library, which plays one hit by itself` });
  }
  return out;
}

/** The transitions a riser builds into: their middle is the cut. */
const TRANSITIONS = new Set(["Drop", "Flash", "Dip", "Light leak", "Bridge flash"]);

/**
 * A riser whose climax misses the cut it builds into (`riser_off_cut`): JJ,
 * Nov 8, on Killer Pastor's four risers that ended 0.3 to 1.7 s before their
 * bridges' flashes (the cuts moved after the risers were placed): "This riser
 * appears too early. It's really, really important to understand that the
 * risers and sound effects must be placed at their exact point… For a riser,
 * the climax must hit at the exact time where we have our transition." Its
 * climax is its "hit" when that's in its last 40 % (the loudest moment of a
 * build), else its end; the cut is the next transition's middle (or a cut on
 * the bottom video track) within 3 s after it, or just before.
 */
export function risersOffCut(project: Project): Json[] {
  const fps = project.settings.fps;
  const base = project.tracks.find((track) => track.kind === "video")?.id ?? null;
  const cuts = [
    ...project.clips.filter((clip) => TRANSITIONS.has(clip.name ?? "")).map((clip) => clip.start + Math.floor(clip.duration / 2)),
    ...project.clips.filter((clip) => clip.track === base && clip.type === "video").flatMap((clip) => [clip.start, clipEnd(clip)]),
  ].sort((a, b) => a - b);
  const out: Json[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "audio" || clip.volume_db <= -40 || trackOf(project, clip.track)?.muted === true) continue;
    const media = project.media.find((one) => one.id === clip.media);
    if (media === undefined || media.kind !== "audio" || footageMedia(project, clip)?.kind === "video" || !RISER.test(`${clip.name ?? ""} ${media.name}`) || media.duration >= 45) continue;
    if ((clip.duration / fps) * clip.speed > 6) continue;
    const hit = (media.markers ?? []).find((one) => one.name === sfx.HIT)?.time;
    const playedTo = clip.source_in + (clip.duration / fps) * clip.speed;
    const peak = hit !== undefined && hit >= media.duration * 0.6 && hit > clip.source_in && hit <= playedTo ? hit : playedTo;
    const climax = clip.start + Math.round(((peak - clip.source_in) / clip.speed) * fps);
    // The cut it's for: the first after its climax within 3 s, else one just before it.
    const cut = cuts.find((at) => at >= climax - Math.round(0.5 * fps) && at <= climax + 3 * fps && at >= clip.start);
    // Within a fifth of a second is on it (a riser ended on the cut peaks ~5 frames before: never flagged by the team).
    if (cut === undefined || Math.abs(cut - climax) <= Math.round(0.2 * fps)) continue;
    const start = clip.start + (cut - climax);
    out.push({
      kind: "riser_off_cut",
      clip: clip.id,
      start: clip.start,
      cut,
      frames_off: cut - climax,
      fix: `its climax is ${Math.abs(cut - climax)} frames ${cut > climax ? "before" : "after"} the cut at frame ${cut}: move it to start ${start} (update_clips), so it peaks on the cut`,
    });
  }
  return out;
}

/** What an arrest sounds like in bodycam footage. */
const ARREST = /\b(you'?re|you are) (now )?under arrest\b|\bunder arrest\b|\bcuff (you|her|him)\b|\bhands behind your back\b/iu;

/**
 * A bodycam intro that doesn't end on the arrest when the footage has one
 * (`intro_no_arrest`: the team's reference intro ends on the cuffing; ours
 * ended on a calm line). Names the arrest line found, to end on it.
 */
export function introWithoutArrest(project: Project, heard: Map<string, Transcript>, teasers: [number, number][]): Json[] {
  // A script decides where its intro ends ("according to the script, the intro stops after this"): only an edit without one is told to end on the arrest.
  if (!addons.has(project, "bodycam-intro") || teasers.length === 0 || scripted(project)) return [];
  const fps = project.settings.fps;
  const end = Math.max(...teasers.map(([, to]) => to));
  // What the intro's last 10 s say.
  let said = "";
  for (const clip of project.clips) {
    if (clip.type !== "audio" || clipEnd(clip) <= end - 10 * fps || clip.start >= end) continue;
    const words = heard.get(clip.media)?.words ?? [];
    const from = clip.source_in + (Math.max(end - 10 * fps, clip.start) - clip.start) / fps * clip.speed;
    const to = clip.source_in + (Math.min(end, clipEnd(clip)) - clip.start) / fps * clip.speed;
    said += ` ${words.filter((word) => word.start >= from && word.end <= to).map((word) => word.text).join(" ")}`;
  }
  if (ARREST.test(said)) return [];
  for (const media of project.media) {
    if (media.kind !== "video") continue;
    const words = heard.get(media.id)?.words ?? [];
    for (let index = 0; index < words.length; index++) {
      const window = words.slice(index, index + 8).map((word) => word.text).join(" ");
      // The window that starts with the arrest words, so the time is theirs.
      if (ARREST.exec(window)?.index !== 0) continue;
      return [{ kind: "intro_no_arrest", start: Math.max(end - 10 * fps, 0), end, arrest: { media: media.id, at_seconds: Math.round(words[index]!.start * 10) / 10, said: window.slice(0, 80) }, fix: "end the intro on the arrest: a teaser of that line (the cuffing) as its last" }];
    }
  }
  return [];
}

/**
 * Teasers subtitled plainly: an interrogation's or bodycam's intro has its
 * lines as the speakers' captions (caption_speakers: word by word in their
 * colour, glowing). Card 2's agent never ran it and its teasers went out as
 * plain subtitles while card 1's had them (the user, Oct 29: "the intro of
 * the off-duty officer uses the correct subtitle style but for the predator
 * card it does not").
 */
function introUncaptioned(project: Project, teasers: [number, number][]): Json[] {
  if (!addons.has(project, "intro-captions")) return [];
  return teasers.flatMap(([start, end]) => {
    const inside = project.clips.filter((clip) => clip.type === "text" && clip.start >= start && clip.start < end);
    const plain = inside.filter((clip) => (clip.name ?? "").startsWith("Subtitle ·"));
    const captioned = inside.some((clip) => (clip.name ?? "").startsWith("Caption ·") || (clip.name ?? "") === "Subtitle (teaser)");
    return plain.length > 0 && !captioned
      ? [{ kind: "intro_uncaptioned", start, end, lines: plain.length, fix: "caption_speakers over the intro (start and end in seconds): the teasers' lines as the speakers' captions, as every intro has them" }]
      : [];
  });
}

/**
 * Effects on the timeline that name a font they haven't (#107, nightly-118: the title card asked for "Special Elite",
 * was drawn in a plain serif, and only the reviewer noticed). Edit fetches what Google Fonts has before it draws one
 * (effects.ts `fetchNamedFonts`), so what's left is a family it hasn't by that name: a system font, a misspelling.
 */
export function effectFontsMissing(app: App, project: Project): Json[] {
  const hidden = new Set(project.tracks.filter((track) => track.hidden === true).map((track) => track.id));
  const issues: Json[] = [];
  for (const name of effectRenders.onTimeline(project)) {
    const missing = effectRenders.fontsMissing(app.store, project.id, name);
    if (missing.length === 0) continue;
    const media = new Set(project.media.filter((one) => one.effect === name).map((one) => one.id));
    const clips = project.clips.filter((clip) => "media" in clip && typeof clip.media === "string" && media.has(clip.media) && !hidden.has(clip.track));
    if (clips.length === 0) continue;
    const start = Math.min(...clips.map((clip) => clip.start));
    const end = Math.max(...clips.map((clip) => clip.start + clip.duration));
    issues.push({ kind: "effect_font_missing", effect: name, start, end, fonts: missing, fix: `${name} names ${missing.map((family) => `"${family}"`).join(", ")}, which it hasn't, so it's drawn in a stand-in: fetch_font the closest family on Google Fonts by its exact name (search_web), or use one of Edit's faces, and name that in its code` });
  }
  return issues;
}

/** An effect's page as last read, by its file's time: the audit reads each graphic's code once a change, not each audit. */
const pages = new Map<string, { mtime: number; text: string }>();

/** Effect `name`'s scene.html in the project's effects folder, or null when it isn't on this computer (a few kB, read once a version). */
export function effectPage(app: App, project: string, name: string): string | null {
  try {
    const file = join(effectRenders.folder(app.store, project, name), "scene.html");
    const mtime = fs.statSync(file).mtimeMs;
    const known = pages.get(file);
    if (known?.mtime === mtime) return known.text;
    const text = fs.readFileSync(file, "utf8").slice(0, 400_000);
    if (pages.size > 500) pages.clear();
    pages.set(file, { mtime, text });
    return text;
  } catch {
    return null;
  }
}

/**
 * The plan's mechanical audit, plus what it needs the media cache for: B-roll
 * that's mostly pixelated or blurred (files not read yet start reading and
 * are listed as pending) and quote callouts away from the words that point
 * to them. `rev`: the live revision `project` is (null: a copy not saved).
 */
export function audited(app: App, project: Project, rev: number | null): Args {
  const audit = editPlan.audit(project) as Args & { issues: Json[] };
  const heard = cachedTranscripts(app, project, false);
  const onProject = <T>(work: (input: ProjectInput) => T): T =>
    rev === null ? work({ json: jsonForSerde(project) }) : withProject(project.id, rev, () => jsonForSerde(project), work);
  const sections = onProject((input) => native().sections(input));
  const parts = sections.parts;
  const teasers = parts.filter((part) => part.kind === "intro").map((part): [number, number] => [part.start, part.end]);
  // The essay's checks instead of the police edit's (the add-on essay-checks).
  const extra = addons.has(project, "essay-checks") ? [
    ...(unusedNoteLinks(app, project) as Json[]),
    ...hooks.offScript(project, heard),
    ...hooks.cutMidWord(project, heard),
    ...hooks.narrationCutOff(project, heard),
    ...soundEffectsLong(project),
    ...soundEffectsLateHit(project),
    ...soundEffectsSeveralHits(project),
  ] : [
    ...hooks.calloutTiming(project, heard),
    ...hooks.offScript(project, heard),
    ...hooks.narrationInFootage(project, heard),
    ...hooks.footageAhead(project, Math.max(0, ...parts.filter((part) => part.kind === "intro").map((part) => part.end))),
    ...hooks.textNotSaid(project, heard),
    ...hooks.textLate(project, heard),
    ...hooks.unsubtitledSpeech(project, heard),
    ...hooks.cutMidWord(project, heard),
    ...hooks.narrationCutOff(project, heard),
    ...hooks.deadAir(project, heard, teasers),
    ...(framing.interrogationIssues(project, parts, (at) => editPlan.cutSounds(project, at)) as Json[]),
    ...seams.faces.punchInsOffFace(project, teasers),
    ...introLong(project, teasers),
    ...introWithoutArrest(project, heard, teasers),
    ...windowsUnderused(project),
    ...desktopsSparse(project),
    ...graphicsShort(project, sections.outro ?? null),
    ...textsShort(project),
    ...viewersOverCuts(project),
    ...soundEffectsLong(project),
    ...soundEffectsLateHit(project),
    ...soundEffectsSeveralHits(project),
    ...risersOffCut(project),
    ...(typing.typingSoundsOff(project) as Json[]),
    ...(pointerIssues(project) as Json[]),
    ...(blurSizeIssues(project) as unknown as Json[]),
    ...introUncaptioned(project, teasers),
    ...effectFontsMissing(app, project),
    // The house rule (one_line.ts): what's left over from before it, or couldn't be split.
    ...twoLineSubtitles(project).map((one) => ({ kind: "subtitle_two_lines", clip: one.id, start: one.start, text: one.text, lines: 1, fix: "split it into one-line cues at a natural break (any edit to its text splits it itself), or shorten it" })),
  ];
  const { issues: censored, pending } = onProject((input) => native().censorIssues(input, true));
  const lessons = transitions.offLesson(project, (effect) => effectPage(app, project.id, effect)) as Json[];
  const picture = onscreen.issues(project);
  const borders = framing.pending(project);
  const pictureKey = pictureScan.signature(project);
  const scanned = pictureScan.issues(project, pictureKey) as Json[];
  const scanning = pictureScan.pending(app, project, rev, pictureKey);
  const levels = footageLevels.issues(app, project);
  const content = contentAudit.contentIssues(project, (effect) => effectPage(app, project.id, effect), app, heard) as Json[];
  const beds = musicAudit.musicBedIssues(project) as Json[];
  audit.issues = editPlan.sortIssues([
    ...audit.issues,
    ...extra,
    ...content,
    ...beds,
    ...lessons,
    ...censored,
    ...(picture.issues as Json[]),
    ...scanned,
    ...(levels.issues as Json[]),
    ...(takeVoice.mismatches(project) as Json[]),
  ]);
  if (levels.pending > 0) audit.footage_level_pending = levels.pending;
  if (pending.length > 0) audit.censor_check_pending = pending;
  const reading = [...new Set([...picture.pending, ...borders, ...scanning])].sort();
  if (reading.length > 0) audit.picture_check_pending = reading;
  const subtitled = project.clips.some((clip) => clip.type === "text" && (clip.name ?? "").startsWith("Subtitle"));
  audit.issues = capIssues(audit.issues as Args[], subtitled);
  return audit;
}

/**
 * Same audit as `audited`, yielding the server's event loop (`thread.breather()`) between
 * expensive stages so preview frames, tile proxies and HTTP requests stay responsive during
 * end-of-turn and per-change checks.
 *
 * Kept a while per revision (Dec 5, #78): the agent's get_edit_context and review_edit and the end-of-turn check
 * each ran it whole again on the same revision, seconds apart, on edits of thousands of clips. An audit of a live
 * revision (`rev` given) is the same one for the same project object and the same transcripts (`cachedTranscripts`
 * gives a file's same object until it changes) for `AUDIT_KEPT_MS`, or `AUDIT_PENDING_MS` while files are still
 * being read for it (their results come in without a new revision); asked while it runs, it's the same run. A copy
 * not saved (`rev` null: a plan's own check) is audited each time.
 */
export async function auditedGently(app: App, project: Project, rev: number | null): Promise<Args> {
  if (rev === null) return auditNow(app, project, null, cachedTranscripts(app, project, false));
  const heard = cachedTranscripts(app, project, false);
  const kept = audits.get(project.id);
  const now = auditHooks.now();
  if (kept !== undefined && kept.project === project && kept.rev === rev && sameTranscripts(kept.heard, heard) && (kept.done === null || now - kept.done < kept.keepMs)) {
    return copyAudit(await kept.audit);
  }
  const entry: KeptAudit = { project, rev, heard, audit: auditNow(app, project, rev, heard), done: null, keepMs: AUDIT_KEPT_MS };
  audits.set(project.id, entry);
  try {
    const audit = await entry.audit;
    entry.done = auditHooks.now();
    const pending = ["footage_level_pending", "censor_check_pending", "picture_check_pending"].some((key) => audit[key] !== undefined);
    if (pending) entry.keepMs = AUDIT_PENDING_MS;
    return copyAudit(audit);
  } catch (error) {
    if (audits.get(project.id) === entry) audits.delete(project.id);
    throw error;
  }
}

/** How long an audit of a revision is kept (`auditedGently`), and while files it needs are still being read. */
export const AUDIT_KEPT_MS = 30_000;
export const AUDIT_PENDING_MS = 5_000;
/** The clock audits are kept by (tests move it), and how many have run (tests count them). */
export const auditHooks = { now: () => performance.now(), runs: 0 };

interface KeptAudit {
  project: Project;
  rev: number;
  heard: Map<string, Transcript>;
  audit: Promise<Args>;
  /** When it finished (null while it runs). */
  done: number | null;
  keepMs: number;
}
/** The last audit of each project's live revision. */
const audits = new Map<string, KeptAudit>();

function sameTranscripts(a: Map<string, Transcript>, b: Map<string, Transcript>): boolean {
  if (a.size !== b.size) return false;
  for (const [id, transcript] of a) if (b.get(id) !== transcript) return false;
  return true;
}

/** A kept audit as each caller's own: its fields and its list of issues (the issues themselves are shared, read only). */
function copyAudit(audit: Args): Args {
  return { ...audit, ...(Array.isArray(audit.issues) ? { issues: [...(audit.issues as Json[])] } : {}) };
}

async function auditNow(app: App, project: Project, rev: number | null, heard: Map<string, Transcript>): Promise<Args> {
  auditHooks.runs += 1;
  const breathe = thread.breather();
  // Each check is a stage of its own: one that takes long on a big edit holds the thread for itself alone.
  const all = async (checks: (() => Json[])[]): Promise<Json[]> => {
    const out: Json[] = [];
    for (const check of checks) {
      out.push(...check());
      await breathe();
    }
    return out;
  };
  const audit = editPlan.audit(project) as Args & { issues: Json[] };
  await breathe();
  const onProject = <T>(work: (input: ProjectInput) => T): T =>
    rev === null ? work({ json: jsonForSerde(project) }) : withProject(project.id, rev, () => jsonForSerde(project), work);
  const sections = onProject((input) => native().sections(input));
  await breathe();
  const parts = sections.parts;
  const teasers = parts.filter((part) => part.kind === "intro").map((part): [number, number] => [part.start, part.end]);
  let extra: Json[];
  if (addons.has(project, "essay-checks")) {
    extra = await all([
      () => unusedNoteLinks(app, project) as Json[],
      () => hooks.offScript(project, heard),
      () => hooks.cutMidWord(project, heard),
      () => hooks.narrationCutOff(project, heard),
      () => soundEffectsLong(project),
      () => soundEffectsLateHit(project),
      () => soundEffectsSeveralHits(project),
    ]);
  } else {
    extra = await all([
      () => hooks.calloutTiming(project, heard),
      () => hooks.offScript(project, heard),
      () => hooks.narrationInFootage(project, heard),
      () => hooks.footageAhead(project, Math.max(0, ...parts.filter((part) => part.kind === "intro").map((part) => part.end))),
      () => hooks.textNotSaid(project, heard),
      () => hooks.textLate(project, heard),
      () => hooks.unsubtitledSpeech(project, heard),
      () => hooks.cutMidWord(project, heard),
      () => hooks.narrationCutOff(project, heard),
      () => hooks.deadAir(project, heard, teasers),
      () => framing.interrogationIssues(project, parts, (at) => editPlan.cutSounds(project, at)) as Json[],
      () => seams.faces.punchInsOffFace(project, teasers),
      () => introLong(project, teasers),
      () => introWithoutArrest(project, heard, teasers),
      () => windowsUnderused(project),
      () => desktopsSparse(project),
      () => graphicsShort(project, sections.outro ?? null),
      () => textsShort(project),
      () => viewersOverCuts(project),
      () => soundEffectsLong(project),
      () => soundEffectsLateHit(project),
      () => soundEffectsSeveralHits(project),
      () => risersOffCut(project),
      () => typing.typingSoundsOff(project) as Json[],
      () => pointerIssues(project) as Json[],
      () => blurSizeIssues(project) as unknown as Json[],
      () => introUncaptioned(project, teasers),
      () => effectFontsMissing(app, project),
      () => twoLineSubtitles(project).map((one) => ({ kind: "subtitle_two_lines", clip: one.id, start: one.start, text: one.text, lines: 1, fix: "split it into one-line cues at a natural break (any edit to its text splits it itself), or shorten it" })),
    ]);
  }
  await breathe();
  const { issues: censored, pending } = onProject((input) => native().censorIssues(input, true));
  await breathe();
  const lessons = transitions.offLesson(project, (effect) => effectPage(app, project.id, effect)) as Json[];
  await breathe();
  const picture = onscreen.issues(project);
  await breathe();
  const borders = framing.pending(project);
  await breathe();
  const pictureKey = pictureScan.signature(project);
  const scanned = pictureScan.issues(project, pictureKey) as Json[];
  const scanning = pictureScan.pending(app, project, rev, pictureKey);
  await breathe();
  const levels = footageLevels.issues(app, project);
  await breathe();
  // Never waited on: the other edits' names are read in the background (cloud bodies, minutes apart) and the audit
  // uses whatever is cached, so a slow cloud never holds an audit up; the first audit of a channel flags no free names.
  void contentAudit.warmForeignNames(app, project);
  const content = contentAudit.contentIssues(project, (effect) => effectPage(app, project.id, effect), app, heard) as Json[];
  await breathe();
  const beds = musicAudit.musicBedIssues(project) as Json[];
  await breathe();
  const silent = await silentSounds(app, project);
  await breathe();
  const glimpse = await cutin.openingGlimpseIssues(project);
  await breathe();
  // Lesson-required intro sounds (#124): a cloud/library failure never fails the audit itself.
  const requiredSounds = await librarySounds.missingIntroSoundIssues(project, teasers).catch((error: unknown) => {
    diag.warn("audit", `${project.id}: required intro sounds unchecked: ${diag.messageOf(error)}`);
    return [] as Record<string, unknown>[];
  });
  await breathe();
  audit.issues = editPlan.sortIssues([
    ...audit.issues,
    ...extra,
    ...content,
    ...beds,
    ...lessons,
    ...censored,
    ...(picture.issues as Json[]),
    ...scanned,
    ...(levels.issues as Json[]),
    ...(silent as unknown as Json[]),
    ...(glimpse as Json[]),
    ...(requiredSounds as Json[]),
    ...(takeVoice.mismatches(project) as Json[]),
  ]);
  if (levels.pending > 0) audit.footage_level_pending = levels.pending;
  if (pending.length > 0) audit.censor_check_pending = pending;
  const reading = [...new Set([...picture.pending, ...borders, ...scanning])].sort();
  if (reading.length > 0) audit.picture_check_pending = reading;
  const subtitled = project.clips.some((clip) => clip.type === "text" && (clip.name ?? "").startsWith("Subtitle"));
  audit.issues = capIssues(audit.issues as Args[], subtitled);
  return audit;
}

/**
 * The audit's flags the team would catch and an agent can fix, counted (not
 * repeated_broll, which a fixed camera often forces; not marks across the
 * people, which need a clean copy). cut_mid_word is one extend_clip.
 */
export const FIXABLE = [
  "commentary_uncovered_narration", "commentary_placeholder", "commentary_music_over_source", "commentary_static_source", "commentary_repeated_range", "commentary_text_heavy",
  "commentary_flash", "commentary_short_card", "commentary_source_overuse", "commentary_graphics_monotony",
  "commentary_punch_overuse", "commentary_label_overuse", "commentary_sound_without_picture", "commentary_leak_overuse", "note_link_unused",
  "cut_mid_word", "bridge_unillustrated", "long_broll_shot", "broll_recut", "glimpse", "popups_together", "text_late", "silent_popup", "silent_transition", "teaser_wide", "dead_air",
  "letterboxed", "zoom_past_source", "watermarked_picture", "burned_subtitles", "picture_on_face", "name_not_introduced", "unsubtitled_speech", "picture_gap", "graphic_under_footage", "small_text", "rendered_black_frame", "rendered_black_area", "rendered_edge_bar", "rendered_frame_pop", "broll_creator_text",
  "subtitle_unheard", "subtitle_late", "music_loud", "music_bed_long", "music_repeated", "music_change_mid_narration", "music_stops_mid_narration", "music_missing_under_narration", "music_restarts_from_zero", "charge_victim_verdict", "graphic_foreign_names",
  "off_script", "script_order", "voiceover_in_footage", "footage_ahead", "room_wide", "hook_unmarked", "tape_start_unmarked", "prologue_without_map", "text_on_face", "text_under_blur", "text_off_frame",
  "vignette_snaps", "transition_off_lesson", "effect_font_missing", "line_under_black", "punch_in_off_face", "callout_off_speech", "profile_line_off_speech", "subtitle_coloured", "actual_label_in_window", "intro_long", "intro_no_arrest", "windows_underused", "desktop_sparse",
  "blur_off_shot", "blur_too_big", "blur_heavy", "blur_over_face", "blur_over_graphic", "adult_covered", "source_censor", "track_lost", "sfx_long", "sfx_late_hit", "sfx_several_hits", "riser_off_cut", "sfx_loud", "sound_silent", "typing_sound_off", "subtitle_two_lines", "pointer_off_target", "graphic_short", "text_short", "viewer_over_cut",
  "intro_uncaptioned", "intro_required_sound_missing", "short_length", "short_unfilled", "short_subject_off", "short_unsubtitled", "short_no_music", "short_music_stops",
  "face_overused", "countdown_late", "end_new_picture", "stacked_copies", "pause_jump", "voice_mismatch",
];

/** Fixable flags that come once for the whole edit: one is enough for a follow-up. */
export const WHOLE_EDIT = ["countdown_late", "end_new_picture", "intro_uncaptioned", "intro_required_sound_missing", "short_length", "short_unsubtitled", "short_no_music", "short_music_stops", "blur_off_shot", "teaser_wide", "intro_long", "intro_no_arrest", "windows_underused", "hook_unmarked", "tape_start_unmarked", "prologue_without_map", "commentary_uncovered_narration", "commentary_placeholder", "commentary_music_over_source", "commentary_text_heavy", "commentary_flash", "commentary_graphics_monotony"];

/** The most issues of one kind an audit lists; the rest are counted. */
export const ISSUES_PER_KIND = 25;

/**
 * An audit sized to be read: a fresh import's 819 lines of unsubtitled_speech
 * (nothing subtitled yet) made every reply ~250k characters and the agent
 * stopped, blind. Before any subtitles, unsubtitled speech is one note (the
 * subtitles stage covers it); after, and for every other kind, the first
 * ISSUES_PER_KIND in time order and one line counting the rest.
 */
export function capIssues(issues: Args[], subtitled: boolean): Args[] {
  const out: Args[] = [];
  const counts = new Map<string, number>();
  const unheard = issues.filter((issue) => issue.kind === "unsubtitled_speech").length;
  if (!subtitled && unheard > 0) {
    out.push({ kind: "unsubtitled_speech", lines: unheard, note: "nothing is subtitled yet: the subtitles stage covers these" });
  }
  for (const issue of issues) {
    const kind = String(issue.kind);
    if (!subtitled && kind === "unsubtitled_speech") continue;
    const seen = (counts.get(kind) ?? 0) + 1;
    counts.set(kind, seen);
    if (seen <= ISSUES_PER_KIND) out.push(issue);
  }
  for (const [kind, count] of counts) {
    if (count > ISSUES_PER_KIND) out.push({ kind, more: count - ISSUES_PER_KIND, note: `${count - ISSUES_PER_KIND} more ${kind} after these (fix these, then look again)` });
  }
  return out;
}

/** An issue's fields that only say where it is: issues alike in everything else are one row (`groupAlike`). */
const WHERE = new Set(["clip", "clips", "start", "end", "at", "frame", "line", "seconds", "text"]);
/** Alike issues of a kind this many or more are one row. */
const GROUP_AT = 4;

/**
 * The audit as get_edit_context reads it: issues of a kind alike in all but
 * where they are (the same fix for each), four or more, one row counting them
 * with where each is, and the count of more after them folded in (Dec 1, #34:
 * 40 rows of one flag buried the rest). Issues needing their own fix stay one
 * a row. The audit itself (end checks, review_edit) keeps every row.
 */
export function groupAlike(issues: Args[]): Args[] {
  const keyOf = (issue: Args) => stableStringify(Object.fromEntries(Object.entries(issue).filter(([key]) => !WHERE.has(key))));
  const alike = new Map<string, Args[]>();
  for (const issue of issues) {
    if (issue.more !== undefined) continue;
    const key = keyOf(issue);
    alike.set(key, [...(alike.get(key) ?? []), issue]);
  }
  const grouped = new Map([...alike].filter(([, group]) => group.length >= GROUP_AT));
  if (grouped.size === 0) return issues;
  // A kind whose every row shown is one group: its "N more after these" is that group's too.
  const groupsOf = (kind: unknown) => [...grouped.values()].filter((group) => group[0]!.kind === kind);
  const shownOf = (kind: unknown) => issues.filter((issue) => issue.kind === kind && issue.more === undefined).length;
  const out: Args[] = [];
  for (const issue of issues) {
    if (issue.more !== undefined) {
      const groups = groupsOf(issue.kind);
      if (groups.length === 1 && groups[0]!.length === shownOf(issue.kind)) continue;
      out.push(issue);
      continue;
    }
    const key = keyOf(issue);
    const group = grouped.get(key);
    if (group === undefined) {
      out.push(issue);
      continue;
    }
    if (group[0] !== issue) continue;
    const same = Object.fromEntries(Object.entries(issue).filter(([field]) => !WHERE.has(field)));
    const more = issues.find((one) => one.more !== undefined && one.kind === issue.kind);
    const extra = more !== undefined && groupsOf(issue.kind).length === 1 && group.length === shownOf(issue.kind) ? Number(more.more) : 0;
    const where = (field: string) => group.map((one) => one[field]).filter((value) => value !== undefined);
    out.push({
      ...same,
      count: group.length + extra,
      ...(where("clip").length > 0 ? { clips: where("clip") } : {}),
      ...(where("start").length > 0 ? { starts: where("start") } : where("at").length > 0 ? { at: where("at") } : {}),
      note: `${group.length + extra} alike${extra > 0 ? ` (${group.length} listed)` : ""}: the same fix for each`,
    });
  }
  return out;
}

// Agent context and review repeatedly read the same word timings. Bound retained
// transcripts by both file bytes and entry count. A replaced or edited file
// changes its stat fingerprint before the next tool reads it.
const transcriptCache = new Map<string, { fingerprint: string; size: number; transcript: Transcript }>();
const transcriptBudget = 16 * 1024 * 1024;
let transcriptBytes = 0;

/** A transcript file as it reads, or null. */
function readTranscript(path: string): Transcript | null {
  let value: unknown;
  let fingerprint: string;
  let size: number;
  try {
    const stat = fs.statSync(path, { bigint: true });
    fingerprint = [stat.dev, stat.ino, stat.mtimeNs, stat.ctimeNs, stat.size].join("/");
    size = Number(stat.size);
    const prior = transcriptCache.get(path);
    if (prior?.fingerprint === fingerprint) return prior.transcript;
    if (prior !== undefined) {
      transcriptBytes -= prior.size;
      transcriptCache.delete(path);
    }
    value = serdeParse(fs.readFileSync(path, "utf8"));
  } catch {
    return null;
  }
  const given = objectOf(value);
  if (typeof given.model !== "string" || !Array.isArray(given.words)) return null;
  for (const word of given.words as unknown[]) {
    const own = objectOf(word);
    if (typeof own.text !== "string" || typeof own.start !== "number" || typeof own.end !== "number") return null;
    if (!isNull(own.speaker) && typeof own.speaker !== "string") return null;
  }
  // YouTube's captions kept before Nov 11 are rough words: their ">>" turns aren't voices (kept_hearing.ts).
  const transcript = asKept(value as Transcript);
  if (size <= transcriptBudget) {
    for (const [key, entry] of transcriptCache) {
      if (transcriptBytes + size <= transcriptBudget && transcriptCache.size < 128) break;
      transcriptBytes -= entry.size;
      transcriptCache.delete(key);
    }
    transcriptCache.set(path, { fingerprint, size, transcript });
    transcriptBytes += size;
  }
  return transcript;
}

/** The transcripts already made for the project's media (footage only, or every file with sound: voice-overs too). */
export function cachedTranscripts(app: App, project: Project, footageOnly: boolean): Map<string, Transcript> {
  const out = new Map<string, Transcript>();
  for (const media of project.media) {
    if (!media.has_audio || (footageOnly && media.kind !== "video")) continue;
    const transcript = readTranscript(app.media.paths(media.path).transcript);
    // Rough words where nothing kept was heard yet (kept_hearing.ts) still read: the agent cuts on them.
    if (transcript !== null) out.set(media.id, transcript);
  }
  // Sound with its music taken out plays its footage's words (music_removed.ts): looked up by the clip's own media, they're the source's.
  for (const media of project.media) {
    const of = cleanedInfo(media)?.of;
    const words = of === undefined ? undefined : out.get(of);
    if (words !== undefined) out.set(media.id, words);
  }
  return out;
}

// ---------------------------------------------------------------------------
// get_edit_context

/** Sized for a model's context: every token here is read again on each later request of the turn. */
const BUDGET = 36_000;

/**
 * An import still running, or waiting on footage it couldn't fetch, as the
 * agent hears it in get_edit_context: it asks the person instead of editing a
 * hole. Null when there's no import (or it's done).
 */
export function importStatus(app: App, p: Project): Args | null {
  const job = app.scripts.get(p.id);
  // Waiting by itself (the transcription plan's credit, the encoder, a dropped connection tried again): nothing to ask the person.
  const byItself = job?.state === "waiting" && !job.files.some((file) => file.state === "failed");
  // Laid out without footage that couldn't come (the import's own call), the person not answered yet.
  const gone = job === null || job.state === "done" ? unansweredFiles(p) : [];
  if (gone.length > 0) {
    return {
      state: "done",
      missing: gone.map((one) => ({ file: one.file, label: one.name, why: one.why })),
      note: "Laid out without this footage: its ranges are black cards. Edit as usual; if the user gives another link for one, replace_footage fills its cards in place.",
    };
  }
  return job === null || job.state === "done"
    ? null
    : byItself
      ? { state: "waiting", note: `${job.error ?? "The import waits"} It carries on by itself: don't edit yet, and don't ask the user for other links.` }
      : job.state === "waiting"
      ? {
          state: "waiting",
          missing: job.files
            .filter((file) => file.state === "failed")
            .map((file) => ({ file: file.file, label: footageLabel(p, file.file), why: file.error ?? "" })),
          ask: "This footage couldn't be downloaded, even tried again. Don't edit yet. Ask the user, for each: do they have a replacement (a Drive file or YouTube link of the same recording: replace_footage), or should the edit go on without it (skip_footage: its parts are laid out as black cards of their length)?",
        }
      : { state: job.state, note: job.state === "failed" ? (job.error ?? "the import stopped") : "Still importing: wait for it before editing." };
}

export function editContext(app: App, found: Live, args: Args, preAudited?: Args): Args {
  const p = found.project;
  const fps = fpsOf(p);
  const total = durationOf(p);
  const sections = onLive(found, (input) => native().sections(input));
  const ids = Array.isArray(args.clip_ids) ? (args.clip_ids as unknown[]) : null;
  let span: [number, number] | null = null;
  switch (args.section) {
    case "intro":
      span = sections.intro;
      break;
    case "outro":
      span = sections.outro;
      break;
    case "story":
      span = [sections.intro?.[1] ?? 0, sections.outro?.[0] ?? total];
      break;
  }
  const startGiven = num(args.start);
  const endGiven = num(args.end);
  const from = startGiven !== null ? asInt(round(startGiven * fps)) : (span?.[0] ?? null);
  const to = endGiven !== null ? asInt(round(endGiven * fps)) : (span?.[1] ?? null);
  const overview = addons.has(p, "essay-checks") && from === null && to === null && ids === null;
  const narrationIds = new Set((p.script?.blocks ?? []).flatMap((b) => b.kind === "narration" ? [b.clip, b.voiceover].filter((id): id is string => typeof id === "string") : []));
  const narrationLinks = new Set(p.clips.filter((c) => narrationIds.has(c.id)).flatMap((c) => c.link ? [c.link] : []));
  const inside = (start: number, end: number) => !(from !== null && end <= from) && !(to !== null && start >= to);
  const clips: Json[] = [];
  let subtitles = 0;
  for (const clip of p.clips) {
    if ((ids !== null && !ids.some((id) => id === clip.id)) || !inside(clip.start, clipEnd(clip))) continue;
    if (overview && (narrationIds.has(clip.id) || (clip.link && narrationLinks.has(clip.link)))) continue;
    if (ids !== null) {
      // Asked for by id: the whole clip, keyframes too.
      clips.push(clip);
    } else if (trackOf(p, clip.track)?.subtitles === true) {
      subtitles += 1;
    } else {
      clips.push(clipRow(p, clip));
    }
  }
  if (ids !== null) {
    // A revision's lookup: just those clips, and where things stand.
    return { rev: found.rev, duration_frames: total, clips, audit: preAudited ?? audited(app, p, found.rev) };
  }
  // Each label: its lines, colour and the transcript voices it covers.
  const speakers = hooks.peopleSummary(p);
  const cutIns: Json[] = [];
  const footage: Json[] = [];
  // The producer's comments from the script, each at the frame its words are said.
  const comments: Json[] = [];
  (p.script?.blocks ?? []).forEach((block, index) => {
    if (block.kind === "narration") {
      const number = cutIns.length + 1;
      const card = typeof block.clip === "string" ? clipOf(p, block.clip) : undefined;
      const voiceover = typeof block.voiceover === "string" ? clipOf(p, block.voiceover) : undefined;
      const placed = card ?? voiceover;
      // Keep cut-in numbers stable when a span hides some.
      if (placed !== undefined && !inside(placed.start, clipEnd(placed))) {
        cutIns.push(null);
        return;
      }
      for (const comment of block.comments ?? []) {
        const heard = comment.on !== undefined && voiceover !== undefined ? heardBy(app, p, voiceover) : null;
        let at = heard !== null ? scriptComments.heardAt(heard, comment.on!) : null;
        const share = at === null && comment.on !== undefined && placed !== undefined ? scriptComments.shareThrough(block.text, comment.on) : null;
        if (share !== null) at = placed!.start + Math.round(share * (clipEnd(placed!) - placed!.start));
        comments.push({ at: at ?? placed?.start ?? null, cut_in: number, ...(comment.on !== undefined ? { on: comment.on } : {}), text: comment.text });
      }
      cutIns.push({
        cut_in: number,
        text: block.text,
        notes: block.notes ?? [],
        card: block.clip ?? null,
        voiceover: block.voiceover ?? null,
        start: placed?.start ?? null,
        end: placed === undefined ? null : clipEnd(placed),
        words: overview || voiceover === undefined ? null : cutInWords(app, p, voiceover),
        // Who spoke its take (take_voice.ts, #45): the audit's voice_mismatch says when it isn't the channel's voice now.
        ...(voiceover?.type === "audio" ? { voice: takeVoice.said(p.media.find((one) => one.id === voiceover.media)) } : {}),
      });
    } else {
      const placed = typeof block.clip === "string" ? clipOf(p, block.clip) : undefined;
      if (placed !== undefined && inside(placed.start, clipEnd(placed))) {
        for (const comment of block.comments ?? []) {
          const heard = comment.on !== undefined ? heardBy(app, p, placed) : null;
          const at = heard !== null ? scriptComments.heardAt(heard, comment.on!) : null;
          comments.push({ at: at ?? placed.start, footage_block: index, ...(comment.on !== undefined ? { on: comment.on } : {}), text: comment.text });
        }
        footage.push({
          block: index,
          label: block.label,
          notes: block.notes ?? [],
          clip: block.clip ?? null,
          start: placed.start,
          end: clipEnd(placed),
        });
      }
    }
  });
  const tracks = p.tracks.map((track) => {
    let row = `${track.id} ${trackLabel(p, track.id) ?? ""}`;
    for (const [on, word] of [
      [track.subtitles === true, "subtitles"],
      [track.hidden, "hidden"],
      [track.muted, "muted"],
      [track.locked, "locked"],
    ] as const) {
      if (on) row += ` ${word}`;
    }
    return row;
  });
  // Narrowed, only the span's media and the span's issues: the comp's whole
  // media list and audit (44k characters) left no room for a single clip.
  const picked = Array.isArray(args.clip_ids) ? (args.clip_ids as unknown[]) : null;
  const narrowed = from !== null || to !== null || picked !== null;
  const used = new Set(
    p.clips
      .filter((clip) => (picked === null || picked.some((id) => id === clip.id)) && inside(clip.start, clipEnd(clip)))
      .map((clip) => (clip as { media?: string }).media)
      .filter((id): id is string => typeof id === "string"),
  );
  const listedMedia = narrowed ? p.media.filter((own) => used.has(own.id)) : p.media;
  const reused = reusedMedia(p);
  const media = listedMedia.map(
    (own) =>
      `${own.id} ${debugKind(own)} ${fixed(own.duration, 1)}s${own.has_audio ? " sound" : ""} "${takeChars(own.name, 60)}"${cleanRow(reused, own, p)}${clean.staleNote(p, own, effectRenders.root(app.store, p.id))}`,
  );
  if (narrowed && listedMedia.length < p.media.length) media.push(`(${p.media.length - listedMedia.length} more media not used here)`);
  const fullAudit = (preAudited ?? audited(app, p, found.rev)) as Args & { issues: Args[] };
  const audit: Args = narrowed
    ? {
        ...fullAudit,
        issues: fullAudit.issues.filter((issue) => {
          const at = [issue.at, issue.start].find((value) => typeof value === "number") as number | undefined;
          return at === undefined || picked !== null || inside(at, at + 1);
        }),
        span_only: "issues in this span (and those with no time); get_edit_context with no span for all",
      }
    : fullAudit;
  const importing = importStatus(app, p);
  const context: Args = {
    rev: found.rev,
    id: p.id,
    style: p.style,
    ...(importing === null ? {} : { import: importing }),
    settings: p.settings,
    duration_frames: total,
    times: "clip rows are `id track type [start,end) frames …`; cut-in words are word@timeline-seconds",
    tracks,
    sections,
    media,
    // What the user dropped in, newest first, and whether it's placed (Oct 31: "add the new images i've uploaded").
    ...(() => {
      const added = uploads.forContext(app, p);
      return added.length === 0 ? {} : { uploads: added };
    })(),
    ...(addons.has(p, "essay-checks") ? { chapters: commentaryAudit.outline(p) } : {}),
    speaker_line_counts: speakers,
    subtitles_in_span: subtitles,
    ...(comments.length > 0 ? { script_comments: comments.sort((a, b) => Number((a as Args).at ?? 0) - Number((b as Args).at ?? 0)) } : {}),
    footage_blocks: footage,
    cut_ins: cutIns.filter((cutIn) => cutIn !== null),
    audit: { ...audit, issues: groupAlike(audit.issues as Args[]) },
    smoothing: hooks.smoothingPending(p.id, p),
    ...background(p.id),
  };
  if (overview) {
    context.overview = "Commentary overview: narration excerpts, chapter map and source/designed clips. Read start/end for ONE chapter's complete narration, notes, word times and clips as you compose it; do not read every chapter's word times up front.";
    context.cut_ins = (context.cut_ins as Args[]).map(({ words: _words, notes, text, ...row }) => ({ ...row, text: takeChars(String(text), 160), notes_count: Array.isArray(notes) ? notes.length : 0 }));
    context.footage_blocks = (context.footage_blocks as Args[]).map(({ notes, ...row }) => ({ ...row, notes_count: Array.isArray(notes) ? notes.length : 0 }));
    context.media = p.media.filter((m) => m.kind !== "audio").map((m) => `${m.id} ${debugKind(m)} ${fixed(m.duration, 1)}s "${takeChars(m.name, 60)}"`);
    const counts: Record<string, number> = {};
    const examples: Args[] = [];
    const seen: Record<string, number> = {};
    for (const issue of fullAudit.issues) {
      const kind = String(issue.kind);
      counts[kind] = (counts[kind] ?? 0) + (typeof issue.more === "number" ? issue.more : typeof issue.lines === "number" ? issue.lines : 1);
      seen[kind] = (seen[kind] ?? 0) + 1;
      if (seen[kind]! <= 3 && issue.more === undefined) examples.push(issue);
    }
    context.audit = { ...audit, issues: examples, issue_counts: counts, overview_only: "up to three examples per kind; narrow start/end for the chapter's issues" };
  }
  const markerSpan: [number, number] | null =
    from !== null || to !== null ? [from ?? 0, to ?? Number.MAX_SAFE_INTEGER] : null;
  const marked = markers.listing(p, markerSpan);
  if (marked.length > 0) context.markers = marked;
  if (args.include_transcript === true) {
    let heard = timelineTranscript(app, p);
    if (from !== null || to !== null) {
      heard = lines(heard)
        .filter((line) => {
          const at = lineSeconds(line);
          return at === null || inside(asInt(at * fps), asInt(at * fps) + 1);
        })
        .join("\n");
    }
    // Half the budget at most, so the clips still fit beside it.
    const room = BUDGET / 2;
    if (byteLength(heard) > room) {
      const cut = takeChars(heard, room);
      const newline = cut.lastIndexOf("\n");
      context.transcript = `${newline < 0 ? cut : cut.slice(0, newline)}\n[cut here: narrow with start/end for the rest]`;
    } else {
      context.transcript = heard;
    }
  }
  // The cut-ins' word times over a long span (the comp's 16 minutes of three
  // cases) made the reply too big for the agent's client to take, so it
  // edited blind: past the budget, the last cut-ins' words go, with a note.
  const shown = context.cut_ins as Args[];
  let dropped = 0;
  for (let index = shown.length - 1; index >= 0 && byteLength(stableStringify(context)) > BUDGET; index--) {
    if (typeof shown[index]!.words === "string") {
      shown[index]!.words = null;
      dropped += 1;
    }
  }
  if (dropped > 0) context.cut_in_words_cut = `${dropped} cut-ins' word times left out to fit; narrow start/end (or section) to see them`;
  // Clips last, cut to what fits.
  let room = Math.max(BUDGET - byteLength(stableStringify(context)), 0);
  const kept: Json[] = [];
  for (const clip of clips) {
    const size = byteLength(stableStringify(clip)) + 1;
    if (size > room) break;
    room = Math.max(room - size, 0);
    kept.push(clip);
  }
  if (kept.length < clips.length) {
    context.clips_cut = `${kept.length} of ${clips.length} clips shown; narrow with section, start/end or clip_ids`;
  }
  context.clips = kept;
  return context;
}

/** A media row's overlay-cleaning status (`clean.ts`), when known: a cleaned copy's clips playing footage it didn't clean (#61) counted. */
function cleanRow(reused: Set<string>, media: Media, project: Project): string {
  if (media.cleaned_from) {
    const rate = fpsOf(project);
    const outside = project.clips.filter((clip) => clip.type === "video" && clip.media === media.id && !clean.cleanThrough(media, ...sourceStretch(clip, rate))).length;
    return outside === 0
      ? ` · cleaned (from ${media.cleaned_from})`
      : ` · cleaned (from ${media.cleaned_from}) only where it played then: ${outside} clip${outside === 1 ? " plays" : "s play"} footage not cleaned (clean_footage cleans it)`;
  }
  if (media.kind !== "video" || media.effect_key !== undefined || reused.has(media.id)) return "";
  const state = clean.readState(media.path);
  if (state === null || state.detections.length === 0) return "";
  const ids = state.detections.map((d) => d.id).join(", ");
  return ` · ${state.detections.length} overlay${state.detections.length === 1 ? "" : "s"} (${ids}; clean_footage removes them)`;
}

/** Rust's `{:?}` of a MediaKind. */
function debugKind(media: Media): string {
  return media.kind === "video" ? "Video" : media.kind === "audio" ? "Audio" : "Image";
}

/** Rust's `str::lines`: split on \n, a trailing \r dropped, no last empty line. */
function lines(text: string): string[] {
  if (text === "") return [];
  const out = text.split("\n").map((line) => (line.endsWith("\r") ? line.slice(0, -1) : line));
  if (text.endsWith("\n")) out.pop();
  return out;
}

/** A cut-in voice-over's words as `word@timeline-seconds`, from its transcript (null without one). */
/** What a clip plays of its media's transcript, for placing a comment's words; null without one. */
function heardBy(app: App, p: Project, clip: Clip): scriptComments.Heard | null {
  if (clip.type !== "audio" && clip.type !== "video") return null;
  const media = p.media.find((own) => own.id === clip.media);
  const transcript = media === undefined ? null : readTranscript(app.media.paths(media.path).transcript);
  if (transcript === null) return null;
  return { start: clip.start, end: clipEnd(clip), sourceIn: clip.source_in ?? 0, speed: clip.speed ?? 1, fps: fpsOf(p), words: transcript.words };
}

function cutInWords(app: App, p: Project, clip: Clip): string | null {
  if (clip.type !== "audio") return null;
  const media = p.media.find((own) => own.id === clip.media);
  if (media === undefined) return null;
  const transcript = readTranscript(app.media.paths(media.path).transcript);
  if (transcript === null) return null;
  const fps = fpsOf(p);
  const sourceIn = clip.source_in ?? 0;
  const speed = clip.speed ?? 1;
  const to = sourceIn + (clip.duration / fps) * speed;
  return transcript.words
    .filter((word) => word.end > sourceIn && word.start < to)
    .map((word) => `${trim(word.text)}@${fixed(clip.start / fps + (word.start - sourceIn) / speed, 2)}`)
    .join(" ");
}

/** The start of a transcript line ("[12.3] …" / "12.30 …"), in seconds. */
export function lineSeconds(line: string): number | null {
  const rest = line.replace(/^[[ ]+/, "");
  const at = /^[0-9.:]*/.exec(rest)?.[0] ?? "";
  let total = 0;
  for (const part of at.split(":")) {
    if (!/^(?:[0-9]+\.?[0-9]*|\.[0-9]+)$/.test(part)) return null;
    total = total * 60 + Number(part);
  }
  return total;
}

/**
 * One clip as a line a model reads quickly: id, track, type, frames, what it
 * shows or plays, and which params are keyframed (not the keys).
 */
export function clipRow(p: Project, clip: Clip): string {
  let row = `${clip.id} ${trackLabel(p, clip.track) ?? clip.track} ${clip.type} [${clip.start},${clipEnd(clip)})`;
  if (typeof clip.name === "string") row += ` "${clip.name}"`;
  switch (clip.type) {
    case "video": {
      const speed = clip.speed ?? 1;
      row += ` ${clip.media}@${fixed(clip.source_in ?? 0, 2)}s`;
      if (Math.abs(speed - 1) > 1e-6) row += ` x${fixed(speed, 2)}`;
      break;
    }
    case "audio": {
      const speed = clip.speed ?? 1;
      row += ` ${clip.media}@${fixed(clip.source_in ?? 0, 2)}s ${signed32(clip.volume_db ?? 0, 1)}dB`;
      if (Math.abs(speed - 1) > 1e-6) row += ` x${fixed(speed, 2)}`;
      break;
    }
    case "text": {
      row += ` ${debugStr(takeChars(clip.text, 70).replaceAll("\n", " / "))}`;
      const label = clip.style?.label;
      if (label !== undefined && label !== null) row += ` label ${debugStr(label.text)}`;
      break;
    }
    default:
      break;
  }
  if (typeof clip.link === "string") row += ` link ${clip.link}`;
  const params = Object.keys(clip.keyframes ?? {});
  if (params.length > 0) row += ` kf ${params.sort(compareKeys).join(",")}`;
  return row;
}

// ---------------------------------------------------------------------------
// batch

/** Tools that can't go in a batch: they take long, or run batches themselves. */
const SLOW = [
  "build_edit_stage",
  "batch",
  "caption_speakers",
  "add_subtitles",
  "place_subtitles",
  "place_captions",
  "repack_subtitles",
  "watch_footage",
  "place_voiceovers",
  "collect_images",
  "transcribe",
  "export",
];

/** Tools that only look (or each touch just their own clip) and take a while: a run of these with no "$N" references goes side by side. */
const SIDE_BY_SIDE = [
  "render_frame",
  "contact_sheet",
  "look_at_media",
  "measure_audio",
  "media_transcript",
  "find_in_footage",
  "read_transcript",
  "still_frame",
  "track_region",
  "case_articles",
  "read_page",
  "list_library",
];

type Outcome = { ok: Content[] } | { error: string };

/** Runs tool calls one after another for `batch`: "$N" arguments become the id of the clip call N added. */
export async function runBatch(app: App, args: Args, scope: string | null, caller?: Caller): Promise<Content[]> {
  if (!Array.isArray(args.calls)) throw new Error("calls must be a list");
  const calls = args.calls as unknown[];
  const keepGoing = bool(args.keep_going) ?? false;
  const added: (string | null)[] = [];
  const content: Content[] = [];
  let failures = 0;
  const ran = new Set<number>();
  const specOf = (index: number) => objectOf(calls[index]);
  // Claude may use Edit's full MCP name inside a batch. Normalize before
  // both scheduling and dispatch so the same restrictions always apply.
  const toolOf = (index: number) => (str(specOf(index).tool) ?? "").replace(/^mcp__edit__/u, "");
  const runOne = (index: number, refs: (string | null)[]): Promise<Outcome> => {
    const spec = specOf(index);
    const name = toolOf(index);
    let callArgs: Json = spec.args === undefined ? {} : structuredClone(spec.args);
    let ready: string | null = null;
    if (SLOW.includes(name)) {
      ready = `${name} can't run in a batch; call it on its own`;
    } else {
      try {
        callArgs = resolveRefs(callArgs, refs);
      } catch (error) {
        if (isBug(error)) throw error;
        ready = diag.messageOf(error);
      }
    }
    return (async (): Promise<Outcome> => {
      if (ready !== null) return { error: ready };
      try {
        return { ok: await diag.timeAsync("agent", `tool ${name}`, () => call(app, name, objectOf(callArgs), scope, undefined, caller)) };
      } catch (error) {
        if (isBug(error)) throw error;
        return { error: diag.messageOf(error) };
      }
    })();
  };
  const independent = (index: number) =>
    SIDE_BY_SIDE.includes(toolOf(index)) && !hasRefs(specOf(index).args ?? null);
  const ready: [number, Outcome][] = [];
  let index = 0;
  while (index < calls.length) {
    const name = toolOf(index);
    let result: Outcome;
    const waiting = ready.shift();
    if (waiting !== undefined) {
      result = waiting[1];
    } else if (independent(index)) {
      // This call and the independent ones right after it, three at a time.
      let end = index;
      while (end < calls.length && independent(end)) end += 1;
      const snapshot = [...added];
      const results = await buffered(
        Array.from({ length: end - index }, (_, offset) => () => runOne(index + offset, snapshot)),
        3,
      );
      results.forEach((outcome, offset) => ready.push([index + offset, outcome]));
      result = ready.shift()?.[1] ?? { error: "lost" };
    } else {
      result = await runOne(index, added);
    }
    const label = `[${index + 1}] ${name}: `;
    ran.add(index);
    index += 1;
    if ("ok" in result) {
      added.push(result.ok.map(addedClip).find((clip) => clip !== null) ?? null);
      for (const item of result.ok) content.push(item.type === "text" ? { ...item, text: `${label}${item.text}` } : item);
    } else {
      added.push(null);
      failures += 1;
      content.push({ type: "text", text: `${label}FAILED: ${result.error}` });
      if (!keepGoing) {
        // Calls that already ran beside this one still report.
        for (let waiting = ready.shift(); waiting !== undefined; waiting = ready.shift()) {
          const [at, outcome] = waiting;
          ran.add(at);
          const said =
            "ok" in outcome
              ? outcome.ok
                  .filter((item): item is { type: "text"; text: string } => item.type === "text")
                  .map((item) => item.text)
                  .join(" ")
              : `FAILED: ${outcome.error}`;
          content.push({ type: "text", text: `[${at + 1}] ${toolOf(at)}: ${said}` });
          index = at + 1;
        }
        if (index < calls.length) {
          content.push({ type: "text", text: `stopped; calls ${index + 1} to ${calls.length} didn't run` });
        }
        break;
      }
    }
  }
  if (failures === 0) return content;
  // A refused call fails the batch, its whole answer kept and summed up at the end (#109).
  const lines = content.filter((item): item is { type: "text"; text: string } => item.type === "text").map((item) => item.text);
  const refusals = lines.filter((line) => /^\[\d+\] [^:]*: FAILED: /u.test(line)).map((line) => line.replace(": FAILED: ", ": "));
  const skipped = calls.length - ran.size;
  const summary = `${ran.size - refusals.length} applied, ${refusals.length} refused${skipped > 0 ? `, ${skipped} didn't run` : ""}: ${refusals.join("; ")}`;
  throw new Refused(failures === calls.length ? lines.join("\n") : summary, [...content, { type: "text", text: summary }]);
}

/** Runs `work` at most `limit` at a time, results in order (futures' `buffered`). */
async function buffered<T>(work: (() => Promise<T>)[], limit: number): Promise<T[]> {
  const results = new Array<T>(work.length);
  let next = 0;
  const lane = async () => {
    while (next < work.length) {
      const at = next++;
      results[at] = await work[at]!();
    }
  };
  await Promise.all(Array.from({ length: Math.min(limit, work.length) }, lane));
  return results;
}

/** The clip an add_clip / add_text result names ("added clip c12"). */
export function addedClip(item: Content | Json): string | null {
  const said = objectOf(item).text;
  if (typeof said !== "string") return null;
  let rest: string | null = null;
  if (said.startsWith("added clip ")) rest = said.slice("added clip ".length);
  else if (said.startsWith("added text clip ")) rest = said.slice("added text clip ".length);
  if (rest === null) return null;
  return rest.split(/\s+/u).find((word) => word !== "") ?? null;
}

/** "$N" with N a number (Rust's usize parse, which takes a leading "+"). */
function refNumber(said: string): number | null {
  if (!said.startsWith("$")) return null;
  const digits = said.slice(1);
  if (!/^\+?[0-9]+$/.test(digits)) return null;
  const value = Number(digits);
  return Number.isSafeInteger(value) ? value : null;
}

/** Whether `value` holds a "$N" reference to an earlier call's clip. */
export function hasRefs(value: Json): boolean {
  if (typeof value === "string") return refNumber(value) !== null;
  if (Array.isArray(value)) return value.some(hasRefs);
  if (typeof value === "object" && value !== null) return Object.values(value).some(hasRefs);
  return false;
}

/** `value` with "$N" strings replaced by the clip call N added. */
export function resolveRefs(value: Json, added: (string | null)[]): Json {
  if (typeof value === "string") {
    const number = refNumber(value);
    if (number === null) return value;
    if (number < 1 || number - 1 >= added.length) throw new Error(`$${number}: there's no earlier call ${number}`);
    const clip = added[number - 1];
    if (clip === null || clip === undefined) throw new Error(`$${number}: call ${number} added no clip`);
    return clip;
  }
  if (Array.isArray(value)) return value.map((item) => resolveRefs(item, added));
  if (typeof value === "object" && value !== null) {
    const out: Args = {};
    for (const [key, item] of Object.entries(value)) out[key] = resolveRefs(item, added);
    return out;
  }
  return value;
}

// ---------------------------------------------------------------------------
// The words on the timeline

/** Words heard on the timeline (audio clips on unmuted tracks), as phrases with timeline times. A phrase breaks on a pause or a change of voice. */
export function timelineTranscript(app: App, project: Project): string {
  const fps = fpsOf(project);
  const words: [number, string, string | null][] = [];
  const missing: string[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "audio") continue;
    if (trackOf(project, clip.track)?.muted === true) continue;
    const source = project.media.find((own) => own.id === clip.media);
    if (source === undefined) continue;
    const transcript = readTranscript(app.media.paths(source.path).transcript);
    if (transcript === null) {
      // Named with why when it waits (out of the transcription plan's credit, and when Edit tries again).
      const named = app.media.unheard(source.path, source.name);
      if (!missing.includes(named)) missing.push(named);
      continue;
    }
    const from = clip.source_in ?? 0;
    const speed = clip.speed ?? 1;
    const to = from + (clip.duration / fps) * speed;
    for (const word of transcript.words) {
      if (!(word.start >= from && word.start < to)) continue;
      const at = clip.start / fps + (word.start - from) / speed;
      // Named voices ("Officer") read better than Scribe's numbers.
      const voice = word.speaker ?? null;
      const speaker = voice === null ? null : (transcript.speakers?.[voice] ?? voice);
      words.push([at, word.text, speaker]);
    }
  }
  words.sort((a, b) => a[0] - b[0]);
  let out = "";
  let last: [number, string | null] | null = null;
  for (const [at, word, speaker] of words) {
    const breaks = last === null || at - last[0] > 0.8 || last[1] !== speaker;
    if (breaks) {
      if (out !== "") out += "\n";
      out += `[${fixed(at, 2)}s]`;
      if (speaker !== null) out += ` (${speaker})`;
    }
    out += ` ${word}`;
    last = [at, speaker];
  }
  if (out === "") out = "No transcribed speech on the timeline.";
  if (missing.length > 0) out += `\n\nNot transcribed yet: ${missing.join(", ")}.`;
  return out;
}

// ---------------------------------------------------------------------------
// House assets for plans

/**
 * Brings in the house pictures and sounds a plan's graphics use (evidence
 * boards' shutter, desktop profiles' wallpaper and windows) as media of the
 * plan's own copy of the project, so it all saves once or not at all.
 */
/**
 * A desktop profile given no line_at types each line 0.7 s before the
 * narration under it says it (Corrupt Cop's lines typed one after another while the
 * narration was elsewhere: "Text needs to be more synced overall"); lines it
 * never says fall between their neighbours, and with none said the profile
 * keeps its even spacing.
 */
export function timeProfileLines(app: App, project: Project, operations: Json[]): void {
  const profiles = operations.map(objectOf).filter((operation) => operation.op === "desktop_profile" && operation.line_at === undefined);
  const screens = desktopsIn(project, operations);
  if (profiles.length === 0 && screens.length === 0) return;
  const heard = seams.editReview.spokenWords(project, cachedTranscripts(app, project, false));
  const fps = fpsOf(project);
  // The Windows screens' windows open on the words that name them (`said`)
  // and their notes type on as they're said, as the profile's lines do.
  for (const [desktop, start, end] of screens) {
    const windows = Array.isArray(desktop.windows) ? desktop.windows.map(objectOf) : [];
    for (const window of windows) {
      if (window.at === undefined && typeof window.said === "string") {
        const [frame] = seams.editReview.lineFrames([window.said], heard, start, end);
        // A beat before the words (the team: "we need to have it visually in front of us a second before").
        if (frame !== null && frame !== undefined) window.at = Math.max(frame - Math.round(fps * 0.8), start);
      }
      const lines = Array.isArray(window.lines) ? window.lines.filter((line): line is string => typeof line === "string") : [];
      if (window.app !== "notepad" || window.line_at !== undefined || lines.length === 0) continue;
      const from = typeof window.at === "number" ? window.at : start;
      const found = seams.editReview.lineFrames(lines, heard, from, end);
      if (found.every((frame) => frame === null)) continue;
      const at: number[] = [];
      found.forEach((frame, index) => {
        if (frame !== null) {
          at.push(Math.max(frame - Math.round(fps * 0.7), from + Math.round(fps * 0.2), (at[index - 1] ?? 0) + Math.round(fps * 0.3)));
          return;
        }
        const before = at[index - 1] ?? from + Math.round(fps * 0.4);
        const next = found.slice(index + 1).find((one) => one !== null) ?? null;
        at.push(next !== null ? Math.round((before + next) / 2) : before + Math.round(fps));
      });
      window.line_at = at;
    }
    desktop.windows = windows;
  }
  for (const operation of profiles) {
    const start = typeof operation.start === "number" ? operation.start : null;
    const end = typeof operation.duration === "number" && start !== null ? start + operation.duration : typeof operation.end === "number" ? operation.end : null;
    const lines = Array.isArray(operation.lines) ? operation.lines.filter((line): line is string => typeof line === "string") : [];
    if (start === null || end === null || lines.length === 0) continue;
    const found = seams.editReview.lineFrames(lines, heard, start, end);
    if (found.every((frame) => frame === null)) continue;
    // Unsaid lines between the said ones around them (or a second on from the last).
    const at: number[] = [];
    found.forEach((frame, index) => {
      if (frame !== null) {
        at.push(Math.max(frame - Math.round(fpsOf(project) * 0.7), start, (at[index - 1] ?? 0) + Math.round(fpsOf(project) * 0.3)));
        return;
      }
      const before = at[index - 1] ?? start;
      const next = found.slice(index + 1).find((one) => one !== null) ?? null;
      at.push(next !== null ? Math.round((before + next) / 2) : before + Math.round(fpsOf(project)));
    });
    operation.line_at = at;
  }
}

/** The Windows screens in a plan (desktop ops and cover_cut_in desktop shots) with their spans (frames), as objects to fill in. */
function desktopsIn(project: Project, operations: Json[]): [Record<string, unknown>, number, number][] {
  const fps = fpsOf(project);
  const out: [Record<string, unknown>, number, number][] = [];
  for (const operation of operations.map(objectOf)) {
    if (operation.op === "desktop" && typeof operation.start === "number") {
      const end = typeof operation.end === "number" ? operation.end : typeof operation.duration === "number" ? operation.start + operation.duration : operation.start + 30 * fps;
      out.push([operation, operation.start, end]);
    }
    if (operation.op !== "cover_cut_in" || !Array.isArray(operation.shots)) continue;
    let span: [number, number] | null = null;
    try {
      const cut = cutin.findCutIn(project, operation.cut_in);
      span = [cut.start, cut.end];
    } catch {
      continue;
    }
    const shots = operation.shots.map(objectOf);
    shots.forEach((shot, index) => {
      if (typeof shot.desktop !== "object" || shot.desktop === null) return;
      const start = typeof shot.at === "number" ? Math.round(shot.at * fps) : span![0];
      const next = shots[index + 1];
      const end = next !== undefined && typeof next.at === "number" ? Math.round(next.at * fps) : span![1];
      out.push([objectOf(shot.desktop), start, end]);
    });
  }
  return out;
}

/**
 * The frames words are heard at, for ops whose words come up as they're said
 * (intro_captions: the teasers' subtitles; text_slam: the narration's phrase),
 * unless the plan gives them (`heard`).
 */
export function hearWords(app: App, project: Project, operations: Json[]): void {
  const all = operations.map(objectOf);
  const wanting = all.filter((operation) => (operation.op === "intro_captions" || operation.op === "text_slam") && operation.heard === undefined);
  const titles = project.style === "horror" ? all.filter((operation) => operation.op === "commentary_text" && operation.motion === "words" && !wordsAtFits(operation)) : [];
  if (wanting.length === 0 && titles.length === 0) return;
  const heard = seams.editReview.spokenWords(project, cachedTranscripts(app, project, false));
  for (const operation of wanting) operation.heard = heard.map(([frame]) => frame);
  // Horror's words on the voice (Animation 9): each word at the frame it's said, unless the plan gives them right.
  for (const title of titles) {
    if (typeof title.start !== "number" || typeof title.end !== "number" || typeof title.text !== "string") continue;
    const words = title.text.trim().split(/\s+/u).filter(Boolean);
    const found = seams.editReview.wordFrames(words, heard, titleFrom(title), title.end);
    if (found !== null) title.words_at = found;
  }
}

/** Where a horror title's words can start: after the blur behind a centred bold one (horror_graphics.title). */
function titleFrom(title: Args): number {
  const start = title.start as number;
  const end = title.end as number;
  const blurred =
    typeof title.background_blur === "boolean"
      ? title.background_blur
      : (title.look === undefined || title.look === "bold") && (title.at === undefined || title.at === "center");
  return blurred ? Math.min(start + 6, end - 12) : start;
}

/** A plan's words_at that the title takes as given: one frame per word, in order, inside its frames. */
function wordsAtFits(title: Args): boolean {
  if (!Array.isArray(title.words_at) || typeof title.text !== "string" || typeof title.start !== "number" || typeof title.end !== "number") return false;
  const at = title.words_at;
  const from = titleFrom(title);
  const end = title.end;
  return (
    at.length === title.text.trim().split(/\s+/u).filter(Boolean).length &&
    at.every((frame, index) => typeof frame === "number" && frame >= from && frame < end && (index === 0 || frame >= (at[index - 1] as number)))
  );
}

/**
 * What a map's render measured, read by its file's name from this project's maps folder: a cloud project's map points
 * at its cloud copy once it's up, away from the JSON beside the render (E3, Nov 1: place_label refused a map made here).
 * A slowed copy (`map-<key>-0.78x-….mp4`) is the same map played longer.
 */
export function mapMeasuredHere(app: App, project: Project, mediaId: string): Measured | null {
  const media = project.media.find((one) => one.id === mediaId);
  const named = /^map-(\w+?)(?:-wait)?(?:-first\.jpg|-(\d+(?:\.\d+)?)x-\w+\.mp4|\.mp4)$/u.exec(media?.name ?? "");
  if (media === undefined || named === null) return null;
  const maps = join(app.store.uploadsDir(project.id), "maps");
  for (const file of [`map-${named[1]}.json`, `map-${named[1]}-first.json`]) {
    try {
      return { info: serdeParse(fs.readFileSync(join(maps, file), "utf8")), stretch: named[2] !== undefined ? 1 / Number(named[2]) : 1 };
    } catch {
      // The next, or none.
    }
  }
  return null;
}

export async function planAssets(app: App, project: Project, operations: Json[]): Promise<[editPlan.Assets, seams.Made[]]> {
  const needs = editPlan.needs(operations, project);
  const assets: editPlan.Assets = { shutter: null, mapMeasured: (mediaId) => mapMeasuredHere(app, project, mediaId) };
  const made: seams.Made[] = [];
  const home = app.store.home;
  if (needs.shutter) {
    const sound = sfx.find("shutter");
    if (sound === undefined) throw new Error("the shutter sound is missing");
    const path = sfx.path(home, sound);
    const [ids, fresh] = await houseMedia(app, project, [path]);
    made.push(...fresh);
    const mediaId = ids[0];
    if (mediaId === undefined) throw new Error("shutter media");
    const media = project.media.find((own) => own.id === mediaId);
    if (media !== undefined && (media.markers ?? []).length === 0) media.markers = sfx.markers(sound);
    // About 8 LU under the speech: a texture on each photo, not a hit.
    let volume: number;
    try {
      const speech = await hooks.footageLoudness(structuredClone(project));
      const own = await hooks.loudness(path, 0, 1);
      volume = clamp(speech - 8 - own, -40, 6);
    } catch (error) {
      if (isBug(error)) throw error;
      // Nothing to measure yet (no speech): about where it sits on a typical edit.
      volume = -14;
    }
    assets.shutter = { media: mediaId, hit: sound.hit, volume_db: f32(volume) };
  }
  if (needs.screens !== undefined && needs.screens.length > 0) {
    const { width, height } = project.settings;
    const k = Math.min(width / 1920, height / 1080);
    // Horror's desktop is an XP one (its guide's Animation 1): a drawn hill, the windows of that era.
    const xp = project.style === "horror";
    const wallpaper = await diag.timeOnAsync("agent", "desktop: wallpaper", "", async () => (xp ? horrorLook.xpWallpaper(home) : desktopWallpaper(home, width, height)));
    const frames = await diag.timeOnAsync("agent", "desktop: draw windows", "", () =>
      Promise.all(needs.screens!.map(([app, w, h]) => native().desktopWindow(app === "file_viewer" || !xp ? app : `xp_${app}`, w, h, k * FRAME_SCALE))),
    );
    const [ids, fresh] = await houseMedia(app, project, [wallpaper, ...frames]);
    made.push(...fresh);
    const [wall, ...frameIds] = ids;
    if (wall === undefined || frameIds.length !== frames.length) throw new Error("desktop pictures");
    const keyed: Record<string, string> = {};
    needs.screens.forEach(([kind, w, h], index) => {
      keyed[screenFrameKey(kind, w, h)] = frameIds[index]!;
    });
    assets.screen = { wallpaper: wall, frames: keyed };
  }
  if (needs.ears !== undefined) {
    const sides: Record<string, ears.Side | null> = {};
    for (const [mediaId, spans] of Object.entries(needs.ears)) {
      const media = project.media.find((own) => own.id === mediaId);
      if (media === undefined) continue;
      sides[mediaId] = await diag.timeOnAsync("agent", "both_ears: measure", media.name, () => ears.liveSide(localPreviews.pathOf(app.store.cacheDir(), media), spans));
    }
    assets.sides = sides;
  }
  const [retro, aged] = await horrorLook.retroScreenshots(app, project, operations as Record<string, unknown>[]);
  made.push(...(await horrorLook.drawnIcons(app, project, operations as Record<string, unknown>[])));
  made.push(...(await horrorLook.scrollingPages(app, project, operations as Record<string, unknown>[])));
  if (aged.length > 0 || Object.keys(retro).length > 0) {
    assets.retro = retro;
    made.push(...aged);
  }
  return [assets, made];
}

/** The team's Windows wallpaper on their Drive (Oct 20): fetched once, never shipped in the app. */
const WALLPAPER_DRIVE_ID = "1wIrgBepgL3_kwp-rZbflZCLVupLUixqQ";

/**
 * The Windows screen's wallpaper as a PNG in `<home>/graphics/`: the team's,
 * downloaded from their Drive the first time; when that can't be had, the
 * profile's drawn lookalike.
 */
async function desktopWallpaper(home: string, width: number, height: number): Promise<string> {
  const dir = join(home, "graphics");
  const png = join(dir, `desktop-wallpaper-drive-${WALLPAPER_DRIVE_ID}.png`);
  if (fs.existsSync(png)) return png;
  fs.mkdirSync(dir, { recursive: true });
  const raw = join(dir, `.wallpaper-${process.pid}.download`);
  try {
    await tools.run(["curl", "-sfL", "--proto", "=https", "--max-time", "60", "-o", raw, `https://drive.google.com/uc?export=download&id=${WALLPAPER_DRIVE_ID}`]);
    const partial = join(dir, `.wallpaper-${process.pid}.png`);
    await tools.run([tools.ffmpeg(), "-v", "error", "-nostdin", "-y", "-i", raw, "-frames:v", "1", partial]);
    fs.renameSync(partial, png);
    return png;
  } catch (error) {
    diag.warn("agent", `desktop wallpaper from Drive: ${diag.messageOf(error)}; using the drawn one`);
    const [drawn] = await native().desktopFiles(width, height, "Photo Viewer", "Notepad");
    return drawn;
  } finally {
    fs.rmSync(raw, { force: true });
  }
}

// ---------------------------------------------------------------------------
// Placing sounds (add_sound_effect here, add_from_library in media_tools.ts)

/** Where a sound goes: its `times` (timeline seconds) and every place each of its `markers` (names) is. */
export function soundTimes(store: Store, id: string, args: Args): number[] {
  const times = isNull(args.times) ? [] : (serde("times: ", () => read({ vec: "f64" }, args.times)) as number[]);
  // Frames, as a plan gives them: the comp's agent passed frame numbers as
  // times twice, and on a long timeline most of them were still in range.
  if (!isNull(args.frames)) {
    const frames = serde("frames: ", () => read({ vec: "f64" }, args.frames)) as number[];
    const project = store.get(id)?.project;
    if (project === undefined) throw new Error("project vanished");
    times.push(...frames.map((frame) => frame / fpsOf(project)));
  }
  if (!isNull(args.markers)) {
    const names = strings(args.markers, "markers: ");
    const project = store.get(id)?.project;
    if (project === undefined) throw new Error("project vanished");
    times.push(...markers.times(project, names));
  }
  if (times.length === 0) throw new Error("give times (timeline seconds), frames (timeline frames) or markers (names)");
  // Frames given as seconds (a plan's frames reused here) land minutes past
  // the end: say so instead of placing sounds where nothing plays.
  const project = store.get(id)?.project;
  if (project !== undefined && project.clips.length > 0) {
    const fps = fpsOf(project);
    const length = durationOf(project) / fps;
    const past = times.filter((time) => time > length + 1.0);
    if (past.length > 0) {
      const looksLikeFrames = past.every((time) => time / fps <= length + 1.0);
      throw new Error(
        `times are timeline SECONDS and the timeline is ${length.toFixed(1)} s long; ${past.slice(0, 3).join(", ")} ${looksLikeFrames ? `look like frames (${past.slice(0, 3).map((time) => (time / fps).toFixed(2)).join(", ")} s)` : "are past the end"}; nothing placed`,
      );
    }
  }
  return times;
}

export type { PlacedSound } from "./seams.ts";
type PlacedSound = seams.PlacedSound;

/**
 * Places a sound already in the project's media at timeline times (seconds)
 * on a free audio track, its "hit" marker (else its start) on each time. The
 * same sound already within 0.5 s of a time gives way. `given` markers are
 * given to the media if it has none yet.
 */
/** Sounds that build into a moment rather than hit on it. */
const RISER = /riser|rise\b|swell|build[- ]?up|reverse/iu;

export async function placeSound(
  store: Store,
  id: string,
  mediaId: string,
  name: string,
  given: Marker[],
  times: number[],
  sound: PlacedSound,
): Promise<string> {
  const [, [placed, replaced]] = await store.update(id, ORIGIN, (project) => {
    const fps = fpsOf(project);
    const media = project.media.find((own) => own.id === mediaId);
    if (media === undefined) throw new Error("sound media vanished");
    // The sound's markers come with it (kept if the user has moved them).
    if ((media.markers ?? []).length === 0) media.markers = structuredClone(given);
    const own = media.markers ?? [];
    // A riser builds INTO the time: it ends there, its last `seconds` played (a
    // one-second riser's loudest moment came early, so its "hit" put the whole
    // build after the cut it was meant to lead into).
    const builds = RISER.test(name);
    // Typing starts on the line's first letter: from the sound's own start, never lined up on its loudest key.
    const types = typing.TYPING.test(`${name} ${media.name}`);
    // Its climax on the time (JJ, Nov 8: "the climax must hit at the exact time where we have our transition"): its
    // "hit" when that's in its last 40 % (the build's loudest moment, its tail after the cut), else its end.
    const marked = own.find((marker) => marker.name === sfx.HIT)?.time;
    const climax = marked !== undefined && marked >= media.duration * 0.6 && marked <= media.duration ? marked : media.duration;
    const hit = builds ? climax : types ? 0 : ((own.find((marker) => marker.name === sfx.HIT) ?? own[0])?.time ?? 0);
    // Trimmed, a sound with a hit keeps the stretch around it.
    const from = builds
      ? Math.max(media.duration - (sound.seconds ?? media.duration), 0)
      : sound.seconds !== null && hit > 0
        ? Math.max(hit - (sound.lead ?? sound.seconds / 2), 0)
        : 0;
    const music = media.library === "music" || media.duration >= 45;
    let length = Math.max(asInt(Math.floor((media.duration - from) * fps)), 1);
    if (sound.seconds !== null) {
      const asked = Math.max(asInt(round(sound.seconds * fps)), 1);
      // A bed may be asked for longer than its file: it is tiled below. Every other sound is only its file's length.
      length = music && hit === 0 ? asked : Math.min(length, asked);
    }
    // Where a placed copy of the sound lands its moment (frames): a riser's end, else its hit, as placed below.
    const momentOf = (clip: AudioClip): number => {
      if (builds) return clipEnd(clip);
      const its = project.media.find((one) => one.id === clip.media);
      const itsHit = types ? 0 : ((its?.markers ?? []).find((marker) => marker.name === sfx.HIT) ?? its?.markers?.[0])?.time ?? 0;
      return clip.start + (itsHit - clip.source_in) * fps;
    };
    const placed: string[] = [];
    let replaced = 0;
    for (const time of times) {
      // This sound already placed at the time (any version of it) gives way to the new one. Its moment, not
      // any overlap: a music bed looped as back-to-back pieces (times 20 s apart) touched the next piece's
      // half-second window, so each piece removed the one before and only the bed's last piece was left
      // (Nov 29, Gen Alpha: the team asked "do we have music here?" at 9:22, and every case's bed was gone).
      // A bed's piece is where it starts: a piece carrying on through the source (source_in past 0) has its moment
      // there too, not where its source's 0 would be.
      const near = (clip: Clip): boolean =>
        clip.name === name && clip.type === "audio" && Math.abs((music && hit === 0 ? clip.start : momentOf(clip as AudioClip)) - time * fps) <= 0.5 * fps;
      const removing = new Set(project.clips.filter(near).map((clip) => clip.id));
      // Re-placing a bed where its first piece started replaces the whole continuous passage, not only the
      // pieces whose source_in happens to line their theoretical start up with the time (which would leave a
      // looped tail playing under the replacement).
      if (music && hit === 0 && removing.size > 0) {
        const pieces = project.clips.filter((clip): clip is AudioClip => clip.type === "audio" && clip.media === mediaId).sort((a, b) => a.start - b.start);
        let group: AudioClip[] = [];
        // Only when the time is the passage's first piece: placed again over a later piece, that piece alone goes.
        const flush = () => {
          if (group[0] !== undefined && removing.has(group[0].id)) for (const clip of group) removing.add(clip.id);
          group = [];
        };
        for (const piece of pieces) {
          const beforeIt = group.at(-1);
          if (beforeIt !== undefined && musicAudit.continues(beforeIt, piece, media, fps)) group.push(piece);
          else {
            flush();
            group = [piece];
          }
        }
        flush();
      }
      const before = project.clips.length;
      project.clips = project.clips.filter((clip) => !removing.has(clip.id));
      replaced += before - project.clips.length;
      // Its hit marker lands on the time given.
      let start = asInt(round((time - (hit - from)) * fps));
      let length2 = length;
      let sourceIn = from;
      // A hit on frame 0: drop the bit before it.
      if (start < 0) {
        sourceIn = from - start / fps;
        length2 += start;
        start = 0;
      }
      if (length2 < 1) continue;
      // A music bed continues, it doesn't restart. When the agent places the same bed where the last piece ends,
      // the new piece starts where that one's source reaches; when seconds is longer than the source, the bed is
      // tiled as back-to-back pieces through the source and loops to 0 only at the source's own end. Sound effects
      // still start as asked.
      if (music && hit === 0 && sourceIn === 0) {
        const beforeIt = project.clips
          .filter((clip): clip is AudioClip => clip.type === "audio" && clip.media === mediaId && Math.abs(clipEnd(clip) - start) <= 1)
          .sort((a, b) => clipEnd(b) - clipEnd(a))[0];
        if (beforeIt !== undefined) {
          const reached = beforeIt.source_in + (beforeIt.duration / fps) * beforeIt.speed;
          if (reached < media.duration - 0.05) {
            sourceIn = reached;
            if (sound.seconds === null) length2 = Math.min(length2, Math.max(asInt(Math.floor((media.duration - sourceIn) * fps)), 1));
          }
        }
      }
      const pieces: { start: number; duration: number; sourceIn: number; last: boolean }[] = [];
      if (music && hit === 0) {
        let left = length2;
        let at = start;
        let source = sourceIn;
        while (left > 0) {
          // Less than a frame of the source left: the loop goes back to 0 rather than placing a sliver past its end.
          if (Math.floor((media.duration - source) * fps) < 1) source = 0;
          const available = Math.max(asInt(Math.floor((media.duration - source) * fps)), 1);
          const piece = Math.min(left, available);
          pieces.push({ start: at, duration: piece, sourceIn: source, last: piece === left });
          left -= piece;
          at += piece;
          source += piece / fps;
          if (source >= media.duration - 0.001) source = 0;
        }
      } else {
        pieces.push({ start, duration: length2, sourceIn, last: true });
      }
      // Never on A1: that's the footage's own sound. One track holds the whole bed, so its pieces stay together.
      const track = freeTrackFrom(project, "audio", 1, start, start + length2);
      for (const piece of pieces) {
        const clipId = freshId(project, "c");
        project.clips.push({
          id: clipId,
          track,
          start: piece.start,
          duration: piece.duration,
          color: sound.color,
          name,
          fade_in: 0,
          fade_out: piece.last ? Math.min(asInt(round(sound.fade_out * fps)), piece.duration) : 0,
          type: "audio",
          media: mediaId,
          source_in: piece.sourceIn,
          speed: 1,
          volume_db: f32(sound.volume_db),
        });
      }
      placed.push(`${fixed(time, 2)}s`);
    }
    if (typing.TYPING.test(`${name} ${media.name}`)) typing.fitTypingSounds(project);
    return [placed, replaced] as const;
  });
  return `placed ${name} at ${placed.join(", ")} (replacing ${replaced} already near those times)`;
}

// ---------------------------------------------------------------------------
// Closing gaps

/**
 * The empty stretches of the timeline: where nothing on any track plays,
 * between its first frame and its last clip's end (frames, in order). A
 * gap left after a clip was removed shows as black and silence.
 */
export function gapsOf(project: Project): [number, number][] {
  const spans = project.clips.map((clip): [number, number] => [clip.start, clipEnd(clip)]).sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  const out: [number, number][] = [];
  let reached = 0;
  for (const [start, end] of spans) {
    if (start > reached) out.push([reached, start]);
    reached = Math.max(reached, end);
  }
  return out;
}

/**
 * close_gaps: the empty stretch at `at` (seconds), or every one in the edit,
 * closed: everything after slides back (Sphe, Nov 8: "when there is a gap in
 * the edit say after something was removed we should be able to tell the
 * agent to remove that gap").
 */
async function closeGapsTool({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const at = num(args.at);
  const track = str(args.track);
  const [, closed] = await app.store.update(projectId, ORIGIN, (project) => {
    const fps = fpsOf(project);
    const label = ([start, end]: [number, number]) => `${fixed(start / fps, 2)}–${fixed(end / fps, 2)} s`;
    if (at === null) {
      // Every gap in the whole edit (nothing on any track there).
      const gaps = gapsOf(project);
      return [gaps.map(label), closeGaps(project, gaps.map(([start, end]) => ({ start, duration: end - start }) as Clip)), fps] as const;
    }
    // The gap there: in the whole edit, else on `track` (the main footage's by default), taken out of the whole
    // timeline as the timeline's Backspace does: what plays across it (a music bed) is cut, everything after moves up.
    const frame = Math.round(at * fps);
    const whole = gapsOf(project).find(([start, end]) => frame >= start - fps && frame <= end + fps);
    const on = track ?? project.tracks.find((one) => one.kind === "video")?.id ?? null;
    const gap = whole ?? (on === null ? null : gapOnTrack(project, on, frame));
    if (gap === null) return [[], 0, fps] as const;
    const done = cutTime(project, gap[0], gap[1]);
    return [[label(gap)], done.frames, fps] as const;
  });
  const [where, frames, fps] = closed;
  if (where.length === 0) return text(at === null ? "no gaps: something plays at every moment of the edit" : `no gap at ${fixed(at, 2)} s${track === null ? "" : ` on ${track}`}`);
  return text(`closed ${where.length} gap${where.length === 1 ? "" : "s"} (${where.join(", ")}): ${fixed(frames / fps, 2)} s, everything after moved up`);
}

/** The empty stretch on `track` at `frame` (frames), from its clip before to its clip after; null on a clip or after its last. */
export function gapOnTrack(project: Project, track: string, frame: number): [number, number] | null {
  let start = 0;
  let end = Number.POSITIVE_INFINITY;
  for (const clip of project.clips) {
    if (clip.track !== track) continue;
    if (clip.start <= frame && clipEnd(clip) > frame) return null;
    if (clipEnd(clip) <= frame) start = Math.max(start, clipEnd(clip));
    if (clip.start > frame) end = Math.min(end, clip.start);
  }
  if (!Number.isFinite(end) || end <= start) return null;
  return [start, end];
}

/** Closes the spans `gone` left where nothing else plays: everything after each slides back by its length, all tracks together. Returns frames closed. */
export function closeGaps(project: Project, gone: Clip[]): number {
  const spans = gone.map((clip): [number, number] => [clip.start, clipEnd(clip)]).sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  const merged: [number, number][] = [];
  for (const [start, end] of spans) {
    const last = merged[merged.length - 1];
    if (last !== undefined && start <= last[1]) last[1] = Math.max(last[1], end);
    else merged.push([start, end]);
  }
  let closed = 0;
  // Latest first, so closing one never moves another.
  for (const [start, end] of merged.reverse()) {
    if (project.clips.some((clip) => clip.start < end && clipEnd(clip) > start)) continue;
    const length = end - start;
    for (const clip of project.clips) if (clip.start >= end) clip.start -= length;
    // The in and out points, the stretches marked to export and the markers with them.
    closeMarks(project, start, end);
    closed += length;
  }
  return closed;
}
