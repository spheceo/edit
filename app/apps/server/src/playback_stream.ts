// Smooth playback by chunk (off Modal; Sphe, Nov 2): the viewer
// plays the render a chunk at a time as each lands, instead of waiting for the
// whole file, and an edit swaps only the chunks it changed.
//
// The render is a chunked export (crates/edit-engine/src/chunks.rs) into the
// project's own chunk folder (`export-chunks/<project>_playback/`): it writes
// the chunks it will make as it starts (`plan-v1.json`), makes the one at the
// viewer's playhead first (`Plan.focus`), then the rest on from there, then
// those before, each to `<key>.mp4` as it's done, and once joined remembers
// where each sits in the file (`manifest-v1.json`). Here, `GET
// /api/projects/{id}/playback/stream` says which chunks there are and which
// are ready, `…/playback/segment/{key}` gives one as a fragmented MP4 the
// page's MediaSource takes (picture only, remuxed from its chunk file or the
// joined file as it's asked for: a key is what's in it, so it never
// changes), and `…/playback/sound` the render's sound (the mix the export
// made first, then the joined file's), which the page plays beside the
// picture.
//
// A phone (AVPlayer, through its tunnel) plays the render under way as HLS
// instead (Sphe, Dec 9: a revision should show "somewhat instantly", where the
// phone waited for the whole file): `…/playback/live.m3u8?rev=&from=` is an
// EVENT playlist of the chunks made from the one holding frame `from` on, in a
// row, which grows as each lands (the engine makes that chunk first, then on
// from there) and ends once the last is in; each chunk, `…/playback/hls/{rev}/
// {key}.ts`, is an MPEG-TS of its picture and its stretch of the render's
// sound, stamped at its own place in the edit so they play on one clock. A
// chunk is listed only once the sound is mixed too (a minute's chunks from the
// playhead are made before the mix, render.rs), so none is ever heard silent.

import * as fs from "node:fs";

import type { App } from "./app.ts";
import * as diag from "./diag.ts";
import { ApiError, json, notFound } from "./http/errors.ts";
import { serveFile } from "./http/files.ts";
import type { Router } from "./http/router.ts";
import { isFile, join } from "./paths.ts";
import * as tools from "./tools.ts";

/** One chunk of the render: frames `[start, end)` of the edit, and whether it can be played. */
export interface Segment {
  start: number;
  end: number;
  key: string;
  ready: boolean;
}

export interface Stream {
  /** The render's chunks, in timeline order. */
  segments: Segment[];
  /** The MediaSource type of the picture (`avc1.640028`), once a chunk is there to read it from. */
  codec: string | null;
  /** The sound: there to play, still being mixed, or none (nothing heard). */
  sound: "ready" | "pending" | "none";
  /** Where it plays from now (`soundUrl`), when it's ready. */
  soundUrl: string | null;
}

interface Planned {
  extension: string;
  chunks: { start: number; end: number; key: string }[];
}

interface Manifest {
  output: string;
  size: number;
  fps: number;
  chunks: { key: string; at: number; frames: number }[];
  sound: string | null;
}

/** The render's chunk folder: the engine's `chunks::folder` for `<project>.playback`. */
export function chunkDir(app: App, id: string): string {
  return join(app.store.cacheDir(), "export-chunks", `${id}.playback`.replace(/[^A-Za-z0-9_-]/g, "_"));
}

function readJson<T>(path: string): T | null {
  try {
    return JSON.parse(fs.readFileSync(path, "utf8")) as T;
  } catch {
    return null;
  }
}

/** The render kept from before the one at `output` (keepPrevious), beside it, played until the viewer moves on. */
export function previousOf(output: string): string {
  return output.replace(/\.mp4$/u, ".previous.mp4");
}

/** The kept render's manifest, beside its file: the chunk folder is the engine's, and its tidy keeps nothing of a render before. */
function previousManifest(previous: string): string {
  return previous.replace(/\.mp4$/u, ".manifest.json");
}

