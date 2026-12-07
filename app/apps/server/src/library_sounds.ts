// Audio files in Edit's library (#124): a sound effect or piece of music saved
// straight from a project's media, not a coded sound.html. Its library version
// is `audio<ext>` beside `library-sound.json`; the JSON carries the file's name,
// duration, sha256 and R2 backing and the gain and source_in it was taught
// with, immutable with the version. Lessons attach intro sounds in one
// machine-readable line (`[requires-intro-sounds: …]`); reading such a lesson
// brings the files into the project, briefs and contexts surface them, and
// the audit flags one missing from the intro by the file's content hash, so a
// manually imported copy of the same file counts too. Brought in, the media keeps
// the library half it was saved from (music or sfx, sfx by default), so a long
// riser is never treated as a recording's speech or room tone.

import fs from "node:fs";
import os from "node:os";
import { join } from "node:path";

import type { App } from "./app.ts";
import * as agentLibrary from "./agent_library.ts";
import * as channels from "./channels.ts";
import * as cloud from "./cloud.ts";
import * as cloudMedia from "./cloud_media.ts";
import { importPaths } from "./import.ts";
import type { Marker, Media, Project } from "./model.ts";
import { isFile } from "./paths.ts";
import { mediaOf, clipEnd } from "./project.ts";
import { fixed, signed } from "./rust.ts";

export const META_FILE = "library-sound.json";
const META_TYPE = "edit-library-sound";
const AUDIO_BASE = "audio";

export interface AudioMeta {
  type: typeof META_TYPE;
  version: 1;
  audio: string;
  filename: string;
  extension: string;
  duration: number;
  volume_db: number;
  source_in: number;
  sha256: string;
  cloud: Media["cloud"] | null;
  /** Music or a sound effect, as clips of it are treated (the team's sound library's tag). */
  library: NonNullable<Media["library"]>;
  markers: Marker[];
}

export interface SoundVersion {
  item: agentLibrary.Item;
  version: agentLibrary.Version;
  meta: AudioMeta;
}

/** Whether a library version is an audio file rather than a coded sound. */
export function isAudioFiles(files: agentLibrary.File[] | null | undefined): boolean {
  return (files ?? []).some((file) => file.path === META_FILE) && (files ?? []).some((file) => file.path.startsWith(`${AUDIO_BASE}.`));
}

/** A file name safe as one path segment, its extension lower-case. */
function cleanFilename(name: string): string {
  const clean = name.replace(/[\\/\u0000-\u001f\u007f]/gu, "_").trim();
  return clean === "" || clean === "." || clean === ".." ? "sound.wav" : clean;
}

/** A library item name from a media file's name (its stem), lower-case as library names are. */
export function slugify(name: string): string {
  const stem = name.replace(/\.[^.]+$/u, "").toLowerCase().normalize("NFKD").replace(/[^a-z0-9]+/gu, "-").replace(/^-+|-+$/gu, "").slice(0, 60).replace(/-+$/u, "");
  return /^[a-z0-9]/.test(stem) ? stem : "";
}

function extensionIn(filename: string): string | undefined {
  return /\.([a-z0-9]{1,8})$/iu.exec(filename)?.[1]?.toLowerCase();
}

