// What of an effect's folder goes into the library when it's kept (Nov 21,
// setting up Shorts on dev: save_to_library kept the whole folder, so
// v1-shorts-blur-bars carried five reference pictures and a 14 MB
// footage.mp4, and v1-windows-desktop 55 MB of one video's footage). Kept:
// what its page draws from, found by following what it names, from its
// scene.html (or sound.html) through every page, script and style it loads;
// a whole folder it names ("img/" + n) comes whole, so a name the code builds
// is kept too. Left out: whatever nothing names (the agent's references, its
// tests), and footage handed to it from this project with effect_footage,
// which is that video's and is given again wherever it's used (`.given.json`
// says what's expected there: its kind, length and shape, never the media of
// the project it came from, which means nothing in another; the M1 trial, Nov
// 22: a kept effect's named `m8`). The agent can name more to keep (`also`).
//
// What each handed file was made from in this project (`.sources.json`: its
// media and seconds) is this project's note too, never kept in the library: a
// clean of that footage counts what the effect plays of it, and says the
// effect's footage is from before the clean (clean.ts `derivedOf`, #63).

import * as fs from "node:fs";
import { basename, dirname, join, posix } from "node:path";

import { writeAtomic } from "./files.ts";

/** What effect_footage handed an effect: each file by its path in the folder, and what's expected there. */
export const GIVEN = ".given.json";

/** Each file handed: its picture, its sound's levels or its wave; the seconds it holds; the picture's size. */
export interface Footage {
  kind: "picture" | "levels" | "wave";
  seconds: number;
  width?: number;
  height?: number;
}

export type Given = Record<string, Footage>;

/**
 * What library item the folder was brought in as (`use_from_library`): `{ "name": "v1-analog-look" }`, read onto its
 * media by add_effect (`effect_from`), so the add-ons' checks know V1's house graphics by it whatever the folder is
 * called. This project's note, never kept in the library.
 */
export const FROM = ".from.json";

/** What each file handed to an effect was made from here: its media, and the seconds of it (a frame: `from` = `to`). */
export const SOURCES = ".sources.json";

export interface Source {
  media: string;
  from: number;
  to: number;
}

/** Notes that `file` of the effect in `dir` was made from `source`. */
export function noteSource(dir: string, file: string, source: Source): void {
  writeAtomic(join(dir, SOURCES), JSON.stringify({ ...sourcesOf(dir), [file]: source }, null, 1));
}

/** What the files handed to the effect in `dir` were made from (empty when nothing, or unreadable). */
export function sourcesOf(dir: string): Record<string, Source> {
  return sourcesIn(readOr(join(dir, SOURCES)));
}

/** The same read off the server's thread. */
export async function sourcesOfAsync(dir: string): Promise<Record<string, Source>> {
  return sourcesIn(await fs.promises.readFile(join(dir, SOURCES), "utf8").catch(() => null));
}

function readOr(path: string): string | null {
  try {
    return fs.readFileSync(path, "utf8");
  } catch {
    return null;
  }
}

function sourcesIn(text: string | null): Record<string, Source> {
  if (text === null) return {};
  try {
    const read = JSON.parse(text) as unknown;
    if (typeof read !== "object" || read === null || Array.isArray(read)) return {};
    return Object.fromEntries(Object.entries(read as Record<string, Partial<Source>>).filter(([, one]) => typeof one?.media === "string" && typeof one.from === "number" && typeof one.to === "number")) as Record<string, Source>;
  } catch {
    return {};
  }
}

/** Notes that the folder `dir` is library item `name`. */
export function noteFrom(dir: string, name: string): void {
  writeAtomic(join(dir, FROM), JSON.stringify({ name }));
}

/** The library item the folder `dir` was brought in as, or null. */
export function fromOf(dir: string): string | null {
  try {
    const read = JSON.parse(fs.readFileSync(join(dir, FROM), "utf8")) as { name?: unknown };
    return typeof read.name === "string" && read.name !== "" ? read.name : null;
  } catch {
    return null;
  }
}

/** The files a page reads as text, followed for the names in them. */
const TEXT = /\.(html?|m?js|css|json|svg|txt)$/iu;

/** Every file of `dir`, however deep, by its path inside it (sorted). */
function filesOf(dir: string, under = ""): string[] {
  const found: string[] = [];
  for (const entry of fs.readdirSync(join(dir, under), { withFileTypes: true })) {
    const inside = under === "" ? entry.name : `${under}/${entry.name}`;
    if (entry.isDirectory()) found.push(...filesOf(dir, inside));
    else if (entry.isFile()) found.push(inside);
  }
  return found.sort();
}

/** What effect_footage handed the effect in `dir` (empty when nothing, or unreadable). */
export function given(dir: string): Given {
  try {
    const read = JSON.parse(fs.readFileSync(join(dir, GIVEN), "utf8")) as unknown;
    return typeof read === "object" && read !== null && !Array.isArray(read) ? (read as Given) : {};
  } catch {
    return {};
  }
}

/** What a file handed says to another project: only what's expected there (a note from before Nov 22 named its media). */
function shareable(path: string, said: Partial<Footage> & { start?: number; end?: number }): Footage {
  const kind = said.kind ?? (path.endsWith(".levels.js") ? "levels" : path.endsWith(".wave.js") ? "wave" : "picture");
  const seconds = typeof said.seconds === "number" ? said.seconds : typeof said.start === "number" && typeof said.end === "number" ? said.end - said.start : 0;
  const size = kind === "picture" && typeof said.width === "number" && typeof said.height === "number" ? { width: said.width, height: said.height } : {};
  return { kind, seconds: Math.round(seconds * 100) / 100, ...size };
}