/** The last joined render's manifest (`manifest-v1.json` in `dir`), or the one at `path`, when its file is still as it was written. */
function manifestOf(dir: string, path = join(dir, "manifest-v1.json")): Manifest | null {
  const manifest = readJson<Manifest>(path);
  if (manifest === null) return null;
  try {
    return fs.statSync(manifest.output).size === manifest.size ? manifest : null;
  } catch {
    return null;
  }
}

/** A finished render's chunks, by its manifest. */
function plannedBy(manifest: Manifest): Planned {
  return { extension: "mp4", chunks: manifest.chunks.map((one) => ({ start: one.at, end: one.at + one.frames, key: one.key })) };
}

/** Where chunk `key`'s picture is: its own file, or a stretch of the joined render. */
function sourceOf(dir: string, planned: Planned, manifest: Manifest | null, key: string): { path: string; at: number; frames: number } | null {
  const chunk = planned.chunks.find((one) => one.key === key);
  if (chunk === undefined) return null;
  const own = join(dir, `${key}.${planned.extension}`);
  if (isFile(own)) return { path: own, at: 0, frames: chunk.end - chunk.start };
  const saved = manifest?.chunks.find((one) => one.key === key);
  if (manifest === null || saved === undefined) return null;
  return { path: manifest.output, at: saved.at, frames: saved.frames };
}

const codecs = new Map<string, string>();

/** A picture's MediaSource codec (`avc1.<profile><constraints><level>`), read from the file. */
async function codecOf(path: string): Promise<string | null> {
  const known = codecs.get(path);
  if (known !== undefined) return known;
  try {
    const text = new TextDecoder().decode(await tools.run([tools.ffprobe(), "-v", "error", "-select_streams", "v:0", "-show_entries", "stream=codec_name,profile,level", "-of", "json", path], { timeoutMs: 30_000 }));
    const stream = (JSON.parse(text) as { streams?: { codec_name?: string; profile?: string; level?: number }[] }).streams?.[0];
    if (stream?.codec_name !== "h264" || typeof stream.level !== "number") return null;
    const [profile, constraints] = ({ Baseline: [0x42, 0x00], "Constrained Baseline": [0x42, 0x40], Main: [0x4d, 0x00], High: [0x64, 0x00] } as Record<string, [number, number]>)[stream.profile ?? ""] ?? [0x64, 0x00];
    const hex = (value: number) => value.toString(16).padStart(2, "0");
    const codec = `avc1.${hex(profile)}${hex(constraints)}${hex(stream.level)}`;
    codecs.set(path, codec);
    return codec;
  } catch {
    return null;
  }
}

/** The render's sound file now: the joined render's once it's there, else the mix beside the render being made. */
function soundOf(id: string, output: string, manifest: Manifest | null): string | null {
  if (manifest !== null && manifest.sound !== null && isFile(manifest.output)) return manifest.output;
  const folder = output.slice(0, output.lastIndexOf("/"));
  const stem = output.slice(output.lastIndexOf("/") + 1);
  let names: string[] = [];
  try {
    names = fs.readdirSync(folder);
  } catch {
    return null;
  }
  // The export's partial file is `<output>.<pid>-<project>.partial.mp4` (this server's pid: the engine runs in it),
  // its mix beside it with `.sound.m4a`; one another process left is never this render's.
  const mix = names.find((name) => name === `${stem}.${process.pid}-${id}.playback.partial.mp4.sound.m4a`);
  return mix === undefined ? null : join(folder, mix);
}

/**
 * What the render of one revision has to play now: a render under way
 * (`since`: when it started) by the plan it wrote then, a finished one by its
 * manifest. A plan older than the render is another render's (the one before,
 * or one stopped part-way), and its chunks are never served as this one's
 * (JJ, Nov 2: "on the screen, it still shows the paper thing").
 */
export async function stream(app: App, id: string, output: string, heard: boolean, since: number | null, previous = false): Promise<Stream> {
  const found = chunksOf(app, id, output, since, previous);
  if (found === null) return { segments: [], codec: null, sound: heard ? "pending" : "none", soundUrl: null };
  const { dir, planned, manifest } = found;
  const segments = planned.chunks.map((chunk) => ({ ...chunk, ready: sourceOf(dir, planned, manifest, chunk.key) !== null }));
  const first = segments.find((one) => one.ready);
  const source = first === undefined ? null : sourceOf(dir, planned, manifest, first.key);
  const codec = source === null ? null : await codecOf(source.path);
  // The kept render's sound is in its joined file, when it has any.
  const url = !heard ? null : previous ? addressOf(id, manifest?.sound != null ? manifest.output : null) : soundUrl(app, id, output);
  return { segments, codec, sound: !heard ? "none" : url !== null ? "ready" : "pending", soundUrl: url };
}

