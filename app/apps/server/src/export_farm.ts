// An export as a bag of chunks (Nov 30, the render farm). The engine already makes a video in chunks, each its own
// file keyed by what's on screen in it (crates/edit-engine/src/chunks.rs); this is what lets those chunks be made
// anywhere and kept for any export that needs them:
//
// - The chunk cache: `<cache>/render-chunks/<key>.mp4`, chunks by content whatever export made them, read by every
//   export after its own folder (render.rs `export_chunked`), kept within `chunkBudget` (least recently used go
//   first). Chunks of the shared encoder profile (`sw-x264`: Edit's own FFmpeg and libx264 at fixed settings, the
//   same on every machine, so they join by stream copy whoever made them) also go to R2 under
//   `edit/render-chunks/<key>.mp4`, through the relay as every R2 object does: any machine reuses any machine's.
//   A hardware profile's chunks (`hw-videotoolbox`, `hw-nvenc`) stay on the machine that made them.
// - `planChunks` freezes the edit as it's exported (a snapshot: the project, its options and plan, its chunks) and
//   puts it in R2 by its content, under the project's exports (`edit/exports/<project>/farm/<sha256>.json`: only who
//   may open the project reads it), so any machine renders from the same edit. Exports never take or wait for the
//   project's lock: they work from that snapshot.
// - `renderChunk` renders one chunk on this machine from the snapshot, reading only the footage its frames use
//   (cloud_media `forExport` for its span), into the chunk cache (and R2 when shared). The engine works its key out
//   again and refuses a chunk it doesn't make the same (another build's drawing), never renders it as something else.
// - `assemble` brings every chunk here and hands the export to the export registry as any export (exports.ts), told
//   its picture is all in the chunk cache (`stitch`: its footage isn't cut, only its sound copied and mixed), so its
//   file, listing, share and archive are a normal export's.
// - The idle pre-render (`start`): while this machine has been left alone a while (headroom.ts says heavy work may
//   run), the changed chunks of recently edited projects are rendered into the chunk cache, as their next Share
//   would make them, so pressing Export mostly joins. Only chunks, never whole exports (export_ahead.ts says why);
//   it stops the moment the machine is wanted, and never fills the cache past its budget.

import { createHash } from "node:crypto";
import * as fs from "node:fs";
import * as os from "node:os";

import type { App } from "./app.ts";
import * as cloud from "./cloud.ts";
import * as diag from "./diag.ts";
import { lastChunks, planExport } from "./exports.ts";
import * as speeds from "./export_speeds.ts";
import { writeAtomic } from "./files.ts";
import { headroom, mayRun, onHeadroomChange } from "./headroom.ts";
import * as missingMedia from "./missing_media.ts";
import type { ExportOptions, Media, Plan, Project } from "./model.ts";
import type { ExportStart } from "./native/index.ts";
import { isFile, join } from "./paths.ts";
import { jsonForSerde } from "./rust.ts";
import * as seams from "./seams.ts";
import { stableStringify } from "./stable.ts";
import * as storage from "./storage.ts";
import type { StartExtra } from "./exports.ts";
import { breather } from "./thread.ts";
import { BUILD } from "./version.ts";

export type EncoderProfile = "hw-videotoolbox" | "hw-nvenc" | "sw-x264";
export type PlannedChunk = { key: string; from: number; to: number; estSeconds: number; cached: boolean };

/** The profile whose chunks join with any machine's (the engine's `EncoderProfile::shared`). */
export const SHARED_PROFILE: EncoderProfile = "sw-x264";
/** R2's chunk cache. */
export const CHUNK_PREFIX = "edit/render-chunks/";
/** The most the chunk cache here may hold (bytes): its least recently used chunks go past it (`chunkBudget`). */
export const CACHE_BYTES = { value: 8e9 };
/** Of the disk's room over what Edit keeps free (storage.ts), the share the chunk cache may take. */
const CACHE_SHARE = 0.25;

/**
 * What the chunk cache may hold on a disk with `free` bytes free while it holds `held`: a quarter of the room over
 * what Edit keeps free (counting what it holds as room), at most `CACHE_BYTES`. Sphe's M4 with 17 GB free keeps
 * half a gigabyte of chunks, JJ's Mac with 41 GB 6.5 GB (test/storage_machines.test.ts): chunks are a cache, never
 * room taken from footage.
 */
