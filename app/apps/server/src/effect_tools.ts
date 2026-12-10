// The agent's tools for coded effects (effects.ts). It writes an effect's code itself, with its own file tools in the
// project's effects folder (agent.ts); these are the three things code can't
// do from there: see the page drawn, bring one of the project's pictures into
// its folder, and put it among the project's media.

import { registerAddonTools } from "./addon_tools.ts";
import type { App } from "./app.ts";
import fs from "node:fs";
import os from "node:os";
import { join } from "node:path";
import * as channels from "./channels.ts";
import * as effectInputs from "./effect_inputs.ts";
import * as effectKept from "./effect_kept.ts";
import * as effects from "./effects.ts";
import * as trace from "./trace.ts";
import * as looker from "./effect_looker.ts";
import * as frameCompare from "./frame_compare.ts";
import * as fonts from "./fonts.ts";
import * as localPreviews from "./local_previews.ts";
import * as houseWords from "./house_words_pass.ts";
import { handlerFor, image, registerTool, text, type Content, type ToolCall } from "./mcp/registry.ts";
import { fixed, signed } from "./rust.ts";
import * as tools from "./tools.ts";
import { changeLesson, changedMost, crossLessonRewriteRefusal, dryRun, lessonRefusal, MEMORY_MOST, noteLessonUsed, PART_MOST } from "./teaching.ts";
import * as teachingConflicts from "./teaching_conflicts.ts";
import * as draft from "./teaching_draft.ts";
import * as lanes from "./lanes.ts";
import * as agentLibrary from "./agent_library.ts";
import * as librarySounds from "./library_sounds.ts";
import * as channelUses from "./channel_uses.ts";
import * as teachingQueue from "./teaching_queue.ts";
import type * as driveLibrary from "./library.ts";

/** An effect's name from a call. */
function named(_app: App, _projectId: string, args: Record<string, unknown>): string {
  if (typeof args.name !== "string" || args.name === "") throw new Error("name is required: the effect's folder under effects/");
  return args.name;
}

/** What a frame's cost means for playing it: the video's own frame time is what it's held to. */
function costLine(look: effects.Look, fps: number): string {
  const frame = 1000 / fps;
  // The cost is counted in the screen's refreshes, so one over the frame time by less than half a refresh still fits it.
  const slow = look.stills.filter((still) => still.cost > frame + look.interval / 2);
  if (look.stills.length === 0) return "";
  if (!look.measured) return "What a frame costs to play wasn't measured: someone was watching a play on this computer meanwhile, which a look runs below. Look again to measure it.";
  if (slow.length === 0) return `It plays live on this computer: a frame took ${fixed(Math.max(...look.stills.map((still) => still.cost)), 0)} ms at most to draw from the moments looked at, and the video's frames are ${fixed(frame, 0)} ms apart.`;
  return `ITS LIVE PREVIEW WILL STUTTER at ${slow.map((still) => `${fixed(still.time, 2)} s (${fixed(still.cost, 0)} ms a frame, about ${fixed(1000 / still.cost, 0)} a second)`).join(", ")} on this computer: the video's frames are ${fixed(frame, 0)} ms apart. The finished render still plays every frame; make those moments lighter so the viewer and effect checks stay responsive (whole-frame blurs and filters, big blurred shadows and thousands of things redrawn each frame are what cost).`;
}

/** Code running this long without a break while a page gets ready is said: the person's viewer runs it too. */
const UNBROKEN_MS = 2_000;

/** How the page got ready, when this look loaded it and its code ran long without a break: "" otherwise. */
/**
 * What a look's page threw: the code's to fix first, but the browser's WebGL not starting or map tiles being starved
 * on a busy computer are the environment's, said as such (`effects.NO_WEBGL_LINE`, `effects.STARVED_TILES_LINE`), so
 * what's there stays and isn't removed or rewritten.
 */
function errorLines(errors: string[]): string[] {
  const computer = errors.filter(effects.noWebgl);
  const tiles = errors.filter((error) => !effects.noWebgl(error) && effects.starvedTiles(error));
  const own = errors.filter((error) => !effects.noWebgl(error) && !effects.starvedTiles(error));
  return [
    ...(computer.length > 0 ? [`${effects.NO_WEBGL_LINE}\nWhat its page said:\n${computer.map((error) => `- ${error}`).join("\n")}`] : []),
    ...(tiles.length > 0 ? [`${effects.STARVED_TILES_LINE}\nWhat its page said:\n${tiles.map((error) => `- ${error}`).join("\n")}`] : []),
    ...(own.length > 0 ? [`ERRORS its page threw (fix these first):\n${own.map((error) => `- ${error}`).join("\n")}`] : []),
  ];
}

/** A look that failed because this computer's browser couldn't start WebGL or map tiles were starved: never blamed on the code. */
function toldOfWebgl(error: unknown): never {
  const said = error instanceof Error ? error.message : String(error);
  if (effects.noWebgl(said)) throw new Error(`${effects.NO_WEBGL_LINE}\nWhat its page said: ${said}`);
  if (effects.starvedTiles(said)) throw new Error(`${effects.STARVED_TILES_LINE}\nWhat its page said: ${said}`);
  throw error;
}

function readyLine(look: effects.Look): string {
  if (look.ready === null || look.ready.longest < UNBROKEN_MS) return "";
  return `ITS CODE RAN ${fixed(look.ready.longest / 1000, 1)} s WITHOUT A BREAK getting ready (${fixed(look.ready.ms / 1000, 1)} s in all). It may take as long as it needs, but the person's viewer loads the same page, where a long stretch can hold up Edit's window: do that work in slices of about 50 ms, with await new Promise((go) => setTimeout(go)) between them.`;
}

/** Frames a look at a stretch shows, each one, at most (1.6 s at 30 fps); 16 to a sheet, 4 across. */
export const EFFECT_FRAMES_MOST = 48;
const PER_SHEET = 16;
/** A frame's width on a sheet (px): four across stay under the 2,000 px a picture is read at whole. */
const SHEET_FRAME = 480;

/**
 * look_at_effect over a stretch, every frame of it (Sphe, Nov 12): stills at
 * moments can't show what only moves between frames, a handwriting that
 * shimmers as the board drifts under it, so a board read right in each still
 * jittered on screen. Each frame drawn by the page, tiled into numbered
 * sheets with FFmpeg, to set beside the reference's (look_at_media every_frame).
 * A long stretch is read by the looker (effect_looker.ts): the agent gets its
 * words and the frames it picks, every frame only with detail "full".
 */