/** The chunks of the render of one revision as `stream` reads them: by its plan while under way, by its manifest once made. */
function chunksOf(app: App, id: string, output: string, since: number | null, previous: boolean): { dir: string; planned: Planned; manifest: Manifest | null } | null {
  const dir = chunkDir(app, id);
  const manifest = previous ? manifestOf(dir, previousManifest(output)) : manifestOf(dir);
  let planned: Planned | null = null;
  if (since !== null) {
    try {
      if (fs.statSync(join(dir, "plan-v1.json")).mtimeMs >= since) planned = readJson<Planned>(join(dir, "plan-v1.json"));
    } catch {
      // Not written yet.
    }
  } else if (manifest !== null) {
    planned = plannedBy(manifest);
  }
  return planned === null ? null : { dir, planned, manifest };
}

/** The chunks a phone can play now from frame `from` on: the one holding it and those made after it in a row; whether that's all of them to the end. */
export function playable(app: App, id: string, output: string, heard: boolean, since: number | null, from: number, previous = false): { chunks: { start: number; end: number; key: string }[]; whole: boolean } | null {
  const found = chunksOf(app, id, output, since, previous);
  if (found === null) return null;
  const { dir, planned, manifest } = found;
  if (heard && (previous ? manifest?.sound == null : soundOf(id, output, manifest) === null)) return { chunks: [], whole: false };
  const ordered = [...planned.chunks].sort((a, b) => a.start - b.start);
  const first = Math.max(0, ordered.findIndex((chunk) => chunk.end > from));
  const chunks: { start: number; end: number; key: string }[] = [];
  for (const chunk of ordered.slice(first)) {
    if (sourceOf(dir, planned, manifest, chunk.key) === null) break;
    chunks.push(chunk);
  }
  return { chunks, whole: first + chunks.length === ordered.length };
}

/**
 * The EVENT playlist of what `playable` gives: the chunks so far, and
 * `#EXT-X-ENDLIST` once the last is in. It starts at its first chunk
 * (`EXT-X-START`), not at its live edge.
 */
export function playlist(rev: number, fps: number, chunks: { start: number; end: number; key: string }[], whole: boolean): string {
  const seconds = (chunk: { start: number; end: number }) => (chunk.end - chunk.start) / fps;
  const target = Math.max(1, Math.ceil(Math.max(0, ...chunks.map(seconds))));
  const lines = ["#EXTM3U", "#EXT-X-VERSION:3", "#EXT-X-PLAYLIST-TYPE:EVENT", `#EXT-X-TARGETDURATION:${target}`, "#EXT-X-MEDIA-SEQUENCE:0", "#EXT-X-START:TIME-OFFSET=0,PRECISE=YES", "#EXT-X-INDEPENDENT-SEGMENTS"];
  for (const chunk of chunks) lines.push(`#EXTINF:${seconds(chunk).toFixed(6)},`, `hls/${rev}/${chunk.key}.ts`);
  if (whole) lines.push("#EXT-X-ENDLIST");
  return `${lines.join("\n")}\n`;
}

/**
 * Chunk `key` of the render of `rev` as MPEG-TS for HLS: its picture copied
 * (from its own file or its stretch of the joined render) and its stretch of
 * the render's sound, both stamped from the chunk's place in the edit, so the
 * chunks play on one clock without a discontinuity between them.
 */