export function chunkBudget(free: number, held: number, keepFree: number = storage.KEEP_FREE_LEAST_BYTES): number {
  return Math.max(0, Math.min(CACHE_BYTES.value, (free + held - keepFree) * CACHE_SHARE));
}
/** A chunk being written that's this old was left by a render that stopped (ms). */
const STALE_PARTIAL_MS = 60 * 60_000;
/** The idle pre-render: the machine left alone this long (seconds), and projects edited this recently (ms). */
export const prerender = { idleSeconds: 15 * 60, recentMs: 2 * 24 * 3600_000, projects: 3, batch: 2, lookEveryMs: 60_000 };
/** A snapshot's layout. */
const SNAPSHOT_VERSION = 1;

/** A frozen export: what every machine renders its chunks from and the one that assembles it joins. */
export interface Snapshot {
  version: number;
  /** The build that froze it. */
  build: string;
  name: string;
  project: Project;
  options: ExportOptions;
  plan: Plan;
  fps: number;
  encoder: EncoderProfile;
  /** The chunks' files' extension. */
  extension: string;
  chunks: { key: string; from: number; to: number }[];
  /** How the export is started when it's assembled (exports.ts `StartExtra`, what makes sense on any machine), and its file. */
  extra: Pick<StartExtra, "keepLocal" | "share" | "note" | "replace">;
  output?: string;
}

// ------------------------------------------------------------------ encoders

let profiles: EncoderProfile[] | null = null;

/** The encoder profiles this machine makes chunks with, best first: read from the engine once (`refreshEncoders`), till then what the platform has. */
export function encodersHere(): EncoderProfile[] {
  return profiles ?? (process.platform === "darwin" ? ["hw-videotoolbox", "sw-x264"] : ["sw-x264"]);
}

/** Asks the engine which profiles answer here (NVENC needs a card that takes a session). */
export async function refreshEncoders(app: App): Promise<EncoderProfile[]> {
  const found = (await app.native.encoderProfiles?.()) ?? null;
  if (found !== null) profiles = found.filter((name): name is EncoderProfile => name === "hw-videotoolbox" || name === "hw-nvenc" || name === "sw-x264");
  return encodersHere();
}

// ------------------------------------------------------------------ the chunk cache

/** The chunk cache's folder (the engine's `chunks::cache_dir`). */
export function cacheDir(cache: string): string {
  return join(cache, "render-chunks");
}

export function chunkFile(cache: string, key: string, extension: string): string {
  return join(cacheDir(cache), `${key}.${extension}`);
}

/** A shared chunk's object in R2. */
export function chunkObject(key: string, extension: string): string {
  return `${CHUNK_PREFIX}${key}.${extension}`;
}

/** A snapshot's object in R2: under its project's exports, so only who may open the project reads it. */
export function snapshotObject(project: string, hash: string): string {
  return `edit/exports/${project}/farm/${hash}.json`;
}

/** Chunks an assemble is joining now: never trimmed from under it. */
const inUse = new Map<string, number>();

function hold(keys: string[]): () => void {
  for (const key of keys) inUse.set(key, (inUse.get(key) ?? 0) + 1);
  return () => {
    for (const key of keys) {
      const left = (inUse.get(key) ?? 1) - 1;
      if (left <= 0) inUse.delete(key);
      else inUse.set(key, left);
    }
  };
}

/** What the chunk cache holds (bytes). */
export async function cacheBytes(cache: string): Promise<number> {
  return (await listCache(cache)).reduce((sum, one) => sum + one.bytes, 0);
}

async function listCache(cache: string): Promise<{ path: string; name: string; bytes: number; used: number }[]> {
  const dir = cacheDir(cache);
  let names: string[] = [];
  try {
    names = await fs.promises.readdir(dir);
  } catch {
    return [];
  }
  const rest = breather();
  const out: { path: string; name: string; bytes: number; used: number }[] = [];
  for (const name of names) {
    await rest();
    const path = join(dir, name);
    const stat = await fs.promises.stat(path).catch(() => null);
    if (stat?.isFile() === true) out.push({ path, name, bytes: stat.size, used: Math.max(stat.mtimeMs, stat.atimeMs) });
  }
  return out;
}

