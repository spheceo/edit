// `edit clips` and `edit media`: a project's timeline and footage read from a shell (#179), through the
// running Edit's project API. Both are reads, so neither opens the project in the UI or starts an Edit
// (cli.ts `startsServer`). Times on the timeline are frames and seconds; footage times are source seconds,
// with `source_out` worked out from the clip's length and speed, so a script can convert either way.
//
//   edit clips <project> [--at 12.5 | --range 10-20] [--type video] [--effect name] [--json]
//   edit media <project> [--json]

import { api, checkFlags, flags, resolveProject, table, wantHelp, width } from "./cli_client.ts";
import type { Clip, Project } from "./model.ts";

const CLIPS_USAGE = "usage: edit clips <project> [--at 12.5|300f] [--range 10-20|300f-600f] [--type video|audio|text|adjustment|solid|waveform] [--effect <name>] [--json]";
const MEDIA_USAGE = "usage: edit media <project> [--json]";

type Flags = ReturnType<typeof flags>;

interface ProjectAnswer {
  project: Project;
}

/** "12.5", "1:02.5" or "300f" as seconds at `fps`. */
export function timeOf(text: string, fps: number): number {
  const frame = /^(?:f(\d+)|(\d+)f)$/iu.exec(text);
  if (frame !== null) return Number(frame[1] ?? frame[2]) / fps;
  const parts = text.replace(/s$/u, "").split(":");
  if (parts.length > 3 || !parts.every((part) => /^\d+(?:\.\d+)?$/u.test(part))) throw new Error(`"${text}" isn't a time: 12.5 seconds, 1:02.5, or 300f`);
  return parts.reduce((total, part) => total * 60 + Number(part), 0);
}

const seconds = (frames: number, fps: number) => Math.round((frames / fps) * 1000) / 1000;
const endOf = (clip: Clip) => clip.start + clip.duration;
const timed = (clip: Clip): clip is Extract<Clip, { type: "video" | "audio" }> => clip.type === "video" || clip.type === "audio";
const fixed = (value: number) => Math.round(value * 1000) / 1000;

function clipRow(project: Project, clip: Clip) {
  const fps = project.settings.fps;
  const media = timed(clip) ? project.media.find((one) => one.id === clip.media) : undefined;
  const sourceOut = timed(clip) ? clip.source_in + (clip.duration / fps) * clip.speed : null;
  return {
    id: clip.id,
    type: clip.type,
    track: clip.track,
    start_frame: clip.start,
    end_frame: endOf(clip),
    start_s: seconds(clip.start, fps),
    end_s: seconds(endOf(clip), fps),
    duration_s: seconds(clip.duration, fps),
    ...(clip.name === undefined ? {} : { name: clip.name }),
    ...(media === undefined ? {} : { media: media.id, media_name: media.name }),
    ...(timed(clip) ? { source_in_s: fixed(clip.source_in), source_out_s: fixed(sourceOut!), speed: clip.speed } : {}),
    ...(clip.type === "video" ? { scale: clip.transform.scale } : {}),
    ...(media?.effect === undefined ? {} : { effect: media.effect }),
  };
}

type ClipRow = ReturnType<typeof clipRow>;

/** The clips' table: compact, but with both timeline and source times on every footage row. */
export function clipsTable(rows: readonly ClipRow[], room = width()): string {
  if (rows.length === 0) return "No clips match";
  return table(
    rows.map((row) => ({
      id: row.id,
      type: row.type,
      track: row.track,
      timeline: `${row.start_s}–${row.end_s}s (${row.start_frame}–${row.end_frame}f)`,
      media: row.media ?? "",
      source: row.source_in_s === undefined ? "" : `${row.source_in_s}–${row.source_out_s}s`,
      speed: row.speed ?? "",
      scale: row.scale ?? "",
      effect: row.effect ?? "",
      name: row.name ?? row.media_name ?? "",
    })),
    ["id", "type", "track", "timeline", "media", "source", "speed", "scale", "effect", "name"],
    ["name", "effect", "media"],
    room,
  );
}

interface MediaRow {
  id: string;
  name: string;
  kind: string;
  duration_s: number;
  path: string;
  used_source_ranges_s: [number, number][];
  scale: number[];
  speed: number[];
  effect?: string;
  cleaned_from?: string;
  clips: number;
}