export async function hlsSegment(app: App, id: string, key: string, fps: number, found: { output: string; heard: boolean; since: number | null; previous?: boolean }): Promise<Response> {
  if (!/^[A-Za-z0-9_-]+$/.test(key)) throw new ApiError(400, "not a chunk");
  const chunks = chunksOf(app, id, found.output, found.since, found.previous === true);
  const chunk = chunks?.planned.chunks.find((one) => one.key === key);
  const source = chunks === null || chunk === undefined ? null : sourceOf(chunks.dir, chunks.planned, chunks.manifest, key);
  if (chunks === null || chunk === undefined || source === null) throw notFound("that chunk isn't made yet");
  const sound = !found.heard ? null : found.previous === true ? (chunks.manifest?.sound != null ? chunks.manifest.output : null) : soundOf(id, found.output, chunks.manifest);
  if (found.heard && sound === null) throw notFound("the sound isn't mixed yet");
  // Its place in the render: the render's frame 0 is the plan's first chunk's start.
  const first = Math.min(...chunks.planned.chunks.map((one) => one.start));
  const at = (chunk.start - first) / fps;
  // Its sound: the mix's AAC frames from the one at its start to the one at the next chunk's, taken whole, so the
  // chunks' sounds meet with nothing lost or heard twice (FFmpeg's own seek, copying, started each up to 0.7 s early).
  const heard = sound === null ? null : await soundSlice(chunks.dir, sound, at, (chunk.end - first) / fps);
  // A stretch of the joined file starts on its chunk's keyframe: half a frame in keeps the seek on it, and the half
  // frame is given back so its first frame is at its place.
  const seek = source.at > 0 ? ["-ss", ((source.at + 0.5) / fps).toFixed(6)] : [];
  const shift = HLS_BASE + at + (source.at > 0 ? 0.5 / fps : 0);
  const child = Bun.spawn([tools.ffmpeg(), "-v", "error", "-nostdin", ...seek, "-itsoffset", shift.toFixed(6), "-i", source.path,
    ...(heard === null ? [] : ["-itsoffset", (HLS_BASE + heard.at).toFixed(6), "-f", "aac", "-i", "pipe:0"]), "-frames:v", String(source.frames), "-map", "0:v:0", ...(heard === null ? [] : ["-map", "1:a:0"]),
    "-c", "copy", "-f", "mpegts", "pipe:1"], { stdin: heard === null ? "ignore" : new Blob([heard.bytes]), stdout: "pipe", stderr: "pipe" });
  const [bytes, code, error] = await Promise.all([new Response(child.stdout).bytes(), child.exited, new Response(child.stderr).text()]);
  if (code !== 0 || bytes.length === 0) {
    diag.warn("playback", `${id}: chunk ${key} for HLS: ${code === 0 ? "nothing written" : `FFmpeg ended with ${code}: ${error.trim().slice(0, 200)}`}; asked again`);
    return new Response("that chunk couldn't be read just now", { status: 503, headers: { "cache-control": "no-store", "retry-after": "1" } });
  }
  return new Response(bytes, { headers: { "content-type": "video/mp2t", "cache-control": "private, max-age=3600" } });
}

/**
 * Seconds under every HLS chunk's clock: the first chunk's B-frames start decoding before 0, and the muxer shifted
 * that chunk alone (0.1 s) to keep them above it, so its sound overlapped the next chunk's.
 */
const HLS_BASE = 10;

/** A sound's AAC as ADTS (`<chunk folder>/sound-<version>.aac`), indexed: where each frame starts, the first's time, and the rate. */
interface Adts {
  path: string;
  offsets: number[];
  first: number;
  rate: number;
}

const adts = new Map<string, Promise<Adts>>();