/**
 * Keeps the chunk cache within `budget`: chunks half-written by a render that stopped go, then the least recently
 * used, never one an assemble is joining. Off the server's thread (its stats a breather apart). Bytes removed.
 */
export async function trimCache(cache: string, budget: number | null = null, now = Date.now()): Promise<number> {
  const files = await listCache(cache);
  budget ??= chunkBudget(freeBytes(cache), files.reduce((sum, one) => sum + one.bytes, 0), storage.keepFreeBytes(cache));
  let removed = 0;
  let total = 0;
  const whole: typeof files = [];
  for (const one of files) {
    if (one.name.includes(".partial")) {
      if (now - one.used > STALE_PARTIAL_MS) {
        await fs.promises.rm(one.path, { force: true });
        removed += one.bytes;
      }
      continue;
    }
    whole.push(one);
    total += one.bytes;
  }
  whole.sort((a, b) => a.used - b.used);
  for (const one of whole) {
    if (total <= budget) break;
    if (inUse.has(one.name.replace(/\.[^.]+$/u, ""))) continue;
    await fs.promises.rm(one.path, { force: true });
    total -= one.bytes;
    removed += one.bytes;
  }
  return removed;
}

// ------------------------------------------------------------------ what the chunks are keyed by

/**
 * Each media of `project` by what it is, as an export of it on any machine reads it (exports.ts `contentOf`): an
 * effect by its code, footage by its cloud source whether it's read from its URL or a copy here. A media with neither
 * isn't named, and is keyed by its file (which is this machine's alone).
 */
export function portableContents(project: Project): Record<string, string> {
  const out: Record<string, string> = {};
  for (const media of project.media) {
    const content = portableContent(media);
    if (content !== null) out[media.id] = content;
  }
  return out;
}

function portableContent(media: Media): string | null {
  const picture = `${media.width}x${media.height}`;
  if (typeof media.effect === "string") {
    if (typeof media.effect_key !== "string") return null;
    return `effect:${media.effect}:${media.effect_key}:${media.stacked_alpha === true ? "stacked" : "whole"}:${picture}`;
  }
  const where = media.cloud;
  if (where === undefined || where === null || where.source === "" || where.original === "" || !(where.size > 0)) return null;
  return `cloud:${where.source}:${where.size}:${picture}`;
}

/** The media frames `start..end` of `project` show or play. */
function usedMedia(project: Project, start: number, end: number): Media[] {
  const ids = new Set<string>();
  for (const clip of project.clips) {
    if (clip.start >= end || clip.start + clip.duration <= start) continue;
    const media = (clip as { media?: unknown }).media;
    if (typeof media === "string") ids.add(media);
  }
  return project.media.filter((media) => ids.has(media.id));
}

// ------------------------------------------------------------------ snapshots

function sha256(text: string): string {
  return createHash("sha256").update(text).digest("hex");
}

function snapshotFile(cache: string, hash: string): string {
  return join(cache, "farm-snapshots", `${hash}.json`);
}

/** The snapshot `key` names, from this machine's copy or R2's, checked against its name (its content's hash). */
export async function loadSnapshot(app: App, key: string, signal?: AbortSignal): Promise<Snapshot> {
  const hash = /\/([0-9a-f]{64})\.json$/u.exec(key)?.[1];
  if (hash === undefined) throw new Error(`not an export snapshot: ${key}`);
  const local = snapshotFile(app.store.cacheDir(), hash);
  if (!isFile(local)) await cloud.download(key, local, undefined, signal);
  const text = await fs.promises.readFile(local, "utf8");
  if (sha256(text) !== hash) {
    await fs.promises.rm(local, { force: true });
    throw new Error("the export's snapshot came back different from what was frozen");
  }
  const snapshot = JSON.parse(text) as Snapshot;
  if (snapshot.version !== SNAPSHOT_VERSION) throw new Error(`the export's snapshot is of another layout (${snapshot.version}); this build reads ${SNAPSHOT_VERSION}`);
  return snapshot;
}

