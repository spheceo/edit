// `edit frames` and `edit clip`: stretches of the edit as files, through this machine's running Edit, each landing in
// `--out <dir>` (default a fresh folder in the temp directory) with its path printed as it lands:
//
//   frames <id> <from>-<to> [--every N]   every Nth frame of the stretch as PNGs at the edit's own size, as its export
//                                         draws them (`POST /api/projects/{id}/frames`: a few dozen drawn in one pass)
//   frames <id> --all [--every N]         the whole edit's
//   clip <id> <from>-<to>                 the stretch as an MP4: the house export of that range (the Export dialog's
//                                         in to out), its chunks the same as every other export of the edit's
//
// Times as `edit stills` takes them (14, 12.5, 0:14, 1:02.5, 300f); a stretch ends just before <to>. Progress goes to
// stderr (cli_client.ts `progress`): a bar on a terminal, JSON lines otherwise. `bringExport` is `edit export --out`'s
// too: a finished export put in a folder here, fetched from the cloud when it was made on another machine.

import * as fs from "node:fs";
import * as path from "node:path";

import { api, checkFlags, flags, outDir, progress, resolveProject, size, wantHelp } from "./cli_client.ts";
import { parseTime, timeName } from "./cli_stills.ts";
import { waitOn } from "./cli_wait.ts";

const FRAMES_USAGE = "usage: edit frames <project> <from>-<to> [--every N] [--out <dir>] [--json], or edit frames <project> --all [--every N] [--out <dir>]  (times: 14, 0:14, 1:02.5, 300f)";
const CLIP_USAGE = "usage: edit clip <project> <from>-<to> [--out <dir>] [--json]  (times: 14, 0:14, 1:02.5, 300f)";

/** Frames asked of the server in one call (its route takes up to 48). */
const BATCH = 24;

/** How long an export made on another machine has to reach the cloud once it's done (its upload, on a home line). */
const CLOUD_WAIT_MS = 2 * 3600_000;

interface Edit {
  id: string;
  shortId: string;
  name: string;
  fps: number;
  /** Its length in frames. */
  length: number;
}

/** The project `query` names, with its rate and length. */
async function editOf(query: string): Promise<Edit> {
  const found = await resolveProject(query);
  const { project } = await api<{ project: { settings: { fps: number; ntsc?: boolean }; clips: { start: number; duration: number }[] } }>("GET", `/api/projects/${encodeURIComponent(found.id)}`);
  const fps = Math.max(project.settings.fps, 1) * (project.settings.ntsc === true ? 1000 / 1001 : 1);
  return { ...found, fps, length: project.clips.reduce((end, clip) => Math.max(end, clip.start + clip.duration), 0) };
}

type At = ReturnType<typeof parseTime>;

/** "<from>-<to>" as frames [start, end) of an edit at `fps`, `length` frames long. */
export function stretchOf(text: string, fps: number, length: number): { start: number; end: number; from: At; to: At } {
  const parts = text.split("-");
  if (parts.length !== 2 || parts[0]!.trim() === "" || parts[1]!.trim() === "") throw new Error(`${text} isn't a stretch: <from>-<to>, as 0:10-0:20, 10-20.5 or 300f-600f`);
  const from = parseTime(parts[0]!);
  const to = parseTime(parts[1]!);
  const frame = (at: At) => ("frame" in at ? at.frame : Math.floor(at.time * fps));
  const start = Math.max(0, frame(from));
  const end = Math.min(length, frame(to));
  if (end <= start) throw new Error(`${text}: none of the edit is there (it's ${(length / fps).toFixed(1)} s long)`);
  return { start, end, from, to };
}

/** Runs `edit frames …` or `edit clip …` (`args[0]` is which). */
export async function run(args: string[]): Promise<void> {
  const [command, ...rest] = args;
  const given = flags(rest);
  try {
    if (command === "clip") await clip(given);
    else await frames(given);
  } catch (error) {
    console.error(`edit: ${error instanceof Error ? error.message : String(error)}`);
    process.exit(1);
  }
}

type Flags = ReturnType<typeof flags>;

async function frames(given: Flags): Promise<void> {
  if (wantHelp(given)) return void console.log(FRAMES_USAGE);
  checkFlags(given, ["every", "all", "out", "o"], FRAMES_USAGE);
  const [query, stretch] = given.rest;
  if (query === undefined || (stretch === undefined) === !given.has("all") || given.rest.length > 2) throw new Error(FRAMES_USAGE);
  const everyText = given.get("every") ?? "1";
  if (!/^[1-9]\d*$/u.test(everyText)) throw new Error("--every is how many frames apart: 1, 2, 30…");
  const every = Number(everyText);
  const edit = await editOf(query);
  const { start, end } = stretch === undefined ? { start: 0, end: edit.length } : stretchOf(stretch, edit.fps, edit.length);
  const wanted: number[] = [];
  for (let frame = start; frame < end; frame += every) wanted.push(frame);
  if (wanted.length === 0) throw new Error(`${edit.name} has nothing on its timeline`);
  const dir = outDir(given, `frames-${edit.shortId}`);
  const bar = progress();
  const made: { frame: number; path: string }[] = [];
  for (let at = 0; at < wanted.length; at += BATCH) {
    const batch = wanted.slice(at, at + BATCH);
    bar.say(at / wanted.length, `frame ${batch[0]}, ${at} of ${wanted.length} in ${dir}`);
    const { files } = await api<{ files: string[] }>("POST", `/api/projects/${encodeURIComponent(edit.id)}/frames`, { frames: batch, dir, prefix: `${edit.shortId}-` });
    bar.end();
    files.forEach((file, index) => made.push({ frame: batch[index]!, path: file }));
    if (!given.json) for (const file of files) console.log(file);
  }
  if (given.json) console.log(JSON.stringify({ project: edit.id, dir, frames: made }, null, 2));
}