/** The render's sound as ADTS, made once per version of its file (a fifth of a second for 45 minutes: a copy). */
function adtsOf(dir: string, sound: string): Promise<Adts> {
  const path = join(dir, `sound-${versionOf(sound) ?? "unknown"}.aac`);
  const known = adts.get(path);
  if (known !== undefined && isFile(path)) return known;
  const made = (async (): Promise<Adts> => {
    const probe = JSON.parse(new TextDecoder().decode(await tools.run([tools.ffprobe(), "-v", "error", "-select_streams", "a:0", "-show_entries", "stream=sample_rate", "-show_entries", "packet=pts_time", "-read_intervals", "%+#1", "-of", "json", sound], { timeoutMs: 30_000 }))) as { streams?: { sample_rate?: string }[]; packets?: { pts_time?: string }[] };
    const rate = Number(probe.streams?.[0]?.sample_rate);
    if (!(rate > 0)) throw new Error("the sound has no rate");
    const partial = `${path}.${process.pid}.partial`;
    await tools.run([tools.ffmpeg(), "-v", "error", "-nostdin", "-y", "-i", sound, "-map", "0:a:0", "-c", "copy", "-f", "adts", partial], { timeoutMs: 120_000 });
    fs.renameSync(partial, path);
    const bytes = await Bun.file(path).bytes();
    const offsets: number[] = [];
    for (let at = 0; at + 7 <= bytes.length; ) {
      if (bytes[at] !== 0xff || (bytes[at + 1]! & 0xf0) !== 0xf0) throw new Error("the sound's ADTS lost its frames");
      const length = ((bytes[at + 3]! & 0x03) << 11) | (bytes[at + 4]! << 3) | (bytes[at + 5]! >> 5);
      if (length < 7) throw new Error("the sound's ADTS lost its frames");
      offsets.push(at);
      at += length;
    }
    offsets.push(bytes.length);
    return { path, offsets, first: Number(probe.packets?.[0]?.pts_time ?? 0) || 0, rate };
  })();
  adts.set(path, made);
  made.catch(() => adts.delete(path));
  return made;
}

/** The sound's AAC frames for `[from, to)` seconds of the render, cut on its frames' own grid, and when the first starts. */
async function soundSlice(dir: string, sound: string, from: number, to: number): Promise<{ bytes: Uint8Array; at: number }> {
  const { path, offsets, first, rate } = await adtsOf(dir, sound);
  const frames = offsets.length - 1;
  const frame = (seconds: number) => Math.min(frames, Math.max(0, Math.round(((seconds - first) * rate) / 1024)));
  // Never the encoder's priming before 0: a time below 0 had the muxer shift the first chunk 0.1 s from the rest.
  const start = frame(Math.max(0, from));
  const end = Math.max(start, frame(to));
  const file = await fs.promises.open(path, "r");
  try {
    const bytes = new Uint8Array(offsets[end]! - offsets[start]!);
    await file.read(bytes, 0, bytes.length, offsets[start]!);
    return { bytes, at: first + (start * 1024) / rate };
  } finally {
    await file.close();
  }
}

/**
 * Chunk `key` as a fragmented MP4 (picture only, its time 0 the chunk's first
 * frame), remuxed as it's asked for (a chunk's copy, ~0.1 s): nothing more is
 * kept on disk than the render's own chunks.
 */
/** The frames in a fragmented MP4's bytes: every moof's trun sample counts, summed (0 when there are none). */
export function fragmentFrames(bytes: Uint8Array): number {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const type = (at: number) => String.fromCharCode(bytes[at + 4]!, bytes[at + 5]!, bytes[at + 6]!, bytes[at + 7]!);
  const children = (from: number, to: number, visit: (at: number, size: number) => void) => {
    for (let at = from; at + 8 <= to; ) {
      const size = view.getUint32(at);
      if (size < 8 || at + size > to) return;
      visit(at, size);
      at += size;
    }
  };
  let frames = 0;
  children(0, bytes.length, (moof, moofSize) => {
    if (type(moof) !== "moof") return;
    children(moof + 8, moof + moofSize, (traf, trafSize) => {
      if (type(traf) !== "traf") return;
      children(traf + 8, traf + trafSize, (trun, trunSize) => {
        if (type(trun) === "trun" && trunSize >= 16) frames += view.getUint32(trun + 12);
      });
    });
  });
  return frames;
}

/**
 * A chunk for smooth playback (`smoothStream.ts`): its own frames, remuxed as a fragmented MP4, answered only once
 * FFmpeg has made all of them. It's kept for good by the page and the browser (immutable, and in Cache Storage), so an
 * answer FFmpeg failed or cut short is a 503 they ask again (Nov 21 audit, P5: answered 200 before FFmpeg ran, an empty
 * or short chunk froze playback at that second on every play, and a reload didn't help).
 */