/** What `settings` (an export's options, with its file and how it's started, all optional) asks. */
function asked(settings: unknown): { options: Partial<ExportOptions>; extra: Snapshot["extra"]; output?: string } {
  const given = (settings ?? {}) as Record<string, unknown>;
  const { output, extra, ...options } = given;
  const from = (extra ?? {}) as Record<string, unknown>;
  const kept: Snapshot["extra"] = {};
  if (from.keepLocal === true) kept.keepLocal = true;
  if (from.share === true) kept.share = true;
  if (from.replace === true) kept.replace = true;
  if (typeof from.note === "string") kept.note = from.note;
  return { options: options as Partial<ExportOptions>, extra: kept, ...(typeof output === "string" ? { output } : {}) };
}

/** Seconds this machine takes to render `seconds` of video in `encoder`'s chunks, roughly (placement measures its own). */
function estimate(app: App, seconds: number, fps: number, encoder: EncoderProfile): number {
  if (encoder === SHARED_PROFILE) {
    // Footage drawing and libx264 at veryfast: about 1.2 s a second of 1080p on 4 cores (boat, Nov 30).
    return (seconds * 4.8) / Math.max(1, os.cpus().length);
  }
  const perFrame = speeds.read(app.store.home).export_spf;
  return perFrame !== undefined ? perFrame * seconds * fps : seconds * 0.14;
}

/**
 * Freezes project `projectId` as an export of `settings` (its options, and `output` and `extra` if wanted) in
 * `encoder`'s chunks: the snapshot goes to R2 by its content (and stays here), and its chunks are said with whether
 * they're already made (here, or in R2 for the shared profile), about how long each takes here, and the footage its
 * frames read.
 */
export async function planChunks(app: App, projectId: string, settings: unknown, encoder: EncoderProfile): Promise<{ snapshotKey: string; chunks: PlannedChunk[]; footageBytes: number }> {
  const live = app.store.get(projectId);
  if (live === null) throw new Error(`there's no project ${projectId} on this machine`);
  const shared = encoder === SHARED_PROFILE;
  if (shared && !cloud.enabled()) throw new Error("an export split across machines needs the cloud: sign in to Edit");
  const project = missingMedia.playable(app.store.home, structuredClone(live.project) as Project);
  const wanted = asked(settings);
  const options: ExportOptions = { ...app.native.exportDefaults(), ...wanted.options, encoder };
  const { plan, fps } = planExport(project, options, null);
  const contents = portableContents(project);
  const used = usedMedia(project, plan.start, plan.end);
  if (shared) {
    // Another machine reads it from the cloud: a file only this machine has can't be rendered there.
    const strays = used.filter((media) => contents[media.id] === undefined && !media.path.includes("://"));
    if (strays.length > 0) throw new Error(`the edit uses files that aren't in the cloud (${strays.map((media) => media.name).join(", ")}): it can only be exported here`);
  }
  if (app.native.exportChunks === undefined) throw new Error("this build's engine can't plan an export's chunks");
  const made = await app.native.exportChunks({ project: { json: jsonForSerde(project) }, options, plan, contents });
  if (made === null) throw new Error("this export isn't made in chunks (only H.264 and HEVC at the edit's own rate are)");
  const snapshot: Snapshot = {
    version: SNAPSHOT_VERSION,
    build: BUILD,
    name: project.name,
    project,
    options,
    plan,
    fps,
    encoder: made.encoder,
    extension: made.extension,
    chunks: made.chunks.map(({ key, start, end }) => ({ key, from: start, to: end })),
    extra: wanted.extra,
    ...(wanted.output === undefined ? {} : { output: wanted.output }),
  };
  const text = stableStringify(snapshot);
  const hash = sha256(text);
  const snapshotKey = snapshotObject(project.id, hash);
  const cache = app.store.cacheDir();
  const local = snapshotFile(cache, hash);
  if (!isFile(local)) {
    await fs.promises.mkdir(join(cache, "farm-snapshots"), { recursive: true });
    writeAtomic(local, text);
  }
  if (shared && (await cloud.head(snapshotKey)) === null) {
    const bytes = new TextEncoder().encode(text);
    await cloud.uploadStream(cloud.bytesSource(bytes), snapshotKey, bytes.length);
  }
  const chunks: PlannedChunk[] = [];
  for (const chunk of snapshot.chunks) {
    const here = isFile(chunkFile(cache, chunk.key, snapshot.extension));
    const cached = here || (shared && (await cloud.head(chunkObject(chunk.key, snapshot.extension))) !== null);
    chunks.push({ ...chunk, estSeconds: estimate(app, (chunk.to - chunk.from) / fps, fps, made.encoder), cached });
  }
  const footageBytes = used.reduce((sum, media) => sum + (media.cloud?.size ?? 0), 0);
  diag.info("export", `${project.name}: planned ${chunks.length} ${made.encoder} chunks (${chunks.filter((one) => one.cached).length} made already) as ${snapshotKey}`);
  return { snapshotKey, chunks, footageBytes };
}

