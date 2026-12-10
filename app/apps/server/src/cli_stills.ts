// `edit stills`: frames of the edit as it exports, saved as pictures for approval (#36, Dec 1: a shell loop of MCP
// `render_frame` calls, each base64 decoded, then `cp` into a folder).
//
//   edit stills <project> <time> [<time> …] [--out <dir>] [--grid]
//   edit stills <project> --sweep [--every 5] [--grid]
//
// --grid tiles the stills into one labelled contact sheet, each tile labelled with its timeline time. --sweep picks
// the middle of every graphic clip plus a frame every N minutes (default 5) across the edit, and reports timeline
// graphics that are unrendered, hidden or empty.
//
// A time is seconds (14, 12.5), m:ss (0:14, 1:02.5) or h:mm:ss, or a frame (300f). Each is drawn at the edit's own
// size by the agent's `render_frame` (what the export draws there), written as `<project short id>-<m>m<ss>s.png`
// into `--out` (default a fresh folder in the temp directory), and its path printed.

import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

import { api, checkFlags, flags, resolveProject, wantHelp } from "./cli_client.ts";
import * as frameCompare from "./frame_compare.ts";

const USAGE = "usage: edit stills <project> <time> [<time> …] [--grid] [--sweep] [--every 5] [--watermark] [--language <es|de|…>] [--out <dir>] [--json]  (times: 14, 0:14, 1:02.5, 300f)";

/** Extracts any `LIVE:` notices returned by `render_frame` when an effect was drawn live (#53). */
export function liveNotices(parts: readonly Part[]): string[] {
  return parts
    .filter((part) => part.type === "text" && typeof part.text === "string")
    .flatMap((part) => part.text!.split("\n").map((line) => line.trim()))
    .filter((line) => line.startsWith("LIVE:"));
}

type Part = { type: string; text?: string; mimeType?: string; data?: string };

/** One of the agent's MCP tools on `project`, through the running Edit's /mcp: its answer's parts, or its error thrown. */
export async function callTool(name: string, args: Record<string, unknown>, project: string | null): Promise<Part[]> {
  const answer = await api<{ result?: { content?: Part[]; isError?: boolean }; error?: { message?: string } }>(
    "POST",
    `/mcp${project === null ? "" : `?project=${encodeURIComponent(project)}`}`,
    { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args } },
  );
  if (answer.error !== undefined) throw new Error(answer.error.message ?? `${name} failed`);
  const parts = answer.result?.content ?? [];
  if (answer.result?.isError === true) throw new Error(parts.map((part) => part.text ?? "").join("\n").trim() || `${name} failed`);
  return parts;
}

/** A time as typed: seconds, m:ss, h:mm:ss, or a frame ("300f"). */
export function parseTime(text: string): { time: number } | { frame: number } {
  const given = text.trim();
  const frame = /^(\d+)f$/iu.exec(given);
  if (frame !== null) return { frame: Number(frame[1]) };
  const parts = given.split(":");
  if (parts.length <= 3 && parts.every((part) => /^\d+(?:\.\d+)?$/u.test(part))) {
    const seconds = parts.reduce((sum, part) => sum * 60 + Number(part), 0);
    if (Number.isFinite(seconds)) return { time: seconds };
  }
  throw new Error(`${text} isn't a time: 14, 12.5, 0:14, 1:02.5 or 300f`);
}

/** A file name's part for a time: "0m14s", "1m02.5s", "f300". */
export function timeName(at: { time: number } | { frame: number }): string {
  if ("frame" in at) return `f${at.frame}`;
  const minutes = Math.floor(at.time / 60);
  const seconds = at.time - minutes * 60;
  const whole = Number.isInteger(seconds) ? String(seconds) : seconds.toFixed(2).replace(/0+$/u, "");
  return `${minutes}m${whole.padStart(whole.includes(".") ? 4 : 2, "0")}s`;
}

/** A tile's label for a time: "0:14", "1:02.5". */
export function timeLabel(at: { time: number } | { frame: number }, fps: number): string {
  const time = "frame" in at ? at.frame / Math.max(fps, 1) : at.time;
  const minutes = Math.floor(time / 60);
  const seconds = time - minutes * 60;
  const shown = Number.isInteger(seconds) ? String(seconds).padStart(2, "0") : seconds.toFixed(2).replace(/0+$/u, "").replace(/\.$/u, "").padStart(4, "0");
  return `${minutes}:${shown}`;
}