export async function segment(app: App, id: string, key: string, fps: number, output: string): Promise<Response> {
  if (!/^[A-Za-z0-9_-]+$/.test(key)) throw new ApiError(400, "not a chunk");
  const dir = chunkDir(app, id);
  const manifest = manifestOf(dir);
  // The render under way's plan, else the finished one's manifest (a render from before plans were written has only that),
  // else the previous render's, still played by a viewer that hasn't moved to the new one.
  const previous = manifestOf(dir, previousManifest(previousOf(output)));
  const plans: [Planned | null, Manifest | null][] = [[readJson<Planned>(join(dir, "plan-v1.json")), manifest], [manifest === null ? null : plannedBy(manifest), manifest], [previous === null ? null : plannedBy(previous), previous]];
  const source = plans.map(([planned, from]) => (planned === null ? null : sourceOf(dir, planned, from, key))).find((one) => one !== null) ?? null;
  if (source === null) throw notFound("that chunk isn't made yet");
  // A stretch of the joined file starts on its chunk's keyframe: half a frame in keeps the seek on it.
  const seek = source.at > 0 ? ["-ss", ((source.at + 0.5) / fps).toFixed(6)] : [];
  const child = Bun.spawn([tools.ffmpeg(), "-v", "error", "-nostdin", ...seek, "-i", source.path, "-frames:v", String(source.frames), "-map", "0:v:0", "-c", "copy",
    "-movflags", "frag_keyframe+empty_moov+default_base_moof", "-f", "mp4", "pipe:1"], { stdin: "ignore", stdout: "pipe", stderr: "ignore" });
  const [bytes, code] = await Promise.all([new Response(child.stdout).bytes(), child.exited]);
  const frames = code === 0 ? fragmentFrames(bytes) : 0;
  if (frames < source.frames) {
    diag.warn("playback", `${id}: chunk ${key} for the viewer: ${code === 0 ? `${frames} of its ${source.frames} frames` : `FFmpeg ended with ${code}`}; asked again`);
    return new Response("that chunk couldn't be read just now", { status: 503, headers: { "cache-control": "no-store", "retry-after": "1" } });
  }
  return new Response(bytes, { headers: { "content-type": "video/mp4", "cache-control": "private, max-age=31536000, immutable" } });
}

/** The sound's address now, versioned by the file it reads (the mix, then the joined render): a new one is a new address. */
export function soundUrl(app: App, id: string, output: string): string | null {
  return addressOf(id, soundOf(id, output, manifestOf(chunkDir(app, id))));
}

/** A sound file's version: its size and when it was written (a hard link keeps both). */
function versionOf(path: string): string | null {
  try {
    const stat = fs.statSync(path);
    return `${stat.size}-${Math.floor(stat.mtimeMs)}`;
  } catch {
    return null;
  }
}

function addressOf(id: string, path: string | null): string | null {
  const version = path === null ? null : versionOf(path);
  return version === null ? null : `${urlBase(id)}/playback/sound?v=${version}`;
}

/** How a script's cut is named among the renders (writer/cut_playback.ts): `script-<script id>`, an edit's being its project's id. */
export const SCRIPT_KEY = "script-";

/** Where a render's routes are: an edit's under its project, a script's cut under its script. */
export function urlBase(key: string): string {
  return key.startsWith(SCRIPT_KEY) ? `/api/writer/scripts/${encodeURIComponent(key.slice(SCRIPT_KEY.length))}` : `/api/projects/${encodeURIComponent(key)}`;
}

/** Who reads a render: this computer's own pages and window, or a phone through the tunnel (tunnel.ts). */
export type Viewer = "here" | "remote";

/** The sound file to serve for version `asked`: the kept render's when that's the one it names (a viewer still on it), else the render's now. */
export function soundPath(app: App, id: string, output: string, asked: string | null): string | null {
  const before = manifestOf(chunkDir(app, id), previousManifest(previousOf(output)));
  if (asked !== null && before !== null && before.sound !== null && versionOf(before.output) === asked) return before.output;
  return soundOf(id, output, manifestOf(chunkDir(app, id)));
}