function mediaRows(project: Project): MediaRow[] {
  const fps = project.settings.fps;
  return project.media.map((media) => {
    const clips = project.clips.filter((clip): clip is Extract<Clip, { type: "video" | "audio" }> => timed(clip) && clip.media === media.id);
    const ranges = clips.map((clip): [number, number] => [fixed(clip.source_in), fixed(clip.source_in + (clip.duration / fps) * clip.speed)]);
    const unique = (values: number[]) => [...new Set(values.map(fixed))].sort((a, b) => a - b);
    return {
      id: media.id,
      name: media.name,
      kind: media.kind,
      duration_s: fixed(media.duration),
      path: media.path,
      used_source_ranges_s: ranges,
      scale: unique(clips.filter((clip) => clip.type === "video").map((clip) => clip.transform.scale)),
      speed: unique(clips.map((clip) => clip.speed)),
      clips: clips.length,
      ...(media.effect === undefined ? {} : { effect: media.effect }),
      ...(media.cleaned_from === undefined ? {} : { cleaned_from: media.cleaned_from }),
    };
  });
}

/** The media table: where the file is, and which parts of its source the timeline plays. */
export function mediaTable(rows: readonly MediaRow[], room = width()): string {
  if (rows.length === 0) return "No media in this project";
  const ranges = (one: MediaRow) => one.used_source_ranges_s.map(([from, to]) => `${from}–${to}`).join(", ");
  return table(
    rows.map((row) => ({
      id: row.id,
      name: row.name,
      kind: row.kind,
      length: `${row.duration_s}s`,
      clips: row.clips,
      used: ranges(row),
      speed: row.speed.join(","),
      scale: row.scale.join(","),
      effect: row.effect ?? "",
      path: row.path,
    })),
    ["id", "name", "kind", "length", "clips", "used", "speed", "scale", "effect", "path"],
    ["path", "name", "used"],
    room,
  );
}

async function projectOf(query: string): Promise<Project> {
  const found = await resolveProject(query);
  return (await api<ProjectAnswer>("GET", `/api/projects/${encodeURIComponent(found.id)}`)).project;
}

async function clips(given: Flags): Promise<void> {
  checkFlags(given, ["at", "range", "type", "effect"], CLIPS_USAGE);
  const [query] = given.rest;
  if (query === undefined) throw new Error(CLIPS_USAGE);
  const project = await projectOf(query);
  const fps = project.settings.fps;
  let rows = project.clips.map((clip) => clipRow(project, clip));
  const at = given.get("at");
  const range = given.get("range");
  if (at !== undefined && range !== undefined) throw new Error("--at or --range: give one of them");
  if (at !== undefined) {
    const frame = Math.round(timeOf(at, fps) * fps);
    rows = rows.filter((row) => row.start_frame <= frame && frame < row.end_frame);
  }
  if (range !== undefined) {
    const match = /^(.+?)-(.+)$/u.exec(range);
    if (match === null) throw new Error("--range is two times joined with a dash, like 10-20 or 300f-600f");
    const from = Math.round(timeOf(match[1]!, fps) * fps);
    const to = Math.round(timeOf(match[2]!, fps) * fps);
    if (to <= from) throw new Error("--range's end must be after its start");
    rows = rows.filter((row) => row.start_frame < to && from < row.end_frame);
  }
  const type = given.get("type");
  if (type !== undefined) rows = rows.filter((row) => row.type === type);
  const effect = given.get("effect");
  if (effect !== undefined) rows = rows.filter((row) => row.effect === effect);
  rows.sort((a, b) => a.start_frame - b.start_frame || a.track.localeCompare(b.track));
  console.log(given.json ? JSON.stringify({ project: project.id, fps, clips: rows }, null, 2) : clipsTable(rows));
}

async function media(given: Flags): Promise<void> {
  checkFlags(given, [], MEDIA_USAGE);
  const [query] = given.rest;
  if (query === undefined) throw new Error(MEDIA_USAGE);
  const project = await projectOf(query);
  const rows = mediaRows(project);
  console.log(given.json ? JSON.stringify({ project: project.id, media: rows }, null, 2) : mediaTable(rows));
}

/** Runs `edit clips` or `edit media` (`args[0]` is the command). */
export async function run(args: string[]): Promise<void> {
  const [command, ...rest] = args;
  const given = flags(rest);
  if (wantHelp(given)) {
    console.log(command === "clips" ? CLIPS_USAGE : MEDIA_USAGE);
    return;
  }
  if (command === "clips") return clips(given);
  if (command === "media") return media(given);
  throw new Error(`not a clips command: ${command}`);
}