interface SweepClip {
  track: string;
  start: number;
  duration: number;
  media?: string;
  type?: string;
}
interface SweepMedia {
  id: string;
  effect?: string | null;
  effect_key?: string | null;
  duration?: number;
}
interface SweepProject {
  settings: { fps: number };
  clips: SweepClip[];
  media: SweepMedia[];
  tracks: { id: string; hidden?: boolean }[];
}
interface SweepEffect {
  name: string;
  key: string;
  old?: string;
}

export interface GraphicState {
  name: string;
  state: "unrendered" | "hidden" | "empty";
  detail: string;
}

/**
 * The moments `--sweep` looks at (seconds): the middle of every clip of a coded graphic, plus one every
 * `everyMinutes` across the edit. Also the graphic states the sweep can tell from the project alone: a render key
 * that isn't the effect's current code (or none yet), clips only on hidden tracks, or a render with no duration.
 */
export function sweepPlan(project: SweepProject, effects: SweepEffect[], everyMinutes = 5): { times: number[]; graphics: GraphicState[] } {
  const fps = Math.max(project.settings.fps || 30, 1);
  const end = Math.max(0, ...project.clips.map((clip) => clip.start + clip.duration));
  const duration = end / fps;
  const hiddenTracks = new Set(project.tracks.filter((track) => track.hidden === true).map((track) => track.id));
  const effectMedia = new Map(project.media.filter((media) => typeof media.effect === "string" && media.effect !== "").map((media) => [media.id, media]));
  const times: number[] = [];
  const step = Math.max(everyMinutes, 0.1) * 60;
  for (let time = 0; time < duration; time += step) times.push(Math.min(time, Math.max(duration - 0.05, 0)));
  const states: GraphicState[] = [];
  for (const [id, media] of effectMedia) {
    const name = media.effect!;
    const clips = project.clips.filter((clip) => clip.type === "video" && clip.media === id);
    for (const clip of clips) times.push((clip.start + clip.duration / 2) / fps);
    if (clips.length === 0) continue;
    const effect = effects.find((one) => one.name === name);
    const fresh = media.effect_key != null && effect !== undefined && (media.effect_key === effect.key || media.effect_key === effect.old);
    if (!fresh) {
      states.push({ name, state: "unrendered", detail: media.effect_key == null ? "no render of its current code placed yet" : effect === undefined ? "its code isn't on this machine" : "its render isn't of its current code" });
    }
    if (clips.every((clip) => hiddenTracks.has(clip.track))) states.push({ name, state: "hidden", detail: `all ${clips.length} clip${clips.length === 1 ? "" : "s"} ${clips.length === 1 ? "is" : "are"} on hidden tracks` });
    if ((media.duration ?? 0) <= 0 || clips.every((clip) => clip.duration <= 0)) states.push({ name, state: "empty", detail: "its render or clips have no duration" });
  }
  times.sort((a, b) => a - b);
  const deduped: number[] = [];
  for (const time of times) if (deduped.length === 0 || Math.abs(time - deduped.at(-1)!) > 0.25) deduped.push(Math.max(0, time));
  states.sort((a, b) => a.name.localeCompare(b.name) || a.state.localeCompare(b.state));
  return { times: deduped, graphics: states };
}

const EXTENSIONS: Record<string, string> = { "image/png": "png", "image/jpeg": "jpg", "image/webp": "webp" };

/** Stills asked of the running Edit at once. */
const STILLS_AT_ONCE = 3;