/** The media's file name, its extension found in its cloud original or local path when its display name drops it. */
function filenameOf(media: Media): { filename: string; extension: string } {
  const filename = cleanFilename(media.name);
  const own = extensionIn(filename);
  if (own !== undefined) return { filename, extension: own };
  const original = media.cloud?.original?.split("/").pop() ?? media.path.split(/[?#]/u, 1)[0]?.split("/").pop() ?? "";
  const ext = extensionIn(original);
  if (ext === undefined) throw new Error(`${media.name} has no audio file extension`);
  return { filename: `${filename}.${ext}`, extension: ext };
}

async function copyMediaBytes(app: App, media: Media, target: string): Promise<void> {
  if (isFile(media.path)) {
    await fs.promises.copyFile(media.path, target);
    return;
  }
  const original = media.cloud?.original;
  if (typeof original === "string" && cloud.validKey(original)) {
    const local = cloudMedia.localOriginal(app.store.cacheDir(), original, true);
    if (local !== null) {
      await fs.promises.copyFile(local, target);
      return;
    }
    await cloudMedia.fetchKey(original, target);
    return;
  }
  throw new Error(`${media.name}'s bytes aren't on this computer or in Edit's cloud`);
}

/**
 * Stages `media` as a library-audio version in `dir` (one audio file plus its metadata).
 * `volume_db` and `source_in` are the defaults it is taught with, usually those of the clip it was saved from.
 */
export async function stageFromMedia(app: App, media: Media, dir: string, defaults: { volume_db: number; source_in: number }): Promise<AudioMeta> {
  const { filename, extension } = filenameOf(media);
  const audio = `${AUDIO_BASE}.${extension}`;
  const target = join(dir, audio);
  await fs.promises.mkdir(dir, { recursive: true });
  await copyMediaBytes(app, media, target);
  const sha256 = await cloudMedia.sha256File(target);
  const meta: AudioMeta = {
    type: META_TYPE,
    version: 1,
    audio,
    filename,
    extension,
    duration: media.duration,
    volume_db: Math.fround(defaults.volume_db),
    source_in: defaults.source_in,
    sha256,
    cloud: media.cloud ?? null,
    library: media.library ?? "sfx",
    markers: structuredClone(media.markers ?? []),
  };
  await fs.promises.writeFile(join(dir, META_FILE), `${JSON.stringify(meta, null, 1)}\n`);
  return meta;
}

function parseMeta(value: unknown): AudioMeta | null {
  if (typeof value !== "object" || value === null) return null;
  const given = value as Record<string, unknown>;
  if (given.type !== META_TYPE || given.version !== 1) return null;
  if (typeof given.audio !== "string" || typeof given.filename !== "string" || typeof given.extension !== "string") return null;
  if (typeof given.duration !== "number" || typeof given.volume_db !== "number" || typeof given.source_in !== "number" || typeof given.sha256 !== "string") return null;
  if (!Number.isFinite(given.duration) || !Number.isFinite(given.volume_db) || !Number.isFinite(given.source_in) || !/^[a-f0-9]{64}$/u.test(given.sha256)) return null;
  return { ...(given as unknown as AudioMeta), cloud: (given.cloud as Media["cloud"] | null | undefined) ?? null, library: given.library === "music" ? "music" : "sfx", markers: Array.isArray(given.markers) ? (given.markers as Marker[]) : [] };
}

const metas = new Map<string, Promise<AudioMeta | null>>();

/** A library sound's metadata, read once for an immutable version (`n` or the item's current one). */
export async function readMeta(item: agentLibrary.Item, n: number | null = null): Promise<SoundVersion | null> {
  // The version in use goes through the held-versions cache (`current`): an audit asking
  // again on every revision doesn't make one cloud call per required sound.
  const version = n === null ? await agentLibrary.current(item) : (await agentLibrary.version(item.key, n))?.version ?? null;
  if (version === null || version.files === null || !isAudioFiles(version.files)) return null;
  const id = `${item.key}@${version.n}`;
  let reading = metas.get(id);
  if (reading === undefined) {
    reading = (async () => {
      const entry = version.files?.find((file) => file.path === META_FILE);
      if (entry === undefined) return null;
      const dir = await fs.promises.mkdtemp(join(os.tmpdir(), "edit-library-sound-meta-"));
      try {
        const target = join(dir, META_FILE);
        await cloud.download(agentLibrary.libraryFileKey(entry.sha256), target);
        return parseMeta(JSON.parse(await fs.promises.readFile(target, "utf8")));
      } finally {
        await fs.promises.rm(dir, { recursive: true, force: true });
      }
    })();
    if (metas.size > 500) metas.clear();
    reading.catch(() => {
      if (metas.get(id) === reading) metas.delete(id);
    });
    metas.set(id, reading);
  }
  const meta = await reading;
  return meta === null ? null : { item, version, meta };
}

const REQUIREMENTS = /^\[requires-intro-sounds:\s*([^\]]+)\]\s*$/gimu;

/** Library sound names a lesson requires in the intro, in order, duplicates removed. */
export function requiredInLesson(text: string): string[] {
  const out: string[] = [];
  for (const match of text.matchAll(REQUIREMENTS)) {
    for (const one of match[1]!.split(",")) {
      const name = one.trim();
      if (name !== "" && !out.includes(name)) out.push(name);
    }
  }
  return out;
}

/** `text` with its required-intro-sounds line replaced (or removed with an empty list). */
export function withRequired(text: string, names: readonly string[]): string {
  const clean = text
    .split("\n")
    .filter((line) => !/^\[requires-intro-sounds:\s*[^\]]+\]\s*$/iu.test(line.trim()))
    .join("\n")
    .trim();
  if (names.length === 0) return clean;
  return `${clean}\n\n[requires-intro-sounds: ${names.join(", ")}]`;
}