/** Runs one engine job until it ends, or `signal` cancels it (it then says "cancelled"). */
async function runEngine(app: App, start: ExportStart, signal?: AbortSignal, onProgress: (progress: number) => void = () => {}): Promise<void> {
  if (signal?.aborted) throw new Error("cancelled");
  const job = app.native.ExportJob.start(start, onProgress);
  const stop = () => job.cancel();
  signal?.addEventListener("abort", stop, { once: true });
  try {
    // Ends when the engine's job does: its frames made, or its cancel.
    await job.wait();
  } finally {
    signal?.removeEventListener("abort", stop);
  }
}

/** Puts a shared chunk made here in R2, unless it's there. */
async function sendUp(path: string, key: string, extension: string, signal?: AbortSignal): Promise<void> {
  const object = chunkObject(key, extension);
  if ((await cloud.head(object, signal)) !== null) return;
  await cloud.uploadFile(path, object, () => {}, signal, true);
}

/**
 * Renders `chunk` of the snapshot `snapshotKey` here, reading only the footage its frames use, into the chunk cache,
 * and for the shared profile into R2 too. A chunk already made (here, or in R2) is left as it is.
 */
export async function renderChunk(app: App, snapshotKey: string, chunk: PlannedChunk, encoder: EncoderProfile, signal: AbortSignal): Promise<void> {
  const snapshot = await loadSnapshot(app, snapshotKey, signal);
  // One export's chunks all come from one profile, or they don't join.
  if (encoder !== snapshot.encoder) throw new Error(`this export's chunks are ${snapshot.encoder}, not ${encoder}`);
  if (!snapshot.chunks.some((one) => one.key === chunk.key)) throw new Error(`chunk ${chunk.key} isn't one of this export's`);
  const cache = app.store.cacheDir();
  const file = chunkFile(cache, chunk.key, snapshot.extension);
  const shared = snapshot.encoder === SHARED_PROFILE;
  if (!isFile(file)) {
    if (shared && (await cloud.head(chunkObject(chunk.key, snapshot.extension), signal)) !== null) return;
    const [exported, originals] = await seams.cloudMedia.forExport(snapshot.project, chunk.from, chunk.to, cache, () => signal.aborted, undefined, signal);
    try {
      await runEngine(
        app,
        {
          project: { json: jsonForSerde(exported) },
          options: snapshot.options,
          plan: snapshot.plan,
          output: file,
          cacheDir: cache,
          excerpts: originals.excerpts ?? [],
          contents: portableContents(snapshot.project),
          renderOnly: [chunk.key],
        },
        signal,
      );
    } finally {
      originals.release();
    }
  }
  if (shared) await sendUp(file, chunk.key, snapshot.extension, signal);
  void trimCache(cache).catch((error: unknown) => diag.warn("export", `keeping the chunk cache in its budget: ${diag.messageOf(error)}`));
}

/** Waits `ms`, or less when `signal` ends it. */
function pause(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    const timer = setTimeout(done, ms);
    function done() {
      clearTimeout(timer);
      signal?.removeEventListener("abort", done);
      resolve();
    }
    signal?.addEventListener("abort", done, { once: true });
  });
}