/** `edit stills …` (`args` after the command's name). */
export async function run(args: string[]): Promise<void> {
  const given = flags(args);
  if (wantHelp(given)) {
    console.log(USAGE);
    return;
  }
  checkFlags(given, ["o", "out", "watermark", "language", "grid", "sweep", "every"], USAGE);
  const [project, ...times] = given.rest;
  if (project === undefined || (times.length === 0 && !given.has("sweep"))) throw new Error(USAGE);
  const found = await resolveProject(project);
  const { project: live } = await api<{ project: SweepProject & { settings: { width: number; height: number; fps: number } } }>("GET", `/api/projects/${encodeURIComponent(found.id)}`);
  const fps = live.settings.fps || 30;
  const longest = Math.max(live.settings.width, live.settings.height);
  let graphics: GraphicState[] = [];
  const ats = times.map(parseTime);
  if (given.has("sweep")) {
    const everyText = given.get("every");
    const every = everyText === undefined ? 5 : Number(everyText);
    if (!Number.isFinite(every) || every <= 0) throw new Error("--every is minutes between sweep frames: a positive number");
    const effects = await api<{ effects: SweepEffect[] }>("GET", `/api/projects/${encodeURIComponent(found.id)}/effects`).catch(() => ({ effects: [] as SweepEffect[] }));
    const swept = sweepPlan(live, effects.effects, every);
    graphics = swept.graphics;
    ats.push(...swept.times.map((time) => ({ time })));
  }
  // The same moment asked twice (once explicitly, once by the sweep) is drawn once.
  const unique: typeof ats = [];
  const seen = new Set<string>();
  for (const at of ats) {
    const key = "frame" in at ? `f${at.frame}` : `t${at.time.toFixed(3)}`;
    if (!seen.has(key)) {
      seen.add(key);
      unique.push(at);
    }
  }
  if (unique.length === 0) throw new Error("the sweep found no frames: the edit is empty");
  const out = given.get("out") ?? given.get("o") ?? fs.mkdtempSync(path.join(os.tmpdir(), `edit-stills-${found.shortId}-`));
  fs.mkdirSync(out, { recursive: true });
  // A few asked at once (#48: 12 one after another took 19 s): the engine draws one at a time, but each one's live
  // graphics, its picture's encoding and its trip here overlap the next one's drawing. Printed in the order given.
  const written: { at: string; path: string; label: string; live?: string[] }[] = Array.from({ length: unique.length });
  const still = async (i: number) => {
    const at = unique[i]!;
    const parts = await callTool("render_frame", { project_id: found.id, ...at, max_size: longest, ...(given.has("watermark") ? { watermark: true } : {}), ...(given.get("language") ? { language: given.get("language") } : {}) }, found.id);
    const picture = parts.find((part) => part.type === "image" && part.data !== undefined);
    if (picture === undefined) throw new Error(`${times[i] ?? timeLabel(at, fps)}: no picture came back${parts[0]?.text ? ` (${parts[0].text})` : ""}`);
    const file = path.join(out, `${found.shortId}-${given.get("language") ? `${given.get("language")}-` : ""}${timeName(at)}.${EXTENSIONS[picture.mimeType ?? ""] ?? "png"}`);
    fs.writeFileSync(file, Buffer.from(picture.data!, "base64"));
    const liveLines = liveNotices(parts);
    written[i] = { at: timeLabel(at, fps), path: path.resolve(file), label: timeLabel(at, fps), ...(liveLines.length > 0 ? { live: liveLines } : {}) };
  };
  let next = 0;
  let shown = 0;
  const print = (item: { path: string; live?: string[] }) => {
    console.log(item.path);
    for (const notice of item.live ?? []) console.error(`  ${notice}`);
  };
  await Promise.all(
    Array.from({ length: Math.min(STILLS_AT_ONCE, unique.length) }, async () => {
      while (next < unique.length) {
        await still(next++);
        while (!given.json && !given.has("grid") && shown < written.length && written[shown] !== undefined) print(written[shown++]!);
      }
    }),
  );
  let sheet: string | null = null;
  if (given.has("grid")) {
    const work = fs.mkdtempSync(path.join(os.tmpdir(), "edit-stills-grid-"));
    const cells = written.map((item) => ({ files: [item!.path], labels: [item!.label] }));
    // One sheet even for a long sweep: tiles get smaller rather than the answer splitting into pages to join by hand.
    const across = cells.length <= 12 ? 4 : cells.length <= 30 ? 5 : 6;
    const rows = Math.ceil(cells.length / across);
    const made = await frameCompare.sheets(cells, null, 360, across, rows, work, frameCompare.labelFont(work));
    const first = made[0];
    if (first === undefined) throw new Error("the contact sheet wasn't made");
    sheet = path.resolve(path.join(out, `${found.shortId}-grid.jpg`));
    fs.writeFileSync(sheet, first);
    fs.rmSync(work, { recursive: true, force: true });
    if (!given.json) console.log(sheet);
  }
  if (!given.json) {
    for (const graphic of graphics) console.log(`${graphic.name}: ${graphic.state} (${graphic.detail})`);
  } else {
    console.log(JSON.stringify({ project: found.id, stills: written, ...(sheet === null ? {} : { sheet }), ...(graphics.length > 0 ? { graphics } : {}) }, null, 2));
  }
}