/**
 * Keeps the render about to be replaced playable until the viewer moves to
 * the new one (Sphe, Nov 12: watching on while the agent works, its changes
 * swapped in ahead of the playhead): its joined file is hard-linked to
 * `previous` (no copy: the new render's rename leaves it the old file) and its
 * manifest kept beside it pointing there. One render back is all that's kept.
 */
export function keepPrevious(app: App, id: string, output: string, previous: string): boolean {
  const manifest = manifestOf(chunkDir(app, id));
  fs.rmSync(previous, { force: true });
  fs.rmSync(previousManifest(previous), { force: true });
  if (manifest === null || manifest.output !== output) return false;
  try {
    fs.linkSync(output, previous);
  } catch {
    return false;
  }
  fs.writeFileSync(previousManifest(previous), JSON.stringify({ ...manifest, output: previous }));
  return true;
}

/** What playback_render.ts knows of a render of revision `rev` (by its key: an edit's project id, or `script-<id>`): its file, whether it's heard, its rate, and when it started if it's under way; null when there's none of that revision here. `viewer`: who reads it, noted as watching. */
export type Lookup = (app: App, id: string, rev: number, viewer?: Viewer) => { output: string; heard: boolean; fps: number; since: number | null; previous?: boolean } | null;

/**
 * The render's routes under `base` (`/api/projects/{id}`, or `/api/writer/scripts/{id}` for a script's cut), `keyOf`
 * naming the render from the route's id. `guard` refuses what the caller may not see (a script's, as its other routes do).
 */
export function routes(router: Router<App>, lookup: Lookup, fpsOf: (app: App, id: string) => number, output: (app: App, id: string) => string, base = "/api/projects/{id}", keyOf: (id: string) => string = (id) => id, guard: (app: App, id: string) => void = () => {}): void {
  const keyed = (app: App, params: Record<string, string>): string => {
    guard(app, params.id ?? "");
    return keyOf(params.id ?? "");
  };
  const viewerOf = (door: boolean | undefined): Viewer => (door === true ? "remote" : "here");
  router
    .get(`${base}/playback/stream`, async ({ app, params, url, door }) => {
      const id = keyed(app, params);
      const found = lookup(app, id, Number(url.searchParams.get("rev")), viewerOf(door));
      if (found === null) return json({ segments: [], codec: null, sound: "pending", soundUrl: null } satisfies Stream);
      return json(await stream(app, id, found.output, found.heard, found.since, found.previous === true));
    })
    .get(`${base}/playback/live.m3u8`, ({ app, params, url, door }) => {
      const id = keyed(app, params);
      const rev = Number(url.searchParams.get("rev"));
      const found = lookup(app, id, rev, viewerOf(door));
      if (found === null) throw new ApiError(410, "that revision's render isn't here: ask for the playback again");
      const from = Math.max(0, Number(url.searchParams.get("from")) || 0);
      const now = playable(app, id, found.output, found.heard, found.since, from, found.previous === true) ?? { chunks: [], whole: false };
      return new Response(playlist(rev, found.fps, now.chunks, now.whole), { headers: { "content-type": "application/vnd.apple.mpegurl", "cache-control": "no-store" } });
    })
    .get(`${base}/playback/hls/{rev}/{key}`, ({ app, params, door }) => {
      const id = keyed(app, params);
      const found = lookup(app, id, Number(params.rev), viewerOf(door));
      if (found === null) throw new ApiError(410, "that revision's render isn't here: ask for the playback again");
      return hlsSegment(app, id, (params.key ?? "").replace(/\.ts$/u, ""), found.fps, found);
    })
    .get(`${base}/playback/segment/{key}`, ({ app, params }) => {
      const id = keyed(app, params);
      return segment(app, id, params.key ?? "", fpsOf(app, id), output(app, id));
    })
    .get(`${base}/playback/sound`, ({ app, params, request, url }) => {
      const id = keyed(app, params);
      const path = soundPath(app, id, output(app, id), url.searchParams.get("v"));
      if (path === null) throw notFound("the sound isn't mixed yet");
      const response = serveFile(request, path);
      // Each file is its own address (`soundUrl`'s `v`).
      response.headers.set("cache-control", "private, max-age=86400");
      return response;
    });
}