/**
 * Joins the snapshot's chunks (`chunkKeys`, all of them) into its export here: each brought from R2 where another
 * machine made it, then the export started as any export (exports.ts), told its picture is all made, so it mixes the
 * sound, joins, and is listed, shared and archived as any export is. Its file once it's done.
 */
export async function assemble(app: App, snapshotKey: string, chunkKeys: string[], signal: AbortSignal): Promise<{ path: string }> {
  const snapshot = await loadSnapshot(app, snapshotKey, signal);
  const keys = snapshot.chunks.map((one) => one.key);
  const given = new Set(chunkKeys);
  if (keys.some((key) => !given.has(key)) || chunkKeys.some((key) => !keys.includes(key))) throw new Error("those aren't this export's chunks");
  const cache = app.store.cacheDir();
  const release = hold(keys);
  try {
    await fs.promises.mkdir(cacheDir(cache), { recursive: true });
    let fetched = 0;
    for (const key of new Set(keys)) {
      if (signal.aborted) throw new Error("cancelled");
      const file = chunkFile(cache, key, snapshot.extension);
      if (isFile(file)) continue;
      if (snapshot.encoder !== SHARED_PROFILE) throw new Error(`chunk ${key} was made on another machine's own encoder (${snapshot.encoder}), which only joins with that machine's`);
      await cloud.download(chunkObject(key, snapshot.extension), file, undefined, signal);
      fetched += 1;
    }
    if (fetched > 0) diag.info("export", `${snapshot.name}: fetched ${fetched} of its ${keys.length} chunks from the cloud`);
    const project = snapshot.project;
    const output = snapshot.output ?? seams.server.defaultExportPath(app.store, project);
    const path = await app.exports.start(app.store, app.library, project, structuredClone(snapshot.options), output, { ...snapshot.extra, stitch: true });
    const cancel = () => app.exports.cancel(project.id);
    signal.addEventListener("abort", cancel, { once: true });
    try {
      // Until the registry's export of it ends (made, failed or cancelled), looked at each second.
      while ((app.exports.runningFor?.(project.id) ?? null) !== null) await pause(1000, signal);
    } finally {
      signal.removeEventListener("abort", cancel);
    }
    if (signal.aborted) throw new Error("cancelled");
    const ended = app.exports.activity?.().find((one) => one.id === project.id && one.path === path);
    if (ended !== undefined && ended.state !== "done") throw new Error(ended.error ?? `the export was ${ended.state}`);
    if (!isFile(path)) throw new Error("the export ended without its file");
    return { path };
  } finally {
    release();
    void trimCache(cache).catch((error: unknown) => diag.warn("export", `keeping the chunk cache in its budget: ${diag.messageOf(error)}`));
  }
}

// ------------------------------------------------------------------ the idle pre-render

/** The options a project's next export is made with: the Share's (apps/web ShareDialog's `HOUSE`). */
function nextExportOptions(app: App): ExportOptions {
  return { ...app.native.exportDefaults(), size: null, fps: null, preset: "youtube" } as ExportOptions;
}

/** Whether the idle pre-render may go on: the machine left alone a while, heavy work allowed, no export here. */
function mayPrerender(app: App): string | null {
  const now = headroom();
  if (now.idleSeconds < prerender.idleSeconds) return "the machine is in use";
  const may = mayRun("heavy");
  if (!may.ok) return may.why;
  if (app.exports.running()) return "an export is running";
  return null;
}

/**
 * The chunks of `project`'s next export not made yet: none in the chunk cache, none its last export holds (those are
 * copied out of it), in order.
 */
async function chunksToMake(app: App, project: Project): Promise<{ options: ExportOptions; plan: Plan; extension: string; todo: { key: string; from: number; to: number }[] } | null> {
  if (app.native.exportChunks === undefined) return null;
  const options = nextExportOptions(app);
  let planned;
  try {
    planned = planExport(project, options, null);
  } catch {
    return null;
  }
  const made = await app.native.exportChunks({ project: { json: jsonForSerde(project) }, options, plan: planned.plan, contents: portableContents(project) });
  if (made === null) return null;
  const cache = app.store.cacheDir();
  const last = new Set((lastChunks(cache, planned.chunks ?? project.id)?.chunks ?? []).map((one) => one.key));
  const todo = made.chunks
    .filter((one) => !last.has(one.key) && !isFile(chunkFile(cache, one.key, made.extension)))
    .map(({ key, start, end }) => ({ key, from: start, to: end }));
  return { options, plan: planned.plan, extension: made.extension, todo };
}