export interface RequiredSound {
  lesson: string;
  name: string;
  key: string | null;
  version: number | null;
  filename: string | null;
  duration: number | null;
  volume_db: number | null;
  source_in: number | null;
  sha256: string | null;
  media_id: string | null;
  error?: string;
}

function mediaIdBySha(project: Project, sha256: string | null): string | null {
  if (sha256 === null) return null;
  return project.media.find((media) => media.cloud?.source === `sha256:${sha256}`)?.id ?? null;
}

/** `mediaIdBySha`, with a local file's bytes hashed when its cloud identity hasn't caught up (sha256File caches them). */
async function mediaIdByShaDeep(project: Project, sha256: string): Promise<string | null> {
  const known = mediaIdBySha(project, sha256);
  if (known !== null) return known;
  for (const media of project.media) {
    if (media.kind !== "audio" || !isFile(media.path)) continue;
    try {
      if ((await cloudMedia.sha256File(media.path)) === sha256) return media.id;
    } catch {
      // A file being replaced or fetched isn't the required sound yet.
    }
  }
  return null;
}

/** The intro sounds a project's channel/group lessons require, resolved against the library and this project's media. */
export async function requiredIntroSounds(project: Project): Promise<RequiredSound[]> {
  const places = channels.placesOfProject(project);
  const lessons = agentLibrary.memories(places);
  const wanted: { lesson: string; name: string }[] = [];
  for (const lesson of lessons) {
    for (const name of requiredInLesson(lesson.text)) {
      if (!wanted.some((one) => one.name === name)) wanted.push({ lesson: lesson.name, name });
    }
  }
  if (wanted.length === 0) return [];
  const items = agentLibrary.forPlace(await agentLibrary.list("sound"), places);
  // Local bytes are hashed at most once each however many sounds are required (#124's eleven):
  // the first miss of the cloud identity reads them, the rest use the same map.
  let hashing: Promise<Map<string, string>> | null = null;
  const mediaFor = async (sha256: string): Promise<string | null> => {
    const known = mediaIdBySha(project, sha256);
    if (known !== null) return known;
    hashing ??= audioSha256s(project);
    for (const [id, sha] of await hashing) if (sha === sha256) return id;
    return null;
  };
  return await Promise.all(wanted.map(async ({ lesson, name }) => {
    const item = items.find((one) => one.name === name);
    if (item === undefined) return { lesson, name, key: null, version: null, filename: null, duration: null, volume_db: null, source_in: null, sha256: null, media_id: null, error: "not in the library" };
    // A metadata download failing rejects the whole resolution: the audit catches that and
    // checks nothing rather than flag a sound missing because the cloud is out.
    const found = await readMeta(item);
    if (found === null) return { lesson, name, key: item.key, version: null, filename: null, duration: null, volume_db: null, source_in: null, sha256: null, media_id: null, error: "a coded sound, not an audio file" };
    return {
      lesson,
      name,
      key: item.key,
      version: found.version.n,
      filename: found.meta.filename,
      duration: found.meta.duration,
      volume_db: found.meta.volume_db,
      source_in: found.meta.source_in,
      sha256: found.meta.sha256,
      media_id: await mediaFor(found.meta.sha256),
    };
  }));
}