async function lookAtStretch(app: ToolCall["app"], projectId: string, name: string, args: Record<string, unknown>): Promise<Content[]> {
  const fps = app.store.get(projectId)!.project.settings.fps;
  const start = typeof args.start === "number" && Number.isFinite(args.start) && args.start >= 0 ? args.start : 0;
  const end = typeof args.end === "number" && Number.isFinite(args.end) && args.end > start ? args.end : start + 1;
  const first = Math.round(start * fps);
  const last = Math.max(first, Math.round(end * fps) - 1);
  const count = Math.min(last - first + 1, EFFECT_FRAMES_MOST);
  const times = Array.from({ length: count }, (_, index) => (first + index) / fps);
  // A stretch says nothing of a frame's cost: not measured.
  const look = await trace.step("draw the stills", () => effects.look(app, projectId, name, times, SHEET_FRAME, false)).catch(toldOfWebgl);
  const sheets: { data: Uint8Array; caption: string }[] = [];
  const dir = fs.mkdtempSync(join(app.store.cacheDir(), "effect-frames-"));
  let seen: looker.Seen | null = null;
  let picked: Uint8Array | null = null;
  try {
    for (let at = 0; at < look.stills.length; at += PER_SHEET) {
      const part = look.stills.slice(at, at + PER_SHEET);
      part.forEach((still, index) => fs.writeFileSync(join(dir, `f${String(index).padStart(3, "0")}.jpg`), still.picture));
      const sheet = join(dir, `sheet-${at}.jpg`);
      const label = `drawtext=${frameCompare.labelFont(app.store.cacheDir())}:text='%{eif\\:n+${first + at}\\:d}':x=8:y=8:fontsize=22:fontcolor=yellow:box=1:boxcolor=black@0.7`;
      await tools.run([tools.ffmpeg(), "-v", "error", "-y", "-framerate", "1", "-i", join(dir, "f%03d.jpg"), "-frames:v", "1", "-vf", `${label},tile=4x${Math.ceil(part.length / 4)}:padding=4`, "-q:v", "3", sheet], { background: true });
      const from = first + at;
      sheets.push({ data: new Uint8Array(fs.readFileSync(sheet)), caption: `${name}: every frame, ${from}–${from + part.length - 1} (${fixed(from / fps, 2)}–${fixed((from + part.length - 1) / fps, 2)} s), left-to-right then down, numbered by frame` });
      for (const file of fs.readdirSync(dir)) fs.rmSync(join(dir, file), { force: true });
    }
    // Read by the looker unless every frame is asked for (detail "full") or there are few.
    if (looker.ON && args.detail !== "full" && look.stills.length >= looker.LOOKED_LEAST) {
      seen = await looker.read(app, name, first, first + look.stills.length - 1, fps, sheets);
      if (seen !== null) {
        const cells = seen.frames.map((frame) => {
          const file = join(dir, `picked-${frame}.jpg`);
          fs.writeFileSync(file, look.stills[frame - first]!.picture);
          return { files: [file], labels: [`${frame}`] };
        });
        picked = (await frameCompare.sheets(cells, null, SHEET_FRAME, 3, 2, dir, frameCompare.labelFont(app.store.cacheDir())))[0] ?? null;
      }
    }
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
  const out: Content[] = [];
  if (seen === null) for (const sheet of sheets) out.push(...image(sheet.data, sheet.caption, "image/jpeg"));
  else {
    const to = first + look.stills.length - 1;
    out.push(...text(`${name}, every frame ${first}–${to} (${fixed(first / fps, 2)}–${fixed(to / fps, 2)} s), looked at frame by frame for you:\n${seen.words}\n(detail "full" shows you every frame.)`));
    if (picked !== null) out.push(...image(picked, `${name}: frames ${seen.frames.join(", ")}, left-to-right then down, numbered by frame`, "image/jpeg"));
  }
  const lines: string[] = [];
  if (first + count <= last) lines.push(`Frames ${first + count}–${last} are left: look again with start ${fixed((first + count) / fps, 3)}.`);
  lines.push(...errorLines(look.errors));
  if (readyLine(look) !== "") lines.push(readyLine(look));
  if (look.problems.length > 0) lines.push(`BREAKS THE EFFECT CONTRACT:\n${look.problems.map((problem) => `- ${problem}`).join("\n")}`);
  if (lines.length > 0) out.push(...text(lines.join("\n")));
  return out;
}

/** Pairs a look at its frames beside a reference shows at most; 8 to a sheet. */
export const BESIDE_MOST = 24;

/**
 * look_at_effect `beside` a reference and/or `zoom`ed: each of its frames (a
 * stretch, or the moments asked) drawn at full size, cropped to the region,
 * and set beside the reference's frame at the matching moment (`beside.start`
 * lines up with the first; the rest follow at the project's pace), labelled.
 */
async function lookCompared(app: ToolCall["app"], projectId: string, name: string, args: Record<string, unknown>): Promise<Content[]> {
  const project = app.store.get(projectId)!.project;
  const { width, height, fps } = project.settings;
  const zoom = frameCompare.regionOf(args.zoom, width, height);
  const beside = args.beside as { media_id?: unknown; start?: unknown } | undefined | null;
  const reference = beside === undefined || beside === null ? null : project.media.find((one) => one.id === beside.media_id);
  if (beside !== undefined && beside !== null && (reference === undefined || reference === null)) throw new Error(`beside.media_id: no media ${String(beside.media_id)} (the reference's, from look_at_media)`);
  const refStart = typeof beside?.start === "number" && Number.isFinite(beside.start) ? beside.start : 0;
  const most = reference ? BESIDE_MOST : EFFECT_FRAMES_MOST;
  let times: number[];
  let rest = "";
  if (args.every_frame === true) {
    const start = typeof args.start === "number" && Number.isFinite(args.start) && args.start >= 0 ? args.start : 0;
    const end = typeof args.end === "number" && Number.isFinite(args.end) && args.end > start ? args.end : start + 1;
    const first = Math.round(start * fps);
    const total = Math.max(1, Math.round(end * fps) - first);
    times = Array.from({ length: Math.min(total, most) }, (_, index) => (first + index) / fps);
    if (times.length < total) rest = `Frames ${first + times.length}–${first + total - 1} are left: look again with start ${fixed((first + times.length) / fps, 3)}.`;
  } else {
    const given = Array.isArray(args.times) ? (args.times as unknown[]).filter((one): one is number => typeof one === "number" && Number.isFinite(one) && one >= 0) : [];
    if (given.length === 0) throw new Error("times (moments, seconds into the effect) or every_frame with start and end");
    if (given.length > 8) throw new Error("times: at most 8 moments a look (every_frame for a stretch)");
    times = given;
  }
  const look = await effects.look(app, projectId, name, times, 0, false).catch(toldOfWebgl);
  const dir = fs.mkdtempSync(join(app.store.cacheDir(), "effect-compare-"));
  try {
    const ours = look.stills.map((still, index) => {
      const file = join(dir, `ours${String(index).padStart(3, "0")}.png`);
      fs.writeFileSync(file, still.picture);
      return file;
    });
    let refs: string[] = [];
    const still = reference?.kind === "image";
    // Its whole copy when it's here, rather than streamed from the cloud a range at a time.
    const source = reference ? localPreviews.pathOf(app.store.cacheDir(), reference) : "";
    if (reference) {
      // A still is the same picture at every moment.
      if (still) {
        const one = (await frameCompare.framesOf(source, 0, 1, fps, width, height, dir, "ref"))[0] ?? "";
        refs = times.map(() => one);
      } else if (args.every_frame === true) refs = await frameCompare.framesOf(source, refStart, times.length, fps, width, height, dir, "ref");
      else for (const [index, time] of times.entries()) refs[index] = (await frameCompare.framesOf(source, refStart + time - times[0]!, 1, fps, width, height, dir, `ref${index}-`))[0] ?? "";
    }
    // Past the reference's end, black of the same size: every pair is as wide as the others on a sheet.
    const black = join(dir, "black.png");
    if (reference && ours.some((_, index) => (refs[index] ?? "") === "")) await tools.run([tools.ffmpeg(), "-v", "error", "-y", "-f", "lavfi", "-i", `color=black:s=${width}x${height}`, "-frames:v", "1", black], { background: true });
    const cells = ours.map((file, index) => {
      const frame = Math.round(times[index]! * fps);
      const said = `yours ${fixed(times[index]!, 2)}s f${frame}`;
      if (!reference) return { files: [file], labels: [said] };
      const ref = refs[index] ?? "";
      const at = `${fixed(refStart + times[index]! - times[0]!, 2)}s`;
      return { files: [ref === "" ? black : ref, file], labels: [ref === "" ? `reference ended before ${at}` : still ? "reference (a still)" : `reference ${at}`, said] };
    });
    const few = cells.length <= 2;
    const size = few ? 960 : 480;
    const across = reference ? (few ? 1 : 2) : few ? 2 : 4;
    const font = frameCompare.labelFont(app.store.cacheDir());
    const grid = args.grid === true ? await frameCompare.gridImage(width, height, dir, font) : null;
    const pictures = await frameCompare.sheets(cells, zoom, size, across, 4, dir, font, grid);
    const what = `${reference ? `beside ${reference.id} (reference left, yours right)` : "each frame"}${zoom === null ? "" : `, zoomed to ${zoom.width}×${zoom.height} at ${zoom.x},${zoom.y}`}${grid === null ? "" : ", the same lettered grid over both"}`;
    const out: Content[] = [];
    pictures.forEach((picture, index) => out.push(...image(picture, `${name} ${what}: sheet ${index + 1} of ${pictures.length}, left-to-right then down`, "image/jpeg")));
    const lines: string[] = rest === "" ? [] : [rest];
    lines.push(...errorLines(look.errors));
    if (readyLine(look) !== "") lines.push(readyLine(look));
    if (look.problems.length > 0) lines.push(`BREAKS THE EFFECT CONTRACT:\n${look.problems.map((problem) => `- ${problem}`).join("\n")}`);
    if (lines.length > 0) out.push(...text(lines.join("\n")));
    return out;
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

async function lookAtEffect({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const name = named(app, projectId, args);
  if ((args.beside !== undefined && args.beside !== null) || (args.zoom !== undefined && args.zoom !== null) || args.grid === true) return await lookCompared(app, projectId, name, args);
  if (args.every_frame === true) return await lookAtStretch(app, projectId, name, args);
  let times: number[] | null = null;
  if (args.times !== undefined && args.times !== null) {
    if (!Array.isArray(args.times) || args.times.some((time) => typeof time !== "number" || !Number.isFinite(time) || time < 0)) throw new Error("times is a list of seconds into the effect, each 0 or more");
    if (args.times.length > 8) throw new Error("times: at most 8 moments a look");
    times = args.times as number[];
  }
  const fps = app.store.get(projectId)!.project.settings.fps;
  // detail "full": each still at the frame's own size, for small text and fine edges.
  const full = args.detail === "full";
  // Its stills drawn, a stage of the tool call (trace.ts).
  const look = await trace.step("draw the stills", () => effects.look(app, projectId, name, times, full ? 0 : 960)).catch(toldOfWebgl);
  const out: Content[] = [];
  for (const still of look.stills) out.push(...image(still.picture, `${name} at ${fixed(still.time, 2)} s${full ? ", at full size" : ""}`, still.mime));
  const lines = [`${name}: ${look.duration > 0 ? `${fixed(look.duration, 2)} s long` : "no length (window.duration)"}.`];
  // What it leaves unpainted plays over what's beneath it: said, so a background left out by mistake is seen as one.
  if (look.stills.some((still) => still.seeThrough)) lines.push("See-through where the checkerboard shows: there it plays over whatever is beneath it on the timeline. Paint a background if it should fill the frame.");
  lines.push(...errorLines(look.errors));
  if (readyLine(look) !== "") lines.push(readyLine(look));
  if (look.problems.length > 0) lines.push(`BREAKS THE EFFECT CONTRACT:\n${look.problems.map((problem) => `- ${problem}`).join("\n")}`);
  const house = houseWords.effectLine(app.store, projectId, name);
  if (house !== null) lines.push(house);
  const cost = costLine(look, fps);
  if (cost !== "") lines.push(cost);
  const render = effects.renderLine(app, projectId, name);
  if (render !== null) lines.push(render);
  out.push(...text(lines.join("\n")));
  return out;
}

/**
 * A Google Fonts family into the project's fonts (fonts.ts), for its effects
 * to use by name at once: closer to a reference's handwriting or a brand's
 * type than Edit's own faces (Sphe, Nov 12). Google Fonts' are all open
 * licences, free to use in videos; a font from elsewhere is the person's to add.
 */
async function fetchFont({ app, args, projectId }: ToolCall): Promise<Content[]> {
  named(app, projectId, { name: "-" });
  if (typeof args.family !== "string" || args.family.trim() === "") throw new Error("family is required: its name on Google Fonts (\"Reenie Beanie\", \"Caveat\")");
  const weights = Array.isArray(args.weights) ? (args.weights as unknown[]).filter((one): one is number => typeof one === "number") : [];
  const font = await fonts.fetchGoogle(app.store, projectId, args.family, weights);
  const faces = font.faces.map((face) => `${face.weight}${face.style === "italic" ? " italic" : ""}`).join(", ");
  return text(`"${font.family}" (${faces}) is this project's (${font.slug}): use it in any effect by that name, as font-family "${font.family}" (await document.fonts.load in ready). ${font.source}. Compare it with the reference (look_at_effect beside, zoomed) before settling on it; save_to_library kind font name ${font.slug} keeps it for every agent when the person says to.`);
}

async function addEffect({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const name = named(app, projectId, args);
  const added = await effects.add(app, projectId, name);
  const fps = app.store.get(projectId)!.project.settings.fps;
  const house = houseWords.effectLine(app.store, projectId, name);
  return text(`${name} is media ${added.media}: ${fixed(added.duration, 2)} s (${Math.max(1, Math.ceil(added.duration * fps - 1e-6))} frames). Place it like a video (add_clip or apply_edit_plan with media ${added.media}); the viewer plays its page live wherever its clip is, and a change to its code shows there at once. Edit's frames (render_frame, contact_sheet) show it at once too, drawn live from its code until its render lands.${house === null ? "" : `\n${house}`}`);
}

async function effectPicture({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const name = named(app, projectId, args);
  if (typeof args.media_id !== "string") throw new Error("media_id is required");
  const time = typeof args.time === "number" && Number.isFinite(args.time) ? args.time : null;
  const given = await effects.give(app, projectId, name, args.media_id, time, typeof args.as === "string" && args.as !== "" ? args.as : null);
  return text(`effects/${name}/${given.file} (${given.width}x${given.height}): load it in the page as "${given.file}".`);
}

async function effectFootage({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const name = named(app, projectId, args);
  if (typeof args.media_id !== "string") throw new Error("media_id is required");
  const seconds = (value: unknown) => (typeof value === "number" && Number.isFinite(value) ? value : null);
  const given = await effects.giveFootage(app, projectId, name, args.media_id, seconds(args.start), seconds(args.end), typeof args.as === "string" && args.as !== "" ? args.as : null);
  const lines = [`${fixed(given.duration, 2)} s of ${args.media_id} from ${fixed(given.start, 2)} s, in effects/${name}/:`];
  if (given.video !== null) lines.push(`- "${given.video}": its picture (${given.width}x${given.height}, no sound). Play it in the page and seek it to the moment in seek(t), returning a Promise that resolves on its "seeked" (its time 0 is ${fixed(given.start, 2)} s of the media); wait for its "loadeddata" in window.ready.`);
  if (given.levels !== null) lines.push(`- "${given.levels}": its sound's levels. Load it with <script src="${given.levels}"></script> before your own script, and they're window.levels[${JSON.stringify(given.key)}]: { fps, frames, rms: [per frame], bands: [per frame][16, low to high] }, each 0 (silent) to 1; frame i is i / fps seconds in.`);
  if (given.wave !== null) lines.push(`- "${given.wave}": the sound itself, its wave. Load it the same way, and it's window.waves[${JSON.stringify(given.key)}]: { rate: ${effects.WAVE_RATE}, peak, samples: Int8Array }, sample i at i / rate seconds, -127 to 127 (the loudest of it at ±127). Draw it for a waveform: a stretch of it is the sound's own shape, where the levels are only how loud.`);
  if (given.video === null && given.levels === null) lines.push("- nothing: it has neither picture nor sound");
  return text(lines.join("\n"));
}

/** Edit's library is there (signed in), or the tool says why not. */
function cloudOn(): void {
  if (!agentLibrary.enabled()) throw new Error("The library needs this computer signed in to Edit: nothing is kept or shared signed out");
}

/** A teacher's tool: refused, in words, to anyone else. */
function teacherOnly(what: string): void {
  if (!agentLibrary.teacher()) throw new Error(`${what} is a teacher's to do (agent.teach; admins have it): this computer's account isn't one. Say so to the person: an admin can make them a teacher at accounts.spheceo.com.`);
  // Not read yet, a lesson kept now could replace one the team has, unseen (Nov 16 audit).
  if (!agentLibrary.teachingKnown()) throw new Error(`What's taught couldn't be read from Edit's cloud yet, so nothing is kept now. Say so to the person, and keep it in a moment, once it reads.`);
}

const when = (at: number) => new Date(at).toISOString().replace("T", " ").slice(0, 16);

// ---------------------------------------------------------------- where it's taught (a channel's edit lane)

/** The project's places in the library (its channel's edit lane, then its group's; null without a channel), the skills read fresh enough. */
async function placeHere(app: App, projectId: string): Promise<string[] | null> {
  // The channels too: a group made (or joined) since the turn began decides where a lesson is kept (Nov 16 audit).
  await Promise.all([agentLibrary.refreshSkills(), channels.refresh()]);
  return channels.placesOfProject(app.store.get(projectId)?.project ?? {});
}

/**
 * Where what's taught here is kept: the channel's edit style, its group's
 * unless `given` says this channel alone (channels.ts `keptIn`). An edit
 * made without a channel keeps nothing (it's taught the global skill alone),
 * refused in words for the person.
 */
function keptIn(app: App, projectId: string, given: unknown): { place: string; words: string } {
  const channel = app.store.get(projectId)?.project.channel;
  if (typeof channel !== "string" || channel === "") throw new Error("This project isn't a channel's, so nothing is kept from it: what's taught is a channel's edit style. Say so to the person: an edit made for a channel (New edit, Channel) keeps what it's taught.");
  return channels.keptIn(channel, "edit", given);
}

async function effectVersions({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const name = named(app, projectId, args);
  cloudOn();
  const listed = await agentLibrary.versions(agentLibrary.effectKey(projectId, name));
  if (listed.length === 0) return text(`${name} has no versions in Edit's library yet: one is kept each time its code settles and renders.`);
  const item = (await agentLibrary.version(agentLibrary.effectKey(projectId, name)))?.item;
  return text(listed.map((one) => `- version ${one.n}${one.n === item?.current ? " (in use)" : ""}: ${when(one.at)}, ${agentLibrary.whoIs(one.by)}${one.reason ? `, ${one.reason}` : ""}${one.from ? `, from ${one.from.key} version ${one.from.n}` : ""}, ${one.files?.length ?? 0} files`).join("\n"));
}

async function restoreEffect({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const name = named(app, projectId, args);
  cloudOn();
  const n = typeof args.version === "number" && Number.isInteger(args.version) ? args.version : null;
  if (n === null || n < 1) throw new Error("version is required: a version's number (effect_versions lists them)");
  const key = agentLibrary.effectKey(projectId, name);
  const restored = await agentLibrary.fetchInto(key, n, effects.folder(app.store, projectId, name));
  if (restored === null) throw new Error(`${name} has no version ${n}`);
  await agentLibrary.setCurrent(key, n);
  return text(`${name} is version ${n} again (${when(restored.at)}${restored.reason ? `, ${restored.reason}` : ""}): the viewer plays it now and it renders by itself. The newer versions are kept; effect_versions lists them.`);
}

/** A library kind as the agent names it: effect (a template) or sound. */
function kindArg(value: unknown): "template" | "sound" | "font" {
  if (value === "effect") return "template";
  if (value === "sound") return "sound";
  if (value === "font") return "font";
  throw new Error('kind is effect, sound or font');
}

const keyOf = (kind: "template" | "sound" | "font", name: string) => (kind === "template" ? agentLibrary.templateKey(name) : kind === "font" ? agentLibrary.fontKey(name) : agentLibrary.soundKey(name));

/** A name the library takes: lower-case letters, digits and hyphens. */
function libraryName(value: unknown, what: string): string {
  if (typeof value !== "string" || !/^[a-z0-9][a-z0-9-]{0,59}$/.test(value)) throw new Error(`${what} is lower-case letters, digits and hyphens: "${String(value)}" isn't`);
  return value;
}

async function library({ app, args, projectId }: ToolCall): Promise<Content[]> {
  named(app, projectId, { name: "-" });
  cloudOn();
  const kind = kindArg(args.kind);
  const words = typeof args.query === "string" ? args.query.toLowerCase().split(/\s+/).filter(Boolean) : [];
  // What this channel can use: its own (fonts are every project's).
  const here = await placeHere(app, projectId);
  // One read for how it's made, not brought in (Sphe, Nov 13: a new effect starts from "some inspiration here as to how
  // things are done"): its note and brief, then its page's code, from a copy outside the project that's gone after.
  if (typeof args.name === "string" && kind !== "font") {
    const name = libraryName(args.name, "name");
    const found = agentLibrary.forPlace(await agentLibrary.list(kind), here).find((one) => one.name === name);
    if (found === undefined) throw new Error(`no ${kind === "template" ? "effect" : "sound"} ${name} in the library this project can use (library lists them)`);
    const listed = await agentLibrary.current(found);
    if (librarySounds.isAudioFiles(listed?.files)) {
      const sound = await librarySounds.readMeta(found);
      if (sound === null) throw new Error(`${name}'s library audio metadata can't be read`);
      return text(`${found.name} (version ${sound.version.n}; ${agentLibrary.originOf(found, here)}) [${found.category ?? "no category"}]: ${found.note ?? ""}
Audio file: ${sound.meta.filename}, ${fixed(sound.meta.duration, 2)} s, sha256 ${sound.meta.sha256}, default source_in ${fixed(sound.meta.source_in, 2)} s and volume_db ${signed(sound.meta.volume_db, 1)} dB. use_from_library brings it into this project's media; place it as an audio clip.`);
    }
    const dir = fs.mkdtempSync(join(app.store.cacheDir(), "library-read-"));
    try {
      const version = await agentLibrary.fetchInto(found.key, found.current, join(dir, "item"));
      const entry = join(dir, "item", kind === "template" ? effects.ENTRY : effects.SOUND_ENTRY);
      const code = version !== null && fs.existsSync(entry) ? fs.readFileSync(entry, "utf8") : "";
      const files = (version?.files ?? []).map((file) => file.path).filter((path) => path !== effects.ENTRY && path !== effects.SOUND_ENTRY);
      const most = 60_000;
      return text(
        `${found.name} (version ${version?.n ?? "?"}; ${agentLibrary.originOf(found, here)}) [${found.category ?? "no category"}]: ${found.note ?? ""}${found.brief ? `\nTo change it: ${found.brief}` : ""}` +
          (files.length > 0 ? `\nBeside its page: ${files.slice(0, 40).join(", ")}${files.length > 40 ? ", …" : ""}` : "") +
          `\n\n${code.length > most ? `${code.slice(0, most)}\n… (${code.length - most} more characters: use_from_library brings it in whole)` : code}`,
      );
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  }
  const all = await agentLibrary.list(kind, args.archived === true);
  const listed = (kind === "font" ? all : agentLibrary.forPlace(all, here)).filter((one) => {
    const said = `${one.name} ${one.category ?? ""} ${one.note ?? ""}`.toLowerCase();
    return words.every((word) => said.includes(word));
  });
  const what = kind === "template" ? "effects" : kind === "font" ? "fonts" : "sounds";
  if (kind === "font") {
    const kept = await fonts.refreshCloud(app.store, true);
    if (listed.length === 0) return text(words.length === 0 ? "No fonts in Edit's library yet: fetch_font one, and it's kept (save_to_library kind font) when the person says to." : `No fonts match "${String(args.query)}".`);
    return text(listed.map((one) => {
      const font = kept.find((mine) => mine.slug === one.name);
      return `- ${one.name}${one.archived ? " (put away)" : ""}: "${font?.family ?? one.name}" (${font?.faces.map((face) => `${face.weight}${face.style === "italic" ? " italic" : ""}`).join(", ") ?? "?"}) [${one.category ?? "no category"}]: ${one.note ?? ""}`;
    }).join("\n") + "\nEach is there in every effect by its family name, as Edit's own faces are.");
  }
  // A sound asked for by name is looked for where the team's sounds are too (#111: library {query: "Riser_1sec"} found
  // nothing, the riser being a file in the team's sound library and the channel's edits, so the agent made do with others).
  const elsewhere = kind === "sound" && words.length > 0 ? await soundsElsewhere(app, projectId, words) : "";
  if (listed.length === 0) return text((words.length === 0 ? `No ${what} in Edit's library yet: write one, and it's kept when the person says to.` : `No ${kind === "sound" ? "coded " : ""}${what} match "${String(args.query)}".`) + elsewhere);
  return text(listed.map((one) => `- ${one.name}${one.archived ? " (put away)" : ""} [${one.category ?? "no category"}; ${agentLibrary.originOf(one, here)}]: ${one.note ?? ""}${one.brief ? ` To change it: ${one.brief}` : ""}`).join("\n") + elsewhere);
}

/** The sound files named like `words` in the team's sound library and in this channel's other edits: "" when none. */
async function soundsElsewhere(app: App, projectId: string, words: string[]): Promise<string> {
  const has = (said: string) => words.every((word) => said.toLowerCase().includes(word));
  const parts: string[] = [];
  const listing = await (app.library as driveLibrary.Library).list(false).catch(() => null);
  const drive = (listing?.sounds ?? []).filter((sound) => has(`${sound.name} ${sound.category} ${sound.note ?? ""}`)).slice(0, 12);
  if (drive.length > 0) parts.push(`In the team's sound library (add_from_library {id}):\n${drive.map((sound) => `- ${sound.id} | ${sound.name} (${sound.category})${sound.note === undefined ? "" : ` — ${sound.note}`}`).join("\n")}`);
  const edits = await channelUses.channelEdits(app, projectId).catch(() => null);
  if (edits !== null) {
    const counts = new Map<string, { name: string; uses: number; edits: Set<string> }>();
    for (const use of edits.edits.flatMap((edit) => channelUses.usesIn(edit, (media) => media.kind === "audio" && has(media.name)))) {
      const known = counts.get(use.media.name.toLowerCase()) ?? { name: use.media.name, uses: 0, edits: new Set<string>() };
      known.uses += 1;
      known.edits.add(use.edit.name);
      counts.set(use.media.name.toLowerCase(), known);
    }
    const found = [...counts.values()].sort((a, b) => b.uses - a.uses).slice(0, 12);
    if (found.length > 0) parts.push(`In this channel's other edits (channel_uses {query} shows how each is placed; its bring puts one here):\n${found.map((one) => `- ${one.name}: ${one.uses} use${one.uses === 1 ? "" : "s"} in ${[...one.edits].slice(0, 4).join(", ")}${one.edits.size > 4 ? ", …" : ""}`).join("\n")}`);
  }
  return parts.length === 0 ? "" : `\n\n${parts.join("\n\n")}`;
}

async function useFromLibrary({ app, args, projectId }: ToolCall): Promise<Content[]> {
  named(app, projectId, { name: "-" });
  cloudOn();
  const kind = kindArg(args.kind);
  if (kind === "font") throw new Error("a font in the library is there in every effect already, by its family name (library kind font lists them): nothing to bring in");
  const name = libraryName(args.name, "name");
  const n = typeof args.version === "number" && Number.isInteger(args.version) ? args.version : null;
  // The one of that name this channel uses (its own).
  const here = await placeHere(app, projectId);
  const found = agentLibrary.forPlace(await agentLibrary.list(kind), here).find((one) => one.name === name);
  // Only this channel's (or its group's): another channel's comes in by other_channels' bring.
  if (found === undefined) throw new Error(`no ${kind === "template" ? "effect" : "sound"} ${name} in this channel's edit style (library lists them)`);
  const listed = n === null ? await agentLibrary.current(found) : (await agentLibrary.version(found.key, n))?.version ?? null;
  if (listed === null) throw new Error(`no ${kind === "template" ? "effect" : "sound"} ${name}${n === null ? "" : ` version ${n}`} in the library`);
  // An audio file saved from media (#124) comes into the project's media directly, not into effects/.
  if (librarySounds.isAudioFiles(listed.files)) {
    const brought = await librarySounds.ensureInProject(app, projectId, found, n);
    return text(`${name} (version ${brought.version.n}) is media ${brought.mediaId}${brought.already ? ", already here as the same file" : ""}: ${brought.meta.filename}, ${fixed(brought.meta.duration, 2)} s. Place it as an audio clip; its taught defaults are source_in ${fixed(brought.meta.source_in, 2)} s and volume_db ${signed(brought.meta.volume_db, 1)} dB.`);
  }
  const as = args.as === undefined ? name : libraryName(args.as, "as");
  const into = effects.folder(app.store, projectId, as);
  if (fs.existsSync(into)) throw new Error(`there's a folder called ${as} already: give another with as`);
  const from = await agentLibrary.fetchInto(found.key, n ?? found.current, into);
  if (from === null) throw new Error(`no ${kind === "template" ? "effect" : "sound"} ${name}${n === null ? "" : ` version ${n}`} in the library`);
  effectKept.noteFrom(into, name);
  // Footage its own project handed it isn't kept (effect_kept.ts): this project gives its own, by the same name.
  const expected = effectKept.given(into);
  const footage = Object.keys(expected).filter((path) => path.endsWith(".mp4") && !fs.existsSync(join(into, path)));
  const shape = (path: string) => {
    const one = expected[path]!;
    return `${path}: ${one.seconds > 0 ? `${fixed(one.seconds, 1)} s of ` : ""}footage${one.width !== undefined && one.height !== undefined ? ` ${one.width}x${one.height}` : ""} where it was made`;
  };
  // Done here, not left to the person (the M1 trial, Nov 22: the agent told them of the tool instead).
  const give = footage.length === 0 ? "" : ` Its page plays footage it isn't kept with (${footage.map(shape).join("; ")}): give it this project's now with effect_footage, as: ${footage.map((path) => JSON.stringify(path.replace(/\.mp4$/u, ""))).join(", ")}, the footage on this timeline it's for; ask the person which only when that isn't plain, and never leave the tool to them.`;
  return text(`effects/${as}/ is ${name} (version ${from.n}, ${from.files?.length ?? 0} files): yours to change.${give}${kind === "sound" ? " make_sound renders it." : " Look at it, then add_effect."}`);
}

async function saveToLibrary({ app, args, projectId }: ToolCall): Promise<Content[]> {
  named(app, projectId, { name: "-" });
  cloudOn();
  teacherOnly("Keeping it in the library");
  const kind = kindArg(args.kind);
  const name = typeof args.name === "string" ? libraryName(args.name, "name") : "";
  const as = args.as === undefined ? name : libraryName(args.as, "as");
  const line = (field: string, most: number) => {
    const value = args[field];
    if (typeof value !== "string" || value.trim() === "") throw new Error(`${field} is required`);
    if (value.length > most) throw new Error(`${field} is at most ${most} characters: keep it short`);
    return value.trim();
  };
  if (kind === "font") {
    if (typeof args.name !== "string") throw new Error("name is required: the font's folder from fetch_font");
    // A font the project fetched (fetch_font), kept for every agent: its note says when it's the one to use.
    const font = fonts.projectFonts(app.store, projectId).find((one) => one.slug === name);
    if (font === undefined) throw new Error(`no font ${name} in this project: fetch_font it first (the project's are ${fonts.projectFonts(app.store, projectId).map((one) => one.slug).join(", ") || "none"})`);
    const kept = await agentLibrary.save(keyOf(kind, as), as, font.dir, { category: line("category", 40), note: line("note", 160), ...(typeof args.reason === "string" && args.reason !== "" ? { reason: args.reason } : {}) });
    await fonts.refreshCloud(app.store, true);
    return text(kept.made ? `${as} ("${font.family}") is version ${kept.n} in the library: every edit's effects, in every channel, have it by that name now. If the person said when to use it ("on evidence boards from now on"), remember that too.` : `${as} is already exactly this (version ${kept.n}).`);
  }
  // An audio file saved straight from this project's media (#124): `media_id` chooses
  // this over the coded-sound folder form. Its version is the bytes plus library-sound.json's
  // metadata, so another project never imports a Drive link by hand.
  if (kind === "sound" && typeof args.media_id === "string") {
    const project = app.store.get(projectId)?.project;
    if (project === undefined) throw new Error("project vanished");
    const media = project.media.find((one) => one.id === args.media_id);
    if (media === undefined) throw new Error(`no media ${String(args.media_id)} in this project`);
    if (media.kind !== "audio") throw new Error(`${media.id} is ${media.kind}, not audio: save_to_library's media_id is an audio media id`);
    const placed = project.clips.find((one) => one.type === "audio" && one.media === media.id);
    const clip = placed?.type === "audio" ? placed : undefined;
    const numberArg = (field: string, fallback: number, least: number | null): number => {
      const value = args[field];
      if (value === undefined) return fallback;
      if (typeof value !== "number" || !Number.isFinite(value)) throw new Error(`${field} is a number`);
      if (least !== null && value < least) throw new Error(`${field} is at least ${least}`);
      return value;
    };
    const defaults = { volume_db: numberArg("volume_db", clip?.volume_db ?? 0, null), source_in: numberArg("source_in", clip?.source_in ?? 0, 0) };
    if (defaults.source_in >= media.duration && media.duration > 0) throw new Error(`source_in ${fixed(defaults.source_in, 2)} s is outside ${media.name}'s ${fixed(media.duration, 2)} s`);
    const target = args.as === undefined ? librarySounds.slugify(media.name) : libraryName(args.as, "as");
    if (target === "") throw new Error(`${media.name} has no letters or digits for a library name: give one with as`);
    const category = line("category", 40);
    const note = line("note", 160);
    const brief = typeof args.brief === "string" && args.brief.trim() !== "" ? line("brief", 240) : undefined;
    await placeHere(app, projectId);
    const where = keptIn(app, projectId, args.for);
    const dir = await fs.promises.mkdtemp(join(os.tmpdir(), "edit-library-audio-save-"));
    try {
      const meta = await librarySounds.stageFromMedia(app, media, dir, defaults);
      const kept = await agentLibrary.save(agentLibrary.ownKey(kind, where.place, target), target, dir, { category, note, ...(brief !== undefined ? { brief } : {}), ...(typeof args.reason === "string" && args.reason !== "" ? { reason: args.reason } : {}) });
      return text((kept.made ? `${target} is version ${kept.n} in the library, in this channel's edit style${where.words === "" ? "" : ` ${where.words}`}: ${meta.filename}, ${fixed(meta.duration, 2)} s, sha256 ${meta.sha256.slice(0, 12)}…, default source_in ${fixed(meta.source_in, 2)} s and volume_db ${signed(meta.volume_db, 1)} dB. use_from_library brings it into any project here as media; a lesson can require it in the intro with remember's intro_sounds.` : `${target} is already exactly this audio file and metadata (version ${kept.n}).`));
    } finally {
      await fs.promises.rm(dir, { recursive: true, force: true });
    }
  }
  if (typeof args.name !== "string") throw new Error("name is required: the effect's folder under effects/ (or give media_id for an audio file)");
  const dir = effects.folder(app.store, projectId, name);
  const entry = kind === "template" ? effects.ENTRY : effects.SOUND_ENTRY;
  if (!fs.existsSync(join(dir, entry))) throw new Error(`effects/${name}/ has no ${entry}`);
  // Optional in the schema only because a font has none.
  if (typeof args.brief !== "string" || args.brief.trim() === "") throw new Error(`brief is required for ${kind === "sound" ? "a sound" : "an effect"}: how to change it without making it again, in a line or two`);
  if (args.also !== undefined && (!Array.isArray(args.also) || args.also.some((one) => typeof one !== "string"))) throw new Error("also is a list of the folder's files to keep as well, by their paths inside it");
  // Only what its page draws from (effect_kept.ts): never the references and tests beside it, nor this video's footage,
  // whose note says only what another project gives it.
  effectKept.forLibrary(dir);
  const files = effectKept.needed(dir, entry, (args.also as string[] | undefined) ?? []);
  await placeHere(app, projectId);
  const where = keptIn(app, projectId, args.for);
  const kept = await agentLibrary.save(agentLibrary.ownKey(kind, where.place, as), as, dir, { category: line("category", 40), note: line("note", 160), brief: line("brief", 240), only: files.keep, ...(typeof args.reason === "string" && args.reason !== "" ? { reason: args.reason } : {}) });
  const handed = effectKept.given(dir);
  const left =
    files.left.length === 0
      ? ""
      : ` Left out, as its page doesn't load them: ${files.left.map((one) => `${one.path} (${effectKept.sizeText(one.size)}${handed[one.path] === undefined ? "" : ", this video's footage: a project using it gives its own with effect_footage"})`).join(", ")}. If the page does need one (a name its code builds), keep it again with also naming it.`;
  return text((kept.made ? `${as} is version ${kept.n} in the library, in this channel's edit style${where.words === "" ? "" : ` ${where.words}`}: what its projects start from.` : `${as} is already exactly this (version ${kept.n}).`) + left);
}

async function removeEffectFiles({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const name = named(app, projectId, args);
  if (!Array.isArray(args.paths) || args.paths.length === 0 || args.paths.some((one) => typeof one !== "string")) throw new Error("paths is a list of the effect's files to take out, by their paths inside its folder");
  const dir = effects.folder(app.store, projectId, name);
  if (!fs.existsSync(dir)) throw new Error(`there's no effect ${name} in this project (effects/${name}/)`);
  const entry = fs.existsSync(join(dir, effects.SOUND_ENTRY)) && !fs.existsSync(join(dir, effects.ENTRY)) ? effects.SOUND_ENTRY : effects.ENTRY;
  const gone = effectKept.remove(dir, entry, args.paths as string[]);
  return text(`Taken out of effects/${name}/: ${gone.map((one) => `${one.path} (${effectKept.sizeText(one.size)})`).join(", ")}. Look at it again if its page used one; save_to_library keeps it as its next version, without them.`);
}

async function archiveInLibrary({ app, args, projectId }: ToolCall): Promise<Content[]> {
  named(app, projectId, { name: "-" });
  cloudOn();
  teacherOnly("Putting it away");
  const name = libraryName(args.name, "name");
  if (args.kind === "skill" && name === agentLibrary.GLOBAL) throw new Error("the global skill stays: it's Edit's own");
  // A channel's add-on is switched off by its own tool, whose item says so (put away, the group's would win again unseen; Nov 21).
  if (args.kind === "skill" && agentLibrary.isAddon(name)) throw new Error(`${name} is one of this channel's add-ons, not a lesson: switch it off with set_addon (on: false), never put it away.`);
  // This channel's own (a font is every project's).
  const kind = args.kind === "skill" ? "skill" : kindArg(args.kind);
  let key = keyOf("font", name);
  if (kind !== "font") {
    keptIn(app, projectId, undefined);
    // The one of that name this channel uses: its own, else its group's.
    const places = (await placeHere(app, projectId)) ?? [];
    const seen = agentLibrary.forPlace(await agentLibrary.list(kind, true), places).find((one) => one.name === name);
    if (seen === undefined || !places.includes(agentLibrary.ownPlaceOf(seen.key) ?? "")) throw new Error(`no ${kind === "template" ? "effect" : kind} ${name} in this channel's edit style`);
    key = seen.key;
  }
  const archived = args.archived !== false;
  await agentLibrary.archive(key, archived);
  if (args.kind === "skill") agentLibrary.forgetSkills();
  if (args.kind === "font") await fonts.refreshCloud(app.store, true);
  return text(archived ? `${name} is put away: out of every list, its versions kept (archived: false brings it back).` : `${name} is back.`);
}

export async function rememberEditLesson({ app, args, projectId, channel: givenChannel }: Pick<ToolCall, "app" | "args" | "projectId"> & { channel?: string }): Promise<Content[]> {
  named(app, projectId, { name: "-" });
  cloudOn();
  if (!agentLibrary.teacher()) throw new Error(`Remembering it for this channel's agents is a teacher's to do (agent.teach; admins have it): this computer's account isn't one. Say so to the person: an admin can make them a teacher at accounts.spheceo.com.`);
  const projectChannel = projectId === "" ? undefined : app.store.get(projectId)?.project.channel;
  const channel = givenChannel ?? (typeof projectChannel === "string" && projectChannel !== "" ? projectChannel : undefined);
  if (channel === undefined) throw new Error("This project isn't a channel's, so nothing is kept from it: what's taught is a channel's edit style. Say so to the person: an edit made for a channel (New edit, Channel) keeps what it's taught.");
  const skill = libraryName(args.skill, "skill");
  if (skill === agentLibrary.GLOBAL) throw new Error("the global skill is Edit's own: give your own a name");
  // A channel's add-ons are kept by their own tool, never written over by hand.
  const reserved = agentLibrary.reservedName(skill);
  if (reserved !== null) throw new Error(reserved);
  if (args.change === undefined && args.intro_sounds === undefined && (typeof args.text !== "string" || args.text.trim() === "")) throw new Error("text is required (or change, for part of a skill that's there)");
  if (typeof args.reason !== "string" || args.reason.trim() === "") throw new Error("reason is required: what the person said");
  const note = typeof args.note === "string" && args.note.trim() !== "" ? args.note.trim() : undefined;
  if (note !== undefined && note.length > 160) throw new Error("note is at most 160 characters: when to read it");
  // Ask before holding the lesson locally: a server just started often hasn't read yet although the cloud answers.
  // Only when it still hasn't read (`refreshSkills` itself waits at most SKILLS_WAIT_MS) is the call queued.
  if (!agentLibrary.teachingKnown() && args.queued_source === undefined) await agentLibrary.refreshSkills();
  if (!agentLibrary.teachingKnown() && args.queued_source === undefined && args.dry_run !== true) return text(teachingQueue.enqueue(app, projectId, args, channel));
  teacherOnly("Remembering it for this channel's agents");
  // A channel-level call (`edit lessons add`) has no project: its channel itself is the context. A project's call
  // takes the same places and scope from its own channel, so both are the edit lane's one remember path.
  await Promise.all([agentLibrary.refreshSkills(), channels.refresh()]);
  const places = channels.placesOf(channel, "edit");
  const where = channels.keptIn(channel, "edit", args.for);
  // A part's skill, or one already longer than a memory (the house rules, always in mind): saved whole again with the change,
  // or with change, just the lines that change (teaching.ts changeLesson), the rest word for word however long it is.
  const before = agentLibrary.skill(skill, places);
  const changing = args.change !== undefined;
  if (changing && before === undefined) throw new Error(`there's no ${skill} to change: give its text to keep it as a new skill`);
  if (!changing && typeof args.text !== "string" && before === undefined) throw new Error(`there's no ${skill} to attach sounds to: give its text to keep it as a new skill`);
  const changed = changing ? changeLesson(skill, before!.text, args.change) : typeof args.text === "string" ? { text: args.text.trim(), added: args.text.trim() } : { text: before!.text, added: "" };
  // A lesson's required intro sounds are library sound names (#124), checked now so a
  // misspelt or coded sound isn't taught. The canonical line is part of the lesson, so
  // read_skill, briefs and the audit all parse the same thing.
  let introNames: string[] | undefined;
  if (args.intro_sounds !== undefined) {
    if (!Array.isArray(args.intro_sounds) || args.intro_sounds.some((one) => typeof one !== "string")) throw new Error("intro_sounds is a list of library sound names");
    introNames = [...new Set((args.intro_sounds as string[]).map((one) => libraryName(one, "an intro sound's name")))];
    const sounds = agentLibrary.forPlace(await agentLibrary.list("sound"), places);
    const bad = (await Promise.all(introNames.map(async (one): Promise<string | null> => {
      const item = sounds.find((sound) => sound.name === one);
      if (item === undefined) return `${one} isn't in this channel/group library`;
      const listed = await agentLibrary.current(item);
      return librarySounds.isAudioFiles(listed?.files) ? null : `${one} is a coded sound, not an audio file`;
    }))).filter((one): one is string => one !== null);
    if (bad.length > 0) throw new Error(`intro_sounds: ${bad.join("; ")}`);
  }
  // A line change doesn't drop a requirement it never touched: only intro_sounds itself rewrites
  // or removes that line (an empty list removes it). A canonical line already in the changed text wins.
  const keptIntroNames = introNames === undefined && changing && librarySounds.requiredInLesson(changed.text).length === 0 ? librarySounds.requiredInLesson(before!.text) : [];
  const finalText = introNames !== undefined ? librarySounds.withRequired(changed.text, introNames) : keptIntroNames.length > 0 ? librarySounds.withRequired(changed.text, keptIntroNames) : changed.text;
  const part = note !== undefined || before?.note !== undefined || (before?.text.length ?? 0) > MEMORY_MOST;
  const most = changing ? changedMost(part ? PART_MOST.edit : MEMORY_MOST, before!.text.length) : part ? PART_MOST.edit : MEMORY_MOST;
  const refused = lessonRefusal(finalText, "edit", part, most, changing ? before!.text.length : undefined);
  const dry = args.dry_run === true;
  if (refused !== null && !dry) throw new Error(refused);
  // What it contradicts or reaches past is said first, and kept only once the person says so (teaching_conflicts.ts,
  // #119): for a change, the words it puts in, read in the lesson whole. The note backstop refuses one note rewriting
  // several lessons silently.
  const settled = typeof args.settled === "string" && args.settled.trim() !== "";
  const rewriting = before !== undefined && finalText.trim() !== before.text.trim();
  const noteScope = projectId === "" ? `channel:${channel}` : projectId;
  const crossRewrite = settled ? null : crossLessonRewriteRefusal(noteScope, args.reason, skill, rewriting);
  let clashes: teachingConflicts.Conflict[] | null = [];
  let scope: teachingConflicts.ScopeProblem[] = [];
  if (!settled && changed.added !== "") {
    const checked = await teachingConflicts.review(skill, changed.added, agentLibrary.memories(places), changing ? finalText : undefined, args.reason);
    clashes = checked?.conflicts ?? null;
    scope = checked?.scope ?? [];
  }
  // A dry run (#106): what it would read, its length, scope and clashes, nothing kept.
  if (dry) return text(dryRun(skill, finalText, most, before?.text, refused, teachingConflicts.dryLine(clashes), teachingConflicts.scopeDryLine(scope), crossRewrite));
  if (crossRewrite !== null) throw new Error(crossRewrite);
  noteLessonUsed(noteScope, args.reason, skill);
  if (scope.length > 0 && clashes !== null && clashes.length > 0) throw new Error(teachingConflicts.scopeClashRefusal(scope, clashes));
  if (scope.length > 0) throw new Error(teachingConflicts.scopeRefusal(scope));
  if (clashes !== null && clashes.length > 0) throw new teachingConflicts.Clash(clashes);
  // A part keeps its note when it's saved somewhere else (a channel's own changed for its group).
  const key = agentLibrary.ownKey("skill", where.place, skill);
  const reason = settled ? `${args.reason.trim()} (settled against what was taught: ${String(args.settled).trim()})` : args.reason.trim();
  // The version carries this call's stable id even before anything is queued: when the mutation lands but its
  // answer is lost, the queued retry is the relay's `made: false`, never a second version (#173).
  const source = typeof args.queued_source === "string" ? args.queued_source : `teaching-queue:${teachingQueue.idOf(projectId, args)}`;
  let saved: { n: number };
  try {
    saved = await agentLibrary.saveSkill(skill, finalText, reason, note ?? before?.note, { key, ...(before?.key === key && before.latest !== undefined ? { latest: before.latest } : {}), source });
  } catch (error) {
    if (teachingQueue.cloudUnanswered(error)) return text(teachingQueue.enqueue(app, projectId, args, channel));
    throw error;
  }
  // Kept for the group while this channel has its own of that name: the channel's still wins here.
  const shadowed = places !== null && where.place !== places[0] && agentLibrary.ownPlaceOf(before?.key ?? "") === places[0];
  agentLibrary.forgetSkills();
  const changedExisting = changing || (typeof args.text !== "string" && introNames !== undefined);
  const soundsSaid = introNames === undefined ? "" : introNames.length === 0 ? " Required intro sounds removed." : ` Required intro sounds attached: ${introNames.join(", ")}.`;
  return text(`${changedExisting ? "Changed" : "Remembered as"} ${skill} (version ${saved.n}) in this channel's edit style${where.words === "" ? "" : ` ${where.words}`}: its agents have it from their next turn.${soundsSaid}${shadowed ? ` This channel's own ${skill} still wins here: change that one (for: "channel") to change it for this channel.` : ""}${clashes === null ? teachingConflicts.UNCHECKED : ""}`);
}

// ---------------------------------------------------------------- the teaching draft (teaching_draft.ts; Sphe, Nov 22)

/** A `for` the draft keeps, or none. */
const forOf = (value: unknown): "group" | "channel" | undefined => (value === "group" || value === "channel" ? value : value === undefined || value === null ? undefined : (() => { throw new Error('for is "group" or "channel"'); })());

/** A string the draft needs, trimmed, at most `most` characters. */
function said(value: unknown, what: string, most: number): string {
  if (typeof value !== "string" || value.trim() === "") throw new Error(`${what} is required`);
  if (value.trim().length > most) throw new Error(`${what} is at most ${most} characters`);
  return value.trim();
}

/** What's taught now in `lane` of the project's channel, by name (the channel's own winning over its group's). */
function taughtIn(channel: string, lane: draft.Lane): agentLibrary.Skill[] {
  return lane === "edit" ? agentLibrary.memories(channels.placesOf(channel, "edit")) : lanes.lessonsOf({ channel, lane });
}

async function draftTeaching({ app, args, projectId }: ToolCall): Promise<Content[]> {
  named(app, projectId, { name: "-" });
  const channel = app.store.get(projectId)!.project.channel;
  if (typeof channel !== "string" || channel === "") throw new Error("This project isn't a channel's, so nothing is drafted or kept from it.");
  const now = draft.read(app.store, projectId);
  const list = (value: unknown, what: string): Record<string, unknown>[] => {
    if (value === undefined || value === null) return [];
    if (!Array.isArray(value) || value.some((one) => typeof one !== "object" || one === null)) throw new Error(`${what} is a list of objects`);
    return value as Record<string, unknown>[];
  };
  const names = (value: unknown, what: string): string[] => {
    if (value === undefined || value === null) return [];
    if (!Array.isArray(value) || value.some((one) => typeof one !== "string")) throw new Error(`${what} is a list of names in the draft`);
    return value as string[];
  };
  const done: string[] = [];
  await placeHere(app, projectId);
  for (const given of list(args.lessons, "lessons")) {
    const name = libraryName(given.name, "a lesson's name");
    const lane = given.lane === undefined ? "edit" : typeof given.lane === "string" && (draft.LANES as readonly string[]).includes(given.lane) ? (given.lane as draft.Lane) : (() => { throw new Error(`${name}: lane is ${draft.LANES.join(", ")}`); })();
    const reserved = agentLibrary.reservedName(name);
    if (reserved !== null) throw new Error(reserved);
    const text = said(given.text, `${name}: text`, PART_MOST[lane]);
    const note = given.note === undefined || given.note === "" ? undefined : said(given.note, `${name}: note`, 160);
    const quoted = said(given.said, `${name}: said`, 600);
    // Checked now as remember will check it, so it moves word for word: a part (with a note, or one taught as a part) up to its lane's longest, else a memory.
    const before = taughtIn(channel, lane).find((one) => one.name === name);
    const part = note !== undefined || before?.note !== undefined || (before?.text.length ?? 0) > MEMORY_MOST;
    const refused = lessonRefusal(text, lane, part, part ? PART_MOST[lane] : MEMORY_MOST);
    if (refused !== null) throw new Error(`${name}: ${refused.replace("(a longer part, read when needed, takes a note)", "(a longer part takes a note: when to read it)")}`);
    if (taughtIn(channel, lane).some((one) => one.name === name && one.text.trim() === text)) {
      done.push(`${name} is taught already, word for word: not drafted`);
      continue;
    }
    // A draft is unseen, never the person's review of wider wording: it is held to the same scope as a kept lesson (#119).
    const scope = (await teachingConflicts.review(name, text, taughtIn(channel, lane), undefined, quoted))?.scope ?? [];
    if (scope.length > 0) throw new Error(`${name}: ${teachingConflicts.scopeRefusal(scope, "drafted")}`);
    const lesson: draft.Lesson = { name, lane, text, said: quoted, at: Date.now(), ...(note !== undefined ? { note } : {}), ...(forOf(given.for) !== undefined ? { for: forOf(given.for)! } : {}) };
    const at = now.lessons.findIndex((one) => one.name === name && one.lane === lane);
    if (at >= 0) now.lessons[at] = lesson;
    else if (now.lessons.length >= draft.LESSONS_MOST) throw new Error(`the draft holds ${draft.LESSONS_MOST} lessons at most: teach or drop some first`);
    else now.lessons.push(lesson);
    done.push(`${at >= 0 ? "changed" : "drafted"} lesson ${name} [${lane}]`);
  }
  for (const given of list(args.effects, "effects")) {
    const name = libraryName(given.name, "an effect's name");
    const kind = given.kind === "sound" ? "sound" : "effect";
    const entry = kind === "sound" ? effects.SOUND_ENTRY : effects.ENTRY;
    if (!fs.existsSync(join(effects.folder(app.store, projectId, name), entry))) throw new Error(`effects/${name}/ has no ${entry}: draft an effect built in this project`);
    const as = given.as === undefined || given.as === "" ? undefined : libraryName(given.as, `${name}: as`);
    const effect: draft.Effect = { name, kind, category: said(given.category, `${name}: category`, 40), note: said(given.note, `${name}: note`, 160), brief: said(given.brief, `${name}: brief`, 240), said: said(given.said, `${name}: said`, 600), at: Date.now(), ...(as !== undefined ? { as } : {}), ...(forOf(given.for) !== undefined ? { for: forOf(given.for)! } : {}) };
    const at = now.effects.findIndex((one) => one.name === name);
    if (at >= 0) now.effects[at] = effect;
    else if (now.effects.length >= draft.EFFECTS_MOST) throw new Error(`the draft holds ${draft.EFFECTS_MOST} effects at most: teach or drop some first`);
    else now.effects.push(effect);
    done.push(`${at >= 0 ? "changed" : "drafted"} ${kind} ${name}`);
  }
  const known = (name: string) => now.lessons.some((one) => one.name === name) || now.effects.some((one) => one.name === name);
  for (const name of names(args.asked, "asked")) {
    if (!known(name)) throw new Error(`asked: there's no ${name} in the draft`);
    for (const one of [...now.lessons, ...now.effects]) if (one.name === name) one.asked = true;
  }
  for (const name of names(args.drop, "drop")) {
    if (!known(name)) throw new Error(`drop: there's no ${name} in the draft`);
    now.lessons = now.lessons.filter((one) => one.name !== name);
    now.effects = now.effects.filter((one) => one.name !== name);
    done.push(`dropped ${name}`);
  }
  if (done.length === 0 && names(args.asked, "asked").length === 0) throw new Error("give lessons or effects to draft, asked, or drop");
  draft.write(app.store, projectId, now);
  return text(`${done.join("; ") || "marked as asked"}. The draft holds ${now.lessons.length} lesson${now.lessons.length === 1 ? "" : "s"} and ${now.effects.length} effect${now.effects.length === 1 ? "" : "s"}, unseen by the person.`);
}

async function teachDrafted({ app, args, projectId, scope }: ToolCall): Promise<Content[]> {
  named(app, projectId, { name: "-" });
  cloudOn();
  teacherOnly("Teaching the draft");
  const channel = app.store.get(projectId)!.project.channel;
  if (typeof channel !== "string" || channel === "") throw new Error("This project isn't a channel's, so nothing is drafted or kept from it.");
  const now = draft.read(app.store, projectId);
  const wanted = args.names === undefined || args.names === null ? null : Array.isArray(args.names) && args.names.every((one) => typeof one === "string") ? new Set(args.names as string[]) : (() => { throw new Error("names is a list of the draft's names (leave it out for all of it)"); })();
  if (wanted !== null) for (const name of wanted) if (!now.lessons.some((one) => one.name === name) && !now.effects.some((one) => one.name === name)) throw new Error(`there's no ${name} in the draft`);
  if (now.lessons.length === 0 && now.effects.length === 0) return text("The draft is empty: nothing to teach.");
  const kept: string[] = [];
  const left: string[] = [];
  const keptLessons = new Set<draft.Lesson>();
  const keptEffects = new Set<draft.Effect>();
  // Each through the tool a kept one takes (remember, a lane's remember, save_to_library), word for word.
  for (const one of now.lessons) {
    if (wanted !== null && !wanted.has(one.name)) continue;
    const given = { skill: one.name, text: one.text, reason: one.said, ...(one.note !== undefined ? { note: one.note } : {}), ...(one.for !== undefined ? { for: one.for } : {}) };
    try {
      if (taughtIn(channel, one.lane).some((taught) => taught.name === one.name && taught.text.trim() === one.text.trim())) kept.push(`${one.name} (taught already, word for word)`);
      else if (one.lane === "edit") kept.push(textOf(await rememberEditLesson({ app, args: given, projectId })));
      else kept.push(await lanes.call("remember", given, { channel, lane: one.lane }));
      keptLessons.add(one);
    } catch (error) {
      left.push(`${one.name}: ${error instanceof Error ? error.message : String(error)}`);
    }
  }
  for (const one of now.effects) {
    if (wanted !== null && !wanted.has(one.name)) continue;
    const given = { kind: one.kind, name: one.name, category: one.category, note: one.note, brief: one.brief, reason: one.said, ...(one.as !== undefined ? { as: one.as } : {}), ...(one.for !== undefined ? { for: one.for } : {}) };
    try {
      kept.push(textOf(await saveToLibrary({ app, args: given, projectId, scope })));
      keptEffects.add(one);
    } catch (error) {
      left.push(`${one.name}: ${error instanceof Error ? error.message : String(error)}`);
    }
  }
  // What went is gone from the draft; what didn't stays, for the person to settle.
  const after = draft.read(app.store, projectId);
  draft.write(app.store, projectId, {
    ...after,
    lessons: after.lessons.filter((one) => ![...keptLessons].some((gone) => gone.name === one.name && gone.lane === one.lane && gone.text === one.text)),
    effects: after.effects.filter((one) => ![...keptEffects].some((gone) => gone.name === one.name && gone.at === one.at)),
  });
  return text([kept.length === 0 ? "Nothing was kept." : `Kept:\n${kept.map((one) => `- ${one}`).join("\n")}`, left.length === 0 ? "" : `Left in the draft:\n${left.map((one) => `- ${one}`).join("\n")}`].filter((one) => one !== "").join("\n"));
}

const textOf = (content: Content[]): string => content.map((one) => (one.type === "text" ? one.text : "")).join(" ").trim();

async function readSkill({ app, args, projectId }: ToolCall): Promise<Content[]> {
  named(app, projectId, { name: "-" });
  const name = libraryName(args.name, "name");
  const found = agentLibrary.skill(name, await placeHere(app, projectId));
  if (found === undefined) throw new Error(`no skill ${name}: the ones there are listed in your instructions`);
  let sounds: string[] = [];
  try {
    sounds = await librarySounds.ensureRequired(app, projectId, found.text);
  } catch (error) {
    sounds = [`the required intro sounds couldn't be brought in yet (${error instanceof Error ? error.message : String(error)})`];
  }
  return text(found.text + (sounds.length === 0 ? "" : `\n\nRequired intro sounds for this project:\n${sounds.map((one) => `- ${one}`).join("\n")}`));
}

async function makeSound({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const name = named(app, projectId, args);
  const made = await effects.makeSound(app, projectId, name);
  return text(`${name} is media ${made.media}: ${fixed(made.duration, 2)} s. Place it as an audio clip; make_sound again after changing its code (the same media plays the new sound).`);
}

/** A box [x0, y0, x1, y1] from the agent, or the error that says what one is. */
function boxOf(value: unknown, what: string): [number, number, number, number] {
  if (!Array.isArray(value) || value.length !== 4 || value.some((one) => typeof one !== "number" || !Number.isFinite(one))) throw new Error(`${what} is [x0, y0, x1, y1] in project pixels from the top-left`);
  return value as [number, number, number, number];
}

async function effectTrack({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const name = named(app, projectId, args);
  if (typeof args.time !== "number" || !Number.isFinite(args.time) || args.time < 0) throw new Error("time is required: the timeline second the boxes are as given");
  if (!Array.isArray(args.points)) throw new Error("points is a list of {name, box, boxes?}");
  const points = (args.points as unknown[]).map((given, at): effectInputs.Point => {
    const point = (typeof given === "object" && given !== null ? given : {}) as Record<string, unknown>;
    if (typeof point.name !== "string") throw new Error(`points[${at}] needs a name`);
    const boxes = Array.isArray(point.boxes)
      ? (point.boxes as unknown[]).map((more) => {
          const one = (typeof more === "object" && more !== null ? more : {}) as Record<string, unknown>;
          if (typeof one.time !== "number") throw new Error(`${point.name}'s boxes are {time, box}`);
          return { time: one.time, box: boxOf(one.box, `${point.name}'s box at ${one.time}`) };
        })
      : [];
    return { name: point.name, box: boxOf(point.box, `${point.name}'s box`), boxes };
  });
  const span: [number | null, number | null] = [typeof args.from === "number" ? args.from : null, typeof args.to === "number" ? args.to : null];
  return text(await effectInputs.track(app, projectId, name, args.time, points, span, typeof args.as === "string" ? args.as : "track"));
}

async function effectBeneath({ app, args, projectId }: ToolCall): Promise<Content[]> {
  const name = named(app, projectId, args);
  const made = await effectInputs.beneath(app, projectId, name);
  return text(
    `effects/${name}/${effectInputs.BENEATH}: what the tracks below ${name}'s clip show over its ${fixed(made.seconds, 2)} s (no sound), second t of it at second t of the effect${made.made ? "" : " (already of what's there now)"}. ` +
      `Play it in the page (a <video> you seek to t and wait for, as effect_footage's) and draw it as you like: blurred, bent, refracted, cut up. Edit makes it again by itself when what's beneath changes, or the clip moves; the effect is rendered again after it. If it reads only part of the frame, say so in effects/${name}/beneath-region.json as {"x":0,"y":0,"width":500,"height":300} (project pixels from the frame's centre, or {"regions":[…]}): a pure regional blur outside it then doesn't make the effect again.`,
  );
}

const TOOLS: [string, (call: ToolCall) => Promise<Content[]>][] = [
  ["effect_track", effectTrack],
  ["effect_beneath", effectBeneath],
  ["effect_versions", effectVersions],
  ["restore_effect", restoreEffect],
  ["library", library],
  ["use_from_library", useFromLibrary],
  ["save_to_library", saveToLibrary],
  ["remove_effect_files", removeEffectFiles],
  ["archive_in_library", archiveInLibrary],
  ["remember", rememberEditLesson],
  ["draft_teaching", draftTeaching],
  ["teach_drafted", teachDrafted],
  ["read_skill", readSkill],
  ["make_sound", makeSound],
  ["effect_footage", effectFootage],
  ["look_at_effect", lookAtEffect],
  ["fetch_font", fetchFont],
  ["add_effect", addEffect],
  ["effect_picture", effectPicture],
];

/** Registers the effects' tools with the MCP server, and the add-ons' beside them (once; later calls do nothing). */
export function registerEffectTools(): void {
  effectInputs.start();
  registerAddonTools();
  for (const [name, handler] of TOOLS) {
    if (handlerFor(name)?.handler === handler) continue;
    registerTool(name, handler);
  }
}