/** One pass of the idle pre-render: the recent projects' missing chunks, a few at a time, until `stop` or the budget. */
async function prerenderPass(app: App, stop: AbortSignal): Promise<number> {
  const cache = app.store.cacheDir();
  const since = Date.now() - prerender.recentMs;
  const recent = app.store
    .list()
    .filter((one) => one.modified_ms >= since && one.problem === undefined)
    .sort((a, b) => b.modified_ms - a.modified_ms)
    .slice(0, prerender.projects);
  let made = 0;
  for (const summary of recent) {
    const live = app.store.get(summary.id);
    if (live === null) continue;
    const project = missingMedia.playable(app.store.home, structuredClone(live.project) as Project);
    const next = await chunksToMake(app, project);
    if (next === null || next.todo.length === 0) continue;
    for (let at = 0; at < next.todo.length; at += prerender.batch) {
      if (stop.aborted || mayPrerender(app) !== null) return made;
      // Never past the budget: what's made ahead mustn't push out what's kept.
      const held = await cacheBytes(cache);
      if (held >= chunkBudget(freeBytes(cache), held, storage.keepFreeBytes(cache)) * 0.9) return made;
      const batch = next.todo.slice(at, at + prerender.batch);
      const from = Math.min(...batch.map((one) => one.from));
      const to = Math.max(...batch.map((one) => one.to));
      const [exported, originals] = await seams.cloudMedia.forExport(project, from, to, cache, () => stop.aborted, undefined, stop);
      try {
        await runEngine(
          app,
          {
            project: { json: jsonForSerde(exported) },
            options: next.options,
            plan: next.plan,
            output: join(cacheDir(cache), "ahead"),
            cacheDir: cache,
            excerpts: originals.excerpts ?? [],
            contents: portableContents(project),
            background: true,
            renderOnly: batch.map((one) => one.key),
          },
          stop,
        );
        made += batch.length;
      } finally {
        originals.release();
      }
    }
    diag.info("export", `${project.name}: its next export's changed chunks made ahead while the machine was idle`);
  }
  return made;
}

/**
 * Starts the idle pre-render and trims the chunk cache (serve.ts, as the server starts). It looks every minute and
 * whenever the machine's headroom changes; a pass stops the moment the machine is wanted. Returns its stop.
 */
export function start(app: App): () => void {
  void refreshEncoders(app).catch((error: unknown) => diag.warn("export", `listing this machine's encoders: ${diag.messageOf(error)}`));
  const cache = app.store.cacheDir();
  void trimCache(cache).catch((error: unknown) => diag.warn("export", `keeping the chunk cache in its budget: ${diag.messageOf(error)}`));
  let running: AbortController | null = null;
  let stopped = false;
  const look = () => {
    if (stopped) return;
    const why = mayPrerender(app);
    if (running !== null) {
      // Wanted again: the pass stops now, its chunk cut short goes (the engine removes it).
      if (why !== null) running.abort();
      return;
    }
    if (why !== null || storage.keepFreeBytes(cache) > freeBytes(cache)) return;
    const pass = new AbortController();
    running = pass;
    void prerenderPass(app, pass.signal)
      .then(
        (made) => {
          if (made > 0) diag.info("export", `made ${made} chunks ahead while the machine was idle`);
        },
        (error: unknown) => {
          if (!pass.signal.aborted) diag.warn("export", `making chunks ahead: ${diag.messageOf(error)}`);
        },
      )
      .finally(() => {
        if (running === pass) running = null;
      });
  };
  const timer = setInterval(look, prerender.lookEveryMs);
  timer.unref?.();
  const unsubscribe = onHeadroomChange(look);
  return () => {
    stopped = true;
    clearInterval(timer);
    unsubscribe();
    running?.abort();
  };
}

function freeBytes(path: string): number {
  try {
    const stat = fs.statfsSync(path);
    return stat.bavail * stat.bsize;
  } catch {
    return 0;
  }
}