/** Notes footage handed to the effect in `dir`: its picture, its sound's levels and wave, the seconds they hold, the picture's size. */
export function noteGiven(dir: string, files: { video: string | null; levels: string | null; wave: string | null }, seconds: number, size: { width: number; height: number }): void {
  const now = given(dir);
  if (files.video !== null) now[files.video] = shareable(files.video, { kind: "picture", seconds, ...size });
  if (files.levels !== null) now[files.levels] = shareable(files.levels, { kind: "levels", seconds });
  if (files.wave !== null) now[files.wave] = shareable(files.wave, { kind: "wave", seconds });
  writeAtomic(join(dir, GIVEN), JSON.stringify(now, null, 1));
}

/** The note of what was handed, as it goes into the library: written again in what another project can use, a project's media named nowhere. */
export function forLibrary(dir: string): void {
  const now = given(dir);
  if (Object.keys(now).length === 0) return;
  const shared = Object.fromEntries(Object.entries(now).map(([path, said]) => [path, shareable(path, said as Partial<Footage>)]));
  writeAtomic(join(dir, GIVEN), JSON.stringify(shared, null, 1));
}

/** Whether `text` names `path` (a file of the folder), as written or as a URL would. */
function names(text: string, path: string): boolean {
  const name = basename(path);
  if (text.includes(name) || text.includes(encodeURI(name)) || text.includes(path)) return true;
  // A folder it names ("img/" + n, `frames/${i}.png`): everything in it may be read.
  const folder = dirname(path);
  return folder !== "." && text.includes(`${folder}/`);
}

/**
 * The files of `dir` the page at `entry` draws from: `entry`, every file a
 * page, script or style it reaches names, and Edit's own marks (dot files,
 * such as what's beneath it was made from). Footage given from this project
 * is left out unless `also` names it; `also` adds any file that's there.
 */
export function needed(dir: string, entry: string, also: readonly string[] = []): { keep: string[]; left: { path: string; size: number }[] } {
  const all = filesOf(dir);
  const handed = new Set(Object.keys(given(dir)));
  const keep = new Set<string>([entry]);
  const queue = [entry];
  while (queue.length > 0) {
    const at = queue.shift()!;
    if (!TEXT.test(at)) continue;
    let text: string;
    try {
      text = fs.readFileSync(join(dir, at), "utf8");
    } catch {
      continue;
    }
    for (const path of all) {
      if (keep.has(path) || handed.has(path) || !names(text, path)) continue;
      keep.add(path);
      queue.push(path);
    }
  }
  for (const path of all) if (basename(path).startsWith(".") && !path.includes("/") && path !== FROM && path !== SOURCES) keep.add(path);
  for (const one of also) {
    const path = posix.normalize(one.replace(/^\.\//u, ""));
    if (!all.includes(path)) throw new Error(`there's no ${one} in the effect's folder (also names its files as they are inside it, such as img/top.png)`);
    keep.add(path);
  }
  const left = all.filter((path) => !keep.has(path) && path !== FROM && path !== SOURCES).map((path) => ({ path, size: fs.statSync(join(dir, path)).size }));
  return { keep: all.filter((path) => keep.has(path)), left };
}

/** Bytes, said short (14 MB, 820 KB). */
export function sizeText(bytes: number): string {
  return bytes >= 1_000_000 ? `${(bytes / 1_000_000).toFixed(bytes >= 10_000_000 ? 0 : 1)} MB` : `${Math.max(1, Math.round(bytes / 1000))} KB`;
}

/**
 * Takes `paths` out of the effect's folder `dir` (the agent's references and
 * tests it no longer needs). Its page stays: it's the effect. Answers what
 * went, with its size.
 */
export function remove(dir: string, entry: string, paths: readonly string[]): { path: string; size: number }[] {
  const all = new Set(filesOf(dir));
  const gone: { path: string; size: number }[] = [];
  for (const one of paths) {
    const path = posix.normalize(one.replace(/^\.\//u, ""));
    if (path === entry) throw new Error(`${entry} is the effect itself: it stays (archive_in_library puts a kept one away)`);
    if (!all.has(path)) throw new Error(`there's no ${one} in the effect's folder: nothing was taken out`);
  }
  const handed = given(dir);
  for (const one of paths) {
    const path = posix.normalize(one.replace(/^\.\//u, ""));
    const size = fs.statSync(join(dir, path)).size;
    fs.rmSync(join(dir, path));
    gone.push({ path, size });
    delete handed[path];
  }
  if (Object.keys(handed).length === 0) fs.rmSync(join(dir, GIVEN), { force: true });
  else writeAtomic(join(dir, GIVEN), JSON.stringify(handed, null, 1));
  const sources = sourcesOf(dir);
  if (gone.some((one) => sources[one.path] !== undefined)) {
    for (const one of gone) delete sources[one.path];
    if (Object.keys(sources).length === 0) fs.rmSync(join(dir, SOURCES), { force: true });
    else writeAtomic(join(dir, SOURCES), JSON.stringify(sources, null, 1));
  }
  return gone;
}