async function clip(given: Flags): Promise<void> {
  if (wantHelp(given)) return void console.log(CLIP_USAGE);
  checkFlags(given, ["out", "o"], CLIP_USAGE);
  const [query, stretch] = given.rest;
  if (query === undefined || stretch === undefined || given.rest.length > 2) throw new Error(CLIP_USAGE);
  const edit = await editOf(query);
  const { start, end, from, to } = stretchOf(stretch, edit.fps, edit.length);
  const dir = outDir(given, `clip-${edit.shortId}`);
  const since = Date.now();
  // On this machine only, as the Export dialog's in-to-out is: no cloud copy, no Drive.
  const asked = await api<{ path?: string; cancelled?: boolean }>("POST", `/api/projects/${encodeURIComponent(edit.id)}/export`, {
    path: path.join(dir, `${edit.shortId} ${timeName(from)}-${timeName(to)}.mp4`),
    keepLocal: true,
    options: { range: [start, end], chapters: [] },
  });
  if (asked.cancelled === true) throw new Error("another export of it took its place before it started");
  const bar = progress();
  const { code, outcome } = await waitOn({ what: "export", project: edit.id, since: String(since) }, null, (status) => bar.say(shareOf(status.data), status.line));
  bar.end();
  if (code !== 0) {
    console.error(`edit: ${outcome.line}`);
    process.exit(code);
  }
  const file = typeof outcome.data?.path === "string" ? outcome.data.path : (asked.path ?? "");
  console.log(given.json ? JSON.stringify({ project: edit.id, start, end, path: file }, null, 2) : file);
}

/** A wait's share done, when its status says one. */
export const shareOf = (data: Record<string, unknown> | undefined): number | null => (typeof data?.progress === "number" ? data.progress : null);

/**
 * A finished export of `project`, its file `made` where it was made, put in `dir` here: linked or copied when it's
 * on this machine, else fetched from the cloud once the machine that made it has put it there (`GET
 * /api/projects/{id}/exports/cloud`). Its path here.
 */
export async function bringExport(project: string, made: string, dir: string, say: (share: number | null, on: string) => void, by = "the machine that made it"): Promise<string> {
  const name = path.basename(made);
  const into = path.join(dir, name);
  fs.mkdirSync(dir, { recursive: true });
  if (fs.existsSync(made)) {
    if (path.resolve(made) === path.resolve(into)) return into;
    fs.rmSync(into, { force: true });
    try {
      fs.linkSync(made, into);
    } catch {
      say(null, `copying ${name} to ${dir}`);
      await fs.promises.copyFile(made, into);
    }
    return into;
  }
  const until = Date.now() + CLOUD_WAIT_MS;
  let found: { url: string; bytes: number } | null = null;
  while (found === null) {
    try {
      found = await api<{ url: string; bytes: number }>("GET", `/api/projects/${encodeURIComponent(project)}/exports/cloud?name=${encodeURIComponent(name)}`);
    } catch (error) {
      if (!/isn't in the cloud yet/u.test(error instanceof Error ? error.message : "")) throw error;
      if (Date.now() > until) throw new Error(`${name} didn't reach the cloud within ${CLOUD_WAIT_MS / 3600_000} h of being made (edit task logs says what ${by} did)`);
      say(null, `waiting for ${by} to put ${name} in the cloud`);
      await Bun.sleep(5_000);
    }
  }
  const response = await fetch(found.url);
  if (!response.ok || response.body === null) throw new Error(`fetching ${name} from the cloud: ${response.status}`);
  const partial = `${into}.partial`;
  const out = fs.createWriteStream(partial);
  let got = 0;
  try {
    for await (const chunk of response.body as unknown as AsyncIterable<Uint8Array>) {
      if (!out.write(chunk)) await new Promise((resolve) => out.once("drain", resolve));
      got += chunk.length;
      say(found.bytes > 0 ? got / found.bytes : null, `fetching ${name}: ${size(got)} of ${size(found.bytes)}`);
    }
    await new Promise<void>((resolve, reject) => out.end((error?: Error | null) => (error ? reject(error) : resolve())));
  } catch (error) {
    out.destroy();
    fs.rmSync(partial, { force: true });
    throw error;
  }
  fs.renameSync(partial, into);
  return into;
}