/** One line of the metadata an agent places a required sound by. */
export function soundLine(one: RequiredSound): string {
  const details = [
    one.filename ?? "missing file",
    one.duration === null ? null : `${fixed(one.duration, 2)} s`,
    one.source_in === null ? null : `source_in ${fixed(one.source_in, 2)} s`,
    one.volume_db === null ? null : `volume_db ${signed(one.volume_db, 1)} dB`,
  ].filter((part) => part !== null).join(", ");
  return `${one.name} (${details})${one.media_id === null ? "" : ` is media ${one.media_id}`}${one.error === undefined ? "" : ` — ${one.error}`}`;
}

function safeImportName(filename: string): string {
  return cleanFilename(filename);
}

interface Brought {
  mediaId: string;
  version: agentLibrary.Version;
  meta: AudioMeta;
  already: boolean;
}

/** Imports under way, by project and content hash: two agents asking together add the sound once. */
const bringing = new Map<string, Promise<Brought>>();

/** Marks an imported or already present media as the library sound it is, with its markers when it has none. */
async function noteInProject(app: App, projectId: string, mediaId: string, meta: AudioMeta): Promise<void> {
  const media = app.store.get(projectId)?.project.media.find((one) => one.id === mediaId);
  if (media === undefined || (media.library != null && (meta.markers.length === 0 || (media.markers ?? []).length > 0))) return;
  await app.store.update(projectId, "agent", (edited) => {
    const media = mediaOf(edited, mediaId);
    if (media === undefined) return;
    if (media.library === undefined || media.library === null) media.library = meta.library;
    if (meta.markers.length > 0 && (media.markers ?? []).length === 0) media.markers = structuredClone(meta.markers);
  });
}

/**
 * Brings an audio library item into a project's media (once, by content hash) and returns its media id.
 * The bytes are the library version's; importing through the ordinary path gives the project the same
 * cloud-backed media as any other sound, with no Drive step.
 */
export async function ensureInProject(app: App, projectId: string, item: agentLibrary.Item, n: number | null = null): Promise<Brought> {
  const found = await readMeta(item, n);
  if (found === null) throw new Error(`${item.name} isn't an audio file in the library`);
  const project = app.store.get(projectId)?.project;
  if (project === undefined) throw new Error("project vanished");
  const existing = await mediaIdByShaDeep(project, found.meta.sha256);
  if (existing !== null) {
    await noteInProject(app, projectId, existing, found.meta);
    return { mediaId: existing, version: found.version, meta: found.meta, already: true };
  }
  const key = `${projectId}:${found.meta.sha256}`;
  const there = bringing.get(key);
  if (there !== undefined) return there;
  const importingNow = (async (): Promise<Brought> => {
    // The first import may have landed while this one's metadata was read.
    const again = app.store.get(projectId)?.project;
    if (again === undefined) throw new Error("project vanished");
    const already = await mediaIdByShaDeep(again, found.meta.sha256);
    if (already !== null) {
      await noteInProject(app, projectId, already, found.meta);
      return { mediaId: already, version: found.version, meta: found.meta, already: true };
    }
    const dir = await fs.promises.mkdtemp(join(os.tmpdir(), "edit-library-sound-"));
    try {
      await agentLibrary.fetchVersion(found.version, dir);
      const audio = join(dir, found.meta.audio);
      if ((await cloudMedia.sha256File(audio)) !== found.meta.sha256) throw new Error(`${item.name}'s audio file doesn't match its library metadata`);
      const importing = join(dir, "import");
      await fs.promises.mkdir(importing);
      const named = join(importing, safeImportName(found.meta.filename));
      await fs.promises.copyFile(audio, named);
      const [, added, errors] = await importPaths(app, projectId, [named], false, "agent");
      const mediaId = added[0];
      if (mediaId === undefined) throw new Error(`couldn't import ${found.meta.filename}: ${errors.join("; ") || "import failed"}`);
      await noteInProject(app, projectId, mediaId, found.meta);
      return { mediaId, version: found.version, meta: found.meta, already: false };
    } finally {
      await fs.promises.rm(dir, { recursive: true, force: true });
    }
  })();
  bringing.set(key, importingNow);
  try {
    return await importingNow;
  } finally {
    if (bringing.get(key) === importingNow) bringing.delete(key);
  }
}

/** Brings every intro sound required by `text` into the project; the lines to append to read_skill's answer. */
export async function ensureRequired(app: App, projectId: string, text: string): Promise<string[]> {
  const names = requiredInLesson(text);
  if (names.length === 0) return [];
  const project = app.store.get(projectId)?.project;
  if (project === undefined) throw new Error("project vanished");
  const places = channels.placesOfProject(project);
  const items = agentLibrary.forPlace(await agentLibrary.list("sound"), places);
  const lines: string[] = [];
  for (const name of names) {
    const item = items.find((one) => one.name === name);
    if (item === undefined) {
      lines.push(`${name}: not in this channel/group library`);
      continue;
    }
    try {
      const brought = await ensureInProject(app, projectId, item);
      lines.push(`${name}: media ${brought.mediaId}${brought.already ? " (already here)" : ""}, ${brought.meta.filename}, ${fixed(brought.meta.duration, 2)} s, default source_in ${fixed(brought.meta.source_in, 2)} s and volume_db ${signed(brought.meta.volume_db, 1)} dB`);
    } catch (error) {
      lines.push(`${name}: couldn't be brought in (${error instanceof Error ? error.message : String(error)})`);
    }
  }
  return lines;
}

/** The sha256 of audio media's bytes, by media id (`only` narrows them), cloud-backed first and local files hashed once. */
export async function audioSha256s(project: Project, only: ReadonlySet<string> | null = null): Promise<Map<string, string>> {
  const out = new Map<string, string>();
  await Promise.all(project.media.filter((media) => media.kind === "audio" && (only === null || only.has(media.id))).map(async (media) => {
    const source = media.cloud?.source;
    if (typeof source === "string" && /^sha256:[a-f0-9]{64}$/u.test(source)) out.set(media.id, source.slice("sha256:".length));
    else if (isFile(media.path)) {
      try {
        out.set(media.id, await cloudMedia.sha256File(media.path));
      } catch {
        // A file being replaced or fetched: not counted as the required sound.
      }
    }
  }));
  return out;
}

/**
 * The audit's missing-required-intro-sound issues (#124). A sound counts by
 * content hash in any audio clip overlapping any intro, so the same file
 * imported before the library counts too; a clip outside the intro does not.
 */
export async function missingIntroSoundIssues(project: Project, teasers: [number, number][]): Promise<Record<string, unknown>[]> {
  const required = await requiredIntroSounds(project);
  if (required.length === 0 || teasers.length === 0) return [];
  const fps = project.settings.fps;
  const muted = new Set(project.tracks.filter((track) => track.muted === true).map((track) => track.id));
  const used = new Set<string>();
  for (const clip of project.clips) {
    if (clip.type !== "audio" || muted.has(clip.track)) continue;
    if (!teasers.some(([start, end]) => clip.start < end && clipEnd(clip) > start)) continue;
    used.add(clip.media);
  }
  const hashes = await audioSha256s(project, used);
  const present = new Set([...used].map((id) => hashes.get(id)).filter((sha): sha is string => typeof sha === "string"));
  const start = Math.min(...teasers.map(([from]) => from));
  const end = Math.max(...teasers.map(([, to]) => to));
  return required.flatMap((one) => {
    if (one.sha256 !== null && present.has(one.sha256)) return [];
    const seconds = Math.max(1, Math.round(teasers.reduce((sum, [from, to]) => sum + (to - from), 0) / fps));
    const why = one.error === undefined ? "" : one.error === "not in the library" ? "it isn't in this channel/group library" : `its library sound is ${one.error}`;
    const where = one.error !== undefined ? `${why}: save it with save_to_library kind sound media_id or change the lesson` : one.media_id === null ? `use_from_library kind sound name ${one.name}, then place it` : `it is already media ${one.media_id}: place it`;
    return [{
      kind: "intro_required_sound_missing",
      sound: one.name,
      lesson: one.lesson,
      start,
      end,
      seconds,
      ...(one.filename !== null ? { file: one.filename } : {}),
      fix: `${one.lesson} requires ${one.name} in the intro: ${where}${one.source_in === null || one.volume_db === null ? "" : ` from source_in ${fixed(one.source_in, 2)} s at volume_db ${signed(one.volume_db, 1)} dB`}`,
    }];
  });
}
