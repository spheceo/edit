// Coded effects (Edit V2, a beta: a project with `hq`). A graphic is a web
// page the agent writes, kept as a folder of code among the project's media:
//
//     <home>/media/<project>/effects/<name>/scene.html   (and whatever it loads from beside it)
//
// The page draws any moment on request (`window.duration`, `window.ready`,
// `window.seek(t)`: effect_runtime.html, which the server puts into the page,
// says the rest). Playing it is asking it for the playhead's moment, so the
// viewer plays it the instant it's written, with no render (the page in a
// frame over the picture; apps/web's `EffectLayer`), and the agent looks at it
// as stills from the Chrome Edit drives (`look`).
//
// The code is the agent's, so the page is shut in wherever it runs: no origin
// of its own (no cookies, no storage, no way to the page around it), no
// network, and nothing loaded from outside its own folder (`policy`). Checked
// Nov 10 with the team's evidence board in headless Chrome on Linux: inside
// those walls, the playhead sent by message, it held 60 frames a second for
// its 44 s (two late).
//
//     GET /api/projects/{id}/effects                 the project's effects, each with its page's address and when it last changed
//     GET /api/effects/{key}/{id}/{name}/{file…}     a file of one, the page itself with Edit's runtime in it
//
// A page with no origin is a stranger to the server as well: every route
// refuses it (http/host.ts), so nothing of the app answers it. Its own files
// are the one thing it's let read, and by the address alone: `KEY`, made anew
// each time Edit starts and told only to Edit's own page with the list above,
// is part of every file's path, so no other site's page can name one.
//
// The render: once an effect's code has stopped changing for a few seconds,
// and while it's on the timeline, it's drawn frame by frame in Chromes Edit
// drives, side by side (each `seek` is pure, so any frame can be drawn by any
// of them), and the video made of the frames takes the still's place under the
// same media id (`Media::effect_key` says which version of the code it is). The
// engine then plays and exports it like footage, and the viewer stops playing
// the page live (a Mac's window draws the render on its own player, where a
// heavy page can't keep up: Nov 10, the evidence board's blur at 16 frames a
// second in WKWebView). Every export waits for the renders it needs
// (`waitForRenders`). Measured Nov 11 on mandalorian: a 1080p frame captured as
// JPEG in 84 ms, four Chromes 41 frames a second together; as PNG with
// optimizeForSpeed (and its alpha) 52 ms, so frames are PNG.
//
// See-through parts (Sphe, Nov 11: "do the transparency"): Chrome draws on
// nothing (no white behind the page), so what the page leaves unpainted is
// transparent. A render whose frames all fill the frame is plain H.264 as
// before; one with see-through parts is stacked (`Media::stacked_alpha`): the
// picture, its colour premultiplied, above its alpha as grey, in one H.264
// twice the height, which every decoder, the cloud and the engine's shared
// compositor carry as any video and which plays over what's beneath it. While
// its code is newer than its render, the engine draws a clear picture for it
// (`standIn`) and the page plays alone, so nothing shows twice.
//
// Each render is a job of trace.ts's (Dec 2: `edit timeline effect:<project>:<name>`, `edit timings --category
// render`), under whatever waits on it when that started it (an export's or a tool call's wait), else of its own: the
// render found made already (here, or brought from the cloud), its wait for the render slot (and whose renders it
// waited behind), each turn with the slot (its pages opened, WebKit or Chrome and how many, loaded, its frames drawn
// with each frame's seek, screenshot and write and each page's speed, its waits for a play and the encoder, the join),
// then its video put in (the play waited out, the upload, the save). Its outcome, frames and frames a second are its
// own, and the log has one line for it as it ends, unless it was quick and went well. The pass that makes a project
// ready for its renders is a job too (`effects made ready`: code brought down, keys, fonts, what's beneath), and so is
// each picture with an effect drawn live (`live frames`, effect_frames.ts).
//
// Not yet: sound.

import { randomBytes } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import { join, sep } from "node:path";
import type { App } from "./app.ts";
import * as devtools from "./chrome_devtools.ts";
import { whenWaited } from "./browser_slots.ts";
import * as webkit from "./webkit_page.ts";
import * as frameCapture from "./frame_capture.ts";
import { seekExpression } from "./effect_seek.ts";
import * as diag from "./diag.ts";
import * as gpuCard from "./gpu.ts";
import * as events from "./events.ts";
import * as memory from "./memory.ts";
import * as headroom from "./headroom.ts";
import * as cloudProjects from "./cloud_projects.ts";
import * as jobs from "./jobs.ts";
import * as opened from "./opened.ts";
import * as effectCloud from "./effect_cloud.ts";
import * as effectKept from "./effect_kept.ts";
import * as filePins from "./file_pins.ts";
import { diskFull, outOfSpace } from "./export_prep.ts";
import * as speeds from "./export_speeds.ts";
import * as effectMap from "./effect_map.ts";
import * as failures from "./failure.ts";
import runtimeText from "./effect_runtime.html" with { type: "text" };
import watchText from "./effect_watch.html" with { type: "text" };
import { writeAtomic } from "./files.ts";
import { ApiError, json, notFound } from "./http/errors.ts";
import { serveFile } from "./http/files.ts";
import { letStrangersRead } from "./http/host.ts";
import type { RouteContext, Router } from "./http/router.ts";
import { importPaths } from "./import.ts";
import { fingerprint } from "./hash.ts";
import { probe as probeFile } from "./media.ts";
import { Turns, type Turn, type TurnHooks } from "./render_turns.ts";
import type { Media, Project } from "./model.ts";
import { native } from "./native/index.ts";
import { fps as rateOf } from "./project.ts";
import * as relay from "./relay.ts";
import * as seams from "./seams.ts";
import { Semaphore } from "./semaphore.ts";
import * as storage from "./storage.ts";
import { WORK_FLOOR_BYTES } from "./storage.ts";
import * as playing from "./playing.ts";
import { NotHeldHere, type Store } from "./store.ts";
import * as tools from "./tools.ts";
import * as agentLibrary from "./agent_library.ts";
import * as fonts from "./fonts.ts";
import * as accounts from "./accounts.ts";
import * as trace from "./trace.ts";
import * as scheduler from "./scheduler.ts";
import { turnsRunning } from "./agent_slots.ts";

import font0 from "../../../crates/edit-render/fonts/Geist-Regular.ttf" with { type: "file" };
import font1 from "../../../crates/edit-render/fonts/Geist-Medium.ttf" with { type: "file" };
import font2 from "../../../crates/edit-render/fonts/Geist-SemiBold.ttf" with { type: "file" };
import font3 from "../../../crates/edit-render/fonts/Geist-Bold.ttf" with { type: "file" };
import font4 from "../../../crates/edit-render/fonts/Geist-Black.ttf" with { type: "file" };
import font5 from "../../../crates/edit-render/fonts/GeistMono-Medium.ttf" with { type: "file" };
import font6 from "../../../crates/edit-render/fonts/GeistMono-SemiBold.ttf" with { type: "file" };
import font7 from "../../../crates/edit-render/fonts/Montserrat-SemiBold.ttf" with { type: "file" };
import font8 from "../../../crates/edit-render/fonts/ReenieBeanie.ttf" with { type: "file" };
import font9 from "../../../crates/edit-render/fonts/VT323-Regular.ttf" with { type: "file" };
import font10 from "../../../crates/edit-render/fonts/Tinos-Regular.ttf" with { type: "file" };
import font11 from "../../../crates/edit-render/fonts/Tinos-Bold.ttf" with { type: "file" };
import font12 from "../../../crates/edit-render/fonts/Arimo-Regular.ttf" with { type: "file" };
import font13 from "../../../crates/edit-render/fonts/Arimo-Bold.ttf" with { type: "file" };
import font14 from "../../../crates/edit-render/fonts/AkwePro-Bold.otf" with { type: "file" };

/**
 * Edit's own faces (the renderer's, crates/edit-render/fonts; all SIL OFL 1.1
 * but Akwe Pro, whose licence is to be bought: TODO.md), there for every effect
 * page as if they were in its folder (`edit-fonts/…`, declared by the runtime),
 * so an effect draws the same text on every computer that renders it: the
 * agent's first board asked for Marker Felt, which a Mac has and Linux hasn't.
 * Akwe Pro is commentary's face (its text and graphics are set in it; Sphe,
 * Nov 22: a font that's used stays), here so a channel's agent can draw V1's
 * commentary graphics as they were. Noto Sans JP (a fallback of 9 MB) stays
 * the renderer's.
 */
export const FONTS: readonly { family: string; weight: number; file: string; path: string; later?: true }[] = [
  { family: "Geist", weight: 400, file: "Geist-Regular.ttf", path: font0 },
  { family: "Geist", weight: 500, file: "Geist-Medium.ttf", path: font1 },
  { family: "Geist", weight: 600, file: "Geist-SemiBold.ttf", path: font2 },
  { family: "Geist", weight: 700, file: "Geist-Bold.ttf", path: font3 },
  { family: "Geist", weight: 900, file: "Geist-Black.ttf", path: font4 },
  { family: "Geist Mono", weight: 500, file: "GeistMono-Medium.ttf", path: font5 },
  { family: "Geist Mono", weight: 600, file: "GeistMono-SemiBold.ttf", path: font6 },
  { family: "Montserrat", weight: 600, file: "Montserrat-SemiBold.ttf", path: font7 },
  { family: "Reenie Beanie", weight: 400, file: "ReenieBeanie.ttf", path: font8 },
  { family: "VT323", weight: 400, file: "VT323-Regular.ttf", path: font9 },
  { family: "Tinos", weight: 400, file: "Tinos-Regular.ttf", path: font10 },
  { family: "Tinos", weight: 700, file: "Tinos-Bold.ttf", path: font11 },
  { family: "Arimo", weight: 400, file: "Arimo-Regular.ttf", path: font12 },
  { family: "Arimo", weight: 700, file: "Arimo-Bold.ttf", path: font13 },
  { family: "Akwe Pro", weight: 700, file: "AkwePro-Bold.otf", path: font14, later: true },
];

/** The faces, declared for the page: loaded only when the page uses one. */
const faces = (fonts: typeof FONTS) => fonts.map((font) => `@font-face { font-family: "${font.family}"; font-weight: ${font.weight}; src: url(edit-fonts/${font.file}); }`).join("\n");
const FACES = faces(FONTS);
/** The faces a render's key has: all but those added `later` (see `RENDERER`). */
const KEYED = faces(FONTS.filter((font) => font.later !== true));

/** Edit's side of every effect page (effect_runtime.html), put in ahead of the page's own code. */
const RUNTIME = runtimeText as unknown as string;
/** What Edit watches while a page gets ready (effect_watch.html): no part of a render's key, as it changes no picture. */
const WATCH = watchText as unknown as string;
/**
 * What of Edit's own is in every render's key (`codeKey`): its runtime and its
 * faces. A change to either draws every effect of every project again, on
 * every computer that opens one; effects.test.ts pins it so that's never by
 * accident. What changes no picture goes in effect_watch.html instead. A face
 * added `later` is no part of it: no page drawn before could have used it, so
 * adding it changes no picture already made (Akwe Pro, Nov 22).
 */
export const RENDERER = fingerprint([RUNTIME, KEYED]);
/** What the runtime says of a CSS animation running, which it checks at a page's first seek alone (a kept page says it again: `look`). */
export const ANIMATION = /problem\("(A CSS animation[^"]*)"\)/.exec(RUNTIME)?.[1] ?? "";

/** The page an effect's folder must have. */
export const ENTRY = "scene.html";

const KEY = randomBytes(16).toString("hex");
/** Where every effect's files are served: unguessable, and the one path a page with no origin may read. */
const BASE = `/api/effects/${KEY}/`;
letStrangersRead(BASE);

/** An effect's folder as an address on this server (ending "/"). */
function addressOf(project: string, name: string): string {
  return `${BASE}${encodeURIComponent(project)}/${name}/`;
}

const NAME = /^[a-z0-9][a-z0-9-]{0,39}$/;

/** Where a project's effects are kept: a folder each, by name. */
export function root(store: Store, project: string): string {
  return join(store.uploadsDir(project), "effects");
}

/** One effect's folder; a name that isn't lower-case letters, digits and hyphens is refused. */
export function folder(store: Store, project: string, name: string): string {
  if (!NAME.test(name)) throw new Error(`an effect's name is lower-case letters, digits and hyphens (its folder's name): "${name}" isn't`);
  return join(root(store, project), name);
}

export interface Effect {
  name: string;
  /** When its newest file last changed (ms): a new number is a new page to load. */
  changed: number;
  /** Its page's address on this server, for the viewer's frame. */
  page: string;
  /** The version of its code (`codeKey`): a media whose `effect_key` is this one plays its render, not the page. */
  key: string;
  /** Its files' key as renders had it before Nov 16 (`oldKey`): a render saved with that is of this code too. */
  old: string;
}

/** Every file in a folder, however deep: its path inside the folder, size and when it changed. */
function filesIn(dir: string, under = ""): [string, number, number][] {
  const found: [string, number, number][] = [];
  for (const entry of fs.readdirSync(join(dir, under), { withFileTypes: true })) {
    const inside = under === "" ? entry.name : `${under}/${entry.name}`;
    if (entry.isDirectory()) found.push(...filesIn(dir, inside));
    else if (entry.isFile()) {
      const stat = fs.statSync(join(dir, inside));
      found.push([inside, stat.size, Math.floor(stat.mtimeMs)]);
    }
  }
  return found.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
}

/**
 * Whether a file of an effect's folder is its code: not what Edit makes again
 * from the timeline (effect_inputs.ts's `beneath.mp4`, whose `.beneath.json`
 * says what it was made from and is code) nor a write that hasn't finished.
 * The same files V2's cloud keeps of a version (agent_library.ts `walk`), so a
 * version's key can be told from its list of files.
 */
function isCode(path: string): boolean {
  return path !== "beneath.mp4" && !path.endsWith(".partial.mp4");
}

/** Each file's sha256, kept while its size, time and inode stay the same: a folder's key is read on every save. */
const contents = new Map<string, { size: number; mtimeMs: number; ino: number; sha256: string }>();

/** A file's sha256 (`stat` its own), read again only when it changed. */
function contentOf(path: string, stat: fs.Stats): string {
  const known = contents.get(path);
  if (known !== undefined && known.size === stat.size && known.mtimeMs === stat.mtimeMs && known.ino === stat.ino) return known.sha256;
  const sha256 = new Bun.CryptoHasher("sha256").update(fs.readFileSync(path)).digest("hex");
  if (contents.size > 20_000) contents.clear();
  contents.set(path, { size: stat.size, mtimeMs: stat.mtimeMs, ino: stat.ino, sha256 });
  return sha256;
}

/** Startup compares many effects with their cloud copies. Stream cold files
 * so reading and hashing a project's assets leaves the event loop available. */
async function cloudCode(dir: string, files: ReturnType<typeof filesIn>): Promise<{ path: string; sha256: string }[]> {
  const code = [];
  for (const [path] of files) {
    if (!isCode(path)) continue;
    const full = join(dir, path);
    const stat = await fs.promises.stat(full);
    const known = contents.get(full);
    if (known && known.size === stat.size && known.mtimeMs === stat.mtimeMs && known.ino === stat.ino) {
      code.push({ path, sha256: known.sha256 });
      continue;
    }
    const hash = new Bun.CryptoHasher("sha256");
    for await (const part of fs.createReadStream(full)) hash.update(part);
    const sha256 = hash.digest("hex");
    if (contents.size > 20_000) contents.clear();
    contents.set(full, { size: stat.size, mtimeMs: stat.mtimeMs, ino: stat.ino, sha256 });
    code.push({ path, sha256 });
  }
  return code;
}

/** An effect's code as V2's cloud lists a version's files: each by its path in the folder and its content. */
function codeIn(dir: string): { path: string; sha256: string }[] {
  const code: { path: string; sha256: string }[] = [];
  for (const [path] of filesIn(dir)) {
    if (!isCode(path)) continue;
    const full = join(dir, path);
    code.push({ path, sha256: contentOf(full, fs.statSync(full)) });
  }
  return code;
}

/** `codeKey`'s answers, by what's asked of it beside the runtime. */
const codeKeys = new Map<string, string>();

/**
 * The version of an effect's code: its files (each by name and content, so
 * the same code fetched onto another computer, with times of its own, is the
 * same version and plays the render made of it), Edit's runtime and the frame
 * it's drawn at. A change makes a new one, and so does a new build whose
 * runtime draws differently. The fonts it names beyond Edit's own count only
 * when there are some.
 */
function codeKey(code: { path: string; sha256: string }[], frame: { width: number; height: number; fps: number }, used = ""): string {
  const rest = ["content", ...(used === "" ? [] : [used]), `${frame.width}x${frame.height}@${frame.fps}`, ...code.map((file) => `${file.path} ${file.sha256}`)];
  // Kept for the process, by everything but the runtime and faces (the same for its life): each listing asked it of
  // every effect, hashing the whole runtime each time on the server's thread (TODO.md, Dec 4 nggty).
  const asked = rest.join("\0");
  const known = codeKeys.get(asked);
  if (known !== undefined) return known;
  const key = fingerprint([RUNTIME, KEYED, ...rest]);
  if (codeKeys.size >= 4096) codeKeys.clear();
  codeKeys.set(asked, key);
  return key;
}

/**
 * The key renders had until Nov 16: the files by name, size and when they
 * last changed. A render saved with it is of the code here when it's this
 * key of the files here (`needed`), and is taken as the new key's, never
 * drawn again for the change of key alone.
 */
function oldKey(files: [string, number, number][], frame: { width: number; height: number; fps: number }, used = ""): string {
  const rest = [...(used === "" ? [] : [used]), `${frame.width}x${frame.height}@${frame.fps}`, ...files.map(([path, size, changed]) => `${path} ${size} ${changed}`)];
  // Kept as `codeKey`'s are (Dec 5, #78): every listing still hashed the whole runtime for each effect's old key,
  // "round ← siphash ← fingerprint" in the holds of two agent turns.
  const asked = `old\0${rest.join("\0")}`;
  const known = codeKeys.get(asked);
  if (known !== undefined) return known;
  const key = fingerprint([RUNTIME, KEYED, ...rest]);
  if (codeKeys.size >= 4096) codeKeys.clear();
  codeKeys.set(asked, key);
  return key;
}

/** An effect's folder's version (`codeKey`) now. */
function keyOf(store: Store, project: string, dir: string, frame: { width: number; height: number; fps: number }): string {
  return codeKey(codeIn(dir), frame, fontsUsed(store, project, dir));
}

/**
 * Effect `name`'s version as it is here, for the key of what's beneath the graphics above it (effect_inputs.ts): `whole`
 * false leaves out its own mark of what's beneath it. Null when its code isn't on this computer.
 */
export function codeNow(store: Store, project: string, name: string, whole = true): string | null {
  const live = store.get(project);
  if (live === null) return null;
  try {
    const dir = folder(store, project, name);
    if (!fs.existsSync(join(dir, ENTRY))) return null;
    const code = codeIn(dir).filter((file) => whole || file.path !== BENEATH_MARK);
    return codeKey(code, frameOf(live.project), fontsUsed(store, project, dir));
  } catch {
    return null;
  }
}

/** The files of an effect's folder that can name a font: its page, scripts, styles and drawings. */
const NAMES_FONTS = /\.(html?|m?js|css|svg)$/iu;
/** A file bigger than this is data (a tracked path, sound levels), never read for the fonts it names. */
const NAMES_MOST_BYTES = 2 * 2 ** 20;
/** Each code file's text in lower case, kept while its size, time and inode stay the same: a folder's key is read on every save. */
const texts = new Map<string, { size: number; mtimeMs: number; ino: number; lower: string }>();

/** A code file's text in lower case (`stat` its own), read again only when it changed. */
function lowerTextOf(path: string, stat: fs.Stats): string {
  const known = texts.get(path);
  if (known !== undefined && known.size === stat.size && known.mtimeMs === stat.mtimeMs && known.ino === stat.ino) return known.lower;
  const lower = fs.readFileSync(path, "utf8").toLowerCase();
  if (texts.size > 5_000) texts.clear();
  texts.set(path, { size: stat.size, mtimeMs: stat.mtimeMs, ino: stat.ino, lower });
  return lower;
}

/**
 * The fonts beyond Edit's own an effect's code names (fonts.ts), for its key: one changed or added re-renders only what
 * uses it. Named anywhere in its code (its page, a script or style beside it), in any case. Dec 5, #87: title-card
 * asked for Special Elite from code outside scene.html, which was all this read, so fetch_font changed nothing in its
 * key: it kept playing its render drawn with a fallback serif, and `edit render` called that current. What scene.html
 * names alone gives the same key as before, so nothing else renders again.
 */
function fontsUsed(store: Store, project: string, dir: string): string {
  const all = fonts.fontsFor(store, project);
  if (all.length === 0) return "";
  const named = new Set<string>();
  try {
    for (const [path] of filesIn(dir)) {
      if (!isCode(path) || !NAMES_FONTS.test(path)) continue;
      const full = join(dir, path);
      const stat = fs.statSync(full);
      if (stat.size > NAMES_MOST_BYTES) continue;
      const lower = lowerTextOf(full, stat);
      for (const font of all) if (lower.includes(font.family.toLowerCase())) named.add(font.family);
    }
  } catch {
    // A folder being written: read again on its next key.
  }
  return fonts.keyOf(all.filter((font) => named.has(font.family)));
}

/** Each code file's fonts asked for and declared (fonts.ts `namedIn`), kept while its size, time and inode stay the same. */
const namings = new Map<string, { size: number; mtimeMs: number; ino: number; named: string[]; declared: string[] }>();

/** What effect folder `dir`'s code asks for by font family, and what it declares itself, over all its files. */
function namedFonts(dir: string): { named: string[]; declared: string[] } {
  const named: string[] = [];
  const declared: string[] = [];
  try {
    for (const [path] of filesIn(dir)) {
      if (!isCode(path) || !NAMES_FONTS.test(path)) continue;
      const full = join(dir, path);
      const stat = fs.statSync(full);
      if (stat.size > NAMES_MOST_BYTES) continue;
      let known = namings.get(full);
      if (known === undefined || known.size !== stat.size || known.mtimeMs !== stat.mtimeMs || known.ino !== stat.ino) {
        known = { size: stat.size, mtimeMs: stat.mtimeMs, ino: stat.ino, ...fonts.namedIn(fs.readFileSync(full, "utf8")) };
        if (namings.size > 5_000) namings.clear();
        namings.set(full, known);
      }
      for (const family of known.named) if (!named.some((one) => one.toLowerCase() === family.toLowerCase())) named.push(family);
      declared.push(...known.declared);
    }
  } catch {
    // A folder being written: read again next time.
  }
  return { named, declared };
}

/** Edit's own families (`FONTS`). */
const OWN_FAMILIES = [...new Set(FONTS.map((font) => font.family))];

/**
 * The font families effect `name`'s code asks for that it hasn't (#107): neither Edit's own, the project's, the
 * library's, nor declared in its code. Drawn in a stand-in, so said in its look, its render's answer and the audit.
 */
export function fontsMissing(store: Store, project: string, name: string): string[] {
  try {
    const { named, declared } = namedFonts(folder(store, project, name));
    return named.length === 0 ? [] : fonts.missingOf(named, declared, OWN_FAMILIES, fonts.fontsFor(store, project));
  } catch {
    return [];
  }
}

/** What's said of fonts an effect asks for and hasn't: "" when it has them all. */
export function fontsMissingLine(missing: readonly string[]): string {
  if (missing.length === 0) return "";
  const listed = missing.map((family) => `"${family}"`).join(", ");
  return `It names ${missing.length === 1 ? "a font" : "fonts"} it hasn't, ${listed}: ${missing.length === 1 ? "it's" : "they're"} drawn in a stand-in. Google Fonts has no family by ${missing.length === 1 ? "that name" : "those names"} (Edit fetches one it has by itself): fetch_font the closest there by its exact name, or use one of Edit's faces.`;
}

/** Fetches of fonts effects name, by project and family: one at a time each. */
const fetchingNamed = new Map<string, Promise<unknown>>();

/**
 * The fonts effects `names` ask for and haven't, fetched from Google Fonts into the project's fonts (#107), so they're
 * drawn as asked, never in a stand-in: a family Google hasn't is left to be said (`fontsMissing`). Their keys change
 * as each comes (`fontsUsed`), so what was drawn in a stand-in is drawn again.
 */
export async function fetchNamedFonts(store: Store, project: string, names: readonly string[]): Promise<void> {
  const wanted = new Set<string>();
  for (const name of names) for (const family of fontsMissing(store, project, name)) wanted.add(family);
  for (const family of wanted) {
    const key = `${project}/${family.toLowerCase()}`;
    let fetching = fetchingNamed.get(key);
    if (fetching === undefined) {
      fetching = fonts.fetchNamed(store, project, family).then(
        (font) => {
          if (font !== null) diag.info("effects", `${project}: fetched the ${font.family} font an effect names from Google Fonts`);
        },
        () => {},
      ).finally(() => fetchingNamed.delete(key));
      fetchingNamed.set(key, fetching);
    }
    await fetching;
  }
}

/** The project's effects: every folder with a page in it, by name. */
export function list(store: Store, project: string): Effect[] {
  const live = store.get(project);
  const frame = live === null ? { width: 0, height: 0, fps: 0 } : frameOf(live.project);
  let names: string[];
  try {
    names = fs.readdirSync(root(store, project));
  } catch {
    return [];
  }
  const found: Effect[] = [];
  for (const name of names.sort()) {
    if (!NAME.test(name)) continue;
    const dir = join(root(store, project), name);
    try {
      if (!fs.statSync(join(dir, ENTRY)).isFile()) continue;
      const files = filesIn(dir);
      const used = fontsUsed(store, project, dir);
      found.push({ name, changed: Math.max(0, ...files.map((one) => one[2])), page: `${addressOf(project, name)}${ENTRY}`, key: codeKey(codeIn(dir), frame, used), old: oldKey(files, frame, used) });
    } catch {
      // A folder with no page yet: the agent is still writing it.
    }
  }
  return found;
}

// ---------------------------------------------------------------------------
// The agent's hands

/** Claude Code's own tools the agent of a project with effects has: files, and nothing that runs a command or reaches the network. */
export const FILE_TOOLS: readonly string[] = ["Read", "Write", "Edit", "Glob", "Grep"];

/** Those tools allowed in `dir` and nowhere else (Claude Code's permission rules: `//` opens a path from the disk's root; a search is held to what may be read). */
export function fileRules(dir: string): string[] {
  return [`Read(/${dir}/**)`, `Edit(/${dir}/**)`, `Write(/${dir}/**)`];
}

/** Where a project's agent writes its effects: the folder, made and watched from here on, by the name the disk itself gives it (the rules above are held to that one). */
export function workshop(store: Store, project: string): string {
  const dir = root(store, project);
  fs.mkdirSync(dir, { recursive: true });
  watch(store, project);
  return fs.realpathSync(dir);
}

// ---------------------------------------------------------------------------
// Telling the viewer

const watched = new Map<string, fs.FSWatcher>();
/** Told when a project's effects change on disk (the renders, once `start` has run). */
let changed: ((project: string) => void) | null = null;

/**
 * Watches a project's effects from here on, so a file the agent writes is on
 * screen at once: every change tells the open editors (`{type: "effects"}`),
 * which load the page again. Started by whoever needs it (a turn in an HQ
 * project, an editor asking for the list) and kept while Edit runs.
 */
export function watch(store: Store, project: string): void {
  if (watched.has(project)) return;
  const dir = root(store, project);
  try {
    fs.mkdirSync(dir, { recursive: true });
    let soon: ReturnType<typeof setTimeout> | null = null;
    const watcher = fs.watch(dir, { recursive: true }, (_event, file) => {
      // A fetch's folder beside an effect's (agent_library.ts `getFiles`) is no change to it: only its swap into place
      // is. Heard, a fetch that failed started a render pass, which fetched again (Dec 5, a dev edit whose library files
      // were gone: 16,000 failed downloads in a few minutes).
      if (typeof file === "string" && /\.(incoming|outgoing)-/.test(file.split(/[\\/]/)[0] ?? "")) return;
      // A save is several events (the write, the rename into place): one message for them all.
      if (soon !== null) return;
      soon = setTimeout(() => {
        soon = null;
        store.emit({ type: "effects", id: project, effects: list(store, project) });
        changed?.(project);
      }, 40);
    });
    watcher.on("error", (error) => {
      diag.warn("effects", `${project}: watching its effects stopped: ${diag.messageOf(error)}`);
      watcher.close();
      watched.delete(project);
    });
    watched.set(project, watcher);
  } catch (error) {
    diag.warn("effects", `${project}: its effects can't be watched: ${diag.messageOf(error)}`);
  }
}

// ---------------------------------------------------------------------------
// Serving the page, shut in

/**
 * What the page may do, sent with every file of an effect. `sandbox` with only
 * scripts allowed gives it no origin; the rest lets it load from its own
 * folder (`own`), from data it made itself, and from nowhere else, and ask the
 * network for nothing. The server's own guard is the second wall: a page with
 * no origin is a stranger to every route but its effect's files (http/host.ts).
 */
function policy(own: string): string {
  return [
    "sandbox allow-scripts",
    "default-src 'none'",
    `script-src 'unsafe-inline' 'unsafe-eval' ${own}`,
    `style-src 'unsafe-inline' ${own}`,
    `img-src ${own} data: blob:`,
    `font-src ${own} data:`,
    `media-src ${own} data: blob:`,
    // Its own folder only: a map's tiles and library come through Edit under it (effect_map.ts), its workers start from blobs.
    `connect-src ${own}`,
    `worker-src ${own} blob:`,
    "frame-src 'none'",
    "form-action 'none'",
    "base-uri 'none'",
    // Framed by Edit's own viewer and by no other site's page.
    "frame-ancestors 'self'",
  ].join("; ");
}

/**
 * The effect's own folder as the page's browser names it: the host it asked
 * (already checked against the hosts Edit answers to) and the folder's path,
 * by either scheme (behind Tailscale's HTTPS the page came by https, which
 * this server never sees). The scheme has to be there: a page with no origin
 * has no scheme of its own for a source to borrow, and WebKit then matches a
 * source without one to nothing (Nov 11, Edit.app's window on kenobi: the
 * evidence board's photos and fonts refused, its `ready` failed, the page
 * black; Chrome let it through, so the Linux checks passed).
 */
function ownSource(request: Request, project: string, name: string): string {
  const host = request.headers.get("host") ?? "";
  // A policy can't name an IPv6 address: the whole of Edit's own address then, which works in Chrome only (WebKit has no origin to match 'self' against).
  if (!/^[A-Za-z0-9.-]+(:\d+)?$/.test(host)) return "'self'";
  const path = `${host}${addressOf(project, name)}`;
  // On a loopback name, its siblings too (t0…t7.localhost on the same port): a map's hundreds of tiles come six at a
  // time a host over HTTP/1.1, so the map helper spreads them (V1's map page does the same, http/host.ts loopbackSibling).
  const port = /:(\d+)$/.exec(host)?.[1];
  const loopback = /^(127\.0\.0\.1|localhost|[a-z0-9-]+\.localhost)(:\d+)?$/i.test(host) && port !== undefined;
  const siblings = loopback ? ` http://*.localhost:${port}${addressOf(project, name)}` : "";
  return `http://${path} https://${path}${siblings}`;
}

/** Files an effect's page asked for that its folder hasn't, by `project/name`: what a page stuck getting ready waits on. */
const misses = new Map<string, { path: string; at: number }[]>();

function missed(project: string, name: string, path: string): void {
  const key = `${project}/${name}`;
  const list = (misses.get(key) ?? []).filter((one) => one.path !== path && one.at > Date.now() - 10 * 60_000);
  list.push({ path, at: Date.now() });
  misses.set(key, list.slice(-12));
}

/**
 * What an effect's page asked of the network through Edit (its map's tiles,
 * its place, the map's library), by `project/name`: the requests not answered
 * yet, and the last that failed (Edit's relay unreachable or timing out, a
 * 5xx). A page that gets nowhere while these hang or fail is waiting on the
 * network, not stuck in its code (Nov 17, Sphe's M4 on nightly-78: the relay
 * unreachable from 03:03 to 03:04, the tiles answered 502 after 17–61 s, and
 * date-tulsa's render was failed as "waiting on something that never comes",
 * the code's to fix, and never tried again).
 */
const reaching = new Map<string, { pending: Set<{ path: string; at: number }>; failure: { at: number; said: string } | null; askedAt: number }>();

function reachOf(project: string, name: string) {
  const key = `${project}/${name}`;
  let found = reaching.get(key);
  if (found === undefined) {
    found = { pending: new Set(), failure: null, askedAt: 0 };
    reaching.set(key, found);
  }
  return found;
}

/** One of the map's files (effect_map.ts), its asking and answer noted in `reaching`. */
async function reachOut(app: App, request: Request, project: string, name: string, parts: string[]): Promise<Response | null> {
  const reach = reachOf(project, name);
  const asking = { path: parts.join("/"), at: Date.now() };
  reach.pending.add(asking);
  reach.askedAt = asking.at;
  let answer: Response | null;
  try {
    answer = await effectMap.serve(app, request, parts);
  } catch (error) {
    reach.failure = { at: Date.now(), said: diag.messageOf(error) };
    throw error;
  } finally {
    reach.pending.delete(asking);
  }
  if (answer !== null && answer.status >= 500) {
    let said = `${asking.path.startsWith("v1/3dtiles/") ? "a map tile" : asking.path} answered ${answer.status}`;
    try {
      const error = (JSON.parse(await answer.clone().text()) as { error?: unknown }).error;
      if (typeof error === "string") said = error;
    } catch {
      // Not the relay's JSON: its status says it.
    }
    reach.failure = { at: Date.now(), said };
  }
  return answer;
}

/** What `project/name`'s page asked through Edit's relay that failed since `since` (a 5xx, or no answer), or null. */
function failedThrough(project: string, name: string, since: number): string | null {
  const failure = reaching.get(`${project}/${name}`)?.failure;
  return failure !== null && failure !== undefined && failure.at >= since ? failure.said.replace(/[.\s]+$/u, "") : null;
}

/**
 * What was wrong with the network for `project/name`'s page since `since`, in
 * a line, or null when nothing was: its requests through Edit unanswered for a
 * while, one failing, or the relay unreachable while it asked.
 */
export function networkTrouble(project: string, name: string, since: number, now = Date.now()): string | null {
  const reach = reaching.get(`${project}/${name}`);
  const hanging = [...(reach?.pending ?? [])].filter((one) => now - one.at >= Math.min(5_000, waits.quietMs / 2));
  if (hanging.length > 0) {
    const longest = Math.round((now - Math.min(...hanging.map((one) => one.at))) / 1000);
    const tiles = hanging.every((one) => one.path.startsWith("edit-map/v1/3dtiles/"));
    return `${hanging.length} of its ${tiles ? "map's tiles" : "requests through Edit"} unanswered after ${longest} s (Edit's relay wasn't answering)`;
  }
  if (reach?.failure !== null && reach?.failure !== undefined && reach.failure.at >= since) return `its requests through Edit's relay failing (${reach.failure.said.replace(/[.\s]+$/u, "")})`;
  // The relay unreachable meanwhile counts only for a page that asked something of the network then.
  if (reach !== undefined && reach.askedAt >= since && relay.reach.failedAt >= since) return `Edit's relay unreachable (${relay.reach.failed.replace(/[.\s]+$/u, "")})`;
  return null;
}

/** The page with Edit's runtime and faces ahead of its own code. */
function withRuntime(page: string, more = ""): string {
  const ahead = `<style>\n${FACES}${more === "" ? "" : `\n${more}`}\n</style>\n${RUNTIME}\n${WATCH}`;
  const doctype = /^\s*<!doctype[^>]*>/i.exec(page);
  return doctype === null ? `${ahead}${page}` : `${doctype[0]}\n${ahead}${page.slice(doctype[0].length)}`;
}

async function file(context: RouteContext<App>): Promise<Response> {
  const { app, params, request } = context;
  const project = params.id!;
  if (params.key !== KEY) throw notFound("no such effect");
  if (app.store.get(project) === null) throw notFound("no such project");
  const why = app.store.unavailable(project);
  if (why !== null) throw new ApiError(403, why);
  let dir: string;
  try {
    dir = folder(app.store, project, params.name!);
  } catch {
    throw notFound("no such effect");
  }
  const parts = PARTS.map((part) => params[part]).filter((part): part is string => part !== undefined);
  if (parts.some((part) => part === "" || part === "." || part === ".." || /[/\\\0]/.test(part))) throw notFound("no such file");
  const headers = { "content-security-policy": policy(ownSource(request, project, params.name!)), "cache-control": "no-store" };
  // The map (effect_map.ts), as if it were in the folder (a file of the effect's own by that name is never shadowed).
  const map = parts[0] === "edit-map" && !fs.existsSync(join(dir, ...parts)) ? await reachOut(app, request, project, params.name!, parts) : null;
  if (map !== null) {
    for (const [name, value] of Object.entries(headers)) if (name !== "cache-control" || !map.headers.has(name)) map.headers.set(name, value);
    map.headers.set("access-control-allow-origin", "null");
    return map;
  }
  if (parts.length > 3 && parts[0] !== "edit-map") {
    missed(project, params.name!, parts.join("/"));
    throw notFound("no such file");
  }
  // A still Edit's Chrome just drew, handed back to the page that drew it (`look`), once.
  if (parts.length === 2 && parts[0] === HANDED && !fs.existsSync(join(dir, ...parts))) {
    const key = `${project}/${params.name}/${parts[1]}`;
    const bytes = handed.get(key);
    if (bytes === undefined) throw notFound("no such file");
    handed.delete(key);
    return new Response(bytes, { headers: { ...headers, "content-type": "image/png", "access-control-allow-origin": "null" } });
  }
  // One of Edit's faces, as if it were in the folder (a file of the effect's own by that name is never shadowed: its folder wins).
  const face = parts.length === 2 && parts[0] === "edit-fonts" && !fs.existsSync(join(dir, ...parts)) ? FONTS.find((font) => font.file === parts[1]) : undefined;
  if (face !== undefined) {
    const response = new Response(Bun.file(face.path), { headers: { ...headers, "content-type": "font/ttf", "access-control-allow-origin": "null" } });
    response.headers.set("cache-control", "max-age=86400");
    return response;
  }
  // A font of the project's or V2's cloud's (fonts.ts), as if it were in the folder too.
  const more = parts.length === 3 && parts[0] === "edit-fonts" && !fs.existsSync(join(dir, ...parts)) ? fonts.fileOf(app.store, project, parts[1]!, parts[2]!) : null;
  if (more !== null) {
    const response = new Response(Bun.file(more), { headers: { ...headers, "content-type": more.endsWith(".woff2") ? "font/woff2" : more.endsWith(".woff") ? "font/woff" : more.endsWith(".otf") ? "font/otf" : "font/ttf", "access-control-allow-origin": "null" } });
    response.headers.set("cache-control", "max-age=86400");
    return response;
  }
  // The file itself, wherever a link in the folder points: nothing outside the folder is served.
  let path: string;
  try {
    path = fs.realpathSync(join(dir, ...parts));
    if (!path.startsWith(fs.realpathSync(dir) + sep)) throw new Error("outside");
  } catch {
    missed(project, params.name!, parts.join("/"));
    throw notFound("no such file");
  }
  if (path.endsWith(".html")) {
    let page: string;
    try {
      page = fs.readFileSync(path, "utf8");
    } catch {
      throw notFound("no such file");
    }
    // Fonts beyond Edit's own: the project's (fetch_font) and V2's cloud's (read once before the first page, so it's
    // drawn in them), read again when it's been a while.
    await cloudFontsRead(app);
    void fonts.refreshCloud(app.store);
    return new Response(withRuntime(page, fonts.facesOf(fonts.fontsFor(app.store, project))), { headers: { ...headers, "content-type": "text/html; charset=utf-8" } });
  }
  const response = serveFile(request, path);
  for (const [name, value] of Object.entries(headers)) response.headers.set(name, value);
  // A page with no origin asks for its files as a stranger would, and a browser lets it read one (a font, a module,
  // a picture's or a video's pixels on a canvas) only when the server says a page of no origin may. Said for every
  // file of its folder: it's the agent's to do anything with (Sphe, Nov 11: "FULL control"), and no other page can
  // name one (the key in the address).
  response.headers.set("access-control-allow-origin", "null");
  return response;
}

/** A file's path parts as route params: three for an effect's own files, up to eight under the map's `edit-map/`. */
const PARTS = ["a", "b", "c", "d", "e", "f", "g", "h"] as const;

export function routes(router: Router<App>): void {
  router
    .get("/api/projects/{id}/effects", ({ app, params }: RouteContext<App>) => {
      const project = params.id!;
      if (app.store.get(project) === null) throw notFound("no such project");
      const why = app.store.unavailable(project);
      if (why !== null) throw new ApiError(403, why);
      watch(app.store, project);
      // An editor opening a project made on another computer: its effects' code comes down (the list follows by the watch).
      void bringDown(app, project);
      return json({ effects: list(app.store, project) });
    })
    .post("/api/projects/{id}/effects/cancel", async ({ app, params, request }: RouteContext<App>) => {
      const project = params.id!;
      if (app.store.get(project) === null) throw notFound("no such project");
      const why = app.store.unavailable(project);
      if (why !== null) throw new ApiError(403, why);
      let name: string | undefined;
      try {
        const body = (await request.json()) as { name?: unknown } | null;
        if (typeof body?.name === "string" && body.name !== "") name = body.name;
      } catch {
        // Empty or non-JSON body cancels all renders for this project.
      }
      return json({ cancelled: cancelRender(project, name) });
    })
    .post("/api/projects/{id}/effects/render", async ({ app, params, request }: RouteContext<App>) => {
      const project = params.id!;
      if (app.store.get(project) === null) throw notFound("no such project");
      const why = app.store.unavailable(project);
      if (why !== null) throw new ApiError(403, why);
      let name: string | undefined;
      let force = false;
      try {
        const body = (await request.json()) as { name?: unknown; force?: unknown } | null;
        if (typeof body?.name === "string" && body.name !== "") name = body.name;
        force = body?.force === true;
      } catch {
        // Empty or non-JSON body starts all unrendered effects for this project.
      }
      return json(await startRenders(app, project, name, { retryFailed: true, force }));
    })
    .get("/api/effects/{key}/{id}/{name}/{a}", file)
    .get("/api/effects/{key}/{id}/{name}/{a}/{b}", file)
    .get("/api/effects/{key}/{id}/{name}/{a}/{b}/{c}", file);
  // Deeper paths are the map's alone (its library's folders and the tiles': effect_map.ts).
  for (let depth = 4; depth <= PARTS.length; depth++) router.get(`/api/effects/{key}/{id}/{name}/${PARTS.slice(0, depth).map((part) => `{${part}}`).join("/")}`, file);
}

// ---------------------------------------------------------------------------
// Looking at one: stills from the Chrome Edit drives

const PROFILE = "edit-effect-";

/**
 * Chromes kept for looks, side by side: each holds one effect's page, loaded
 * and ready, while that effect's code stays the same (`Warm`), so a look again
 * is its seeks alone. A map's page took 7–11 s to be ready (CesiumJS, its
 * places found, the first tiles) and its first seek 4–6 s more, every look
 * (Nov 15, mandalorian); looks at two effects no longer wait on each other
 * (the agent asks for several at once; four stretches of one map finished at
 * 34, 66, 104 and 143 s, Nov 13). By the computer's memory, as the render's.
 */
const LOOK_PAGES = os.totalmem() >= 16 * 2 ** 30 ? 3 : 2;
/** Maps among them at most: each holds a 3D city on the graphics card, beside the render's and the viewer's. */
const LOOK_MAPS = LOOK_PAGES > 2 ? 2 : 1;
/** A kept Chrome unused this long is closed. */
const LOOK_IDLE_MS = 5 * 60_000;

/** An effect's page loaded in a kept Chrome, ready, and what it said while it loaded. */
interface Warm {
  /** The version of the page it is (its code's, its address's): another is loaded afresh. */
  version: string;
  duration: number;
  seek: boolean;
  /** What the runtime and the page said up to `ready`, which every look on it says again. */
  problems: string[];
  errors: string[];
  /** A CSS animation seen running at its first seek (the runtime checks once a page): said again by every look, as a fresh page would. */
  animation: string | null;
}

interface Kept {
  page: Promise<devtools.Page>;
  width: number;
  height: number;
  /** The screen's interval in it (ms). */
  interval: number;
  /** The effect it's for (`project/name`), null for any work; and whether that's a map. */
  owner: string | null;
  map: boolean;
  /** A Mac's own WebKit, as renders draw in it (`drawFrames`), not Chrome. */
  webkit: boolean;
  warm: Warm | null;
  /** Looks waiting on it or under way. */
  busy: number;
  line: Promise<unknown>;
  used: number;
  idle: ReturnType<typeof setTimeout> | null;
}

const kept: Kept[] = [];
/** Told when a kept Chrome comes free: a look waiting for one tries again. */
let freed: (() => void)[] = [];

function close(slot: Kept): void {
  const at = kept.indexOf(slot);
  if (at >= 0) kept.splice(at, 1);
  if (slot.idle !== null) clearTimeout(slot.idle);
  // A Chrome that never started: its error went to the look that waited on it.
  void slot.page.then((page) => page.close()).catch(() => {});
}

// Memory nearly out, or no window and no work: the kept Chromes nothing is using go now, not five minutes on (the next
// look opens one again, a second or two).
memory.whenShort("effects' kept Chromes", () => {
  const idle = kept.filter((slot) => slot.busy === 0);
  for (const slot of idle) close(slot);
  return idle.length > 0;
});
// Something waits on the machine's browser budget: the kept Chromes nothing is using give their leases back now.
whenWaited(() => {
  for (const slot of kept.filter((one) => one.busy === 0)) close(slot);
});

/** Opens `slot`'s Chrome at this size, its page and the screen's interval there. */
function open(slot: Kept, width: number, height: number): void {
  slot.width = width;
  slot.height = height;
  slot.interval = 0;
  slot.page = devtools.open({ profile: PROFILE, width, height, gpu: true, what: "Looking at an effect", below: true, webkit: slot.webkit }).then(async (page) => {
    // WebKit's page only draws frames (`drawFrames`): nothing of it is measured, and its window may never animate.
    if (webkit.isWebKit(page)) return page;
    // The screen's own interval there, with nothing to draw: what a frame's cost is held against.
    slot.interval = await page.evaluate<number>(
      "new Promise((resolve) => { const gaps = []; let last = 0; const tick = (now) => { if (last) gaps.push(now - last); last = now; if (gaps.length === 12) resolve(gaps.sort((a, b) => a - b)[6]); else requestAnimationFrame(tick); }; requestAnimationFrame(tick); })",
    );
    return page;
  });
}

/**
 * The kept Chrome a piece of work goes to, or null to wait for one: the one
 * that has its effect's page already (even busy: looks at one effect take
 * turns on it), else a free one or a new one, the one used longest ago
 * giving its page up when all are taken.
 */
function slotFor(owner: string | null, map: boolean, wantWebKit = false): Kept | null {
  if (owner !== null) {
    const own = kept.find((slot) => slot.owner === owner);
    if (own !== undefined) return own;
  }
  const maps = kept.filter((slot) => slot.map).length;
  const free = kept.filter((slot) => slot.busy === 0).sort((a, b) => a.used - b.used);
  // A map past the most: a free map's Chrome is the one it may take, its city given up.
  if (map && maps >= LOOK_MAPS) return free.find((slot) => slot.map) ?? null;
  if (kept.length < LOOK_PAGES) {
    // Opened at its size by its first turn.
    const none = Promise.reject(new Error("not opened"));
    none.catch(() => {});
    const slot: Kept = { page: none, width: 0, height: 0, interval: 0, owner, map, webkit: wantWebKit, warm: null, busy: 0, line: Promise.resolve(), used: 0, idle: null };
    kept.push(slot);
    return slot;
  }
  return free[0] ?? null;
}

/**
 * One piece of work on a page of the Chromes kept for effects (started again
 * once if it went away): `owner`'s own page when there is one, looks at the
 * same effect one at a time, looks at others beside them. The work is handed
 * the page, the screen's interval and the slot's `warm` (null: the page is
 * whatever was there, to load afresh); what it returns as `warm` stays loaded.
 */
async function inChrome<T>(width: number, height: number, want: { owner: string | null; map: boolean; webkit?: boolean }, work: (page: devtools.Page, interval: number, warm: Warm | null) => Promise<{ value: T; warm: Warm | null }>): Promise<T> {
  const wantWebKit = want.webkit === true;
  let slot = slotFor(want.owner, want.map, wantWebKit);
  while (slot === null) {
    await new Promise<void>((resolve) => freed.push(resolve));
    slot = slotFor(want.owner, want.map, wantWebKit);
  }
  const mine = slot;
  if (mine.owner !== want.owner) {
    // Taken over from another effect (or for work of no effect's): what it had loaded is gone.
    mine.owner = want.owner;
    mine.warm = null;
  }
  if (mine.webkit !== wantWebKit) {
    // Chrome for a look, WebKit for frames as a Mac's render draws them: opened again as the other.
    mine.webkit = wantWebKit;
    mine.width = 0;
  }
  mine.map = want.map;
  mine.busy += 1;
  if (mine.idle !== null) clearTimeout(mine.idle);
  const turn = mine.line.then(async () => {
    for (let attempt = 0; ; attempt++) {
      const page = await mine.page.catch(() => null);
      if (page === null || page.closed || mine.width !== width || mine.height !== height) {
        void mine.page.then((one) => one.close()).catch(() => {});
        open(mine, width, height);
        mine.warm = null;
      }
      try {
        // Its owner may have changed while it waited its turn: a page that isn't the work's isn't warm for it.
        const ready = await mine.page;
        const done = await work(ready, mine.interval, mine.owner === want.owner ? mine.warm : null);
        mine.warm = mine.owner === want.owner ? done.warm : null;
        return done.value;
      } catch (error) {
        mine.warm = null;
        const gone = (await mine.page.catch(() => null))?.closed !== false;
        if (!gone || attempt >= 1) throw error;
      }
    }
  });
  // The line only orders the work: each one's error goes to its own caller.
  mine.line = turn.catch(() => {});
  try {
    return await turn;
  } finally {
    mine.busy -= 1;
    mine.used = Date.now();
    if (mine.busy === 0) {
      mine.idle = setTimeout(() => close(mine), LOOK_IDLE_MS);
      mine.idle.unref?.();
    }
    const waiting = freed;
    freed = [];
    for (const resolve of waiting) resolve();
  }
}

/** Closes the Chromes kept for effects (tests, and Edit leaving). */
export function closeChrome(): void {
  for (const slot of [...kept]) close(slot);
}

export interface Still {
  /** Seconds into the effect. */
  time: number;
  picture: Uint8Array;
  mime: string;
  /** What a frame takes while it plays from here, in milliseconds, on this computer (0 when the look didn't measure it). */
  cost: number;
  /** Some of it is see-through (shown over a checkerboard): it plays over what's beneath it. */
  seeThrough: boolean;
}

/** Where a page fetches the still it just drew from (`edit-look/<token>` in its own folder): the screenshot's PNG. */
const HANDED = "edit-look";
const handed = new Map<string, Uint8Array>();

/**
 * Run in the effect's page: its PNG screenshot, fetched from Edit as a file in
 * its own folder (`HANDED`), drawn over a grey checkerboard as a JPEG, and
 * whether any of it was see-through, so the agent sees which parts will show
 * what's beneath. Fetched, not sent in as base64 in the call's source: that
 * was 0.15 s of a 960 px still and 0.8 s of a full one, the same pictures
 * (Nov 15, mandalorian).
 */
const OVER_CHECKS = `async (address, quality) => {
  const shot = await createImageBitmap(await (await fetch(address)).blob());
  const plain = new OffscreenCanvas(shot.width, shot.height).getContext("2d");
  plain.drawImage(shot, 0, 0);
  const pixels = plain.getImageData(0, 0, shot.width, shot.height).data;
  let clear = false;
  for (let at = 3; at < pixels.length; at += 4) if (pixels[at] < 250) { clear = true; break; }
  // A canvas of the page's, encoded at once by toDataURL: OffscreenCanvas.convertToBlob encodes in the page's idle
  // time, which a headless page on a Mac never has, so each waited out its ~1 s fallback (CI's Mac, Nov 16).
  const canvas = document.createElement("canvas");
  canvas.width = shot.width;
  canvas.height = shot.height;
  const ctx = canvas.getContext("2d");
  const cell = Math.max(8, Math.round(shot.width / 60));
  for (let y = 0; y < shot.height; y += cell) for (let x = 0; x < shot.width; x += cell) {
    ctx.fillStyle = ((x / cell + y / cell) & 1) === 0 ? "#9a9a9a" : "#6a6a6a";
    ctx.fillRect(x, y, cell, cell);
  }
  ctx.drawImage(shot, 0, 0);
  const jpeg = canvas.toDataURL("image/jpeg", quality);
  return { jpeg: jpeg.slice(jpeg.indexOf(",") + 1), clear };
}`;

export interface Look {
  /** The effect's length in seconds (`window.duration`; 0 when the page doesn't say). */
  duration: number;
  stills: Still[];
  /** The screen's interval in the Chrome that drew them (ms): a cost near it plays live. */
  interval: number;
  /** Where the page's code breaks the contract (it draws on its own clock, it has no seek…), each once. */
  problems: string[];
  /** What the page threw. */
  errors: string[];
  /** How its page got ready, when this look loaded it (null: kept from a look before): how long it took and the longest its code ran without a break (ms). */
  ready: { ms: number; longest: number } | null;
  /**
   * Whether a frame's cost was measured: not when the look didn't ask, or when a play was watched on this computer
   * while it looked (its Chrome then runs below the player, `playing.keepBelow`, and a cost would be the play's, not
   * its code's).
   */
  measured: boolean;
}

/** The size an effect is drawn at, and its frames a second: the project's. */
function frameOf(project: Project): { width: number; height: number; fps: number } {
  return { width: project.settings.width, height: project.settings.height, fps: rateOf(project) };
}

/**
 * A page getting ready (or making its sound) that has got nowhere this long, its code idle and nothing arriving, is
 * waiting on something that never comes. One still working is waited for, however long it takes (Sphe, Nov 16:
 * "throw this at anything"; a painting of thousands of strokes takes as long as it takes), up to `workingMostMs`.
 */
export const waits = {
  quietMs: 15_000,
  /** A page still working after this long is in a loop that never ends. */
  workingMostMs: 10 * 60_000,
  /** A seek still unsettled after this long never settles (a map's frame waits for its tiles meanwhile: effect_map.html). */
  seekMs: 60_000,
  /** Total active drawing time a single render may spend before stopping (prevents runaway 30+ min map renders). */
  renderMostMs: 25 * 60_000,
};

/**
 * `window.__edit.seek(time)` in `page`, its answer. One that never settles is said with what the page's code said
 * meanwhile, the code's to fix: an error thrown in a listener its promise waited on (a "seeked" handler whose read of
 * the video threw) leaves the promise unresolved, and the render had said only "Chrome Runtime.evaluate timed out",
 * the computer's moment, tried again to the same end (Nov 22, horror's v1-analog-look).
 */
async function seekIn(page: devtools.Page, time: number): Promise<{ error?: string; spent?: number }> {
  try {
    return await page.evaluate<{ error?: string; spent?: number }>(seekExpression(time), waits.seekMs);
  } catch (error) {
    if (page.closed || !/timed out/.test(diag.messageOf(error))) throw error;
    const errors = await page.evaluate<string[]>("[...window.__edit.errors]", 5_000).catch(() => null);
    // Its page doesn't answer either: its code running on without a break, or Chrome stuck (the computer's, tried again).
    if (errors === null) throw error;
    throw new Error(seekNeverFinished(time, waits.seekMs, errors.map(firstLines)));
  }
}

/**
 * What's said of a seek that never finished in a page that still answers: its code's, waiting on something that never
 * comes. Dec 5, #93: czs45's key-27 waited on its background video for good; with nothing said, its timeout was taken
 * for the computer's moment and tried again every half hour without end, the agent never told (it found and fixed it
 * itself). The same words as frame_capture.ts's, which draws a render's frames in a process of its own.
 */
export function seekNeverFinished(time: number, seekMs: number, said: string[]): string {
  const head = `its page's seek(${time.toFixed(2)}) never finished in ${seekMs / 1000} s`;
  if (said.length > 0) return `${head}, after it said: ${said.join("; ")}`;
  return `${head}, though the page answered: it waits on something that never comes (a video that never loads or seeks, a picture or font whose load it awaits and whose error it never hears, a Promise nothing resolves). Give every wait in seek(t) a time limit`;
}
/** The share of the time its main thread runs that counts as working: an idle page's is a fraction of a percent, one drawing nearly all of it. */
const WORKING_SHARE = 0.02;

/** What the runtime says of a page while it's waited on (`window.__edit.waiting()`), with what it's waited for. */
interface Waiting<T> {
  done: T | null;
  /** Milliseconds since a file arrived, a font loaded or a worker answered. */
  quiet: number;
  /** Workers it started that haven't answered yet. */
  unheard: number;
  errors: string[];
}

/**
 * Waits for `poll` (an expression answering a `Waiting`, or null before the
 * runtime is there) to be done, for as long as the page gets anywhere: its
 * main thread working (Chrome's own count, which it answers even while the
 * page's code runs on without a break), a file arriving, a font loading, a
 * worker answering. Refused with what it was waiting on once nothing has
 * happened for `waits.quietMs`, or after `waits.workingMostMs` in all.
 */
async function settle<T>(page: devtools.Page, poll: string, said: { stuck: (errors: string[]) => string | Error; endless: string; unloaded: string }): Promise<{ value: T; ms: number }> {
  const started = Date.now();
  await page.call("Performance.enable").catch(() => {});
  let working = started;
  let task: number | null = null;
  let taskAt = started;
  let seen = false;
  let errors: string[] = [];
  for (;;) {
    const metrics = await page.call("Performance.getMetrics", {}, 5_000).catch(() => null);
    if (page.closed) throw new Error("Chrome closed");
    let now = Date.now();
    const count = (metrics?.metrics as { name: string; value: number }[] | undefined)?.find((metric) => metric.name === "TaskDuration")?.value;
    if (typeof count === "number") {
      // A new document counts from 0 again.
      if (task !== null && count - task > ((now - taskAt) / 1000) * WORKING_SHARE) working = now;
      task = count;
      taskAt = now;
    }
    let state: Waiting<T> | null | "blocked";
    const asked = Date.now();
    try {
      state = await page.evaluate<Waiting<T> | null>(poll, 5_000);
      // Answered only once its code stopped running: it was working all that while.
      if (Date.now() - asked > 1_000 && (state === null || state.done === null)) state = state === null ? "blocked" : { ...state, quiet: 0 };
    } catch (error) {
      if (page.closed) throw error;
      // Its code running on without a break answers nothing; a page between documents has no context to ask.
      state = /timed out/.test(diag.messageOf(error)) ? "blocked" : null;
    }
    now = Date.now();
    if (state === "blocked") working = now;
    else if (state !== null) {
      seen = true;
      errors = state.errors;
      if (state.done !== null) return { value: state.done, ms: now - started };
      working = Math.max(working, state.unheard > 0 ? now : now - state.quiet);
    }
    if (now - working > waits.quietMs) {
      if (!seen) throw new Error(said.unloaded);
      const stuck = said.stuck(await withWebgl(page, errors));
      throw stuck instanceof Error ? stuck : new Error(stuck);
    }
    if (now - started > waits.workingMostMs) throw new Error(said.endless);
    await Bun.sleep(250);
  }
}

/** What a page did getting ready: its length, whether it has a seek, how long it took and the longest its code ran without a break (ms). */
interface Loaded {
  duration: number;
  seek: boolean;
  ms: number;
  longest: number;
}

/** Opens an effect's page (`url`, carrying `token`) in a Chrome's page and waits for it to be ready, as long as it's getting there (`settle`). */
async function load(page: devtools.Page, url: string, token: string, project: string, name: string): Promise<Loaded> {
  const since = Date.now();
  await page.call("Page.navigate", { url });
  const { value, ms } = await settle<{ duration: number; seek: boolean; longest: number }>(
    page,
    `(() => { if (!location.search.includes(${JSON.stringify(token)}) || !window.__edit) return null; const now = window.__edit.waiting(); return { ...now, done: now.loaded }; })()`,
    {
      stuck: (errors) => {
        const trouble = networkTrouble(project, name, since);
        if (trouble !== null) return new NetworkDown(`${name}'s page got nowhere for ${waits.quietMs / 1000} s waiting on the network, with ${trouble}: nothing in its code to fix, it goes once the connection is back`);
        // Its WebGL not starting is what it waits on: this computer's, never a file to put in its folder.
        if (errors.some(noWebgl)) return `${name}'s window.ready never resolved: this computer's browser couldn't start WebGL (it said: ${errors.join("; ")})`;
        const asked = (misses.get(`${project}/${name}`) ?? []).filter((one) => one.at >= since).map((one) => `"${one.path}"`);
        const parts = [`${name}'s window.ready never resolved: its page got nowhere for ${waits.quietMs / 1000} s (no code running, nothing loading), waiting on something that never comes`];
        parts.push(asked.length > 0 ? `it asked for ${asked.join(", ")}, not in its folder` : "a picture, font or video whose load it waits for and whose error it never hears, or a Promise nothing resolves");
        if (errors.length > 0) parts.push(`it said: ${errors.join("; ")}`);
        return `${parts.join(": ")}. Everything it loads must be in its own folder.`;
      },
      endless: `${name}'s page was still working on window.ready after ${waits.workingMostMs / 60_000} minutes: a loop that never ends, or work to make lighter`,
      unloaded: `${name}'s page didn't load in Chrome`,
    },
  );
  return { duration: value.duration, seek: value.seek, ms, longest: value.longest };
}

/**
 * The effect as the Chrome Edit drives draws it: its length, a still at each
 * of `times` (null: six spread over its length; `side`: the longest side in
 * pixels, whole frames when 0), what a frame costs to play from each (when
 * `measure`: five refreshes a still), and everything wrong the page or the
 * runtime noticed. A page that can't be loaded at all is the error.
 */
export async function look(app: App, projectId: string, name: string, times: number[] | null, side = 960, measure = true): Promise<Look> {
  const live = app.store.get(projectId);
  if (live === null) throw new Error("no such project");
  const dir = folder(app.store, projectId, name);
  if (!fs.existsSync(join(dir, ENTRY))) {
    const others = list(app.store, projectId).map((effect) => effect.name);
    throw new Error(`no effect "${name}": it needs ${ENTRY} at effects/${name}/${ENTRY}${others.length > 0 ? `; there are ${others.join(", ")}` : ""}`);
  }
  // The fonts it names fetched first (#107): what's looked at is drawn as asked, and one it can't have is said.
  await fetchNamedFonts(app.store, projectId, [name]);
  const frame = frameOf(live.project);
  const { width, height, fps } = frame;
  const token = `${Date.now()}-${Math.random().toString(36).slice(2)}`;
  const host = seams.broll.pageHost(app);
  const url = `http://${host}${addressOf(projectId, name)}${ENTRY}?look=${token}`;
  // The page as it is now: a kept one of another version is loaded afresh.
  const version = `${host} ${keyOf(app.store, projectId, dir, frame)}`;
  const map = fs.readFileSync(join(dir, ENTRY), "utf8").includes("edit-map/map.js");
  // Wait behind an active map render instead of opening a competing CesiumJS/tile Chrome beside it (Nov 25, M1 Air).
  if (map) await waitBehindMapRender();
  const started = Date.now();
  // A look never waits for a play to stop (the agent works on through a long watch); it only doesn't measure beside one.
  let played = playing.isPlaying();
  const stopListening = playing.onChange((now) => {
    if (now) played = true;
  });
  try {
    const seen = await inChrome(width, height, { owner: `${projectId}/${name}`, map }, async (page, interval, held) => {
      let warm = held !== null && held.version === version ? held : null;
      let readied: Look["ready"] = null;
      if (warm === null) {
        const loaded = await load(page, url, token, projectId, name);
        readied = { ms: loaded.ms, longest: loaded.longest };
        // As it renders: nothing behind the page, its unpainted parts see-through, shown over a checkerboard.
        await page.call("Emulation.setDefaultBackgroundColorOverride", { color: { r: 0, g: 0, b: 0, a: 0 } });
        const said = await page.evaluate<{ problems: string[]; errors: string[] }>("({ problems: [...window.__edit.problems], errors: [...window.__edit.errors] })");
        warm = { version, duration: loaded.duration, seek: loaded.seek, problems: said.problems, errors: await withWebgl(page, said.errors), animation: null };
      } else {
        // Kept from a look before: it says what it said as it loaded, and what this look's seeks say, as a fresh page would.
        const before = [...warm.problems, ...(warm.animation === null ? [] : [warm.animation])];
        await page.evaluate(`(() => { const edit = window.__edit; edit.problems.splice(0, edit.problems.length, ...${JSON.stringify(before)}); edit.errors.splice(0, edit.errors.length, ...${JSON.stringify(warm.errors)}); })()`);
      }
      const stills: Still[] = [];
      if (warm.seek) {
        // Six of it, each from the middle of its sixth, when no moments are asked for.
        const duration = warm.duration;
        const wanted = times ?? (duration > 0 ? [0, 1, 2, 3, 4, 5].map((part) => Math.round(((part + 0.5) * duration * 100) / 6) / 100) : [0]);
        for (const time of wanted) {
          // Unmeasured, the cost's same five seeks one after another, not a refresh apart (five refreshes a still, 4 s of a
          // stretch's 48 frames): what they throw is said as before, and the still is drawn after the same seeks.
          const cost = measure && !played
            ? await page.evaluate<number>(`window.__edit.cost(${time}, ${1 / fps})`)
            : (await page.evaluate(`(() => { for (let drawn = 0; drawn < 5; drawn++) window.__edit.seek(${time} + drawn * ${1 / fps}); })()`), 0);
          await seekIn(page, time);
          const scale = side > 0 ? Math.min(1, side / Math.max(width, height)) : 1;
          const shot = await page.call("Page.captureScreenshot", { format: "png", optimizeForSpeed: true, clip: { x: 0, y: 0, width, height, scale } }, 90_000);
          if (typeof shot.data !== "string") throw new Error("Chrome drew nothing");
          // At full size too a JPEG (fine enough for small text at this quality): a full-size PNG was 1.4–4 MB, kept again
          // in the agent's session with every look (Nov 13: 290 MB of one project's).
          const handle = randomBytes(12).toString("hex");
          handed.set(`${projectId}/${name}/${handle}`, new Uint8Array(Buffer.from(shot.data, "base64")));
          let shown: { jpeg: string; clear: boolean };
          try {
            shown = await page.evaluate<{ jpeg: string; clear: boolean }>(`(${OVER_CHECKS})(${JSON.stringify(`${HANDED}/${handle}`)}, ${side === 0 ? 0.92 : 0.82})`, 60_000);
          } finally {
            handed.delete(`${projectId}/${name}/${handle}`);
          }
          stills.push({ time, picture: new Uint8Array(Buffer.from(shown.jpeg, "base64")), mime: "image/jpeg", cost, seeThrough: shown.clear });
        }
      }
      const said = await page.evaluate<{ problems: string[]; errors: string[] }>("({ problems: window.__edit.problems, errors: window.__edit.errors })");
      if (warm.animation === null) warm.animation = said.problems.find((problem) => problem === ANIMATION) ?? null;
      const measured = measure && !played && stills.length > 0;
      return { value: { duration: warm.duration, stills: measured ? stills : stills.map((still) => ({ ...still, cost: 0 })), interval, problems: said.problems, errors: await withWebgl(page, said.errors), ready: readied, measured }, warm };
    });
    const fontsLine = fontsMissingLine(fontsMissing(app.store, projectId, name));
    return fontsLine === "" ? seen : { ...seen, problems: [fontsLine, ...seen.problems] };
  } finally {
    stopListening();
    diag.record("effects", "look", Date.now() - started);
  }
}

// ---------------------------------------------------------------------------
// Frames on demand (#48, Dec 2): an effect is a function of t, so the frames Edit's pictures need of one whose render
// isn't of its code yet (render_frame, contact_sheet, a frame saved in the app: effect_frames.ts) are drawn now, a
// second or so, rather than after the whole render: on kenobi the agent waited 5 to 45 minutes for renders before it
// could look at one frame of 12 hearing screens. Drawn as the render draws them: the same page at the project's size,
// its frame's moment (index / fps), nothing behind it, a full-size PNG, in WebKit on a Mac as its render is (Chrome for
// a map, and where WebKit won't); what's beneath it made first when that's what it draws. Kept on disk by the code's
// version and the frame, so the same frame of the same code is drawn once.

/** Where effect `name`'s frames drawn on demand are kept: by project, then by effect and its code's version. */
function drawnDir(store: Store, project: string): string {
  return join(store.cacheDir(), "effect-frames", project);
}

/**
 * Frames `indexes` of effect `name` as its code is now (each `index / fps` seconds in), drawn now: each one's PNG file
 * at the project's size, see-through where the page leaves it unpainted, and the code's version they're of. The page
 * failing to load, or throwing at a frame, is the error, in the words its render would fail with.
 */
export function drawFrames(app: App, projectId: string, name: string, indexes: readonly number[]): Promise<{ key: string; files: Map<number, string> }> {
  // A stage of whatever asked (a tool call's, a live frame's: effect_frames.ts), with how many were drawn before and
  // kept (`cached`), how many drawn now, in what, its wait for a page and its load, and each frame's seek, screenshot
  // and write.
  return trace.step("effect drawn live", () => drawFramesNow(app, projectId, name, indexes), { silent: true, attrs: { effect: name, frames: new Set(indexes).size } });
}

async function drawFramesNow(app: App, projectId: string, name: string, indexes: readonly number[]): Promise<{ key: string; files: Map<number, string> }> {
  const dir = folder(app.store, projectId, name);
  if (!fs.existsSync(join(dir, ENTRY))) throw new Error(`no effect "${name}"`);
  // What's beneath it made again first when it changed, as before its render (effect_inputs.ts): this frame is the render's.
  if (drawsBeneath(app.store, projectId, name)) await trace.step("beneath", async () => beforeRenders.get("beneath")?.(app, projectId, new Set([name])), { silent: true });
  // And the fonts it names (#107), as before its render: this frame is the render's.
  await fetchNamedFonts(app.store, projectId, [name]);
  const live = app.store.get(projectId);
  if (live === null) throw new Error("no such project");
  const frame = frameOf(live.project);
  const key = keyOf(app.store, projectId, dir, frame);
  const out = join(drawnDir(app.store, projectId), `${name}-${key}`);
  const files = new Map<number, string>();
  const wanted: number[] = [];
  for (const index of new Set(indexes)) {
    const path = join(out, frameName(index));
    if (fs.existsSync(path)) files.set(index, path);
    else wanted.push(index);
  }
  const span = trace.current();
  span?.set({ cached: files.size, drawn: wanted.length });
  // Kept frames used now count as used (their folder's time), so another effect's draw beside this one, which sweeps
  // what's gone unused for an hour (`sweepDrawn`), never takes them from under it (the Dec 2 review).
  if (files.size > 0) {
    const at = new Date();
    try {
      fs.utimesSync(out, at, at);
      fs.utimesSync(drawnDir(app.store, projectId), at, at);
    } catch {
      // Swept between the look and now: what's missing is drawn again next time.
    }
  }
  if (wanted.length === 0) return { key, files };
  sweepDrawn(app.store, projectId, name, key);
  fs.mkdirSync(out, { recursive: true });
  const map = fs.readFileSync(join(dir, ENTRY), "utf8").includes("edit-map/map.js");
  if (map) await trace.wait("the map's render", () => waitBehindMapRender(), { silent: true });
  const host = seams.broll.pageHost(app);
  const version = `${host} ${key}`;
  const seeks = span?.tally("seek");
  const shots = span?.tally("screenshot");
  const pageWaits = span?.tally("a page to draw in");
  const draw = (inWebKit: boolean) => {
    // Its wait for a kept page of its own (another look may hold it) until the work starts on it, when it held it up.
    const asked = performance.now();
    return inChrome(frame.width, frame.height, { owner: `${projectId}/${name}${inWebKit ? "#webkit" : ""}`, map, webkit: inWebKit }, async (page, _interval, held) => {
      const waited = performance.now() - asked;
      if (waited >= 1) pageWaits?.add(waited, waited);
      let warm = held !== null && held.version === version ? held : null;
      span?.set({ engine: inWebKit ? "WebKit" : "Chrome", warm: warm !== null });
      // By its span, not the current one: the kept page's line (`inChrome`) runs this from another caller's promise.
      const loadPage = async (): Promise<Warm> => {
        const token = `${Date.now()}-${Math.random().toString(36).slice(2)}`;
        const loaded = await load(page, `http://${host}${addressOf(projectId, name)}${ENTRY}?render=${token}`, token, projectId, name);
        // As it renders: nothing behind the page, its unpainted parts see-through.
        await page.call("Emulation.setDefaultBackgroundColorOverride", { color: { r: 0, g: 0, b: 0, a: 0 } });
        const said = await page.evaluate<{ problems: string[]; errors: string[] }>("({ problems: [...window.__edit.problems], errors: [...window.__edit.errors] })");
        const errors = await withWebgl(page, said.errors);
        const computer = errors.find(noWebgl);
        if (computer !== undefined) throw new Error(`its page couldn't start: ${computer}`);
        const rejected = errors.find((error) => error.startsWith("window.ready was rejected"));
        if (rejected !== undefined) throw new Error(`its ${rejected}`);
        if (!loaded.seek) throw new Error("its page has no window.seek(t)");
        return { version, duration: loaded.duration, seek: loaded.seek, problems: said.problems, errors, animation: null };
      };
      if (warm === null) warm = await (span === null ? loadPage() : span.step("load page", loadPage, { silent: true }));
      for (const index of wanted) {
        const time = index / frame.fps;
        const began = performance.now();
        const drawn = await seekIn(page, time);
        if (drawn.error !== undefined) throw new Error(`its page threw at ${time.toFixed(2)} s: ${firstLines(drawn.error)}`);
        const sought = performance.now();
        seeks?.add(sought - began);
        const shot = await page.call("Page.captureScreenshot", { format: "png", optimizeForSpeed: true, clip: { x: 0, y: 0, width: frame.width, height: frame.height, scale: 1 } }, 60_000);
        if (typeof shot.data !== "string") throw new Error(`it drew nothing at ${time.toFixed(2)} s`);
        shots?.add(performance.now() - sought);
        const path = join(out, frameName(index));
        await Bun.write(`${path}.partial`, Buffer.from(shot.data, "base64"));
        fs.renameSync(`${path}.partial`, path);
        files.set(index, path);
      }
      return { value: undefined, warm };
    });
  };
  const inWebKit = webkitDraws(dir, map) && devtools.webkitHooks.wanted && (await webkit.helper()) !== null;
  try {
    await draw(inWebKit);
  } catch (error) {
    // WebKit is the render's faster way, never the only one (`renderNow`): Chrome draws it then, as the render would.
    if (!inWebKit) throw error;
    diag.warn("effects", `${projectId}: ${name}'s frames on demand failed in WebKit (${diag.messageOf(error)}); drawing them in Chrome`);
    span?.set({ engine: "Chrome", webkit_failed: true });
    await draw(false);
  }
  return { key, files };
}

/** A version's drawn frames untouched this long go once its effect's code has moved on (a draw still reading them is done by then). */
const DRAWN_OLD_MS = 5 * 60_000;
/** Any effect's drawn frames untouched this long go (its render has landed, or nobody looks at it any more); any project's, after a day. */
const DRAWN_IDLE_MS = 60 * 60_000;
const DRAWN_PROJECT_MS = 24 * 60 * 60_000;

/** The frames drawn on demand nobody will read again: `name`'s other versions, and whatever has gone untouched (by its folder's time). */
function sweepDrawn(store: Store, project: string, name: string, key: string, now = Date.now()): void {
  const sweep = (root: string, gone: (entry: string, idle: number) => boolean) => {
    let entries: string[];
    try {
      entries = fs.readdirSync(root);
    } catch {
      return;
    }
    for (const entry of entries) {
      try {
        const idle = now - fs.statSync(join(root, entry)).mtimeMs;
        if (gone(entry, idle)) fs.rmSync(join(root, entry), { recursive: true, force: true });
      } catch {
        // Gone already.
      }
    }
  };
  sweep(drawnDir(store, project), (entry, idle) => entry !== `${name}-${key}` && (idle > DRAWN_IDLE_MS || (entry.startsWith(`${name}-`) && /^[0-9a-f]+$/u.test(entry.slice(name.length + 1)) && idle > DRAWN_OLD_MS)));
  sweep(join(store.cacheDir(), "effect-frames"), (entry, idle) => entry !== project && idle > DRAWN_PROJECT_MS);
}

// ---------------------------------------------------------------------------
// On the timeline

/**
 * The effect as one of the project's media, so it's placed and cut like
 * footage: `media.effect` names it, its length is the page's, and what the
 * engine plays for it is a clear picture until the render is built (the
 * viewer plays the page itself, live, alone). Adding one that's there already
 * takes its length again from the page.
 */
export async function add(app: App, projectId: string, name: string): Promise<{ media: string; duration: number }> {
  const first = await look(app, projectId, name, []);
  const wrong = [...first.errors, ...first.problems];
  if (first.duration <= 0 || wrong.length > 0) throw new Error(`${name} isn't ready for the timeline: ${wrong.join(" ") || "its page has no window.duration"}`);
  const live = app.store.get(projectId);
  const existing = live?.project.media.find((media) => media.effect === name);
  let mediaId = existing?.id;
  if (mediaId === undefined) {
    const [, added, errors] = await importPaths(app, projectId, [clearStill(app.store, projectId, name)], false, "agent");
    mediaId = added[0];
    if (mediaId === undefined) throw new Error(errors.join("; "));
  }
  const id = mediaId;
  await app.store.update(projectId, "agent", (project) => {
    const media = project.media.find((one) => one.id === id);
    if (media === undefined) throw new Error(`media ${id} is gone`);
    media.effect = name;
    media.name = name;
    // The library item it came from, whatever its folder is called (effect_kept.ts FROM): the add-ons' checks know it by that.
    const from = effectKept.fromOf(folder(app.store, projectId, name));
    if (from !== null) media.effect_from = from;
    media.duration = first.duration;
    if (media.effect_key === undefined || media.effect_key === null) {
      media.width = project.settings.width;
      media.height = project.settings.height;
    }
  });
  return { media: id, duration: first.duration };
}

/** A 2×2 PNG with nothing in it: what the engine draws for an effect whose render isn't its code's. */
const CLEAR_PNG = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAC0lEQVR42mNgQAcAABIAAeRVjecAAAAASUVORK5CYII=", "base64");

/** An effect's clear picture among the project's uploads (its own file, so it's its own media). */
function clearStill(store: Store, project: string, name: string): string {
  const dir = join(store.uploadsDir(project), "effect-stills");
  const path = join(dir, `${name}.clear.png`);
  if (!fs.existsSync(path)) {
    fs.mkdirSync(dir, { recursive: true });
    writeAtomic(path, CLEAR_PNG);
  }
  return path;
}

/**
 * Each effect whose code here is newer than its render: the engine draws its
 * clear picture in the render's place until the new one is made, so the page
 * playing live is all that's seen of it (a see-through page over its old
 * render would show both), in the browser and a Mac's window alike. Only on
 * the computer editing the project (`editingHere`): code here older than the
 * render another computer made is brought down (`bringDown`), never put in
 * its place.
 */
async function standIn(app: App, project: string): Promise<void> {
  if (!editingHere(app, project)) return;
  const stale = needed(app.store, project).filter((effect) => effect.current !== null && !effect.fresh && typeof effect.media.effect_key === "string");
  // Only where the code was changed: a project another computer is editing keeps its renders, and its lock stays there.
  if (stale.length === 0) return;
  const paths = new Map(stale.map((effect) => [effect.name, clearStill(app.store, project, effect.name)]));
  const gone: [string, string][] = [];
  const kept = readKept(app.store.home);
  await app.store.update(project, "effects", (edited) => {
    let changed = false;
    for (const media of edited.media) {
      const path = media.effect === undefined || media.effect === null ? undefined : paths.get(media.effect);
      if (path === undefined || typeof media.effect_key !== "string") continue;
      // The render it stands in for, when it went up as the project's own: kept as the one before the next (effect_cloud.ts).
      if (effectCloud.isRender(project, media.cloud?.original)) gone.push([media.effect!, media.cloud!.original]);
      // And what the cloud keeps showing everyone until the new one is made (`forCloud`).
      if (media.cloud !== undefined && media.cloud !== null) (kept[project] ??= {})[media.id] = keptOf(media);
      media.path = path;
      media.kind = "image";
      media.width = edited.settings.width;
      media.height = edited.settings.height;
      delete media.effect_key;
      delete media.stacked_alpha;
      delete media.cloud;
      changed = true;
    }
    return changed;
  }, undefined, { background: true });
  writeKept(app.store.home, kept);
  for (const [name, key] of gone) effectCloud.replaced(app.store.home, project, name, key);
}

// ---------------------------------------------------------------------------
// What the team sees while a render is made again
//
// The clear still is this computer's alone: it stands in for a render only
// while this computer's code is newer than it, so the page playing live here
// isn't drawn over its old render. Until Nov 17 it went to the cloud like any
// change, so everyone else saw nothing where the effect was until the new
// render was made and pushed, and a render that never came (kenobi's disk
// full: Cops Found 3 Bodies, five map graphics blank for the team, exports
// included) left it blank for good. Now the render it stands in for is kept
// (`<home>/cloud/effect-standins.json`) and the cloud is sent that render in
// its place (`forCloud`, cloud_projects.ts' `hooks.outgoing`) until a new one
// is placed (`draw`).

/** A render's reference, as its media had it before the clear still took its place. */
type StoodFor = Pick<Media, "path" | "kind" | "duration" | "width" | "height" | "fps" | "has_audio" | "effect_key" | "stacked_alpha" | "cloud"> & { effect: string };

const keptFile = (home: string) => join(home, "cloud", "effect-standins.json");

function keptOf(media: Media): StoodFor {
  const kept: StoodFor = { effect: media.effect!, path: media.path, kind: media.kind, duration: media.duration, width: media.width, height: media.height, fps: media.fps, has_audio: media.has_audio, effect_key: media.effect_key, cloud: media.cloud };
  if (media.stacked_alpha === true) kept.stacked_alpha = true;
  return kept;
}

/** The renders kept, by project and media id. */
function readKept(home: string): Record<string, Record<string, StoodFor>> {
  try {
    const value = JSON.parse(fs.readFileSync(keptFile(home), "utf8")) as unknown;
    return value !== null && typeof value === "object" && !Array.isArray(value) ? (value as Record<string, Record<string, StoodFor>>) : {};
  } catch {
    return {};
  }
}

function writeKept(home: string, kept: Record<string, Record<string, StoodFor>>): void {
  for (const [project, media] of Object.entries(kept)) if (Object.keys(media).length === 0) delete kept[project];
  fs.mkdirSync(join(home, "cloud"), { recursive: true });
  writeAtomic(keptFile(home), JSON.stringify(kept));
}

/**
 * `project` as the cloud is sent it: each effect whose clear still stands in
 * for a render here goes as that render (one the clip would play past the end
 * of stays the still: nothing new rather than a broken edit).
 */
export function forCloud(home: string, id: string, project: Project): Project {
  const kept = readKept(home)[id];
  if (kept === undefined) return project;
  const media = [...project.media];
  let swapped = false;
  for (let at = 0; at < media.length; at++) {
    const here = media[at]!;
    const render = kept[here.id];
    if (render === undefined || here.effect !== render.effect || typeof here.effect_key === "string") continue;
    if (render.duration + 1e-3 < here.duration) continue;
    const { effect: _effect, ...fields } = render;
    const replaced: Media = { ...here, ...fields };
    if (fields.stacked_alpha !== true) delete replaced.stacked_alpha;
    media[at] = replaced;
    swapped = true;
  }
  return swapped ? { ...project, media } : project;
}

cloudProjects.hooks.outgoing = (app, id, project) => forCloud(app.store.home, id, project);

/**
 * Every render key project `id` still names, so none of them is deleted for being old on this computer's list
 * (effect_cloud.ts `inUse`, #111): its body here, what's sent the cloud in place of a clear still (`forCloud`), and the
 * cloud's own body (another computer may have saved it since); null when the cloud's couldn't be read.
 */
effectCloud.hooks.stillNamed = async (app, id) => {
  const named = new Set<string>();
  const add = (media: Media) => {
    for (const key of [media.cloud?.original, media.cloud?.proxy]) if (typeof key === "string") named.add(key);
  };
  const live = app.store.get(id);
  if (live !== null) for (const media of forCloud(app.store.home, id, live.project).media) add(media);
  for (const render of Object.values(readKept(app.store.home)[id] ?? {})) {
    const key = render.cloud?.original;
    if (typeof key === "string") named.add(key);
  }
  const there = await cloudProjects.exportsNamedInCloud(id);
  if (there === null) return null;
  for (const key of there) named.add(key);
  return named;
};

/**
 * A picture of the project's put into an effect's folder, where its page can
 * load it (the page reaches nothing outside the folder): a photo as it is, or
 * the frame of a video at `time`. Answers the file's name beside scene.html
 * and its size.
 */
export async function give(app: App, projectId: string, name: string, mediaId: string, time: number | null, as: string | null): Promise<{ file: string; width: number; height: number }> {
  const live = app.store.get(projectId);
  if (live === null) throw new Error("no such project");
  const media = live.project.media.find((one) => one.id === mediaId);
  if (media === undefined) throw new Error(`no media ${mediaId}`);
  if (media.kind === "audio") throw new Error(`${mediaId} is a sound: an effect takes pictures`);
  if (media.effect !== undefined && media.effect !== null) throw new Error(`${mediaId} is an effect itself`);
  const dir = folder(app.store, projectId, name);
  fs.mkdirSync(dir, { recursive: true });
  const stem = (as ?? media.name).replace(/\.[A-Za-z0-9]+$/, "").toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 40) || "picture";
  if (media.kind === "image") {
    const extension = /\.([A-Za-z0-9]+)$/.exec(media.path)?.[1]?.toLowerCase() ?? "png";
    const file = `${stem}.${extension}`;
    fs.copyFileSync(media.path, join(dir, file));
    return { file, width: media.width, height: media.height };
  }
  if (time === null || !(time >= 0 && time <= media.duration)) throw new Error(`${mediaId} is a video: give the second of the frame to take (0 to ${media.duration.toFixed(2)})`);
  const file = `${stem}.png`;
  await native().saveStill(structuredClone(media), time, join(dir, file));
  // Where it's from, so a clean of that footage says this frame is from before it (clean.ts `derivedOf`).
  effectKept.noteSource(dir, file, { media: mediaId, from: time, to: time });
  return { file, width: media.width, height: media.height };
}

/**
 * Footage longer than this is given only as a stretch the agent names: left to its defaults, a two-hour source
 * would be copied whole. A stretch it names is given at any length (Sphe, Nov 16: nothing the team asks of an
 * effect is refused by a number of ours).
 */
const WHOLE_FOOTAGE_S = 180;
/** The frequency bands a sound's levels are given in, low to high, spaced as the ear hears them. */
const BANDS = 16;

export interface Given {
  /** The footage's moving picture beside scene.html (an H.264 MP4, no sound), when it has one. */
  video: string | null;
  /** Its sound's levels beside scene.html, a script that puts them at `window.levels[key]`, when it has sound. */
  levels: string | null;
  /** Its sound itself beside scene.html, a script that puts it at `window.waves[key]`, when it has sound. */
  wave: string | null;
  /** Their key in `window.levels` and `window.waves`. */
  key: string;
  width: number;
  height: number;
  /** Seconds of the media the files hold. */
  start: number;
  duration: number;
}

/**
 * FFmpeg's copy of a media file's masks for `effect_footage`: the same
 * source-space boxes and Gaussian strength, applied while the stretch is
 * transcoded because the page is handed the file itself rather than a frame
 * composited by Edit. Feather and edge shape are a straight edge here; the
 * compositor's masks are exact everywhere Edit draws the footage itself.
 */
function footageMaskFilter(media: Media, start: number, end: number, outWidth: number): string | null {
  const masks = (media.masks ?? []).filter((mask) => (mask.from ?? 0) < end && (mask.to ?? media.duration) > start);
  if (masks.length === 0) return null;
  const parts: string[] = [];
  let input = "0:v";
  const scale = outWidth / Math.max(1, media.width);
  masks.forEach((mask, index) => {
    const last = index === masks.length - 1;
    const base = `mask${index}base`, blurIn = `mask${index}in`, blurred = `mask${index}blurred`, out = `mask${index}out`;
    const x = mask.x.toFixed(6), y = mask.y.toFixed(6), width = mask.width.toFixed(6), height = mask.height.toFixed(6);
    const radius = Math.max(1, mask.radius * scale).toFixed(2);
    const from = Math.max(start, mask.from ?? 0), to = Math.min(end, mask.to ?? media.duration);
    const enable = from <= start && to >= end ? "" : `:enable='between(t+${start.toFixed(3)},${from.toFixed(3)},${to.toFixed(3)})'`;
    parts.push(`[${input}]split[${base}][${blurIn}]`);
    const hide = (mask.mosaic ?? 0) > 0 ? `pixelize=w=${Math.max(1, Math.round((mask.mosaic ?? 0) * scale))}:h=${Math.max(1, Math.round((mask.mosaic ?? 0) * scale))}` : `gblur=sigma=${radius}`;
    parts.push(`[${blurIn}]crop=w='iw*${width}':h='ih*${height}':x='iw*${x}':y='ih*${y}',${hide}[${blurred}]`);
    parts.push(`[${base}][${blurred}]overlay=x='main_w*${x}':y='main_h*${y}'${enable}${last ? "" : `[${out}]`}`);
    input = out;
  });
  return parts.join(";");
}

/**
 * A stretch of one of the project's videos or sounds put into an effect's
 * folder (Sphe, Nov 11: the agent has "FULL control… just write code and go
 * crazy"): its picture as a video the page plays and seeks itself, and its
 * sound's levels, frame by frame, for the page to draw from (a waveform, a
 * pulse, anything). The sound itself stays on the timeline as an audio clip.
 */
export async function giveFootage(app: App, projectId: string, name: string, mediaId: string, from: number | null, to: number | null, as: string | null): Promise<Given> {
  const live = app.store.get(projectId);
  if (live === null) throw new Error("no such project");
  const media = live.project.media.find((one) => one.id === mediaId);
  if (media === undefined) throw new Error(`no media ${mediaId}`);
  if (media.kind === "image") throw new Error(`${mediaId} is a picture: effect_picture gives one`);
  if (media.effect !== undefined && media.effect !== null) throw new Error(`${mediaId} is an effect itself`);
  const start = Math.max(0, from ?? 0);
  const end = Math.min(media.duration, to ?? media.duration);
  if (!(end > start)) throw new Error(`start and end are seconds of ${mediaId}, 0 to ${media.duration.toFixed(2)}, start before end`);
  if (from === null && to === null && media.duration > WHOLE_FOOTAGE_S) throw new Error(`${mediaId} is ${(media.duration / 60).toFixed(1)} minutes long: give start and end, the stretch the effect shows (any length)`);
  const dir = folder(app.store, projectId, name);
  fs.mkdirSync(dir, { recursive: true });
  const stem = (as ?? media.name).replace(/\.[A-Za-z0-9]+$/, "").toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 40) || "footage";
  const { width, fps } = frameOf(live.project);
  // The original, as an export reads it: a cloud footage's path is its 720p proxy, and an effect drawn on that never
  // matches the 1080p it's placed over (Dec 3, slimming v1-windows-desktop: the footage handed back was the proxy).
  const input = await seams.cloudMedia.originalInput(app.store.cacheDir(), media);
  const range = ["-ss", start.toFixed(3), "-to", end.toFixed(3), "-i", input];
  let video: string | null = null;
  if (media.kind === "video") {
    video = `${stem}.mp4`;
    const partial = join(dir, `${stem}.partial.mp4`);
    // Keyframes every third of a second, so a seek anywhere is quick in the page (and in the render, which seeks every frame).
    const outWidth = Math.min(width, media.width);
    const masks = footageMaskFilter(media, start, end, outWidth);
    const picture = masks === null ? `scale='min(${width},iw)':-2` : `scale='min(${width},iw)':-2[scaled];${masks.replace("[0:v]", "[scaled]")}`;
    await tools.run([tools.ffmpeg(), "-hide_banner", "-loglevel", "error", "-y", ...range, "-an", "-vf", picture, "-c:v", "libx264", "-preset", "veryfast", "-crf", "18", "-g", "10", "-pix_fmt", "yuv420p", "-movflags", "+faststart", partial], { background: true });
    fs.renameSync(partial, join(dir, video));
  }
  let levels: string | null = null;
  let wave: string | null = null;
  if (media.kind === "audio" || media.has_audio) {
    // A script, not JSON: the page has no network, so it can't fetch data; a script from its own folder it can load.
    levels = `${stem}.levels.js`;
    const pcm = await tools.run([tools.ffmpeg(), "-hide_banner", "-loglevel", "error", ...range, "-vn", "-ac", "1", "-ar", "24000", "-f", "f32le", "-"], { background: true });
    const data = JSON.stringify(levelsOf(new Float32Array(pcm.buffer, pcm.byteOffset, Math.floor(pcm.byteLength / 4)), 24000, fps));
    writeAtomic(join(dir, levels), `(window.levels = window.levels || {})[${JSON.stringify(stem)}] = ${data};\n`);
    wave = `${stem}.wave.js`;
    writeAtomic(join(dir, wave), waveScript(stem, new Float32Array(pcm.buffer, pcm.byteOffset, Math.floor(pcm.byteLength / 4)), 24000));
  }
  // That video's, not the effect's: left out of the library when it's kept (effect_kept.ts).
  effectKept.noteGiven(dir, { video, levels, wave }, end - start, { width: media.width, height: media.height });
  // Where its picture is from, so a clean of that footage cleans what it plays and says it's from before it (clean.ts `derivedOf`).
  if (video !== null) effectKept.noteSource(dir, video, { media: mediaId, from: start, to: end });
  return { video, levels, wave, key: stem, width: media.width, height: media.height, start, duration: end - start };
}

/** How many samples a second of a sound's wave a page is given: enough for a voice's shape, under 1 MB for three minutes. */
export const WAVE_RATE = 4000;

/**
 * A sound itself for a page to draw (Sphe, Nov 13: a reference's call
 * waveform is the sound's own shape, dense rippling strands where a voice
 * is, which loudness levels a frame at a time can't give; the agent had to
 * make its bursts up): its samples at `WAVE_RATE`, scaled so the loudest is
 * ±127, as a script putting `{ rate, peak, samples: Int8Array }` at
 * `window.waves[key]` (the page has no network: a script from its own
 * folder it can load). `peak` is the loudest sample before scaling, 0 to 1.
 */
export function waveScript(key: string, samples: Float32Array, rate: number): string {
  const step = rate / WAVE_RATE;
  const count = Math.floor(samples.length / step);
  // Each output sample the mean of the input's it stands for: a plain average keeps a voice's shape and drops the hiss above it.
  const thinned = new Float32Array(count);
  let peak = 0;
  for (let index = 0; index < count; index++) {
    const from = Math.floor(index * step), to = Math.max(from + 1, Math.floor((index + 1) * step));
    let sum = 0;
    for (let at = from; at < to; at++) sum += samples[at] ?? 0;
    thinned[index] = sum / (to - from);
    peak = Math.max(peak, Math.abs(thinned[index]!));
  }
  const bytes = new Int8Array(count);
  for (let index = 0; index < count; index++) bytes[index] = peak > 0 ? Math.round((thinned[index]! / peak) * 127) : 0;
  const text = Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString("base64");
  return `(window.waves = window.waves || {})[${JSON.stringify(key)}] = { rate: ${WAVE_RATE}, peak: ${Math.round(peak * 1000) / 1000}, samples: new Int8Array(Uint8Array.from(atob("${text}"), (c) => c.charCodeAt(0)).buffer) };\n`;
}

/**
 * A sound's levels for a page to draw from, a frame of the project at a time:
 * `rms[i]`, how loud frame i is, and `bands[i]`, its loudness in 16 bands from
 * 40 Hz to 12 kHz; each 0 (silence, -60 dB) to 1 (full scale).
 */
export function levelsOf(samples: Float32Array, rate: number, fps: number): { fps: number; frames: number; rms: number[]; bands: number[][] } {
  const frames = Math.floor((samples.length / rate) * fps);
  const size = 1024;
  const edges = Array.from({ length: BANDS + 1 }, (_, band) => 40 * Math.pow(12_000 / 40, band / BANDS));
  const scale = (power: number) => Math.round(Math.min(1, Math.max(0, (10 * Math.log10(Math.max(power, 1e-12)) + 60) / 60)) * 1000) / 1000;
  const rms: number[] = [];
  const bands: number[][] = [];
  const re = new Float64Array(size);
  const im = new Float64Array(size);
  for (let index = 0; index < frames; index++) {
    const from = Math.floor((index / fps) * rate);
    const to = Math.min(samples.length, Math.floor(((index + 1) / fps) * rate));
    let sum = 0;
    for (let at = from; at < to; at++) sum += samples[at]! * samples[at]!;
    rms.push(scale(to > from ? sum / (to - from) : 0));
    // The frame's spectrum, a Hann window round its middle.
    const middle = Math.floor((from + to) / 2);
    for (let at = 0; at < size; at++) {
      const sample = samples[middle - size / 2 + at] ?? 0;
      re[at] = sample * (0.5 - 0.5 * Math.cos((2 * Math.PI * at) / (size - 1)));
      im[at] = 0;
    }
    fft(re, im);
    const row: number[] = [];
    for (let band = 0; band < BANDS; band++) {
      const low = Math.max(1, Math.floor((edges[band]! * size) / rate));
      const high = Math.max(low + 1, Math.floor((edges[band + 1]! * size) / rate));
      let power = 0;
      for (let bin = low; bin < high && bin < size / 2; bin++) power += (re[bin]! * re[bin]! + im[bin]! * im[bin]!) / ((size / 4) * (size / 4));
      row.push(scale(power / (high - low)));
    }
    bands.push(row);
  }
  return { fps, frames, rms, bands };
}

/** In-place radix-2 FFT (`re.length` a power of two). */
function fft(re: Float64Array, im: Float64Array): void {
  const n = re.length;
  for (let i = 1, j = 0; i < n; i++) {
    let bit = n >> 1;
    for (; j & bit; bit >>= 1) j ^= bit;
    j ^= bit;
    if (i < j) {
      [re[i], re[j]] = [re[j]!, re[i]!];
      [im[i], im[j]] = [im[j]!, im[i]!];
    }
  }
  for (let length = 2; length <= n; length <<= 1) {
    const angle = (-2 * Math.PI) / length;
    for (let i = 0; i < n; i += length) {
      for (let k = 0; k < length / 2; k++) {
        const wr = Math.cos(angle * k);
        const wi = Math.sin(angle * k);
        const ar = re[i + k + length / 2]!;
        const ai = im[i + k + length / 2]!;
        const tr = ar * wr - ai * wi;
        const ti = ar * wi + ai * wr;
        re[i + k + length / 2] = re[i + k]! - tr;
        im[i + k + length / 2] = im[i + k]! - ti;
        re[i + k] = re[i + k]! + tr;
        im[i + k] = im[i + k]! + ti;
      }
    }
  }
}

// ---------------------------------------------------------------- Sounds as code

/** A sound's page: `window.sound = { render(rate) }` answering its samples, a Float32Array a channel (or an AudioBuffer). */
export const SOUND_ENTRY = "sound.html";
const SOUND_RATE = 48_000;
/** Longer is a length gone wrong (milliseconds taken for seconds), not a sound: half an hour is 350 MB of samples in the page. */
const MOST_SOUND_S = 30 * 60;
/** Samples read out of the page a call: 10 s, under 3 MB of base64 (a minute of one channel is 15 MB). */
const SOUND_PART = 10 * SOUND_RATE;

/**
 * A sound effect made from its code (Sphe, Nov 11: sound effects "stored
 * separately as code", made by the agent rather than taken from the house's):
 * the folder's sound.html run in the Chrome Edit drives, shut in as an effect's
 * page is, its samples written as a WAV beside the project's media and put
 * among them, in place of the one made before so the clips playing it play the
 * new sound.
 */
export async function makeSound(app: App, projectId: string, name: string): Promise<{ media: string; duration: number }> {
  const live = app.store.get(projectId);
  if (live === null) throw new Error("no such project");
  const dir = folder(app.store, projectId, name);
  if (!fs.existsSync(join(dir, SOUND_ENTRY))) throw new Error(`effects/${name}/ has no ${SOUND_ENTRY}: write it, with window.sound = { render(rate) } answering a Float32Array a channel (or an AudioBuffer)`);
  const token = `${Date.now()}-${Math.random().toString(36).slice(2)}`;
  const url = `http://${seams.broll.pageHost(app)}${addressOf(projectId, name)}${SOUND_ENTRY}?sound=${token}`;
  const made = await inChrome<{ channels: Float32Array[] } | { error: string }>(640, 360, { owner: null, map: false }, async (page) => {
    await load(page, url, token, projectId, name);
    // Made in the page while Edit waits as long as it's working (`settle`), then read out a stretch at a time.
    await page.evaluate(`(() => {
      const made = (window.__sound = { done: null, channels: [] });
      (async () => {
        const sound = window.sound;
        if (!sound || typeof sound.render !== "function") return { error: "The page has no window.sound = { render(rate) }." };
        let channels = await sound.render(${SOUND_RATE});
        if (typeof AudioBuffer !== "undefined" && channels instanceof AudioBuffer) { const buffer = channels; channels = Array.from({ length: buffer.numberOfChannels }, (_, at) => buffer.getChannelData(at)); }
        if (channels instanceof Float32Array) channels = [channels];
        if (!Array.isArray(channels) || channels.length === 0 || !channels.every((one) => one instanceof Float32Array)) return { error: "render(rate) must answer a Float32Array a channel (or an AudioBuffer)." };
        if (channels[0].length === 0) return { error: "render(rate) answered no samples." };
        if (channels[0].length > ${MOST_SOUND_S * SOUND_RATE}) return { error: "A sound is at most ${MOST_SOUND_S / 60} minutes (this is " + Math.round(channels[0].length / ${SOUND_RATE}) + " s): its length is in seconds of samples at the rate given." };
        made.channels = channels.slice(0, 2);
        return { length: channels[0].length, count: made.channels.length };
      })().then((done) => { made.done = done; }, (error) => { made.done = { error: "render(rate) failed: " + String((error && error.stack) || error) }; });
    })()`);
    const { value: done } = await settle<{ length: number; count: number } | { error: string }>(page, "(() => ({ ...window.__edit.waiting(), done: window.__sound.done }))()", {
      stuck: (errors) => `${name}'s render(rate) never answered: its page got nowhere for ${waits.quietMs / 1000} s (no code running, nothing loading), waiting on a Promise nothing resolves${errors.length > 0 ? `: it said: ${errors.join("; ")}` : ""}`,
      endless: `${name}'s render(rate) was still working after ${waits.workingMostMs / 60_000} minutes: a loop that never ends, or work to make lighter`,
      unloaded: `${name}'s page didn't load in Chrome`,
    });
    if ("error" in done) return { value: done, warm: null };
    const channels: Float32Array[] = [];
    for (let channel = 0; channel < done.count; channel++) {
      const parts: Buffer[] = [];
      for (let at = 0; at < done.length; at += SOUND_PART) {
        const part = await page.evaluate<string>(
          `(() => { const samples = window.__sound.channels[${channel}].subarray(${at}, ${Math.min(done.length, at + SOUND_PART)}); const bytes = new Uint8Array(samples.buffer, samples.byteOffset, samples.byteLength); let out = ""; for (let at = 0; at < bytes.length; at += 32768) out += String.fromCharCode.apply(null, bytes.subarray(at, at + 32768)); return btoa(out); })()`,
        );
        parts.push(Buffer.from(part, "base64"));
      }
      // Copied into its own memory: a Buffer may start anywhere in Node's pool, where a Float32Array can't.
      const bytes = Buffer.concat(parts);
      const samples = new Float32Array(Math.floor(bytes.byteLength / 4));
      new Uint8Array(samples.buffer).set(bytes.subarray(0, samples.byteLength));
      channels.push(samples);
    }
    return { value: { channels }, warm: null };
  });
  if ("error" in made) throw new Error(`${name}: ${made.error}`);
  const channels = made.channels;
  const left = channels[0]!;
  const right = channels[1] ?? left;
  const frames = left.length;
  // 16-bit PCM, stereo, at the rate it was made.
  const wav = Buffer.alloc(44 + frames * 4);
  wav.write("RIFF", 0);
  wav.writeUInt32LE(36 + frames * 4, 4);
  wav.write("WAVEfmt ", 8);
  wav.writeUInt32LE(16, 16);
  wav.writeUInt16LE(1, 20);
  wav.writeUInt16LE(2, 22);
  wav.writeUInt32LE(SOUND_RATE, 24);
  wav.writeUInt32LE(SOUND_RATE * 4, 28);
  wav.writeUInt16LE(4, 32);
  wav.writeUInt16LE(16, 34);
  wav.write("data", 36);
  wav.writeUInt32LE(frames * 4, 40);
  const clamp = (value: number) => Math.max(-32768, Math.min(32767, Math.round((Number.isFinite(value) ? value : 0) * 32767)));
  for (let at = 0; at < frames; at++) {
    wav.writeInt16LE(clamp(left[at]!), 44 + at * 4);
    wav.writeInt16LE(clamp(right[at] ?? 0), 46 + at * 4);
  }
  const out = join(app.store.uploadsDir(projectId), "effect-sounds", `${name}-${fingerprint([wav.toString("base64")])}.wav`);
  fs.mkdirSync(join(app.store.uploadsDir(projectId), "effect-sounds"), { recursive: true });
  writeAtomic(out, wav);
  const probe = await probeFile(out);
  // The sound made before: the same media plays the new one.
  const before = live.project.media.find((media) => media.kind === "audio" && media.name === name && media.path.includes("effect-sounds"));
  if (before !== undefined) {
    await app.store.update(projectId, "agent", (project) => {
      const media = project.media.find((one) => one.id === before.id);
      if (media === undefined) return;
      media.path = out;
      media.duration = probe.duration;
      media.has_audio = true;
      delete media.cloud;
    });
    app.media.ensure(out, probe);
    return { media: before.id, duration: probe.duration };
  }
  const [, added, errors] = await importPaths(app, projectId, [out], false, "agent");
  const id = added[0];
  if (id === undefined) throw new Error(errors.join("; "));
  await app.store.update(projectId, "agent", (project) => {
    const media = project.media.find((one) => one.id === id);
    if (media !== undefined) media.name = name;
  });
  return { media: id, duration: probe.duration };
}

/** What an effect's folder says of the picture beneath it (effect_inputs.ts): an effect with one is drawn over what's below it. */
export const BENEATH_MARK = ".beneath.json";

/** The first clip of effect `name`, as what's beneath it is read (effect_inputs.ts `under`). */
function clipOf(project: Project, name: string): { track: string; start: number; duration: number } | undefined {
  const media = project.media.find((one) => one.effect === name);
  if (media === undefined) return undefined;
  const own = project.clips.find((one) => one.type === "video" && one.media === media.id);
  if (own !== undefined) return own;
  // An effect's copy in another language (languages.ts) is where the clip it plays in that language is.
  for (const language of Object.values(project.languages ?? {})) {
    for (const [clip, entry] of Object.entries(language.clips)) if (entry.media === media.id) return project.clips.find((one) => one.id === clip);
  }
  return undefined;
}

/** The other graphics on the lanes below effect `name`'s clip, within its span: what its picture of what's beneath shows. */
function graphicsBelow(project: Project, name: string): string[] {
  const clip = clipOf(project, name);
  if (clip === undefined) return [];
  const order = project.tracks.filter((one) => one.kind === "video").map((one) => one.id);
  const below = new Set(order.slice(0, Math.max(0, order.indexOf(clip.track))));
  // By id: a two-hour edit has thousands of clips, and this is asked of each graphic on the server's thread.
  const graphics = new Map(project.media.filter((one) => typeof one.effect === "string").map((one) => [one.id, one.effect as string]));
  const found = new Set<string>();
  for (const one of project.clips) {
    if (one.type !== "video" || !below.has(one.track) || one.start >= clip.start + clip.duration || one.start + one.duration <= clip.start) continue;
    const effect = graphics.get(one.media);
    if (effect !== undefined && effect !== name) found.add(effect);
  }
  return [...found];
}

/** The project's graphics, those on the lowest lanes first: each is drawn over the ones before it. */
export function lowestFirst(project: Project): string[] {
  const order = project.tracks.filter((one) => one.kind === "video").map((one) => one.id);
  const lane = (name: string) => {
    const clip = clipOf(project, name);
    return clip === undefined ? -1 : order.indexOf(clip.track);
  };
  return onTimeline(project)
    .map((name) => ({ name, lane: lane(name) }))
    .sort((a, b) => a.lane - b.lane)
    .map((one) => one.name);
}

/** Whether effect `name` draws what's beneath it. */
function drawsBeneath(store: Store, project: string, name: string): boolean {
  try {
    return fs.existsSync(join(folder(store, project, name), BENEATH_MARK));
  } catch {
    return false;
  }
}

/** The graphics below effect `name` whose render isn't of their code here yet: until they land, what's beneath it isn't what it will be. */
export function belowNotDrawn(store: Store, project: string, name: string): string[] {
  const live = store.get(project);
  if (live === null) return [];
  const below = new Set(graphicsBelow(live.project, name));
  if (below.size === 0) return [];
  return needed(store, project)
    .filter((effect) => below.has(effect.name) && !effect.fresh && effect.current !== null)
    .map((effect) => effect.name);
}

// A sheet can span hours. Follow dependencies at the requested moments only.
function graphicsAt(store: Store, project: Project, frames: readonly number[]): Set<string> {
  const shown = new Set<string>();
  const moments = new Set(frames);
  const names = new Map(project.media.map((item) => [item.id, item.effect]));
  for (const clip of project.clips) {
    if (clip.type !== "video" && clip.type !== "audio") continue;
    const name = names.get(clip.media);
    if (typeof name !== "string" || shown.has(name)) continue;
    for (const frame of moments) {
      if (clip.start <= frame && frame < clip.start + clip.duration) {
        shown.add(name);
        break;
      }
    }
  }
  return withDependencies(store, project, shown);
}

/**
 * The graphics an export of frames `range` needs: those with a clip in it, and the ones below any of them that draws
 * what's beneath it, whose picture is made from them wherever they are in its span.
 */
function graphicsIn(store: Store, project: Project, range: readonly [number, number]): Set<string> {
  const [start, end] = range;
  const graphics = new Map(project.media.filter((one) => typeof one.effect === "string").map((one) => [one.id, one.effect as string]));
  const wanted = new Set<string>();
  for (const clip of project.clips) {
    if ((clip.type !== "video" && clip.type !== "audio") || clip.start >= end || clip.start + clip.duration <= start) continue;
    const effect = graphics.get(clip.media);
    if (effect !== undefined) wanted.add(effect);
  }
  return withDependencies(store, project, wanted);
}

function withDependencies(store: Store, project: Project, wanted: Set<string>): Set<string> {
  // A set takes in what's added as it's walked: those below the ones below.
  for (const name of wanted) if (drawsBeneath(store, project.id, name)) for (const below of graphicsBelow(project, name)) wanted.add(below);
  return wanted;
}

/**
 * Of the graphics to draw (`todo`), those to start now, lowest lane first: one drawn over a graphic still to land waits
 * for it, so it's drawn once, over the finished picture. A graphic below that failed holds nothing up, and if they
 * all wait on each other (clips laid across each other's lanes) they all start.
 */
function startable<T extends { name: string; current: Effect | null }>(store: Store, project: string, todo: T[]): T[] {
  const live = store.get(project);
  if (live === null) return todo;
  const coming = new Set(todo.filter((effect) => effect.current !== null && failureOf(id(project, effect.name, effect.current.key)) === undefined).map((effect) => effect.name));
  const ready = todo.filter((effect) => !drawsBeneath(store, project, effect.name) || !graphicsBelow(live.project, effect.name).some((below) => coming.has(below)));
  const order = lowestFirst(live.project);
  return (ready.length > 0 ? ready : todo).slice().sort((a, b) => order.indexOf(a.name) - order.indexOf(b.name));
}

/** Whether a graphic above effect `name` is drawn over it: one `startable` holds back until this one has landed or failed. */
function drawnOver(app: App, project: string, name: string): boolean {
  const now = app.store.get(project)?.project;
  return now !== undefined && onTimeline(now).some((other) => other !== name && drawsBeneath(app.store, project, other) && graphicsBelow(now, other).includes(name));
}

/** The effects a project's timeline shows, by the clips of their media. */
export function onTimeline(project: Project): string[] {
  const used = new Set<string>();
  for (const clip of project.clips) {
    if ((clip.type === "video" || clip.type === "audio") && clip.media !== undefined) used.add(clip.media);
  }
  const names: string[] = [];
  const seen = new Set<string>();
  for (const media of project.media) {
    if (media.effect === undefined || media.effect === null || seen.has(media.effect)) continue;
    if (used.has(media.id)) {
      seen.add(media.effect);
      names.push(media.effect);
    }
  }
  return names;
}

// ---------------------------------------------------------------------------
// The render

/** Footage an effect's folder can hold: what its page plays. */
const FOOTAGE = /\.(mp4|m4v|mov|webm|mkv)$/i;

/**
 * Whether WebKit draws effect folder `dir` here, where it's found (webkit_page.ts), Chrome otherwise: never a map (its
 * WebGL 3D city isn't tried in WebKit yet), and on Linux never one that plays footage. WebKitGTK plays video through
 * GStreamer, which plays no H.264 without gstreamer1.0-libav (not on mandalorian, Dec 3), and what it draws of footage
 * isn't checked against Chrome's yet; such a page waited 15 s for its video, failed and was drawn in Chrome anyway.
 */
export function webkitDraws(dir: string, _map: boolean): boolean {
  if (process.platform !== "linux") return true;
  try {
    const entries = fs.readdirSync(dir, { recursive: true, encoding: "utf8" });
    const videos = entries.filter((name) => FOOTAGE.test(name));
    if (videos.length === 0) return true;
    // Ignore leftover/reference clips (e.g. ref.mp4 or call.mp4 used only to build call.wave.js) that the effect's code never references.
    const codeFiles = entries.filter((name) => /\.(?:html?|m?js)$/iu.test(name));
    if (codeFiles.length === 0) return false;
    let combined = "";
    for (const file of codeFiles) {
      const full = join(dir, file);
      if (fs.statSync(full).size <= 2 * 2 ** 20) combined += "\n" + fs.readFileSync(full, "utf8");
    }
    return !videos.some((video) => {
      const norm = video.replaceAll("\\", "/");
      const base = norm.split("/").pop() ?? norm;
      return combined.includes(norm) || combined.includes(base);
    });
  } catch {
    return false;
  }
}

/** Code files that make the page's drawing GPU work rather than canvas/CPU work. */
const GPU_DRAWING = /\b(?:webgl2?|experimental-webgl|webgpu)\b|edit-map\/map\.js|three(?:\.min)?\.js/iu;

/**
 * Whether `dir`'s page can be drawn with Chrome's software raster (`gpu: false`): never a map or a page whose code
 * asks for WebGL/WebGPU/three.js. A 2D canvas page playing footage qualifies; on Linux those are Chrome's already
 * (`webkitDraws`), and forcing software raster keeps them off the one graphics card whose driver hung under four
 * GPU Chromes (#93).
 */
export function softwareDraws(dir: string, map: boolean): boolean {
  if (map) return false;
  try {
    for (const entry of fs.readdirSync(dir, { recursive: true, encoding: "utf8" })) {
      if (!/\.(?:html?|m?js|css)$/iu.test(entry)) continue;
      const file = join(dir, entry);
      if (fs.statSync(file).size > 2 * 2 ** 20) continue;
      if (GPU_DRAWING.test(fs.readFileSync(file, "utf8"))) return false;
    }
    return true;
  } catch {
    return false;
  }
}

/** How long an effect's code has to stay unchanged before it's rendered: the agent saves a page several times a minute while it works. */
const SETTLE_MS = 6_000;
const RENDER_PROFILE = "edit-effect-render-";

/**
 * What one of a Mac's WebKit pages holds while it draws a render: edit-webkit and its page's WebContent, GPU and
 * Networking processes, 221 MB of footprint each with six drawing a hearing screen (Dec 2, an 8 GB M1 Air), and a
 * little over for a heavier page.
 */
export const WEBKIT_PAGE_BYTES = 256 * 2 ** 20;
/** The most WebKit pages one render draws in. */
export const MOST_WEBKIT_PAGES = 6;

/**
 * Pages drawing one render side by side. Every frame is the page's `seek(t)` alone, so any page draws any frame and
 * the video is the same whichever drew it (effect_renders.test.ts).
 * - Chrome: as the map shots, by the computer's memory. Two at most on Linux, where each draws through Vulkan on the
 *   one graphics card everything else there shares: four (some 56 Chrome processes with a render under way) beside
 *   the encoder, the desktop and a frame asked for filled an 8 GB card's address space, and NVIDIA's driver answers
 *   that by hanging every program that touches the card until the machine is restarted (Nov 22, mandalorian, twice
 *   in an evening: "can't alloc VA space for mapping" by the thousand, Chrome, FFmpeg and the desktop's shell stuck in
 *   the driver). A map's (one that loads edit-map) two at most: each holds a 3D city on the graphics card.
 * - A Mac's WebKit (#48, Dec 2): kenobi (8 cores, 8 GB) drew 12 hearing screens at 7 to 9 frames a second, 45
 *   minutes in all. A page draws its canvas on a core of its own process (canvas isn't the GPU process's there) and
 *   edit-webkit makes and writes each frame's PNG on another while the page draws the next, so a page keeps about two
 *   cores busy: a quarter of the cores (an 8 GB M1 Air, a hearing screen: two pages 20.1 frames a second, three 19.7,
 *   where four drew 18.6 and two 13.6 before the PNGs left the page's thread; past that the cores ran out), as many
 *   as the memory free now holds beside a gigabyte kept for the rest (`headroom.RESERVE_BYTES`), `MOST_WEBKIT_PAGES`
 *   at most, and never fewer than two.
 * - Linux's WebKit (WebKitGTK, Dec 3): two, as Chrome there. Its pages draw WebGL on the same one graphics card whose
 *   driver hung the machine under four Chromes; two already drew ten of the team's effects 1.05-2.8x faster than
 *   Chrome's two, and more weren't tried on that card.
 * A page WebKit lets down comes back as Chrome's (chrome_devtools.ts `open`): a render then opens no more pages than
 * Chrome's count (`drawAndJoin`), its memory being what that count is for.
 */
export function renderPagesFor(machine: { platform: string; cores: number; totalBytes: number; availableBytes: number; webkit: boolean; map: boolean }): number {
  const chromes = machine.platform === "linux" ? 2 : machine.totalBytes >= 16 * 2 ** 30 ? 4 : 2;
  if (machine.map) return Math.min(2, chromes);
  if (!machine.webkit || machine.platform === "linux") return chromes;
  const byCores = Math.floor(machine.cores / 4);
  const byMemory = Math.floor((machine.availableBytes - headroom.RESERVE_BYTES) / WEBKIT_PAGE_BYTES);
  return Math.max(2, Math.min(byCores, byMemory, MOST_WEBKIT_PAGES));
}

/** How many pages a render draws in here and now, and how many when they're Chrome's (tests and benches: numbers of their own). */
export const renderPages = {
  count: async (map: boolean, chrome: boolean): Promise<number> => {
    const webkitHere = !map && !chrome && devtools.webkitHooks.wanted && (await webkit.helper()) !== null;
    return pagesHere(map, webkitHere);
  },
  chromes: (map: boolean): number => pagesHere(map, false),
};

function pagesHere(map: boolean, webkit: boolean): number {
  const room = headroom.headroom();
  return renderPagesFor({ platform: process.platform, cores: room.load.cores, totalBytes: room.memory.totalBytes, availableBytes: room.memory.availableBytes, webkit, map });
}

/** An error's first line, and where it was thrown when that line says nothing more than its kind ("Error"). */
export function firstLines(error: string): string {
  const lines = error.split("\n").map((line) => line.trim()).filter((line) => line !== "");
  const first = lines[0] ?? "";
  return /^[A-Za-z]*Error:?$/.test(first) && lines[1] !== undefined ? `${first} ${lines[1]}` : first;
}

/** Where a project's renders and their frames are kept. */
function rendersDir(store: Store, project: string): string {
  return join(store.uploadsDir(project), "effect-renders");
}

/** A render that stopped because the code changed under it: it's started again for the new code. */
class Outdated extends Error {}

/** A render explicitly cancelled by the user or Stop. */
class Cancelled extends Error {}

/** A render stopped after exceeding `waits.renderMostMs` of active drawing time. */
class RenderLimit extends Error {}

/** A render found made already (here, in the cache, in the cloud) that shows nothing: drawn again here (`seesNothing`). */
class FoundEmpty extends Error {}

/**
 * Renders drawn again under the same code's key, by `id`: forced (`edit render --effect … --force`), or the video found
 * for it showed nothing. Neither brought from the cache or the cloud, nor taken as current until drawn (`needed`), and
 * put up in place of the copy there. Forgotten once placed.
 */
const redrawing = new Set<string>();

/** The most a stacked render's alpha (its lower half, video range: 16 is clear, 235 opaque) is when nothing was drawn. */
export const CLEAR_ALPHA_LUMA = 18;

/**
 * Whether a render's video shows nothing at all: stacked (see-through) and its alpha clear on every frame. Its keyframes
 * first (one every half second, decoded alone), every frame only when they're all clear. Dec 5, #87: desk-c1's render
 * after effect_picture was 15.9 s of nothing (93 KB) where look_at_effect drew it whole; it went up to the cloud, the
 * desktop vanished from the timeline, and the next renders brought the same empty copy back down.
 */
export async function seesNothing(path: string): Promise<boolean> {
  const brightest = async (keyframes: boolean): Promise<number | null> => {
    const said = new TextDecoder().decode(
      await tools.run([tools.ffmpeg(), "-hide_banner", "-loglevel", "error", ...(keyframes ? ["-skip_frame", "nokey"] : []), "-i", path, "-vf", "crop=iw:ih/2:0:ih/2,signalstats,metadata=print:key=lavfi.signalstats.YMAX:file=-", "-f", "null", "-"], { background: true }),
    );
    let most: number | null = null;
    for (const match of said.matchAll(/YMAX=(\d+)/gu)) most = Math.max(most ?? 0, Number(match[1]));
    return most;
  };
  const keys = await brightest(true);
  if (keys === null || keys > CLEAR_ALPHA_LUMA) return false;
  const all = await brightest(false);
  return all !== null && all <= CLEAR_ALPHA_LUMA;
}

/** Waits for an effect's code to stay the same for `SETTLE_MS` (at most ten minutes of changes). */
async function settled(app: App, project: string, name: string): Promise<void> {
  const until = Date.now() + 10 * 60_000;
  let before = "";
  while (Date.now() < until) {
    const live = app.store.get(project);
    if (live === null) return;
    const now = keyOf(app.store, project, folder(app.store, project, name), frameOf(live.project));
    if (now === before) return;
    before = now;
    await Bun.sleep(SETTLE_MS);
  }
}

/** One effect's render: what it's for and how far it's got. */
/** What went wrong while WebKit loaded or drew a render's page (`inWebKit`): drawn again in Chrome. */
const webkitFailures = new WeakSet<object>();

/** `work` (loading or drawing a render's pages), whose failure, when they're WebKit's, is marked as WebKit's. */
async function inWebKit<T>(render: Render, work: () => Promise<T>): Promise<T> {
  try {
    return await work();
  } catch (error) {
    const theirs = !(error instanceof Outdated || error instanceof Cancelled || error instanceof RenderLimit || error instanceof DiskShort || error instanceof NetworkDown);
    if (render.webkit === true && theirs && typeof error === "object" && error !== null) webkitFailures.add(error);
    throw error;
  }
}

interface Render {
  project: string;
  /** Its project's name, for a render waiting behind it. */
  title: string;
  name: string;
  key: string;
  /** Frames drawn of all of them (0 until its length is known). */
  drawn: number;
  frames: number;
  done: Promise<void>;
  /** A map's page (edit-map): far slower to draw, so timed apart. */
  map?: boolean;
  /** When this run began drawing, and the frames it had then (a render cut short goes on from them): its own speed. */
  began?: number;
  from?: number;
  /** Its frames drawn and joined, its video being put in place (the slot given up): under way, not waiting. */
  placing?: boolean;
  /** Where it is in plain words: preparing (its video looked for, its pages opened), queued, rendering, or placing. */
  phase?: "preparing" | "queued" | "rendering" | "placing";
  /** When a frame last finished (or drawing last started): a rendering with none for minutes reads as stalled, not moving. */
  progressedAt?: number;
  /** Why the machine-wide scheduler holds it out of the slot now (memory or the heavy-work budget), when it does. */
  heldWhy?: string;
  /** Its time with the slot and its time waiting for it (ms), across its turns. */
  spent: number;
  queued: number;
  /** Active frame-drawing time counted toward `waits.renderMostMs` (never queue or placement time). */
  limitMs: number;
  /** Automatic resumes after the drawing limit, and the frame count the last one began at. */
  limitResumes?: number;
  limitAt?: number;
  /** Why it gave its last turn up and when (cleared as its next begins): said while it waits (`graphicsWait`, `edit jobs`). */
  gaveWay?: { at: number; to: string };
  /** Frames it drew itself across its turns (not found drawn), for its speed. */
  made: number;
  /** Explicitly cancelled via `cancelRender`. */
  cancelled?: boolean;
  /** Its pages are this Mac's WebKit (webkit_page.ts); `chrome`: it failed there, so it's drawn in Chrome from then on. */
  webkit?: boolean;
  chrome?: boolean;
  /** Its video was drawn and joined by this render (not found made already, here, in the cache or in the cloud). */
  drew?: boolean;
  /** What its completed result says of how it was drawn (a map's tiles, its renderer), kept after `renders` lets it go. */
  note?: string;
  /** A map's quality reports across its turns (the pages are new each turn). */
  mapReports?: MapReport[];
  /** Immediately stops active capture processes and Chromes for this render. */
  abort?: () => void;
  /** Its job in the timings (trace.ts): `edit timeline effect:<project>:<name>`. */
  span?: trace.Span;
}

const renders = new Map<string, Render>();
/** Completed renders' notes (a map's tile coverage and renderer), by render id, for `renderStates` after the render leaves `renders`. */
const renderNotes = new Map<string, string>();

function noteRender(key: string, note: string | undefined): void {
  if (note === undefined || note === "") return;
  renderNotes.set(key, note);
  if (renderNotes.size > 500) renderNotes.delete(renderNotes.keys().next().value!);
}

/** The render drawing now (the slot's), for a render waiting behind it to say whose it waits for. */
let holding: Render | null = null;
/** Callbacks waiting for `holding` to finish its active turn (e.g. map looks waiting behind an active map render). */
let holdingWaiters: (() => void)[] = [];

function notifyHoldingFree(): void {
  const waiting = holdingWaiters;
  holdingWaiters = [];
  for (const resolve of waiting) resolve();
}

async function waitBehindMapRender(): Promise<void> {
  while (holding !== null && holding.map === true) {
    await new Promise<void>((resolve) => holdingWaiters.push(resolve));
  }
}

/**
 * Cancels active or queued effect renders for `project` (or one effect `name`), immediately closing its
 * Chromes and killing its frame-capture processes. Returns how many renders were cancelled.
 */
export function cancelRender(project: string, name?: string): number {
  let count = 0;
  for (const render of renders.values()) {
    if (render.project !== project) continue;
    if (name !== undefined && render.name !== name) continue;
    if (render.cancelled) continue;
    render.cancelled = true;
    render.abort?.();
    count += 1;
  }
  if (name === undefined) {
    const waiting = settling.get(project);
    if (waiting !== undefined) {
      clearTimeout(waiting);
      settling.delete(project);
    }
  }
  return count;
}

/** A render under way: drawing now, or its video being put in place. */
const underWay = (render: Render) => render === holding || render.placing === true;

/**
 * What's rendering on this Mac, the one drawing first, then those waiting
 * their turn (each "<project>'s <name> effect"): empty when nothing is. The
 * keep-awake's, so the Mac stays awake while an effect renders.
 */
export function drawing(): string[] {
  return [...renders.values()].sort((a, b) => Number(underWay(b)) - Number(underWay(a))).map((render) => `${render.title}'s ${render.name} effect`);
}

/** Projects with a render in this run's memory (queued, held or drawing): cheap for waits that needn't scan every timeline. */
export function renderingProjects(): string[] {
  return [...new Set([...renders.values()].map((render) => render.project))];
}

/**
 * What an export of `project` waiting on its effects is waiting for, in a few
 * words: the render drawing and how far it is, or the one it waits behind;
 * null when none of its renders is under way.
 */
export function renderingLine(project: string, only?: ReadonlySet<string>): string | null {
  const own = [...renders.values()].filter((render) => render.project === project && (only === undefined || only.has(render.name)));
  if (own.length === 0) return null;
  const now = own.find(underWay) ?? own[0]!;
  const ahead = holding;
  if (!underWay(now) && ahead !== null) return ahead.project === project ? `waiting behind the ${ahead.name} effect's render` : `waiting behind the render for ${ahead.title}`;
  const more = own.length > 1 ? ` (then ${own.length - 1} more)` : "";
  return now.frames > 0 ? `rendering the ${now.name} effect · ${now.drawn} of ${now.frames} frames${more}` : `rendering the ${now.name} effect${more}`;
}

/**
 * The effects an export waits on, by project: those that weren't rendered
 * from their code as it is when the export was asked for (`noteWait`), so
 * its steps say "Graphic 3 of 5", and never count the ones that were ready.
 */
const waitedOn = new Map<string, string[]>();

/** The graphics an export of part of a project waits on, by project: its row names those alone (`waitLine`). */
const waitScope = new Map<string, ReadonlySet<string>>();

/** An export of `project` is asked for (of frames `range`, or all of it): what it waits on is what isn't rendered now (nothing: none). */
export function noteWait(app: App, project: string, range?: readonly [number, number] | null): void {
  const live = app.store.get(project);
  const only = range === undefined || range === null || live === null ? undefined : graphicsIn(app.store, live.project, range);
  const names = needed(app.store, project)
    .filter((effect) => !effect.fresh && (only === undefined || only.has(effect.name)))
    .map((effect) => effect.name);
  if (names.length === 0) waitedOn.delete(project);
  else waitedOn.set(project, names);
  if (only === undefined) waitScope.delete(project);
  else waitScope.set(project, only);
}

/** What an export of `project` waiting on its graphics is waiting for: `renderingLine`, of the graphics in its range. */
export function waitLine(project: string): string | null {
  return renderingLine(project, waitScope.get(project));
}

/** One graphic an export waits on, as its steps say it. */
export interface Graphic {
  name: string;
  /** Its first frame on the timeline, and the edit's frames a second. */
  at: number;
  fps: number;
  map: boolean;
  sound: boolean;
  state: "done" | "current" | "waiting";
  frames: number;
  drawn: number;
  /** This render's own frames a second, once it has drawn a few seconds' worth. */
  rate: number | null;
}

/** What's needed of a project's effects changes only with its code or timeline: read again at most every few seconds by the steps, which are asked every second. */
const neededLately = new Map<string, { at: number; effects: ReturnType<typeof needed>; maps: Set<string> }>();

/**
 * The graphics an export of `project` waits on (`noteWait`), in the order
 * they're done: rendered, the one drawing, then the rest by their place on
 * the timeline. Empty when it waits on none.
 */
export function graphicsOf(app: App, project: string, now = Date.now()): Graphic[] {
  const names = waitedOn.get(project);
  const live = app.store.get(project);
  if (names === undefined || live === null) return [];
  let known = neededLately.get(project);
  if (known === undefined || now - known.at > 3000) {
    const effects = needed(app.store, project);
    const maps = new Set<string>();
    for (const effect of effects) {
      try {
        if (fs.readFileSync(join(folder(app.store, project, effect.name), ENTRY), "utf8").includes("edit-map/map.js")) maps.add(effect.name);
      } catch {
        // Not on this computer: a page, as far as anyone knows.
      }
    }
    known = { at: now, effects, maps };
    neededLately.set(project, known);
  }
  const fps = rateOf(live.project);
  const out: Graphic[] = [];
  for (const name of names) {
    const effect = known.effects.find((one) => one.name === name);
    // Taken off the timeline since: nothing waits on it.
    if (effect === undefined) continue;
    const clip = live.project.clips.filter((one) => (one.type === "video" || one.type === "audio") && one.media === effect.media.id).sort((a, b) => a.start - b.start)[0];
    const running = [...renders.values()].find((render) => render.project === project && render.name === name);
    const current = running !== undefined && underWay(running);
    const frames = running !== undefined && running.frames > 0 ? running.frames : Math.max(1, Math.ceil(effect.media.duration * fps - 1e-6));
    const drawn = running?.drawn ?? 0;
    const ran = current && running.began !== undefined ? (now - running.began) / 1000 : 0;
    const rate = current && ran >= 3 && drawn - (running.from ?? 0) >= 3 ? (drawn - (running.from ?? 0)) / ran : null;
    out.push({ name, at: clip?.start ?? 0, fps, map: known.maps.has(name) || running?.map === true, sound: effect.media.kind === "audio", state: effect.fresh ? "done" : current ? "current" : "waiting", frames, drawn: Math.min(drawn, frames), rate });
  }
  const rank = { done: 0, current: 1, waiting: 2 } as const;
  return out.sort((a, b) => rank[a.state] - rank[b.state] || a.at - b.at);
}

/** Why a render failed, by what can be done about it. */
type Failure = "code" | "passing" | "network" | "disk";

/**
 * What Edit adds to a page's error naming WebGL when this browser gives a fresh canvas none (`withWebgl`): this
 * computer's, never the effect's code (Nov 25, Boyfriends on mandalorian under WSL: Chrome's WebGL found no graphics
 * card, and the agent, told to fix its code, drew the three 3D date maps as flat 2D titles instead). The page's words
 * alone aren't it: a canvas asked for "webgl" after "2d" gets none on any computer.
 */
const NO_WEBGL = "(this computer's browser has no WebGL)";

/** What the agent is told when this computer's browser couldn't start WebGL: what's there stays, and it waits on Edit. */
export const NO_WEBGL_LINE =
  "THIS COMPUTER'S BROWSER COULDN'T START WEBGL: nothing in the effect's code to fix, and no other look in its place. If you changed its code, put it back exactly as it was: the render Edit kept of that code then plays again, without being drawn. Leave its clips on the timeline as they are, report_problem, and say it's FAILED in your summary: Edit's to fix, and the change waits on it.";

/** Whether `said` is the browser's WebGL not starting, as Edit found it (`NO_WEBGL`, `withWebgl`). */
export function noWebgl(said: string): boolean {
  return said.includes(NO_WEBGL);
}

/** A map page's words for 3D tiles timing out or failing on a busy computer (effect_map.html). */
const STARVED_TILES = /tiles stopped coming|tiles didn't come|map's tiles failed/iu;

/** What the agent is told when a map look failed because tiles were starved on a busy computer: never a black render. */
export const STARVED_TILES_LINE =
  "THE MAP'S 3D TILES WERE STARVED OR TIMED OUT (this computer or the connection was busy): this is NOT a black render and NOT a bug in the map's code. Do NOT remove the map from the timeline or rewrite it as a 2D graphic; leave it as it is and look again once other renders or heavy work finish.";

/** Whether `said` is a map's 3D tiles timing out or failing to load (`effect_map.html`). */
export function starvedTiles(said: string): boolean {
  return STARVED_TILES.test(said);
}

/** Asked in the page: whether this browser gives a fresh canvas WebGL at all (the context let go at once). */
const HAS_WEBGL = `(() => { try { const gl = document.createElement("canvas").getContext("webgl2") || document.createElement("canvas").getContext("webgl"); if (gl && gl.getExtension) gl.getExtension("WEBGL_lose_context")?.loseContext(); return !!gl; } catch { return false; } })()`;

/** A page's words for a WebGL context not made (CesiumJS's, three.js's, Chrome's own): what `withWebgl` then asks about. */
const NO_CONTEXT = /WebGL, but initialization failed|Error creating WebGL context|WebGL (?:isn't|is not) (?:available|supported)|could not create a WebGL/iu;

/**
 * A page's errors, those of a WebGL context not made (`NO_CONTEXT`) marked as this computer's (`NO_WEBGL`) when the
 * browser gives a fresh canvas none either: both, so neither the page's words (a canvas asked for "webgl" after "2d")
 * nor its other errors naming WebGL ("WebGLRenderer is not defined", its code's) are taken for the computer's.
 */
async function withWebgl(page: devtools.Page, errors: string[]): Promise<string[]> {
  const context = (error: string) => NO_CONTEXT.test(error) && !noWebgl(error);
  if (!errors.some(context)) return errors;
  const has = await page.evaluate<boolean>(HAS_WEBGL, 5_000).catch(() => true);
  return has ? errors : errors.map((error) => (context(error) ? `${error} ${NO_WEBGL}` : error));
}

/** A page held up by the network, not its code: Edit's relay unreachable, its requests through Edit hanging or failing. */
export class NetworkDown extends Error {}

/**
 * Renders that failed, by project, effect and code version: not tried again
 * until the code changes, or for `FAILED_RETRY_MS` (a map's page reaches the
 * network: tiles or a place that timed out once may load the next time, and an
 * export shouldn't stop on that failure until Edit restarts). `said` is what
 * went wrong (the agent's and the log's), `told` what a person is told.
 */
const failed = new Map<string, { said: string; told: string; at: number; kind: Failure; until: number }>();
const FAILED_RETRY_MS = 5 * 60_000;

/** Why a render failed, while that still stands. */
function failureOf(render: string): { said: string; told: string; kind: Failure } | undefined {
  const found = failed.get(render);
  if (found === undefined) return undefined;
  if (Date.now() < found.until) return found;
  failed.delete(render);
  return undefined;
}
/**
 * Renders that failed for their code's sake that the agent hasn't been told
 * of, by render (`id`): what went wrong. A render starts seconds after the
 * code settles, mostly after the turn that wrote it has ended, so the agent
 * hears of it with the person's next message (`untoldFailures`), or by
 * looking at the effect; once either way.
 */
const untold = new Map<string, string>();
const settling = new Map<string, ReturnType<typeof setTimeout>>();
/** Extra software-only render slots this machine can afford beside the GPU-capable one: multi-core and 16 GB or more. */
export function softwareRenderSlots(machine: { cores: number; totalBytes: number } = { cores: os.cpus().length, totalBytes: os.totalmem() }): number {
  if (machine.cores >= 24 && machine.totalBytes >= 32 * 2 ** 30) return 2;
  return machine.cores >= 12 && machine.totalBytes >= 16 * 2 ** 30 ? 1 : 0;
}

/**
 * One GPU-capable render draws at a time, renders taking turns at a chunk's end (render_turns.ts). A turn is five
 * minutes, so most renders finish in theirs: at 30 s (Nov 26, mandalorian, five projects rendering) each drew a chunk
 * or two, gave way, waited some 23 min and loaded its pages again, and four compilations' 130 effects went at one or
 * two a quarter hour. A render an export or a tool waits on still goes ahead at the next chunk's end. On a machine
 * with cores and memory to spare, one software-drawn render may draw beside it (`softwareRenderSlots`).
 */
export const turnHooks: TurnHooks = { sliceMs: 5 * 60_000, ageMs: 5 * 60_000, softwareSlots: softwareRenderSlots(), now: () => Date.now() };
const turns = new Turns(turnHooks, () => new Outdated());
scheduler.onSchedulerChange(() => turns.poke());
/** Effects someone waits on now (an export, a tool), by `project/name`, and how many wait: their renders go first. */
const waitedFor = new Map<string, number>();
/** Renders asked for so far: each one's place among its project's (`order`). */
let asks = 0;

/** Someone waits on effect `name`'s render until the answer is called. */
function waitOn(project: string, name: string): () => void {
  const at = `${project}/${name}`;
  waitedFor.set(at, (waitedFor.get(at) ?? 0) + 1);
  let done = false;
  return () => {
    if (done) return;
    done = true;
    const left = (waitedFor.get(at) ?? 1) - 1;
    if (left > 0) waitedFor.set(at, left);
    else waitedFor.delete(at);
  };
}

/**
 * How long a render someone waits on (an export, a tool) gives way to a play before each chunk and before it's put in
 * (Nov 20). Nobody waits on it: it waits for nothing to play and nobody to wait on footage (`playing.whenIdle`), as
 * before. Waited on, that froze an export's graphic at "40 of 300 frames" for as long as anything played, or for hours
 * while a cloud project's footage was still coming down (its page renews `holdLink` every 3 s), and the export failed
 * at 20 minutes. Now footage waited on doesn't stop it at all, and a play gets the machine for up to this long between
 * its chunks: a chunk is a few seconds' drawing, so the export's graphic keeps going at about half speed through a play
 * and the play stays smooth between. Ends at this time or when the play stops.
 */
export const PLAY_FIRST_MS = { value: 5_000 };

/** A play (and footage waited on) first, as long as nobody waits on `project`'s effect `name`; then a play, for a few seconds at most. */
async function giveWayToPlay(project: string, name: string): Promise<void> {
  const waited = () => waitedFor.has(`${project}/${name}`);
  if (!waited()) await playing.whenIdle(waited);
  if (!waited()) return;
  const until = Date.now() + PLAY_FIRST_MS.value;
  await playing.whenNotPlaying(() => Date.now() >= until);
}

const seconds = (ms: number) => `${(ms / 1000).toFixed(1)} s`;
const id = (project: string, name: string, key: string) => `${project}/${name}/${key}`;

/** Six letters for a render's job id (`render-<effect>-<letters>`), as trace.ts makes its own. */
function letters(): string {
  const alphabet = "abcdefghijkmnpqrstuvwxyz23456789";
  return [...crypto.getRandomValues(new Uint8Array(6))].map((byte) => alphabet[byte % alphabet.length]).join("");
}

/** Renders waiting for the slot now, each with the jobs of the renders that held it meanwhile (its wait's `behind`). */
const slotWaits = new Set<Set<string>>();

/**
 * `work` told as stage `name` of the current span (with `wait`, all of it waiting) only when it took a millisecond or
 * more, or failed: the steps before a render that are nearly always nothing (fonts read, no code to bring, keys as they
 * were) don't fill every round of every timeline. What it does meanwhile is under the current span.
 */
export async function ifItTook<T>(name: string, work: () => Promise<T>, wait = false): Promise<T> {
  const under = trace.current();
  const began = performance.now();
  try {
    const value = await work();
    const took = performance.now() - began;
    if (under !== null && !under.ended && took >= 1) under.record(name, took, "ok", undefined, undefined, wait ? took : 0);
    return value;
  } catch (error) {
    if (under !== null && !under.ended) under.record(name, performance.now() - began, trace.cancelled(error) ? "cancelled" : "failed", diag.messageOf(error));
    throw error;
  }
}

/** Why a render's stage ended short of done without failing: its code changed, a cancel, or not this computer's to put in. */
function endedShort(error: unknown): string | null {
  if (error instanceof Outdated) return "its code changed";
  if (error instanceof Cancelled) return "cancelled";
  if (error instanceof NotHeldHere) return `not put in here: ${error.message}`;
  return trace.cancelled(error) ? diag.messageOf(error) : null;
}

/**
 * `work` as a stage (with `wait`, a wait) of the current span, as trace.ts `step`/`wait`, but a render that ended
 * short (`endedShort`) is said cancelled, never failed, and never in the log. With no current span it just runs.
 */
async function stage<T>(name: string, work: () => Promise<T> | T, options: trace.Options & { wait?: boolean } = {}): Promise<T> {
  const under = trace.current();
  if (under === null) return work();
  const span = options.wait === true ? under.waitSpan(name, options) : under.child(name, options);
  try {
    const value = await trace.within(span, work);
    span.end();
    return value;
  } catch (error) {
    const short = endedShort(error);
    span.end(short === null ? "failed" : "cancelled", short ?? diag.messageOf(error));
    throw error;
  }
}

/** The disk can't hold a render: said as how much to free. */
class DiskShort extends Error {
  constructor(readonly short: number) {
    super(diskFull(short));
  }
}

/**
 * What kind of failure a render's is. Chrome not starting or going away, a
 * call timing out and a map losing its drawing are the computer's state at
 * that moment (`passing`): tried again at once. The disk running out is the
 * person's to fix. The rest is the page's code.
 */
export function failureKind(error: unknown): Failure {
  if (error instanceof DiskShort || outOfSpace(error)) return "disk";
  if (error instanceof NetworkDown) return "network";
  const said = diag.messageOf(error);
  // The map helper's own words for tiles that hang or fail (effect_map.html), and the relay's when it can't be reached.
  if (/could not reach Edit's relay|asked for and unanswered|Edit's server didn't answer/.test(said)) return "network";
  // Its frames not joining is the encoder's moment (NVENC refusing a session while the card is shared), never the
  // page's code: its frames were drawn (Nov 22, the trial server: every render for five minutes "failed at encoding",
  // told the agent to fix its effect, and the same command worked by hand two minutes on).
  // The browser's WebGL not starting is this computer's: tried again as Edit tries any passing failure, never the code's.
  if (noWebgl(said)) return "passing";
  if (/Chrome didn't start|Chrome has no page|Chrome's connection|Chrome closed|timed out|lost its drawing|didn't load in Chrome|Chrome drew nothing|needs Google Chrome|frames didn't join into a video/.test(said)) return "passing";
  return "code";
}

/** What a person is told of an effect's render that failed: the effect, and what to do. */
function toldOf(name: string, kind: Failure, error: unknown): string {
  // Edit draws it again by itself once there's room (`FAILED_RETRY_MS`), as the working copy and exports go on.
  if (kind === "disk") return `The disk is too full to draw the ${name} effect: ${error instanceof DiskShort ? `free about ${Math.max(1, Math.ceil(error.short / 1e9))} GB` : "make room"}, and Edit draws it by itself.`;
  if (kind === "passing") return `The ${name} effect couldn't render just now: press Retry.`;
  if (kind === "network") return `The ${name} effect couldn't render while the connection was down. It renders again by itself once it's back.`;
  return `The ${name} effect didn't render: ask the agent to fix the ${name} effect.`;
}

/** The effects on a project's timeline, each with its media, its code now (null: not on this computer) and whether its render is that code's. */
export function needed(store: Store, project: string): { name: string; media: Media; current: Effect | null; fresh: boolean }[] {
  const live = store.get(project);
  if (live === null) return [];
  const effects = list(store, project);
  const out: { name: string; media: Media; current: Effect | null; fresh: boolean }[] = [];
  for (const name of onTimeline(live.project)) {
    const media = live.project.media.find((one) => one.effect === name)!;
    const current = effects.find((one) => one.name === name) ?? null;
    // Made on another computer: whatever it rendered there is what there is. A forced redraw of the same code leaves
    // the render already in the edit current until its replacement has fully landed (`redrawing` only makes the pipeline
    // draw it again rather than reuse it), so a failed try never leaves a good effect counted unrendered (#147).
    const fresh = current === null ? media.effect_key !== undefined && media.effect_key !== null : sameCode(project, name, media.effect_key, current);
    out.push({ name, media, current, fresh });
  }
  return out;
}

/**
 * Keys found (`bringDown`) to name the code here: a render saved under a key
 * of another computer's (before Nov 16 a key had the files' times), its
 * version in V2's cloud the same files as this folder. By `project/name/key`,
 * the code's key here.
 */
const alike = new Map<string, string>();

/** Whether a render saved as `key` is of effect `name`'s code here: its key now, its key from before Nov 16, or one found to be the same files. */
function sameCode(project: string, name: string, key: string | null | undefined, current: Effect): boolean {
  if (typeof key !== "string") return false;
  return key === current.key || key === current.old || alike.get(`${project}/${name}/${key}`) === current.key;
}

/** Whether a version's files (V2's cloud) are the code here: what Edit makes again from the timeline is neither's. */
function sameFiles(files: agentLibrary.File[], code: { path: string; sha256: string }[]): boolean {
  const theirs = files.filter((file) => isCode(file.path)).sort((x, y) => (x.path < y.path ? -1 : x.path > y.path ? 1 : 0));
  return theirs.length === code.length && theirs.every((file, at) => file.path === code[at]!.path && file.sha256 === code[at]!.sha256);
}

/** The folder here was just fetched as the version render `rendered` was made of: that render is of this code (`alike`). */
function sameFilesHere(store: Store, project: string, name: string, rendered: string, frame: { width: number; height: number; fps: number }): void {
  const dir = folder(store, project, name);
  alike.set(`${project}/${name}/${rendered}`, codeKey(codeIn(dir), frame, fontsUsed(store, project, dir)));
}

/**
 * Whether effect `name`'s render on the timeline is of its code here (what's
 * beneath it is then taken as what it was drawn over: effect_inputs.ts).
 */
export function rendersItsCode(store: Store, project: string, name: string): boolean {
  const effect = needed(store, project).find((one) => one.name === name);
  return effect !== undefined && effect.current !== null && effect.fresh;
}

/**
 * Whether this computer is the one editing `project`: its own project (only
 * on this computer), or the cloud's with its lock held here, taken or renewed
 * since Edit started, and someone working on it here, not only having it open
 * to look (cloud_projects.ts `Entry.backgroundRefusal`, #43). Another
 * computer's edit is never written from here by what Edit does by itself, and
 * neither is the cloud's signed out: until Dec 1 a cloud project counted as
 * this computer's whenever it was signed out, so kenobi, restarted signed
 * out, rendered SMART Cops' graphics, saved them into it, and took its lock
 * from mandalorian on signing in, while mandalorian exported it (#35).
 */
function editingHere(app: App, project: string): boolean {
  try {
    return cloudProjects.cloudOf(app)?.holdsHere(project) ?? true;
  } catch {
    return true;
  }
}

/**
 * Someone here waits on `project`'s graphics (an export, a look): it's worked on here from now, its lock taken when
 * nobody holds it, so what's rendered lands in it with no window open (cloud_projects.ts `askedHere`, Dec 4).
 */
async function askedHere(app: App, project: string): Promise<void> {
  let cloud: ReturnType<typeof cloudProjects.cloudOf>;
  try {
    cloud = cloudProjects.cloudOf(app);
  } catch {
    // No cloud here (tests): every project is this computer's.
    return;
  }
  await cloud?.askedHere(project);
}

/** Exports and explicit render asks here waiting on a project's graphics, by project: each keeps a lock taken for them (`waitingHere`). */
const exportWaits = new Map<string, number>();

/**
 * Whether an export or explicit render ask here waits on `project`'s graphics: Edit's own work that keeps its lock while
 * it does (serve.ts's `busy.registerProjectWork`), so a lock taken for it isn't let go before its first render is under way.
 */
export function waitingHere(project: string): boolean {
  return (exportWaits.get(project) ?? 0) > 0;
}

/**
 * Renders saved under a key that names the code here another way (from
 * before Nov 16, or found the same files as their version in V2's cloud): the
 * key written as this computer's, nothing drawn again. Only on the computer
 * editing the project.
 */
async function rekey(app: App, project: string): Promise<void> {
  if (!editingHere(app, project)) return;
  const moved = new Map(needed(app.store, project).filter((effect) => effect.fresh && effect.current !== null && effect.media.effect_key !== effect.current.key).map((effect) => [effect.name, { from: effect.media.effect_key, to: effect.current!.key }]));
  if (moved.size === 0) return;
  await app.store.update(
    project,
    "effects",
    (edited) => {
      let changed = false;
      for (const media of edited.media) {
        const move = media.effect === undefined || media.effect === null ? undefined : moved.get(media.effect);
        if (move === undefined || media.effect_key !== move.from) continue;
        media.effect_key = move.to;
        changed = true;
      }
      return changed;
    },
    undefined,
    { background: true },
  );
}

/**
 * Renders an effect's code as it is now, unless it's rendered already or
 * under way: the frames drawn in several pages at once (`renderPagesFor`), kept on disk as
 * they land (a render cut short goes on from them), joined into a video, and
 * that put in place of the still. Answers when it's in place. A failure that
 * was the computer's at that moment (`passing`) is tried again once at once;
 * one that stands is said with the effect's name and what to do, and the
 * render is started again when that stops standing (unless it's the code's,
 * which waits for the code to change).
 */
export function renderNow(app: App, project: string, name: string): Promise<void> {
  const dir = folder(app.store, project, name);
  const live = app.store.get(project);
  if (live === null) return Promise.reject(new Error("no such project"));
  const key = keyOf(app.store, project, dir, frameOf(live.project));
  const running = renders.get(id(project, name, key));
  if (running !== undefined) return running.done;
  let failure = failureOf(id(project, name, key));
  // The computer's moment, with someone waiting on it now (an export, a tool): tried again for them, not refused until
  // its own try comes (Nov 22: an export after a render the encoder failed refused "ask the agent to fix").
  if (failure !== undefined && failure.kind === "passing" && waitedFor.has(`${project}/${name}`)) {
    failed.delete(id(project, name, key));
    failure = undefined;
  }
  if (failure !== undefined) return Promise.reject(new Error(failure.told));
  // Said in the log as it starts (#107): nothing said the title card was drawn in a plain serif.
  const missingFonts = fontsMissing(app.store, project, name);
  if (missingFonts.length > 0) diag.warn("effects", `${project}: ${name} is rendered with fonts it names and hasn't, in a stand-in: ${missingFonts.join(", ")}`);
  const render: Render = { project, title: live.project.name, name, key, drawn: 0, frames: 0, done: Promise.resolve(), spent: 0, queued: 0, limitMs: 0, made: 0, phase: "preparing" };
  // Its place among its project's renders, kept across the turns it gives way between (render_turns.ts `order`, #73).
  const order = ++asks;
  const since = Date.now();
  // Its job in the timings (trace.ts), under what waits on it now (an export's wait, a tool call's), if anything; its
  // key is the one `edit jobs` lists it by.
  const job = trace.job("render", "effect render", { id: `render-${name}-${letters()}`, key: `effect:${project}:${name}`, subject: project, title: live.project.name, quiet: true, attrs: { effect: name } });
  render.span = job;
  let tries = 0;
  /** Its job ended as the render did, with its frames and speed. */
  const finish = (outcome: trace.Outcome, reason?: string) => {
    if (render.frames > 0) job.set({ frames: render.frames });
    if (render.made > 0) job.set({ drawn: render.made, fps: Math.round((render.made / Math.max(render.spent / 1000, 1e-3)) * 10) / 10 });
    if (tries > 1) job.set({ tries });
    job.end(outcome, reason);
  };
  // Dropped before it draws when cancelled or its code (or what it's given from the timeline) changed while it waited.
  const stale = () => {
    if (render.cancelled) return true;
    const now = app.store.get(project);
    return now !== null && keyOf(app.store, project, dir, frameOf(now.project)) !== key;
  };
  const urgent = () => waitedFor.has(`${project}/${name}`);
  const active = () => workedOnHere(app, project);
  const software = () => {
    try {
      const map = fs.readFileSync(join(dir, ENTRY), "utf8").includes("edit-map/map.js");
      return process.platform === "linux" && !webkitDraws(dir, map) && softwareDraws(dir, map);
    } catch {
      return false;
    }
  };
  const heavyId = `render:${project}:${name}`;
  const heldBack = () => {
    const why = scheduler.holdRender(app.store.home, turnsRunning(app), urgent(), heavyId, project);
    render.heldWhy = why ?? undefined;
    return why;
  };
  const once = () => trace.within(job, async () => {
    tries += 1;
    // Made already, here or on another computer: brought in before it waits for the slot, so a download never holds up
    // another render or counts as one someone waits on (`fetchMade`, #48).
    const made = await stage("made already", () => fetchMade(app, render), { silent: true });
    // Turns with the slot until its frames are drawn and joined: it gives way at a chunk's end to another project's render
    // that goes first, and goes on from its chunks when its turn comes again.
    for (let turn = 1; !made; turn++) {
      if (render.cancelled) throw new Cancelled();
      // Its wait said with the renders it waited behind (their jobs), and whether someone waited on it meanwhile. Said in
      // the log when it's 2 s or more, as "starts after … in the queue" was.
      const behind = new Set<string>();
      if (holding?.span !== undefined) behind.add(holding.span.id);
      slotWaits.add(behind);
      const mine = await stage(
        "the render slot",
        async () => {
          try {
            render.phase = "queued";
            return await turns.take({ project, urgent, stale, active, software: software(), order, heldBack });
          } finally {
            slotWaits.delete(behind);
            const ids = [...behind];
            trace.attrs({ turn, ...(ids.length === 0 ? {} : { behind: `${ids.slice(0, 4).join(" ")}${ids.length > 4 ? ` and ${ids.length - 4} more` : ""}` }), ...(urgent() ? { waited_on: true } : {}) });
          }
        },
        { wait: true },
      );
      if (render.cancelled) {
        mine.release();
        throw new Cancelled();
      }
      holding = render;
      render.phase = "preparing";
      render.gaveWay = undefined;
      scheduler.noteHeavy({ id: heavyId, kind: "render", project, label: `rendering ${live.project.name}'s ${name} effect`, since_ms: Date.now() });
      for (const waiting of slotWaits) waiting.add(job.id);
      render.queued += mine.waited;
      const began = Date.now();
      let gaveWay: boolean;
      render.began = undefined;
      render.from = undefined;
      try {
        gaveWay = await stage("turn with the slot", () => drawIn(app, render, mine), { silent: true, attrs: { turn, from: render.drawn } });
      } finally {
        render.spent += Date.now() - began;
        if (render.began !== undefined && render.from !== undefined) render.made += Math.max(0, render.drawn - render.from);
        holding = null;
        scheduler.clearHeavy(heavyId);
        notifyHoldingFree();
        mine.release();
      }
      if (!gaveWay) break;
      const forOwn = [...renders.values()].some((other) => other !== render && other.project === project && waitedFor.has(`${project}/${other.name}`));
      const held = heldBack();
      render.gaveWay = { at: Date.now(), to: held ?? (forOwn ? "a render its export waits on" : "another project's render") };
      render.phase = "queued";
      diag.info("effects", `${project}: ${name}'s render gives way to ${held ?? (forOwn ? "a render its export waits on" : "another project's render")} at ${render.drawn} of ${render.frames} frames, ${seconds(render.spent)} drawn so far`);
    }
    if (render.cancelled) throw new Cancelled();
    render.placing = true;
    render.phase = "placing";
    try {
      await stage("put in", () => place(app, render), { silent: true });
    } finally {
      render.placing = false;
    }
    // Its speed here, frames drawn and joined a second: the next renders' times.
    if (render.made > 0) speeds.noteGraphic(app.store.home, render.map === true, render.made, render.spent / 1000);
  });
  const recover = (error: unknown): Promise<void> => {
      if (render.cancelled) throw new Cancelled();
      if (error instanceof RenderLimit) {
        // The limit is a guard against a render that never ends, not a reason to throw away a long one that's moving:
        // its chunks are still on the disk, so it goes on from them by itself, a bounded number of times. One that
        // reaches the limit again without another frame drawn is stopped for good.
        const again = render.drawn > 0 && (render.limitResumes ?? 0) < 3 && (render.limitAt === undefined || render.drawn > render.limitAt);
        if (again) {
          render.limitResumes = (render.limitResumes ?? 0) + 1;
          render.limitAt = render.drawn;
          render.limitMs = 0;
          diag.warn("effects", `${project}: ${name}'s render reached its ${Math.max(1, Math.round(waits.renderMostMs / 60_000))}-minute drawing limit at ${render.drawn} of ${render.frames} frames; going on from the frames drawn (try ${render.limitResumes + 1})`);
          return once().catch(recover);
        }
        throw error;
      }
      if (error instanceof Outdated || error instanceof Cancelled || error instanceof NotHeldHere) throw error;
      // What was found made showed nothing: drawn here this time (`redrawing`), once.
      if (error instanceof FoundEmpty) return once();
      // WebKit is the faster way, never the only one: whatever stopped it there, the render is drawn in Chrome, which
      // the agent's looks are too, so what it's told about a page is Chrome's (the frames WebKit drew are kept).
      if (render.webkit === true && webkitFailures.has(error as object)) {
        render.webkit = false;
        render.chrome = true;
        diag.warn("effects", `${project}: ${name}'s render failed in WebKit (${diag.messageOf(error)}); drawing it in Chrome`);
        return once();
      }
      if (failureKind(error) !== "passing") throw error;
      diag.warn("effects", `${project}: ${name}'s render stopped (${diag.messageOf(error)}); trying it again`);
      return once();
  };
  render.done = once()
    .catch(recover)
    .catch((error: unknown) => {
      if (render.cancelled || error instanceof Cancelled) {
        redrawing.delete(id(project, name, key));
        if (renders.get(id(project, name, key)) === render) renders.delete(id(project, name, key));
        finish("cancelled", `cancelled at ${render.drawn}${render.frames > 0 ? ` of ${render.frames}` : ""} frames`);
        throw new Error(`The ${name} effect's render was cancelled.`);
      }
      // The code changed under it: started again once the code has settled, never at once (Nov 11, on kenobi: renders
      // restarted every 60 frames for as long as the agent kept saving, and left 4.6 GB of frames behind). It leaves the
      // list first: when the code came back to this same key meanwhile, the render asked for next found this one still
      // listed and waited on it, which was waiting on that, for ever, with nothing drawing and "180 of 8250 frames" said
      // until Edit restarted (Nov 23, cutin-keys, stuck from 15:52 to 16:11; the same at 12:29, 14:10 and 14:29).
      if (error instanceof Outdated) {
        redrawing.delete(id(project, name, key));
        if (renders.get(id(project, name, key)) === render) renders.delete(id(project, name, key));
        finish("cancelled", `its code changed${render.drawn > 0 ? ` at ${render.drawn} of ${render.frames} frames` : ""}: drawn again once it settles`);
        return settled(app, project, name).then(() => {
          if (editingHere(app, project) && hasStrandedRenders(app, project)) renderSoon(app, project);
          return renderNow(app, project, name);
        });
      }
      // Drawn, but the project isn't this computer's to change now (signed out, or another computer took it meanwhile):
      // nothing failed. Its video waits in its folder and is placed once this computer edits the project again (`hooks.held`).
      if (error instanceof NotHeldHere) {
        redrawing.delete(id(project, name, key));
        if (renders.get(id(project, name, key)) === render) renders.delete(id(project, name, key));
        job.set({ placed: false });
        finish("ok");
        diag.info("effects", `${project}: ${name} rendered; placed once this computer edits the project (${error.message})`);
        throw new Error(`The ${name} effect is rendered and goes into the edit once it's open on this computer.`);
      }
      // A forced redraw that didn't land leaves the render already in the edit as the current one (#147): the mark
      // that only made the pipeline draw over it goes with the failed try. Its chunks stay, so the next forced try
      // resumes from them.
      if (error instanceof RenderLimit) redrawing.delete(id(project, name, key));
      if (error instanceof RenderLimit) {
        const now = Date.now();
        const mins = Math.max(1, Math.round(waits.renderMostMs / 60_000));
        const resumed = (render.limitResumes ?? 0) > 0;
        const told = `The ${name} effect reached Edit's ${mins}-minute drawing limit${resumed ? ` ${render.limitResumes! + 1} times` : ""} and was stopped at ${render.drawn} of ${render.frames} frames. The frames drawn are kept; rendering it again goes on from them.`;
        failed.set(id(project, name, key), { said: diag.messageOf(error), told, at: now, kind: "passing", until: now + 30 * 60_000 });
        finish("failed", `stopped at its time limit: ${diag.messageOf(error)}`);
        events.publish("render", told, { project, severity: "error", data: { effect: name } });
        throw new Error(told);
      }
      redrawing.delete(id(project, name, key));
      let said = diag.messageOf(error);
      let kind = failureKind(error);
      // What breaks while the network is down (a tile that never came, a place not found) is the network's, not the code's.
      const trouble = kind === "code" ? networkTrouble(project, name, since) : null;
      if (trouble !== null) {
        kind = "network";
        said = `${said.replace(/[.\s]+$/u, "")} (with ${trouble})`;
      }
      const told = toldOf(name, kind, error);
      const now = Date.now();
      // The computer's moment: tried again by itself after 1, 5 and 15 minutes, then every 30 (failure.ts), as every
      // passing failure is; the rest stand for `FAILED_RETRY_MS`.
      const tried = kind === "passing" ? (passingTries.get(id(project, name, key)) ?? 0) : 0;
      if (kind === "passing") passingTries.set(id(project, name, key), tried + 1);
      const until = kind === "passing" ? (failures.nextTry("passing", tried, now) ?? now + FAILED_RETRY_MS) : now + FAILED_RETRY_MS;
      failed.set(id(project, name, key), { said, told, at: now, kind, until });
      if (kind === "code") untold.set(id(project, name, key), said);
      // The network's: started again once the relay answers, or in five minutes at most.
      if (kind === "network") retryWhenBack(app, project, id(project, name, key));
      // What isn't the code's may go the next time: started again once the failure stops standing.
      else if (kind !== "code") {
        const again = setTimeout(() => renderSoon(app, project), until - now + 1_000);
        again.unref?.();
      }
      // Its code's to fix, and nothing starts it again: the graphic held back for it goes on over what's there.
      else if (drawnOver(app, project, name)) renderSoon(app, project);
      // Said by its job's line as it ends (trace.ts), with its kind.
      job.set({ failure: kind });
      finish("failed", said);
      events.publish("render", `${name} didn't render: ${said}`, { project, severity: kind === "network" ? "warn" : "error", data: { effect: name } });
      throw new Error(told);
    })
    .then(() => {
      noteRender(id(project, name, key), render.note);
      strikes.delete(id(project, name, key));
      passingTries.delete(id(project, name, key));
      finish("ok");
    })
    .finally(() => {
      // Only its own place: the render that took over from it may be under the same key.
      if (renders.get(id(project, name, key)) === render) renders.delete(id(project, name, key));
      // If another unrendered effect on this project isn't queued/failed (e.g. held back or dropped after giving way),
      // re-queue it automatically so renders are never left stranded (#53).
      if (!render.cancelled && editingHere(app, project) && hasStrandedRenders(app, project)) renderSoon(app, project);
    });
  renders.set(id(project, name, key), render);
  // Its error goes to whoever waits on it; one nobody waits on is in the log.
  render.done.catch(() => {});
  return render.done;
}

/** How often a render failed by the network is checked for the relay's being back (`retryWhenBack`), the first time. */
export const networkRetry = { probeMs: 30_000 };
/** Renders failed for a passing reason one after another, by render: each tried again later than the one before (failure.ts). */
const passingTries = new Map<string, number>();
/** Renders failed by the network one after another, by render: each waits twice as long for the relay as the one before. */
const strikes = new Map<string, number>();
/** Projects whose network-failed renders wait for the relay. */
const probing = new Set<string>();

/**
 * Starts a project's renders failed by the network again once Edit's relay
 * answers (asked every `networkRetry.probeMs`, twice as long after each
 * failure in a row), or after `FAILED_RETRY_MS` at most: a render goes on as
 * soon as the connection is back, and a network that keeps failing isn't
 * hammered.
 */
function retryWhenBack(app: App, project: string, render: string): void {
  const strike = (strikes.get(render) ?? 0) + 1;
  strikes.set(render, strike);
  if (probing.has(project)) return;
  probing.add(project);
  const began = Date.now();
  const wait = Math.min(FAILED_RETRY_MS, networkRetry.probeMs * 2 ** (strike - 1));
  const again = (back: boolean) => {
    probing.delete(project);
    for (const [one, failure] of failed) if (one.startsWith(`${project}/`) && failure.kind === "network") failed.delete(one);
    diag.info("effects", `${project}: rendering its effects the network held up again, ${back ? "Edit's relay answering" : `${FAILED_RETRY_MS / 60_000} minutes on`}`);
    renderSoon(app, project);
  };
  const check = () => {
    const timer = setTimeout(() => {
      void relay.answers().then((back) => {
        if (back || Date.now() - began >= FAILED_RETRY_MS) again(back);
        else check();
      });
    }, Math.min(wait, Math.max(0, FAILED_RETRY_MS - (Date.now() - began))));
    timer.unref?.();
  };
  check();
}

/** Where a forced render is joined until it's whole and checked: never over the render the edit still plays (#147). */
function stagedOut(dir: string, name: string, key: string): string {
  return join(dir, `.${name}-${key}.replacing`, `${name}-${key}.mp4`);
}

/**
 * A render's turn with the slot: its video brought back or its frames drawn
 * and joined (`drawAndJoin`). True when it gave way to another project's
 * render at a chunk's end, its chunks kept for its next turn.
 */
async function drawIn(app: App, render: Render, turn: Turn): Promise<boolean> {
  const { project, name, key } = render;
  const live = app.store.get(project);
  if (live === null) throw new Error("the project is gone");
  const dir = rendersDir(app.store, project);
  const out = join(dir, `${name}-${key}.mp4`);
  const frames = join(dir, `${name}-${key}.frames`);
  const again = redrawing.has(id(project, name, key));
  const staged = stagedOut(dir, name, key);
  // Drawn before and kept in the cache since it went up (effect_cloud.ts): that file again, not drawn again.
  if (!again && !fs.existsSync(out) && effectCloud.bringBack(app.store.cacheDir(), project, `${name}-${key}.mp4`, out)) render.span?.set({ from: "this computer's cache" });
  // Drawn again (`redrawing`): the new video waits beside the old one and takes its place only once it's placed (#147).
  // One already joined is placed from where it waits (an upload or save that failed after the join doesn't draw it again).
  if (again) {
    if (fs.existsSync(staged)) return false;
    fs.mkdirSync(join(dir, `.${name}-${key}.replacing`), { recursive: true });
    return drawAndJoin(app, render, live.project, dir, frames, staged, turn);
  }
  if (fs.existsSync(out)) return false;
  return drawAndJoin(app, render, live.project, dir, frames, out, turn);
}

/**
 * Whether `render`'s video is made already, before it takes the slot: kept in this computer's cache since it went up,
 * or made on another computer (or by an effect here of the same files) and brought down from the cloud (#48).
 */
async function fetchMade(app: App, render: Render): Promise<boolean> {
  const { project, name, key } = render;
  const out = join(rendersDir(app.store, project), `${name}-${key}.mp4`);
  // Drawn again (forced, or what was found showed nothing): never the copy here, in the cache or in the cloud.
  if (redrawing.has(id(project, name, key))) {
    trace.attrs({ found: false, redrawn: true });
    render.span?.set({ from: "drawn" });
    return false;
  }
  // Where it was found (its job's `from`): here already, this computer's cache, the cloud, or nowhere (drawn).
  if (fs.existsSync(out)) render.span?.set({ from: "here" });
  else if (effectCloud.bringBack(app.store.cacheDir(), project, `${name}-${key}.mp4`, out)) render.span?.set({ from: "this computer's cache" });
  if (!fs.existsSync(out) && isCloudProject(app, project)) {
    const alike = needed(app.store, project).filter((one) => one.name !== name && one.current?.key === key).map((one) => one.name);
    if (await effectCloud.fetchRender(app, project, name, key, alike, out)) render.span?.set({ from: "the cloud" });
  }
  const found = fs.existsSync(out);
  trace.attrs({ found });
  if (!found) render.span?.set({ from: "drawn" });
  return found;
}

/** Whether `project` is one of the cloud's here (its renders go up and can come down). */
function isCloudProject(app: App, project: string): boolean {
  try {
    return cloudProjects.cloudOf(app)?.isCloud(project) === true;
  } catch {
    return false;
  }
}

/** A render's video, drawn and joined, put in place of the effect's still: outside the slot, so the next render draws meanwhile. */
async function place(app: App, render: Render): Promise<void> {
  const { project, name, key } = render;
  const live = app.store.get(project);
  if (live === null) throw new Error("the project is gone");
  const frame = frameOf(live.project);
  const dir = rendersDir(app.store, project);
  const out = join(dir, `${name}-${key}.mp4`);
  const staged = stagedOut(dir, name, key);
  const replacing = redrawing.has(id(project, name, key)) && fs.existsSync(staged);
  const source = replacing ? staged : out;
  // A staged redraw that reads as no video, or shows nothing, goes, so the next try draws it again rather than placing the same bad file
  // (`drawIn` places one already staged without drawing).
  const dropStaged = () => {
    if (replacing) fs.rmSync(join(dir, `.${name}-${key}.replacing`), { recursive: true, force: true });
  };
  // A read that fails keeps it: that trouble may pass, and the retry places it (#147).
  const probe = await stage("read its video", () => probeFile(source), { silent: true });
  if (probe.kind !== "video" || !(probe.duration > 0)) {
    dropStaged();
    throw new Error("its render isn't a video Edit can read");
  }
  // A stacked render is twice as tall as the frame is for its width (whatever size it was kept at).
  const stacked = probe.width > 0 && Math.abs(probe.height / probe.width - (2 * frame.height) / frame.width) < 0.01;
  // Nothing on any frame (#87): never placed, never up to the cloud. One found made is drawn again here; one WebKit drew
  // is drawn in Chrome, as the agent's looks are; one Chrome drew is the code's, and the agent is told.
  if (stacked && (await stage("checked for a picture", () => seesNothing(source), { silent: true }))) {
    // Left where it is, drawn over (`drawIn`): it may be what plays now. A staged one is never what plays: it goes.
    dropStaged();
    redrawing.add(id(project, name, key));
    if (render.drew !== true) {
      diag.warn("effects", `${project}: ${name}'s render found made already shows nothing on any frame; drawing it again here`);
      throw new FoundEmpty(`${name}'s render found made already shows nothing`);
    }
    if (render.webkit === true) {
      const error = new Error(`WebKit drew ${name}'s render with nothing on any frame`);
      webkitFailures.add(error);
      throw error;
    }
    throw new Error(`its render came out fully transparent, nothing drawn on any of its ${render.frames} frames, though its page loaded and seeked: check that seek(t) draws every moment once what it shows (pictures, fonts, video) has loaded, with look_at_effect`);
  }
  // Put in once nobody's watching: swapped in under a play, the page playing it live gave way to a video still opening,
  // a blink in the picture (Sphe, Nov 17: the agent's work goes on "as if it's not even happening").
  // A wait in its timeline only when a play held it up (nearly always none).
  const playFrom = performance.now();
  await giveWayToPlay(project, name);
  const played = performance.now() - playFrom;
  if (played >= 1) trace.current()?.record("the play to stop", played, "ok", undefined, undefined, played);
  // Up to the cloud, as a stage of its own: its size, or that it stays here (a project only here, or the cloud off).
  const upload = () =>
    stage(
      "upload",
      async () => {
        const up = await seams.cloudMedia.renderUp(app, project, source, probe, name, replacing);
        trace.attrs(up?.cloud == null ? { up: false } : { bytes: up.cloud.size ?? 0 });
        return up;
      },
      { silent: true },
    );
  // Code changed while the video was made: the next render takes over.
  if (keyOf(app.store, project, folder(app.store, project, name), frame) !== key) throw new Outdated();
  // Saved only into a project this computer is editing (its lock held here): elsewhere the render waits in its folder
  // and is placed once this computer edits it again (Dec 1, #35). It goes up all the same, under its code's version, so
  // the computer that does edit it brings it down rather than drawing it again (`fetchRender`, #48).
  if (!editingHere(app, project)) {
    if (isCloudProject(app, project)) {
      const up = await upload().catch((error: unknown) => {
        diag.warn("effects", `${project}: ${name}'s render didn't go up: ${diag.messageOf(error)}`);
        return null;
      });
      // Known here, so it goes from the cloud with this effect's older renders (effect_cloud.ts `inUse`).
      if (up?.cloud != null) effectCloud.replaced(app.store.home, project, name, up.cloud.original);
    }
    throw new NotHeldHere(project, "its lock isn't held here");
  }
  // A cloud project's graphic only ever names the cloud's copy: the render goes up first, then it's saved with its key.
  const made = await upload();
  if (keyOf(app.store, project, folder(app.store, project, name), frame) !== key) throw new Outdated();
  // The replacement is whole, read, checked and up: only now does it take the current render's place (#147). Until this
  // rename a failed forced try leaves what the edit plays exactly as it was.
  if (replacing) {
    fs.renameSync(staged, out);
    fs.rmSync(join(dir, `.${name}-${key}.replacing`), { recursive: true, force: true });
  }
  let placed = false;
  // The render this one replaces, when it went up as the project's own (effect_cloud.ts keeps it, the one before it goes).
  let before = null as string | null;
  await stage("save into the project", () => app.store.update(
    project,
    "effects",
    (edited) => {
      for (const media of edited.media) {
        if (media.effect !== name) continue;
        if (effectCloud.isRender(project, media.cloud?.original)) before = media.cloud!.original;
        media.path = made?.path ?? out;
        media.kind = probe.kind;
        media.duration = probe.duration;
        media.width = stacked ? frame.width : probe.width;
        media.height = stacked ? frame.height : probe.height;
        media.fps = probe.fps;
        media.has_audio = probe.has_audio;
        media.effect_key = key;
        if (stacked) media.stacked_alpha = true;
        else delete media.stacked_alpha;
        if (made?.cloud != null) media.cloud = made.cloud;
        else delete media.cloud;
        placed = true;
      }
      return placed;
    },
    undefined,
    { background: true },
  ), { silent: true });
  redrawing.delete(id(project, name, key));
  if (!placed) return;
  const kept = readKept(app.store.home);
  const mine = kept[project];
  if (mine !== undefined) {
    for (const [media, render] of Object.entries(mine)) if (render.effect === name) delete mine[media];
    writeKept(app.store.home, kept);
  }
  if (before !== null) effectCloud.replaced(app.store.home, project, name, before);
  prune(app.store, project, name, out);
  // A graphic drawn over this one can go now: its picture of what's beneath is made from this render, then it's drawn.
  if (drawnOver(app, project, name)) renderSoon(app, project);
  // Its own preview: no copy of it made to seek in (see the encode above).
  app.media.ensure(made?.path ?? out, probe, true);
  if (made !== null) await stage("placed in the cloud", () => seams.cloudMedia.renderPlaced(app, project, name, out, made), { silent: true });
  // Said by its job's line as it ends (trace.ts): its time drawing and joining, and waiting for the slot, by stage.
  events.publish("render", `${name} rendered (${render.frames} frames)`, { project, data: { effect: name, done: true } });
  void keepVersion(app, project, name, key);
}

/** An effect's library copy as this computer is keeping it, for `edit project` and `edit status`. */
export interface LibrarySave {
  project: string;
  effect: string;
  key: string;
  state: "pending" | "retrying" | "failed";
  attempt: number;
  tries: number;
  error: string | null;
}

/** Library copies under way or failed, by the effect's item (`effect:<project>/<name>`). */
const librarySaves = new Map<string, LibrarySave>();
/** The newest save asked for each effect's item: only it owns its line (a retry of an older one never writes over it). */
const librarySaveRuns = new Map<string, number>();
let nextLibrarySaveRun = 0;

function noteLibrarySave(project: string, effect: string, key: string, state: LibrarySave["state"], attempt: number, error: string | null, run: number): number {
  const item = agentLibrary.effectKey(project, effect);
  if (run === 0) run = ++nextLibrarySaveRun;
  if (run < (librarySaveRuns.get(item) ?? 0)) return run;
  librarySaveRuns.set(item, run);
  librarySaves.set(item, { project, effect, key, state, attempt, tries: keepHooks.tries, error });
  return run;
}

function clearLibrarySave(project: string, effect: string, key: string, run: number): void {
  const item = agentLibrary.effectKey(project, effect);
  if (librarySaveRuns.get(item) === run && librarySaves.get(item)?.key === key) {
    librarySaveRuns.delete(item);
    librarySaves.delete(item);
  }
}

/** `project`'s library copies being saved or whose last save failed. */
export function librarySaveStates(project: string): LibrarySave[] {
  return [...librarySaves.values()].filter((one) => one.project === project).sort((a, b) => a.effect.localeCompare(b.effect));
}

/** Projects with a library copy under way or failed, so `edit status` never misses one. */
export function librarySaveProjects(): string[] {
  return [...new Set([...librarySaves.values()].map((one) => one.project))];
}

/** `save`'s state in the project's words. */
export function librarySaveLine(save: LibrarySave): string {
  if (save.state === "pending") return `${save.effect}'s library copy is being saved (try ${save.attempt} of ${save.tries})`;
  if (save.state === "retrying") return `${save.effect}'s library copy failed try ${save.attempt} of ${save.tries}; trying again`;
  return `${save.effect}'s library copy couldn't be saved: ${save.error ?? "the cloud never answered"}`;
}

/**
 * Each settled version of an effect's code kept in V2's cloud as the effect's
 * next version: its history, to go back through (`restore`), and its code for
 * another computer's agent to carry on with. Kept as it settles, before its
 * render (Nov 25: the 1957 murder edit's two maps never finished rendering on
 * the MacBook Air, so their code was on that Mac alone and the edit couldn't
 * go on from another computer), and again once rendered (the same files: no
 * new version). In the background; signed out, there's no cloud and nothing
 * is kept.
 */
export function keepVersion(app: App, project: string, name: string, key: string, reason: "settled" | "rendered" = "rendered", attempt = 1): Promise<void> {
  if (!agentLibrary.enabled()) return Promise.resolve();
  return keepVersionTry(app, project, name, key, reason, attempt, 0);
}

/** One try of `keepVersion` (`run` the save it belongs to, kept through its retries). */
function keepVersionTry(app: App, project: string, name: string, key: string, reason: "settled" | "rendered", attempt: number, run: number): Promise<void> {
  const item = agentLibrary.effectKey(project, name);
  const dir = folder(app.store, project, name);
  const saveRun = noteLibrarySave(project, name, key, "pending", attempt, null, run);
  // One effect's saves one after another, in the order asked, each made the version in use: side by side, an older
  // one whose files went up slower was made the version in use after a newer one (PR #14's CodeRabbit review). A save
  // whose code here has moved on is left to the save asked for the newer code: its files aren't the code `key` names.
  const next = (keeping.get(item) ?? Promise.resolve())
    .then(async () => {
      // Its code as `key` names it (here, then in the copy that's sent, once its files are up), and the
      // project still edited here: a save tried again after another computer took it over kept this computer's older
      // code over the code settled there (PR #14's Codex review).
      // The copy sent is judged by the files as they went up (`sent`), never read again here: a copy's every file would
      // be read and hashed at once, an effect's video among them, holding the server's thread (PR #14's CodeRabbit review).
      const still = (folder: string, sent?: readonly { path: string; sha256: string }[]) => {
        const live = app.store.get(project);
        if (live === null || !editingHere(app, project) || !fs.existsSync(join(folder, ENTRY))) return false;
        // Just taken over and not caught up with the cloud's version yet: the code here may be the older one (PR #14's
        // CodeRabbit review); kept once it has caught up, by the pass that follows.
        const catching = catchingUp.get(project);
        if (catching !== undefined && !catching.has(name)) return false;
        const frame = frameOf(live.project);
        const now = sent === undefined ? keyOf(app.store, project, folder, frame) : codeKey(sent.filter((file) => isCode(file.path)).map(({ path, sha256 }) => ({ path, sha256 })), frame, fontsUsed(app.store, project, folder));
        return now === key;
      };
      if (!still(dir)) {
        clearLibrarySave(project, name, key, saveRun);
        return;
      }
      await agentLibrary.save(item, name, dir, { source: key, reason, still });
      clearLibrarySave(project, name, key, saveRun);
      if (attempt > 1) diag.info("effects", `${project}: ${name} was kept in the library on try ${attempt} of ${keepHooks.tries}`);
    })
    .catch((error: unknown) => {
      // Moved on while it went up: the save asked for the newer code keeps that, or, back to this code by now, the
      // try below does (it does nothing once the code here isn't this).
      const last = attempt >= keepHooks.tries;
      if (error instanceof agentLibrary.Moved) clearLibrarySave(project, name, key, saveRun);
      else {
        const message = diag.messageOf(error);
        noteLibrarySave(project, name, key, last ? "failed" : "retrying", attempt, message, saveRun);
        diag.warn("effects", `${project}: ${name} wasn't kept in the library (${last ? "final try" : "try"} ${attempt} of ${keepHooks.tries}): ${message}`);
      }
      // Tried again a little later, while it's still the code here: nothing else may come to keep it (its render failing
      // too, and no change after), and the edit couldn't go on from another computer (PR #14's CodeRabbit review).
      if (!last) setTimeout(() => void keepVersionTry(app, project, name, key, reason, attempt + 1, saveRun), keepHooks.againMs).unref?.();
    })
    .finally(() => {
      if (keeping.get(item) === next) keeping.delete(item);
    });
  keeping.set(item, next);
  return next;
}

/** How often a save that failed is tried in all, and how long after the last (tests make it quick). */
export const keepHooks = { tries: 4, againMs: 30_000 };

/** Each effect's saves to V2's cloud under way, by its item: the last asked, which the next waits on. */
const keeping = new Map<string, Promise<void>>();

/** Each project's bringDown under way: one at a time, every caller waiting on the same. */
const bringing = new Map<string, Promise<string[]>>();

/**
 * Projects whose effects are asked of V2's cloud at once by Edit itself (`bringDown`), and each one's effects at once.
 * A project someone is working on here (its editor open, the agent on it) never waits for a turn, and its effects are
 * all asked at once. Until Dec 2 every project's were asked at once as Edit started (`renderSoon` for each, every
 * effect side by side): kenobi on nightly-108, an 8 GB Mac, sent 441 Convex queries and 472 downloads in its first ten
 * seconds, and the relay answered 390 of them that it couldn't check the sign-in (#26).
 */
export const PROJECTS_AT_ONCE = 2;
export const EFFECTS_AT_ONCE = 4;
let bringingNow = 0;
/** Passes waiting for a turn: each looks again when one ends, and every second (its project may be opened meanwhile). */
const bringWaiting = new Set<() => void>();

/** A turn to bring a project's effects down: at once when it's worked on here, else when fewer than `PROJECTS_AT_ONCE` go. Its end, to call once done. */
export async function bringTurn(app: App, project: string): Promise<() => void> {
  // Ends when another pass ends, or after a second, to look again: either way its waker goes, so a project waiting
  // long leaves one behind, not one a second (the #43 review).
  const look = () =>
    new Promise<void>((resolve) => {
      const wake = () => {
        clearTimeout(timer);
        bringWaiting.delete(wake);
        resolve();
      };
      const timer = setTimeout(wake, 1_000);
      timer.unref?.();
      bringWaiting.add(wake);
    });
  for (;;) {
    if (workedOnHere(app, project)) return () => {};
    if (bringingNow < PROJECTS_AT_ONCE) break;
    await look();
  }
  bringingNow += 1;
  let ended = false;
  return () => {
    if (ended) return;
    ended = true;
    bringingNow -= 1;
    for (const wake of [...bringWaiting]) wake();
  };
}
/** Effects already looked for in V2's cloud (`project/name/render key/key here`), and when: nothing there to bring. */
const lookedFor = new Map<string, number>();
/** Whether each project was edited here when its effects were last looked for: a change of hands forgets what was. */
const lookedWhileEditing = new Map<string, boolean>();
/** How long an effect looked for stays so while another computer edits the project (and may settle newer code). */
const LOOK_AGAIN_MS = 60_000;

/**
 * Whether `asked` was looked for since the cloud could have moved on: while this computer edits the project, only
 * it settles code, so once is enough; while another computer does, a minute (PR #14's CodeRabbit review: a version
 * settled there without a render left the render's key and the code here as they were, and was never asked for).
 */
/**
 * Projects taken over here, and which of their effects have been brought up to the version in use since. Until then
 * code here older than that version is the last editor's and is replaced by it; after, it's this computer's agent's,
 * put back to an older version on purpose maybe, and stays (PR #14's Codex review: a revert to the render's code was
 * fetched over with the newer version settled before it).
 */
const catchingUp = new Map<string, Set<string>>();

/** Project `project` taken over here (its lock taken, or this computer began editing it): its effects catch up once. */
export function tookOver(project: string): void {
  forgetLookedFor(project);
  catchingUp.set(project, new Set());
}

/** What a restart forgets of the cloud (tests). */
export function forgetCloudForTests(): void {
  lookedFor.clear();
  lookedWhileEditing.clear();
  catchingUp.clear();
}

/** What was looked for of a project's effects forgotten: it changed hands (taken here, or the editing changed). */
function forgetLookedFor(project: string): void {
  for (const asked of [...lookedFor.keys()]) if (asked.startsWith(`${project}/`)) lookedFor.delete(asked);
}

function lookedForLately(asked: string, editing: boolean): boolean {
  const at = lookedFor.get(asked);
  return at !== undefined && (editing || Date.now() - at < LOOK_AGAIN_MS);
}

/**
 * The effects of a project's timeline whose code here is older than V2's
 * cloud has, brought down at the version in use (the code its agent last
 * settled on, rendered or not), so its agent can see and change them, and
 * the viewer play them live: one made on another computer, or changed there
 * since this computer last had it. Code here that's the render's (by its
 * files) or the version in use is left as it is, and so is code that's none
 * of the versions kept (the agent's work, not settled yet).
 */
export function bringDown(app: App, project: string): Promise<string[]> {
  const going = bringing.get(project);
  if (going !== undefined) return going;
  // Its own fonts and its effects' code side by side (one after the other, a first open waited 14 s more on kenobi), in
  // its turn (`bringTurn`), that turn a wait of whoever asked first (trace.ts), and what came its fact.
  const work = ifItTook("a turn to ask the cloud", () => bringTurn(app, project), true)
    .then((ended) =>
      Promise.all([
        fonts.bringDownProject(app.store, project).catch((error: unknown) => {
          diag.warn("effects", `${project}: its fonts couldn't come down from the cloud: ${diag.messageOf(error)}`);
          return [] as string[];
        }),
        bringDownNow(app, project),
      ]).finally(ended),
    )
    .then(([fontsCame, code]) => [...fontsCame.map((slug) => `font ${slug}`), ...code])
    .then((brought) => {
      trace.attrs({ brought: brought.length });
      // Said here, not left to the folder's watch (which may not hear a folder swapped in whole): the viewer plays it
      // live, and its render follows on the computer editing it.
      if (brought.length > 0) {
        app.store.emit({ type: "effects", id: project, effects: list(app.store, project) });
        changed?.(project);
      }
      return brought;
    })
    .finally(() => bringing.delete(project));
  bringing.set(project, work);
  return work;
}

async function bringDownNow(app: App, project: string): Promise<string[]> {
  const live = app.store.get(project);
  if (live === null || !agentLibrary.enabled()) return [];
  const frame = frameOf(live.project);
  const editing = editingHere(app, project);
  if (lookedWhileEditing.get(project) !== editing) {
    if (editing && lookedWhileEditing.get(project) === false) tookOver(project);
    else forgetLookedFor(project);
    lookedWhileEditing.set(project, editing);
  }
  // Each effect asked of the cloud side by side: an edit of 19 effects asked one after another kept its renders waiting.
  // Each effect once, however many of the timeline's media are of it: two fetches into one folder side by side
  // cleared each other's (PR #14's CodeRabbit review). A few at a time for a project nobody works on here (#26).
  const seen = new Set<string>();
  const asking = workedOnHere(app, project) ? null : new Semaphore(EFFECTS_AT_ONCE);
  // Each effect asked counted (its time, and its wait for a place among the few asked at once), not a stage each.
  const span = trace.current();
  const asked = span?.tally("an effect's code asked");
  const forPlace = span?.tally("a place to ask the cloud");
  const came = await Promise.all(
    live.project.media.map(async (media): Promise<string | null> => {
      const name = media.effect;
      if (name === undefined || name === null || !NAME.test(name) || seen.has(name)) return null;
      seen.add(name);
      try {
        const queued = performance.now();
        const one = async () => {
          const began = performance.now();
          if (began - queued >= 1) forPlace?.add(began - queued, began - queued);
          try {
            return await bringOne(app, project, name, typeof media.effect_key === "string" ? media.effect_key : null, frame, editing);
          } finally {
            asked?.add(performance.now() - began);
          }
        };
        return (await (asking === null ? one() : asking.with(one))) ? name : null;
      } catch (error) {
        diag.warn("effects", `${project}: ${name} couldn't come down from the library: ${diag.messageOf(error)}`);
        return null;
      }
    }),
  );
  return came.filter((name): name is string => name !== null);
}

/**
 * Of an effect's versions kept in V2's cloud, the one to have here: the one in use (the code its agent last settled on,
 * rendered or not: a render still to come, or one that never finished on the computer it was made on, Nov 25, the 1957
 * murder edit's maps, so the work goes on from it), unless the edit's render is of another version kept there and the
 * one in use isn't work settled after it. Then the render's own: the edit is what the team made and saw, and a version
 * "in use" that no render on the timeline is of was put there by a computer with an older copy of the edit (Dec 2, #43:
 * 1986 Female Felons' glass-timeline was rendered from version 7 and its edit finished so, but a computer still on its
 * Nov 23 copy kept version 3's code again as version 8 on Nov 28; kenobi, opening it to read it, brought version 8
 * down, judged all five such renders older than their code, put clear stills in their place and drew the Nov 23
 * graphics again over the finished ones). Null: none kept.
 */
function wantedVersion(versions: agentLibrary.Version[], inUse: agentLibrary.Version | null, rendered: string | null): agentLibrary.Version | null {
  const its = rendered === null ? undefined : versions.find((one) => one.source === rendered && one.files !== null);
  if (its === undefined || inUse === null || inUse.n === its.n) return inUse;
  return inUse.reason === "settled" && inUse.n > its.n ? inUse : its;
}

/** One effect's code brought down from V2's cloud when what's here is older (`bringDown`): whether it came. */
async function bringOne(app: App, project: string, name: string, rendered: string | null, frame: { width: number; height: number; fps: number }, editing: boolean): Promise<boolean> {
  const dir = folder(app.store, project, name);
  const item = agentLibrary.effectKey(project, name);
  if (!fs.existsSync(dir)) {
    const asked = `${project}/${name}/${rendered}/none`;
    if (lookedForLately(asked, editing)) return false;
    // The version to have here (`wantedVersion`); not swapped in over a folder its agent made meanwhile. One question of
    // the cloud when the one in use is the render's own or there's no render (nearly always), the versions only else.
    const inUse = (await agentLibrary.version(item))?.version ?? null;
    const want = inUse === null || rendered === null || inUse.source === rendered ? inUse : wantedVersion(await agentLibrary.versions(item), inUse, rendered);
    const came = want === null ? null : await agentLibrary.fetchVersion(want, dir, () => !fs.existsSync(dir));
    if (came === null) {
      lookedFor.set(asked, Date.now());
      return false;
    }
    // The render's own version came down: its files are the code the render was made of, whatever key that computer
    // gave it (before Nov 16 a key had the files' times, which no fetch keeps). Said at once, before the clear still is
    // judged (`standIn`): kenobi, Nov 17, swapped five such renders of Cops Found 3 Bodies for clear stills on its first
    // open, for the whole team.
    if (rendered !== null && came.source === rendered) sameFilesHere(app.store, project, name, rendered, frame);
    return true;
  }
  if (!fs.existsSync(join(dir, ENTRY))) return false;
  const files = filesIn(dir);
  const used = fontsUsed(app.store, project, dir);
  const code = await cloudCode(dir, files);
  const here: Effect = { name, changed: 0, page: "", key: codeKey(code, frame, used), old: oldKey(files, frame, used) };
  // Asked once a session for each render and code here: the render's own code here too, as another computer may have
  // settled on newer code since that render.
  const asked = `${project}/${name}/${rendered}/${here.key}`;
  if (lookedForLately(asked, editing)) return false;
  // Said looked for only once the cloud has answered: a question that failed is asked again (PR #14's CodeRabbit review).
  const looked = (came: boolean) => {
    lookedFor.set(asked, Date.now());
    catchingUp.get(project)?.add(name);
    return came;
  };
  const versions = await agentLibrary.versions(item);
  const same = (kept: agentLibrary.File[]) => sameFiles(kept, code);
  const its = versions.find((one) => one.source === rendered && one.files !== null);
  // The same files under another computer's key: the render is of this code.
  if (rendered !== null && its !== undefined && !sameCode(project, name, rendered, here) && same(its.files!)) alike.set(`${project}/${name}/${rendered}`, here.key);
  // The version to have here already (`wantedVersion`: the render's, or settled since and its render to come): left as it is.
  const inUse = versions.length === 0 ? null : ((await agentLibrary.version(item))?.version ?? null);
  const want = wantedVersion(versions, inUse, rendered);
  if (want === null || want.files === null || same(want.files)) return looked(false);
  // An older version of it here (the render's among them): the one in use comes in its place. Code that's no version
  // kept is the agent's work, not settled yet: left as it is, and so is code its agent changed while the cloud was
  // asked (judged again just before the swap, PR #14's CodeRabbit review: the folder was swapped whole over it).
  if (!versions.some((one) => one.files !== null && same(one.files))) return looked(false);
  // Where it's edited, only once it's just been taken over: else the older code here is its agent's own.
  const catching = catchingUp.get(project);
  if (editing && (catching === undefined || catching.has(name))) return looked(false);
  const came = await agentLibrary.fetchVersion(want, dir, () => fs.existsSync(join(dir, ENTRY)) && codeKey(codeIn(dir), frame, fontsUsed(app.store, project, dir)) === here.key);
  if (came === null) return looked(false);
  if (rendered !== null && came.source === rendered) sameFilesHere(app.store, project, name, rendered, frame);
  return looked(true);
}

/**
 * An effect's older renders go once a newer one is in place, all but the one
 * before it (what an undo of the swap would show); so do frames left by a
 * render the code outran. The agent saves a page many times a session, and each
 * settled version is a render: the first trial left 255 MB of three.
 */
function prune(store: Store, project: string, name: string, kept: string): void {
  const dir = rendersDir(store, project);
  let entries: string[];
  try {
    entries = fs.readdirSync(dir);
  } catch {
    return;
  }
  const own = (entry: string) => entry.startsWith(`${name}-`) && /^[0-9a-f]{12}\./.test(entry.slice(name.length + 1));
  const running = new Set([...renders.values()].filter((render) => render.project === project && render.name === name).map((render) => render.key));
  const videos = entries
    .filter((entry) => own(entry) && entry.endsWith(".mp4") && !entry.endsWith(".partial.mp4") && join(dir, entry) !== kept)
    .map((entry) => ({ entry, at: fs.statSync(join(dir, entry)).mtimeMs }))
    .sort((a, b) => b.at - a.at);
  // One an export is reading stays (file_pins.ts): the renders' sweep takes it later.
  for (const { entry } of videos.slice(1)) if (!filePins.pinned(join(dir, entry))) fs.rmSync(join(dir, entry), { force: true });
  for (const entry of entries) {
    if (!own(entry) || !entry.endsWith(".frames") || running.has(entry.slice(name.length + 1, name.length + 13))) continue;
    fs.rmSync(join(dir, entry), { recursive: true, force: true });
  }
}

/**
 * An effect's frames drawn in its Chromes and made into `out`, in chunks of a
 * couple of seconds (`chunkFrames`): each chunk's frames drawn, then encoded
 * into a video of its own while the next is drawn, its frames let go, and the
 * chunks joined at the end by a stream copy (the concat demuxer: nothing
 * encoded twice). So a render needs room for two chunks' frames and its video,
 * not every frame at once: until Nov 17 each of its frames was kept as a PNG
 * (3.1 MB a 1080p frame) until all were drawn, and on kenobi, an M1 with
 * little disk, every render was refused ("free about 8 GB").
 *
 * See-through (some pixel less than opaque) is asked of each chunk as it's
 * encoded: once one is, the whole render is stacked (colour over alpha), the
 * chunks encoded before it plain are drawn again stacked (a page draws each
 * moment the same), never made from their H.264, and `state.json` says so. A
 * render cut short (a quit) goes on from its chunks and frames.
 */
async function drawAndJoin(app: App, render: Render, project: Project, dir: string, frames: string, out: string, turn: Turn): Promise<boolean> {
  const { name, key } = render;
  const frame = frameOf(project);
  const id = render.project;
  fs.mkdirSync(frames, { recursive: true });
  const url = `http://${seams.broll.pageHost(app)}${addressOf(id, name)}${ENTRY}?render=`;
  const opened: devtools.Page[] = [];
  const killActive = new Set<() => void>();
  const turnBegan = Date.now();
  let drawingSince: number | null = null;
  const activeMs = () => render.limitMs + (drawingSince === null ? 0 : Date.now() - drawingSince);
  const stopError = (): Error | null => {
    if (render.cancelled) return new Cancelled();
    if (waits.renderMostMs > 0 && activeMs() > waits.renderMostMs) {
      return new RenderLimit(`${name}'s render ran past its ${Math.max(1, Math.round(waits.renderMostMs / 60_000))}-minute active-drawing limit`);
    }
    return null;
  };
  const checkStop = () => {
    const err = stopError();
    if (err !== null) throw err;
  };
  render.abort = () => {
    for (const kill of killActive) kill();
    for (const page of opened) page.close();
  };
  const claim = storage.claim(0);
  // What this render holds on the disk now beyond what it had when it began, so its claim is what it still needs.
  let held = 0;
  let need = 0;
  const hold = (bytes: number) => {
    held += bytes;
    claim.bytes = Math.max(0, Math.min(need, need - held));
  };
  const statePath = join(frames, "state.json");
  const per = chunkFrames(frame);
  let count = 0;
  let stacked = false;
  // The hardware encoder failed this render once: every chunk on libx264 from then, so its video is one encoder's.
  let software = false;
  // Its chunks so far are the card's (`madeOn`, the encoder): the rest go there too, or all are made again on libx264.
  let onCard = false;
  let madeOn = "libx264";
  // Its chunks made by its WebKit's helper (`encodeInWebKit`) until one says it can't.
  let inProcess = encoderHooks.inProcess;
  const chunkPath = (n: number, alpha: boolean) => join(frames, `chunk-${String(n).padStart(5, "0")}${alpha ? ".alpha" : ""}.mp4`);
  const rangeOf = (n: number): [number, number] => [n * per, Math.min(render.frames, (n + 1) * per)];
  const rate = rateArg(project);
  // This turn's stage in the timings (`renderNow`): whether it gave way, and how far it got.
  const turnSpan = trace.current();
  let map = false;
  let lostToNetwork: string | null = null;
  try {
    try {
      checkStop();
      // A map's page is far heavier on the graphics card (Google's 3D city, drawn half as big again from high up): four of
      // them at once with the viewer's and the agent's looks beside them ran an 8 GB card out, and their maps went black
      // (Nov 13: call-map-a failed at the same second every try, where its camera rose).
      map = fs.readFileSync(join(folder(app.store, id, name), ENTRY), "utf8").includes("edit-map/map.js");
      render.map = map;
      // A map render never opens its pages into a known tile outage: its health is checked first (the relay answering,
      // with maps on it). Signed out of a relay that needs a person the render still tries, as its tile answers say why;
      // a configured relay (or a test's) is checked whether or not anyone is signed in (#128).
      if (map && (process.env.EDIT_RELAY_URL !== undefined || relay.cloudEnabled())) {
        const health = await stage("the map tiles' health", () => relay.health(5_000), { wait: true });
        if (health?.ok !== true) throw new NetworkDown("Edit's relay isn't answering, so the map's tiles can't be checked; the render starts again once it answers");
        if (health.maps === false) throw new NetworkDown("Edit's relay has no map tiles configured; the render starts again once they answer");
      }
      // Chrome's alone: what WebKit doesn't draw here (`webkitDraws`), or a render WebKit let down.
      const chromeOnly = render.chrome === true || !webkitDraws(folder(app.store, id, name), map);
      // Its pages, WebKit's or Chrome's and how many: a stage, and its job's facts (they were a line of the log).
      await stage(
        "open pages",
        async () => {
          const pages = await renderPages.count(map, chromeOnly);
          const chromes = renderPages.chromes(map);
          for (let at = 0; at < pages; at++) {
            checkStop();
            try {
              opened.push(await devtools.open({ profile: RENDER_PROFILE, width: frame.width, height: frame.height, gpu: !(process.platform === "linux" && softwareDraws(folder(app.store, id, name), map)), what: "Rendering an effect", below: true, shared: true, webkit: !chromeOnly, spare: at > 0 }));
            } catch (error) {
              // Its pages past the first only while the machine has browsers to spare: it goes on in those it has.
              if (error instanceof devtools.NoSpareBrowser) break;
              // One page at least: the render goes on with those that opened, its frames kept (#93: a second Chrome that
              // didn't start failed the whole try).
              if (opened.length === 0) throw error;
              diag.warn("effects", `${id}: ${name}'s render goes on in ${opened.length} of ${pages} pages: ${diag.messageOf(error)}`);
              break;
            }
            // WebKit let a page down and it came back as Chrome's: no more pages than Chrome's own count.
            if (opened.length >= chromes && opened.some((page) => !webkit.isWebKit(page))) break;
          }
          render.webkit = opened.some((page) => webkit.isWebKit(page));
          const facts = { engine: render.webkit ? "WebKit" : "Chrome", pages: opened.length, ...(map ? { map } : {}) };
          trace.attrs(facts);
          render.span?.set(facts);
        },
        { silent: true },
      );
      checkStop();
      // Nothing behind the page: what it leaves unpainted is see-through.
      await Promise.all(opened.map((page) => page.call("Emulation.setDefaultBackgroundColorOverride", { color: { r: 0, g: 0, b: 0, a: 0 } })));
      const loaded = await stage("load pages", () => inWebKit(render, async () => {
        const loaded = await Promise.all(opened.map((page, at) => load(page, `${url}${key}-${at}`, `${key}-${at}`, id, name)));
        checkStop();
        // A page whose WebGL wouldn't start here says so first (this computer's, whatever broke after it), then one whose
        // window.ready failed (a map whose place wasn't found), not what breaks after either.
        const said = (await Promise.all(opened.map(async (page) => withWebgl(page, await page.evaluate<string[]>("[...window.__edit.errors]"))))).flat();
        const computer = said.find(noWebgl);
        if (computer !== undefined) throw new Error(`its page couldn't start: ${computer}`);
        const rejected = said.find((error) => error.startsWith("window.ready was rejected"));
        if (rejected !== undefined) throw new Error(`its ${rejected}`);
        if (!(loaded[0]!.duration > 0)) throw new Error("its page has no window.duration");
        if (!loaded[0]!.seek) throw new Error("its page has no window.seek(t)");
        return loaded;
      }), { silent: true });
      const duration = loaded[0]!.duration;
      render.frames = Math.max(1, Math.ceil(duration * frame.fps - 1e-6));
      count = Math.ceil(render.frames / per);
      // Stacked already (said, or a chunk made so): the chunks made plain before that are drawn again.
      const state = readState(statePath);
      stacked = state.stacked || Array.from({ length: count }, (_, n) => n).some((n) => fs.existsSync(chunkPath(n, true)));
      software = state.software;
      // Chunks of an earlier turn on the card: this turn's go there too (`hold`).
      onCard = !software && Array.from({ length: count }, (_, n) => n).some((n) => fs.existsSync(chunkPath(n, stacked)));
      if (onCard) madeOn = process.platform === "darwin" ? "h264_videotoolbox" : "h264_nvenc";
      if (stacked) for (let n = 0; n < count; n++) fs.rmSync(chunkPath(n, false), { force: true });
      const queue: number[] = [];
      let toDraw = 0;
      render.drawn = 0;
      for (let n = 0; n < count; n++) {
        const [first, end] = rangeOf(n);
        if (fs.existsSync(chunkPath(n, stacked))) {
          render.drawn += end - first;
          continue;
        }
        queue.push(n);
        for (let index = first; index < end; index++) {
          if (fs.existsSync(join(frames, frameName(index)))) render.drawn += 1;
          else toDraw += 1;
        }
      }
      render.began = Date.now();
      render.from = render.drawn;
      render.phase = "rendering";
      render.progressedAt = Date.now();
      // Room for what it holds at once (two chunks' frames, its chunks and the video joined from them), asked before it
      // draws, beside every other write under way (storage.ts claims), the disk's floor kept; the cleaner asked once.
      need = renderBytes(frame, toDraw, duration);
      let left = storage.spare(dir, need, WORK_FLOOR_BYTES);
      if (left < 0 && (await stage("room on the disk", () => storage.askForRoomAsync(storage.freeBytes(dir) - left), { wait: true })) > 0) left = storage.spare(dir, need, WORK_FLOOR_BYTES);
      if (left < 0) throw new DiskShort(-left);
      claim.bytes = need;
      const pixels = frame.width * frame.height;
      const stats = newDrawStats();
      const drawChunk = async (n: number) => {
        checkStop();
        // The code changed while it rendered: these frames are an older version's.
        if (keyOf(app.store, id, folder(app.store, id, name), frame) !== key) throw new Outdated();
        const [first, end] = rangeOf(n);
        const wanted: number[] = [];
        for (let index = first; index < end; index++) if (!fs.existsSync(join(frames, frameName(index)))) wanted.push(index);
        // Something else took the disk to its floor meanwhile: refused here, never written into ENOSPC.
        const free = storage.freeBytes(dir);
        if (wanted.length > 0 && free - wanted.length * pixels * PNG_BYTES_A_PIXEL < WORK_FLOOR_BYTES) throw new DiskShort(WORK_FLOOR_BYTES + wanted.length * pixels * PNG_BYTES_A_PIXEL - free);
        // Each page draws its share (every page-th frame, so each works across the chunk) in a process of its own,
        // its PNGs never on the server's thread (frame_capture.ts, or WebKit's own helper: webkit_page.ts); a page with no
        // address of its own draws here.
        if (opened.every((page) => page.target !== undefined || webkit.isWebKit(page))) {
          await captureShares(
            opened,
            wanted,
            frame,
            frames,
            () => keyOf(app.store, id, folder(app.store, id, name), frame) !== key,
            (bytes) => {
              hold(bytes);
              render.drawn += 1;
              render.progressedAt = Date.now();
              noteRenderHeavy(app.store.home, render);
            },
            stopError,
            (kill) => {
              killActive.add(kill);
              return () => killActive.delete(kill);
            },
            (page, ms, said) => noteFrame(stats, page, ms, said),
          );
          return;
        }
        let next = 0;
        await Promise.all(
          opened.map(async (page, at) => {
            for (;;) {
              checkStop();
              const index = wanted[next++];
              if (index === undefined) return;
              if (index % 60 === 0 && keyOf(app.store, id, folder(app.store, id, name), frame) !== key) throw new Outdated();
              const time = index / frame.fps;
              const began = performance.now();
              // A map's frame waits for its tiles while they keep coming (effect_map.html), the first ones longest.
              const drawn = await seekIn(page, time);
              checkStop();
              if (drawn.error !== undefined) throw new Error(`its page threw at ${time.toFixed(2)} s: ${firstLines(drawn.error)}`);
              const sought = performance.now();
              const shot = await page.call("Page.captureScreenshot", { format: "png", optimizeForSpeed: true, clip: { x: 0, y: 0, width: frame.width, height: frame.height, scale: 1 } }, 60_000);
              checkStop();
              if (typeof shot.data !== "string") throw new Error(`Chrome drew nothing at ${time.toFixed(2)} s`);
              const shotAt = performance.now();
              // Whole frames only: one cut short by a quit is drawn again.
              const path = join(frames, frameName(index));
              const png = Buffer.from(shot.data, "base64");
              fs.writeFileSync(`${path}.partial`, png);
              fs.renameSync(`${path}.partial`, path);
              hold(png.length);
              render.drawn += 1;
              render.progressedAt = Date.now();
              noteRenderHeavy(app.store.home, render);
              const done = performance.now();
              noteFrame(stats, at, done - began, { seek_ms: sought - began, shot_ms: shotAt - sought, write_ms: done - shotAt });
            }
          }),
        );
      };
      const encodeChunk = async (n: number) => {
        checkStop();
        const [first, end] = rangeOf(n);
        const input = ["-framerate", rate, "-start_number", String(first), "-i", join(frames, "frame-%05d.png")];
        const limit = ["-frames:v", String(end - first)];
        try {
          if (!stacked && !map && pngsHaveAlphaChannel(frames, first, end) && (await seeThrough(input, limit))) {
            stacked = true;
            writeAtomic(statePath, JSON.stringify({ stacked: true, software }));
            for (let m = 0; m < count; m++) {
              if (m === n || !fs.existsSync(chunkPath(m, false))) continue;
              hold(-fs.statSync(chunkPath(m, false)).size);
              fs.rmSync(chunkPath(m, false), { force: true });
              const [a, b] = rangeOf(m);
              render.drawn -= b - a;
              queue.push(m);
            }
          }
          const partial = join(frames, `chunk-${String(n).padStart(5, "0")}.partial.mp4`);
          const encode = async () => {
            const began = performance.now();
            // NVENC with a slot of the machine's card while it encodes (gpu.ts): the render's first chunk takes one where
            // there's room, else the whole render is libx264's; a render already on the card keeps on it (`hold`), and
            // one whose card stopped answering goes to libx264 as a refused one does (below).
            const card = software ? null : encoderHooks.card(`${name}'s render`, onCard);
            const hardware = software ? null : encoderHooks.hardware(card);
            if (hardware === null && !software) {
              if (onCard) throw new Error("the graphics card isn't responding");
              software = true;
              writeAtomic(statePath, JSON.stringify({ stacked, software }));
            }
            if (hardware !== null) {
              onCard = true;
              madeOn = hardware[1]!;
            }
            try {
              await tools.run([tools.ffmpeg(), "-hide_banner", "-loglevel", "error", "-y", ...input, ...limit, ...encodeArgs(frame, stacked, software ? null : hardware), "-an", partial], { background: true });
            } finally {
              card?.release();
              stats.encode.n += 1;
              stats.encode.ms += performance.now() - began;
            }
          };
          try {
            await encode();
          } catch (error) {
            // The hardware encoder refused (NVENC busy or out of memory while the card is shared): this chunk and the
            // rest on libx264, as review copies do (reviews.ts), and the chunks it made before drawn again, as joined
            // they'd play with the first one's encoder setup. A full disk is the disk's, never the encoder's.
            if (software || !onCard || outOfSpace(error) || outOfSpace(tools.saidOf(error))) throw error;
            software = true;
            writeAtomic(statePath, JSON.stringify({ stacked, software }));
            let again = 0;
            for (let m = 0; m < count; m++) {
              if (m === n || !fs.existsSync(chunkPath(m, stacked))) continue;
              hold(-fs.statSync(chunkPath(m, stacked)).size);
              fs.rmSync(chunkPath(m, stacked), { force: true });
              const [a, b] = rangeOf(m);
              render.drawn -= b - a;
              queue.push(m);
              again += 1;
            }
            diag.warn("effects", `${id}: ${name}'s frames didn't encode on ${madeOn} (${tools.saidOf(error)}): made with libx264 instead${again > 0 ? `, its ${again} chunks before drawn again` : ""}`);
            await encode();
          }
          fs.renameSync(partial, chunkPath(n, stacked));
          let freed = 0;
          for (let index = first; index < end; index++) {
            const path = join(frames, frameName(index));
            try {
              freed += fs.statSync(path).size;
              fs.rmSync(path);
            } catch {
              // Gone already.
            }
          }
          hold(fs.statSync(chunkPath(n, stacked)).size - freed);
        } catch (error) {
          if (error instanceof Outdated || error instanceof DiskShort || error instanceof Cancelled || error instanceof RenderLimit) throw error;
          throw new Error(`its frames didn't join into a video: ${tools.saidOf(error)}`);
        }
      };
      /**
       * Chunk `n` drawn by a WebKit page and made into its video with no PNGs, no frames on the disk and no
       * `seeThrough()` pass: on a Mac by the page's helper itself (`encodeInWebKit`), elsewhere as raw premultiplied
       * BGRA down a FIFO into FFmpeg (`throughFfmpeg`). `"restack"`: a plain chunk turned see-through, to be made
       * again stacked.
       */
      const streamChunk = async (page: webkit.WebKitPage, pageIdx: number, n: number): Promise<"ok" | "restack"> => {
        checkStop();
        const [first, end] = rangeOf(n);
        const indexes = Array.from({ length: end - first }, (_, k) => first + k);
        const partial = join(frames, `chunk-${String(n).padStart(5, "0")}.partial.mp4`);
        const stackedHere = stacked;
        let chunkDrawn = 0;
        let attempt = 0;
        /** Each frame the page says it drew: its timings, the render's progress, and whether its code moved on meanwhile (then `stale`). */
        let stale = false;
        let lastAt = performance.now();
        let counted = 0;
        const landed = (times: webkit.FrameTimes, then: () => void) => {
          const now = performance.now();
          noteFrame(stats, pageIdx, now - lastAt, times);
          lastAt = now;
          render.drawn += 1;
          chunkDrawn += 1;
          render.progressedAt = Date.now();
          noteRenderHeavy(app.store.home, render);
          if (++counted % 60 === 0 && keyOf(app.store, id, folder(app.store, id, name), frame) !== key) {
            stale = true;
            then();
          }
        };
        /**
         * The chunk made by the page's helper itself on this Mac's video hardware (edit-webkit.swift `encode`): each frame
         * drawn into the encoder's own memory, never down a FIFO into FFmpeg (which turned it to 4:2:0 on the processor and
         * handed it back to the same hardware). Null where the helper is older and has no `encode`.
         */
        const encodeInWebKit = async (): Promise<"ok" | "restack" | null> => {
          const kill = () => page.close();
          killActive.add(kill);
          try {
            const { restack } = await page.encode!({ indexes, fps: frame.fps, rate, out: partial, stacked: stackedHere, ...videoRate(frame, stackedHere), seekMs: waits.seekMs }, (_index, times) => landed(times, kill));
            if (stale) throw new Outdated();
            checkStop();
            return restack ? "restack" : "ok";
          } catch (error) {
            if (stale) throw new Outdated();
            checkStop();
            if (!/unknown op/i.test(diag.messageOf(error))) throw error;
            render.drawn -= chunkDrawn;
            chunkDrawn = 0;
            return null;
          } finally {
            killActive.delete(kill);
          }
        };
        const throughFfmpeg = async (hardware: string[] | null): Promise<"ok" | "restack"> => {
          const fifo = join(frames, `stream-${n}-${process.pid}-${Date.now()}-${pageIdx}-${++attempt}.bgra`);
          fs.rmSync(fifo, { force: true });
          const mk = Bun.spawn(["mkfifo", fifo], { stdin: "ignore", stdout: "ignore", stderr: "pipe" });
          const [mkCode, mkErr] = await Promise.all([mk.exited, new Response(mk.stderr).text()]);
          if (mkCode !== 0) throw new Error(`mkfifo failed: ${mkErr.trim()}`);
          const unblockFifo = () => {
            try {
              const fd = fs.openSync(fifo, fs.constants.O_RDONLY | fs.constants.O_NONBLOCK);
              fs.closeSync(fd);
            } catch {
              // Already closed or removed.
            }
          };
          const rawInput = ["-f", "rawvideo", "-pix_fmt", "bgra", "-s", `${frame.width}x${frame.height}`, "-framerate", rate, "-i", fifo];
          const ffCmd = [tools.ffmpeg(), "-hide_banner", "-loglevel", "error", "-y", ...rawInput, "-frames:v", String(indexes.length), ...encodeArgs(frame, stackedHere, software ? null : hardware, true), "-an", partial];
          const ff = Bun.spawn(playing.belowCommand(ffCmd), { stdin: "ignore", stdout: "ignore", stderr: "pipe" });
          const ffStderr = new Response(ff.stderr).text();
          let sawAlpha = false;
          const killPair = () => {
            try { ff.kill(); } catch {}
            unblockFifo();
            page.close();
          };
          killActive.add(killPair);
          try {
            const streamWork = page.stream!({ indexes, fps: frame.fps, fifo, seekMs: waits.seekMs }, (_idx, _bytes, times, alpha) => {
              if (!stackedHere && alpha === true) {
                sawAlpha = true;
                try { ff.kill(); } catch {}
                unblockFifo();
              }
              landed(times, killPair);
            });
            const [streamResult, ffCode, errText] = await Promise.all([
              streamWork.then(() => null, (err: unknown) => err),
              ff.exited,
              ffStderr,
            ]);
            if (stale) throw new Outdated();
            checkStop();
            if (sawAlpha) return "restack";
            if (streamResult !== null) {
              try { ff.kill(); } catch {}
              throw streamResult;
            }
            if (ffCode !== 0) {
              throw new Error(tools.ffmpegSaid(errText) ?? `ffmpeg exited ${ffCode}`);
            }
            return "ok";
          } finally {
            killActive.delete(killPair);
            unblockFifo();
            fs.rmSync(fifo, { force: true });
          }
        };
        const runStream = async (): Promise<"ok" | "restack"> => {
          stale = false;
          counted = 0;
          lastAt = performance.now();
          const began = performance.now();
          const card = software ? null : encoderHooks.card(`${name}'s render`, onCard);
          try {
            const hardware = software ? null : encoderHooks.hardware(card);
            if (hardware === null && !software) {
              if (onCard) throw new Error("the graphics card isn't responding");
              software = true;
              writeAtomic(statePath, JSON.stringify({ stacked, software }));
            }
            if (hardware !== null) {
              onCard = true;
              madeOn = hardware[1]!;
            }
            // A Mac's: the helper makes the video itself, on the same hardware FFmpeg's would (H.264 is kept within its
            // 4096 lines by FFmpeg's scale, so a 4K project's stack is FFmpeg's).
            if (hardware !== null && hardware[1] === "h264_videotoolbox" && inProcess && typeof page.encode === "function" && !(stackedHere && frame.height * 2 > 4096)) {
              const made = await encodeInWebKit();
              if (made !== null) {
                madeOn = IN_WEBKIT;
                return made;
              }
              inProcess = false;
            }
            return await throughFfmpeg(hardware);
          } finally {
            card?.release();
            stats.encode.n += 1;
            stats.encode.ms += performance.now() - began;
          }
        };
        try {
          let outcome: "ok" | "restack";
          try {
            outcome = await runStream();
          } catch (error) {
            if (error instanceof Outdated || error instanceof DiskShort || error instanceof Cancelled || error instanceof RenderLimit) throw error;
            if (software || !onCard || outOfSpace(error) || outOfSpace(tools.saidOf(error))) throw error;
            // Hardware encoder refused: fall back to libx264 on a clean FIFO.
            software = true;
            writeAtomic(statePath, JSON.stringify({ stacked, software }));
            render.drawn -= chunkDrawn;
            chunkDrawn = 0;
            let again = 0;
            for (let m = 0; m < count; m++) {
              if (m === n || !fs.existsSync(chunkPath(m, stacked))) continue;
              hold(-fs.statSync(chunkPath(m, stacked)).size);
              fs.rmSync(chunkPath(m, stacked), { force: true });
              const [a, b] = rangeOf(m);
              render.drawn -= b - a;
              queue.push(m);
              again += 1;
            }
            diag.warn("effects", `${id}: ${name}'s raw stream didn't encode on ${madeOn} (${tools.saidOf(error)}): made with libx264 instead${again > 0 ? `, its ${again} chunks before drawn again` : ""}`);
            fs.rmSync(partial, { force: true });
            outcome = await runStream();
          }
          if (outcome === "restack" || (!stackedHere && stacked)) {
            fs.rmSync(partial, { force: true });
            if (!stacked) {
              stacked = true;
              writeAtomic(statePath, JSON.stringify({ stacked: true, software }));
              for (let m = 0; m < count; m++) {
                if (m === n || !fs.existsSync(chunkPath(m, false))) continue;
                hold(-fs.statSync(chunkPath(m, false)).size);
                fs.rmSync(chunkPath(m, false), { force: true });
                const [a, b] = rangeOf(m);
                render.drawn -= b - a;
                queue.push(m);
              }
            }
            render.drawn -= chunkDrawn;
            queue.unshift(n);
            return "restack";
          }
          fs.renameSync(partial, chunkPath(n, stackedHere));
          hold(fs.statSync(chunkPath(n, stackedHere)).size);
          return "ok";
        } finally {
          fs.rmSync(partial, { force: true });
        }
      };
      // One chunk drawn while the one before it is encoded: at most two chunks' frames on the disk.
      // When all opened pages are WebKit with raw BGRA FIFO streaming, each page streams whole contiguous chunks
      // directly into FFmpeg in parallel (zero PNGs, zero temp frame disk usage, zero `seeThrough()` pass).
      let encoding: Promise<void> = Promise.resolve();
      let drawnThisTurn = 0;
      drawingSince = Date.now();
      let gaveWay: boolean;
      try {
        gaveWay = await stage(
        "draw",
        async () => {
          const span = trace.current();
          const drawing = span?.tally("chunk drawn");
          const forPlay = span?.tally("a play");
          const forEncoder = span?.tally("the encoder");
          /** `work`, its time counted as a wait on `tally` when it held anything up. */
          const waitedOn = async (tally: trace.Tally | undefined, work: () => Promise<void>) => {
            const began = performance.now();
            await work();
            const took = performance.now() - began;
            if (took >= 1) tally?.add(took, took);
          };
          const canStreamWebKit =
            opened.length > 0 &&
            opened.every((page) => webkit.isWebKit(page) && typeof page.stream === "function" && typeof page.probeAlpha === "function") &&
            Bun.which("mkfifo") !== null;
          let useRawStream = canStreamWebKit;
          if (useRawStream && !stacked && queue.length > 0) {
            // Probe frame 0's alpha once (~10 ms) so transparent effects start stacked on the very first chunk.
            try {
              const [firstFrame] = rangeOf(queue[0]!);
              const firstPage = opened[0] as webkit.WebKitPage;
              await seekIn(firstPage, firstFrame / frame.fps);
              if (await firstPage.probeAlpha!()) {
                stacked = true;
                writeAtomic(statePath, JSON.stringify({ stacked: true, software }));
              }
            } catch (error) {
              // Older pre-built edit-webkit binary without `op: "alpha"` / `op: "stream"`: fall back seamlessly to PNGs.
              if (/unknown op/i.test(diag.messageOf(error))) {
                useRawStream = false;
              } else {
                throw error;
              }
            }
          }
          try {
            if (useRawStream) {
              let yielded = false;
              await inWebKit(render, async () => {
                await Promise.all(
                  opened.map(async (page, pageIdx) => {
                    const wk = page as webkit.WebKitPage;
                    for (;;) {
                      checkStop();
                      if (drawnThisTurn > 0 && turn.shouldYield()) {
                        yielded = true;
                        return;
                      }
                      const n = queue.shift();
                      if (n === undefined) return;
                      await waitedOn(forPlay, () => giveWayToPlay(render.project, render.name));
                      checkStop();
                      const began = performance.now();
                      const result = await streamChunk(wk, pageIdx, n);
                      const took = performance.now() - began;
                      drawing?.add(took);
                      stats.drawMs += took;
                      if (result === "ok") drawnThisTurn += 1;
                    }
                  }),
                );
              });
              return yielded;
            }
            for (;;) {
              checkStop();
              if (queue.length === 0) {
                await waitedOn(forEncoder, () => encoding);
                if (queue.length === 0) return false;
              }
              // Another project's render goes first (render_turns.ts): this one gives way at a chunk's end, at least one chunk
              // drawn each turn, its chunks kept for its next turn, which goes on from them.
              if (drawnThisTurn > 0 && turn.shouldYield()) {
                await waitedOn(forEncoder, () => encoding);
                return true;
              }
              const n = queue.shift()!;
              // A play on this Mac comes first: the next chunk waits for it to stop (kenobi, Nov 17: a render's FFmpeg at
              // 160–400% CPU beside a cold play of Cops Found 3 Bodies); for a few seconds only when an export waits on it.
              await waitedOn(forPlay, () => giveWayToPlay(render.project, render.name));
              checkStop();
              const began = performance.now();
              await inWebKit(render, () => drawChunk(n));
              const took = performance.now() - began;
              drawing?.add(took);
              stats.drawMs += took;
              drawnThisTurn += 1;
              await waitedOn(forEncoder, () => encoding);
              encoding = encodeChunk(n);
              encoding.catch(() => {});
            }
          } finally {
            span?.set(drawnFacts(stats, render.drawn - (render.from ?? 0), drawnThisTurn));
          }
        },
        { silent: true },
        );
      } finally {
        if (drawingSince !== null) render.limitMs += Date.now() - drawingSince;
        drawingSince = null;
      }
      if (gaveWay) {
        turnSpan?.set({ gave_way: true, at: render.drawn });
        return true;
      }
    } finally {
      render.abort = undefined;
      // What its page asked through Edit's relay failing during the render (a tile, a place) is the network's: its
      // picture was made without it, so it's never kept (a map low on detail, a page that took a 502 for its answer:
      // Dec 9, a slow Mac's), and it renders again by itself once the relay answers.
      lostToNetwork = failedThrough(id, name, turnBegan);
      if (map) {
        const found = await Promise.all(
          opened.map(async (page) => {
            if (page.closed) return [];
            return mapReportsOf(await page.evaluate<unknown>("window.__editMapReports ?? []", 5_000).catch(() => []));
          }),
        );
        const reports = found.flat();
        if (reports.length > 0) {
          render.mapReports = [...(render.mapReports ?? []), ...reports];
          const all = render.mapReports;
          const engine = render.webkit === true ? "WebKit" : "Chrome";
          render.span?.set(mapAttrsOf(all));
          render.note = mapNoteOf(all, engine) ?? undefined;
          const frames = reports.reduce((sum, one) => sum + one.frames, 0);
          const withTiles = reports.reduce((sum, one) => sum + one.frames_with_tiles, 0);
          const empty = reports.reduce((sum, one) => sum + one.empty_frames, 0);
          const tileFailures = tileFailuresOf(reports);
          const warnings: string[] = [];
          if (frames > 0 && withTiles === 0) warnings.push("no 3D tiles were in view");
          else if (empty > 0) warnings.push(`${empty} of ${frames} frames had no 3D tiles in view`);
          if (tileFailures > 0) warnings.push(`${tileFailures} tile${tileFailures === 1 ? "" : "s"} failed to load, so parts may be low detail`);
          const last = reports.map((one) => one.last_tile_failure).find((one) => one !== null);
          if (lostToNetwork === null && warnings.length > 0) diag.warn("effects", `${id}: ${name}'s map render finished with ${warnings.join(" and ")}${last === undefined ? "" : ` (last tile failure: ${last})`}`);
        }
      }
      for (const page of opened) page.close();
    }
    if (lostToNetwork !== null) throw new Error(`its page couldn't get what it asked through Edit (${lostToNetwork})`);
    const partial = join(dir, `${name}-${key}.partial.mp4`);
    // The joined video is as big as its chunks: room for it asked now, at their real size (its chunks are kept, so a
    // Retry once there's room only joins them).
    let chunkBytes = 0;
    for (let n = 0; n < count; n++) chunkBytes += fs.statSync(chunkPath(n, stacked)).size;
    need = chunkBytes;
    held = 0;
    claim.bytes = 0;
    let room = storage.spare(dir, chunkBytes, WORK_FLOOR_BYTES, claim);
    if (room < 0 && (await stage("room on the disk", () => storage.askForRoomAsync(storage.freeBytes(dir) - room), { wait: true })) > 0) room = storage.spare(dir, chunkBytes, WORK_FLOOR_BYTES, claim);
    if (room < 0) throw new DiskShort(-room);
    claim.bytes = chunkBytes;
    try {
      const list = join(frames, "chunks.txt");
      fs.writeFileSync(list, `${Array.from({ length: count }, (_, n) => `file '${chunkPath(n, stacked).replaceAll("'", "'\\''")}'`).join("\n")}\n`);
      // Which encoder made it (Nov 22: whether a render was the card's or the processor's couldn't be told): its join's
      // facts and its job's, with its size and whether it's stacked (see-through).
      const encoder = software ? "libx264" : madeOn;
      await stage("join", () => tools.run([tools.ffmpeg(), "-hide_banner", "-loglevel", "error", "-y", "-f", "concat", "-safe", "0", "-i", list, "-c", "copy", "-an", "-movflags", "+faststart", partial]), { silent: true, attrs: { chunks: count, bytes: chunkBytes } });
      fs.renameSync(partial, out);
      render.drew = true;
      render.span?.set({ encoder, bytes: chunkBytes, ...(stacked ? { stacked } : {}) });
    } catch (error) {
      fs.rmSync(partial, { force: true });
      throw new Error(`its frames didn't join into a video: ${tools.saidOf(error)}`);
    }
    fs.rmSync(frames, { recursive: true, force: true });
    return false;
  } catch (error) {
    // Outrun by the code: its frames are of a version nobody will play.
    if (error instanceof Outdated) fs.rmSync(frames, { recursive: true, force: true });
    throw error;
  } finally {
    claim.release();
  }
}

/** What a render found (`state.json`): see-through, so its chunks are stacked; the hardware encoder failed it, so they're libx264's. */
function readState(path: string): { stacked: boolean; software: boolean } {
  try {
    const read = JSON.parse(fs.readFileSync(path, "utf8")) as { stacked?: unknown; software?: unknown };
    return { stacked: read.stacked === true, software: read.software === true };
  } catch {
    return { stacked: false, software: false };
  }
}

/** A PNG drawn for speed: about one and a half bytes a pixel. */
const PNG_BYTES_A_PIXEL = 1.5;
/** About how much of its frames a render's chunk holds (`bytes`: two seconds of 1080p); a seam for tests. */
export const chunkHooks = { bytes: 200_000_000 };

/** Frames in a render's chunk: about `chunkHooks.bytes` of its frames, in whole keyframe intervals (half a second), one at least. */
export function chunkFrames(frame: { width: number; height: number; fps: number }): number {
  const gop = Math.max(1, Math.round(frame.fps / 2));
  const fit = Math.floor(chunkHooks.bytes / (frame.width * frame.height * PNG_BYTES_A_PIXEL));
  return gop * Math.max(1, Math.floor(fit / gop));
}

/**
 * How a render's frames are encoded (each chunk alike, so they join by a stream copy): at most twice the bitrate of
 * Edit's best export (export.rs: 0.14 bits a pixel), which is what the render goes into (uncapped, the agent's first
 * board, grain on every frame, was 204 MB for 12 s, too much to send up for the cloud); on the video hardware where
 * there is some (the encoder Edit's export uses: tools.hardwareH264; on a busy M1, libx264 took 75 s to join a 12 s
 * board's frames, Nov 11, kenobi), else libx264 by quality under the cap. Stacked, it's twice the pixels (the alpha
 * half costs little). Every render plays as it is, with no preview copy to seek in (a preview made of each, ~1 MB a
 * second, was thrown away once it went up): a keyframe every half second and no B-frames. Kept within H.264's 4096
 * lines: a 4K project's stack is half size.
 */
/** The hardware encoder a render's chunks are made on, null for libx264 (tests: one that fails). */
export const encoderHooks = {
  /** A chunk's slot of the card (gpu.ts): where there's room for a render starting, counted for one already on it. */
  card: (label: string, onCard: boolean): gpuCard.Slot | null => (onCard ? gpuCard.hold(label) : gpuCard.video(label)),
  hardware: (card: gpuCard.Slot | null): string[] | null => tools.hardwareH264(card),
  /** A Mac's WebKit makes its chunks' video itself (edit-webkit.swift `encode`), not FFmpeg from its frames (benches: each). */
  inProcess: process.platform === "darwin",
};

/** What made a chunk made by WebKit's helper (the render's `encoder`). */
const IN_WEBKIT = "videotoolbox in edit-webkit";

/** A render's bitrate (at most twice the best export's, half as much again stacked) and keyframe interval, FFmpeg's and the helper's alike. */
function videoRate(frame: { width: number; height: number; fps: number }, stacked: boolean): { bitrate: number; gop: number } {
  const cap = Math.round(frame.width * frame.height * frame.fps * 0.14 * 2);
  return { bitrate: stacked ? Math.round(cap * 1.5) : cap, gop: Math.max(1, Math.round(frame.fps / 2)) };
}

function encodeArgs(frame: { width: number; height: number; fps: number }, stacked: boolean, hardware: string[] | null, premultipliedBgra = false): string[] {
  const { bitrate: rate, gop: interval } = videoRate(frame, stacked);
  const shrink = Math.min(1, 4096 / (frame.height * 2));
  const gop = ["-g", String(interval), "-bf", "0"];
  const encode = hardware === null ? ["-c:v", "libx264", "-preset", "medium", "-crf", "17", "-maxrate", String(rate), "-bufsize", String(rate * 2)] : [...hardware, "-b:v", String(rate), "-maxrate", String(rate), "-bufsize", String(rate * 2)];
  const shrinkScale = shrink < 1 ? `,scale=${even(frame.width * shrink)}:${even(frame.height * 2 * shrink)}` : "";
  const picture = stacked
    ? [
        "-filter_complex",
        premultipliedBgra
          ? `[0:v]split[c][m];[c]${TO_VIDEO}[p];[m]alphaextract,scale=out_range=tv,format=yuv420p[a];[p][a]vstack=inputs=2${shrinkScale},${TAGGED}`
          : `[0:v]format=rgba,split[c][m];[c]premultiply=inplace=1,${TO_VIDEO}[p];[m]alphaextract,scale=out_range=tv,format=yuv420p[a];[p][a]vstack=inputs=2${shrinkScale},${TAGGED}`,
      ]
    : ["-vf", `${TO_VIDEO},${TAGGED}`];
  return [...picture, ...encode, ...gop, ...VIDEO_TAGS];
}

/**
 * The room a render asks for before it draws: two chunks of its frames still to draw (one drawn while the one
 * before is encoded), and those chunks' video twice (each chunk, and its share of the video joined from them), at
 * most twice the best export's bitrate (as the encode caps it) and half as much again stacked. The whole video's
 * room is asked for at the join, at the chunks' real size (`drawAndJoin`): asked up front at the cap, an hour of
 * subtitles reserved about 30 GB for what's mostly see-through, and both of Sphe's M4 edits were refused with
 * 20 GB free (Nov 18); each chunk is already drawn only above the floor.
 */
export function renderBytes(frame: { width: number; height: number; fps: number }, frames: number, seconds: number): number {
  const inFlight = Math.min(seconds, (2 * chunkFrames(frame)) / frame.fps);
  const video = (inFlight * frame.width * frame.height * frame.fps * 0.14 * 2 * 1.5) / 8;
  return Math.ceil(Math.min(frames, 2 * chunkFrames(frame)) * frame.width * frame.height * PNG_BYTES_A_PIXEL + 2 * video);
}

/** The frames (RGB) as footage is: BT.709, video range, 4:2:0, and tagged so (the engine's fast path reads it as it is). */
const TO_VIDEO = "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p";
/** Its frames said to be BT.709 throughout: FFmpeg 8 writes untagged frames' primaries and transfer as unknown, `VIDEO_TAGS` or not (export.rs `BT709`; Dec 14, every render), where the helper's own encode (`encodeInWebKit`) tags them. */
const TAGGED = "setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709";
const VIDEO_TAGS = ["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-color_range", "tv"];

/** Even, as H.264's 4:2:0 wants a size. */
function even(value: number): number {
  return Math.max(2, Math.round(value / 2) * 2);
}

/** Fast PNG IHDR color-type check: skips the extra FFmpeg `seeThrough` pass when no PNG in `[first, end)` carries an alpha channel. */
function pngsHaveAlphaChannel(dir: string, first: number, end: number): boolean {
  const header = Buffer.allocUnsafe(26);
  for (let index = first; index < end; index++) {
    let fd: number | undefined;
    try {
      fd = fs.openSync(join(dir, frameName(index)), "r");
      const n = fs.readSync(fd, header, 0, 26, 0);
      // PNG signature (8) + IHDR length/type (8) + width/height (8) + bitDepth (1) + colorType (1) at offset 25.
      // Color types 3 (palette/tRNS), 4 (gray+alpha), 6 (RGBA) can carry transparency; 0 (gray) and 2 (RGB) cannot.
      if (n < 26 || header[25] !== 2) return true;
    } catch {
      return true;
    } finally {
      if (fd !== undefined) fs.closeSync(fd);
    }
  }
  return false;
}

/** Whether any of the frames (`input`: FFmpeg's arguments for them, `limit` how many) has a pixel less than opaque. */
async function seeThrough(input: string[], limit: string[] = []): Promise<boolean> {
  const out = new TextDecoder().decode(await tools.run([tools.ffmpeg(), "-hide_banner", "-loglevel", "error", ...input, ...limit, "-vf", "format=rgba,alphaextract,signalstats,metadata=print:key=lavfi.signalstats.YMIN:file=-", "-f", "null", "-"], { background: true }));
  return [...out.matchAll(/YMIN=(\d+)/g)].some((match) => Number(match[1]) < 255);
}

/** The command that draws a share of a render's frames (frame_capture.ts): the compiled `edit capture-frames`, or the file run by bun. */
function captureCommand(): string[] {
  const compiled = Bun.main.startsWith("/$bunfs/") || Bun.main.startsWith("B:\\~BUN\\");
  return compiled ? [process.execPath, "capture-frames"] : [process.execPath, join(import.meta.dir, "frame_capture.ts")];
}

/** One frame's times as a capture tells them (frame_capture.ts, WebKit's helper): its seek, its screenshot and its write (ms). */
type FrameTimes = webkit.FrameTimes;

/** What a map page says of the tiles it drew (`effect_map.html`): numbers it doesn't have read as zero. */
interface MapReport {
  frames: number;
  frames_with_tiles: number;
  empty_frames: number;
  tile_failures: number;
  tile_failure_keys: string[];
  last_tile_failure: string | null;
  selected: number;
  triangles: number;
  pending: number;
  processing: number;
  max_geometric_error: number;
  renderer: string;
}

/** `window.__editMapReports` as far as it can be believed. */
function mapReportsOf(value: unknown): MapReport[] {
  if (!Array.isArray(value)) return [];
  const number = (one: Record<string, unknown>, name: string) => (typeof one[name] === "number" && Number.isFinite(one[name]) ? (one[name] as number) : 0);
  return value.flatMap((one) => {
    if (typeof one !== "object" || one === null) return [];
    const row = one as Record<string, unknown>;
    return [
      {
        frames: number(row, "frames"),
        frames_with_tiles: number(row, "frames_with_tiles"),
        empty_frames: number(row, "empty_frames"),
        tile_failures: number(row, "tile_failures"),
        tile_failure_keys: Array.isArray(row.tile_failure_keys) ? row.tile_failure_keys.filter((one): one is string => typeof one === "string").slice(0, 100) : [],
        last_tile_failure: typeof row.last_tile_failure === "string" ? row.last_tile_failure.slice(0, 160) : null,
        selected: number(row, "selected"),
        triangles: number(row, "triangles"),
        pending: number(row, "pending"),
        processing: number(row, "processing"),
        max_geometric_error: number(row, "max_geometric_error"),
        renderer: typeof row.renderer === "string" ? row.renderer.slice(0, 120) : "",
      },
    ];
  });
}

/** Distinct tile failures across the render's pages: the pages often ask for the same tile, so summing them would count one hole once a page. */
function tileFailuresOf(reports: MapReport[]): number {
  const keys = new Set(reports.flatMap((one) => one.tile_failure_keys));
  return keys.size > 0 ? keys.size : Math.max(...reports.map((one) => one.tile_failures), 0);
}

/** The reports summed into the render result's note (`renderNotes`): renderer first, then whether its frames had 3D tiles. */
function mapNoteOf(reports: MapReport[], engine: string): string | null {
  const frames = reports.reduce((sum, one) => sum + one.frames, 0);
  if (frames === 0) return null;
  const withTiles = reports.reduce((sum, one) => sum + one.frames_with_tiles, 0);
  const empty = reports.reduce((sum, one) => sum + one.empty_frames, 0);
  const failed = tileFailuresOf(reports);
  const pieces = [`drawn in ${engine}`];
  if (withTiles > 0 && empty === 0) pieces.push("3D tiles present");
  else if (withTiles > 0) pieces.push(`${empty} of ${frames} frames without 3D tiles`);
  else pieces.push("no 3D tiles in view");
  if (failed > 0) pieces.push(`${failed} tile${failed === 1 ? "" : "s"} failed to load, so parts may be low detail`);
  const coarsest = Math.max(...reports.map((one) => one.max_geometric_error));
  if (Number.isFinite(coarsest) && coarsest > 0) pieces.push(`coarsest tile error ${coarsest < 10 ? Math.round(coarsest * 10) / 10 : Math.round(coarsest)} m`);
  const software = reports.map((one) => one.renderer).find((one) => /swiftshader|llvmpipe|software/i.test(one));
  if (software !== undefined) pieces.push(`software WebGL (${software})`);
  return pieces.join("; ");
}

/** Small facts about a map render for its job (`timings.jsonl`). */
function mapAttrsOf(reports: MapReport[]): trace.Attrs {
  if (reports.length === 0) return {};
  const sum = (name: "frames" | "frames_with_tiles" | "empty_frames") => reports.reduce((total, one) => total + one[name], 0);
  const renderers = [...new Set(reports.map((one) => one.renderer).filter((one) => one !== ""))];
  const out: trace.Attrs = {
    map_frames: sum("frames"),
    map_frames_with_tiles: sum("frames_with_tiles"),
    map_empty_frames: sum("empty_frames"),
    map_tile_failures: tileFailuresOf(reports),
  };
  const selected = Math.max(...reports.map((one) => one.selected));
  const triangles = Math.max(...reports.map((one) => one.triangles));
  const geometric = Math.max(...reports.map((one) => one.max_geometric_error));
  if (Number.isFinite(selected)) out.map_selected_tiles = selected;
  if (Number.isFinite(triangles)) out.map_triangles = triangles;
  if (Number.isFinite(geometric) && geometric > 0) out.map_coarsest_tile_error_m = Math.round(geometric * 10) / 10;
  if (renderers.length > 0) out.map_webgl_renderer = renderers.join("; ").slice(0, 160);
  return out;
}

/** What a turn's pages drew (`drawAndJoin`), for its draw stage's facts (`drawnFacts`). */
interface DrawStats {
  /** Each page's frames and their time (from its share's start, frame to frame). */
  pages: { frames: number; ms: number }[];
  seek: { n: number; ms: number; worst: number };
  shot: { n: number; ms: number };
  write: { n: number; ms: number };
  encode: { n: number; ms: number };
  /** The chunks' drawing, one after another (ms). */
  drawMs: number;
}

function newDrawStats(): DrawStats {
  return { pages: [], seek: { n: 0, ms: 0, worst: 0 }, shot: { n: 0, ms: 0 }, write: { n: 0, ms: 0 }, encode: { n: 0, ms: 0 }, drawMs: 0 };
}

/** A frame page `page` drew in `ms`, with its own times when the capture told them. */
function noteFrame(stats: DrawStats, page: number, ms: number, said: FrameTimes): void {
  const one = (stats.pages[page] ??= { frames: 0, ms: 0 });
  one.frames += 1;
  one.ms += ms;
  if (typeof said.seek_ms === "number") {
    stats.seek.n += 1;
    stats.seek.ms += said.seek_ms;
    stats.seek.worst = Math.max(stats.seek.worst, said.seek_ms);
  }
  if (typeof said.shot_ms === "number") {
    stats.shot.n += 1;
    stats.shot.ms += said.shot_ms;
  }
  if (typeof said.write_ms === "number") {
    stats.write.n += 1;
    stats.write.ms += said.write_ms;
  }
}

/**
 * A draw stage's facts, the most telling first: its frames and their speed, a frame's seek (the page drawing it: a
 * map's tiles, a heavy page), screenshot and write, the chunks' encoding, then each page's frames and speed.
 */
function drawnFacts(stats: DrawStats, frames: number, chunks: number): trace.Attrs {
  const tenth = (value: number) => Math.round(value * 10) / 10;
  const out: trace.Attrs = { frames };
  if (stats.drawMs > 0 && frames > 0) out.fps = tenth(frames / (stats.drawMs / 1000));
  if (stats.seek.n > 0) {
    out.seek_avg_ms = tenth(stats.seek.ms / stats.seek.n);
    out.seek_worst_ms = tenth(stats.seek.worst);
  }
  if (stats.shot.n > 0) out.shot_avg_ms = tenth(stats.shot.ms / stats.shot.n);
  if (stats.write.n > 0) out.write_avg_ms = tenth(stats.write.ms / stats.write.n);
  if (stats.encode.n > 0) out.encode_ms = Math.round(stats.encode.ms);
  out.chunks = chunks;
  const pages = stats.pages.flatMap((one) => (one === undefined ? [] : [`${one.frames} at ${one.ms > 0 ? tenth(one.frames / (one.ms / 1000)) : "?"} fps`]));
  if (pages.length > 0) out.pages = pages.join(", ");
  return out;
}

/**
 * Draws `wanted` across `pages`, each page's share by a process of its own (frame_capture.ts), counting each frame as
 * it lands (`landed`, its PNG's size; `told`, which page drew it, in how long, and its own times when Chrome's capture
 * says them). Its code changing meanwhile (`outdated`, asked every 60 frames) stops them all.
 */
async function captureShares(
  pages: devtools.Page[],
  wanted: number[],
  frame: ReturnType<typeof frameOf>,
  dir: string,
  outdated: () => boolean,
  landed: (bytes: number) => void,
  stopError?: () => Error | null,
  registerKill?: (kill: () => void) => () => void,
  told?: (page: number, ms: number, said: FrameTimes) => void,
): Promise<void> {
  const children: ReturnType<typeof Bun.spawn>[] = [];
  /** WebKit's pages drawing their own shares (webkit_page.ts): stopped by closing them. */
  const drawing: devtools.Page[] = [];
  let counted = 0;
  let stale = false;
  let stopped: Error | null = null;
  // A page drawing its share stops only when the render does (or its code changed): one chunk's end leaves it for the next.
  let ending = false;
  const killAll = () => {
    for (const each of children) each.kill();
    if (!ending) for (const page of drawing) page.close();
  };
  const checkStop = (): boolean => {
    const err = stopError?.() ?? null;
    if (err === null) return false;
    stopped ??= err;
    killAll();
    return true;
  };
  const unregister = registerKill?.(() => {
    checkStop();
    killAll();
  });
  const timer = stopError === undefined ? null : setInterval(() => {
    checkStop();
  }, 2_000);
  timer?.unref?.();
  const one = async (page: devtools.Page, indexes: number[], at: number) => {
    if (indexes.length === 0) return;
    if (checkStop()) throw stopped!;
    // Each frame's time on its page: from the share's start, then from the frame before.
    let last = performance.now();
    const timed = (said: FrameTimes) => {
      const now = performance.now();
      told?.(at, now - last, said);
      last = now;
    };
    if (webkit.isWebKit(page)) {
      drawing.push(page);
      let failed: unknown = null;
      await page
        .frames({ indexes, fps: frame.fps, dir, seekMs: waits.seekMs }, (_, bytes, times) => {
          landed(bytes);
          timed(times);
          if (checkStop()) return;
          if (++counted % 60 === 0 && outdated()) {
            stale = true;
            killAll();
          }
        })
        .catch((error: unknown) => (failed = error));
      if (stopped !== null) throw stopped;
      const after = stopError?.() ?? null;
      if (after !== null) throw after;
      if (stale) throw new Outdated();
      if (failed !== null) throw failed;
      return;
    }
    const spec: frameCapture.Spec = { target: page.target!, indexes, fps: frame.fps, width: frame.width, height: frame.height, dir, seekMs: waits.seekMs };
    const child = Bun.spawn(captureCommand(), { stdin: new Blob([JSON.stringify(spec)]), stdout: "pipe", stderr: "ignore" });
    children.push(child);
    let said: string | null = null;
    let rest = "";
    const decoder = new TextDecoder();
    for await (const chunk of child.stdout as ReadableStream<Uint8Array>) {
      rest += decoder.decode(chunk, { stream: true });
      let at = rest.indexOf("\n");
      while (at >= 0) {
        const line = rest.slice(0, at);
        rest = rest.slice(at + 1);
        at = rest.indexOf("\n");
        let message: { index?: number; bytes?: number; error?: string } & FrameTimes;
        try {
          message = JSON.parse(line) as typeof message;
        } catch {
          continue;
        }
        if (message.error !== undefined) said = message.error;
        else if (typeof message.bytes === "number") {
          landed(message.bytes);
          timed(message);
          if (checkStop()) continue;
          if (++counted % 60 === 0 && outdated()) {
            stale = true;
            killAll();
          }
        }
      }
    }
    const code = await child.exited;
    if (stopped !== null) throw stopped;
    const after = stopError?.() ?? null;
    if (after !== null) throw after;
    if (stale) throw new Outdated();
    if (said !== null) throw new Error(said);
    if (code !== 0) throw new Error(`its frames stopped being drawn (the drawing process ended with ${code})`);
  };
  try {
    await Promise.all(pages.map((page, at) => one(page, wanted.filter((_, k) => k % pages.length === at), at)));
  } finally {
    if (timer !== null) clearInterval(timer);
    unregister?.();
    ending = stopped === null && !stale;
    killAll();
  }
}

function frameName(index: number): string {
  return frameCapture.frameName(index);
}

/** The project's rate as FFmpeg reads it ("30", "30000/1001"). */
function rateArg(project: Project): string {
  const whole = Math.max(project.settings.fps, 1);
  return project.settings.ntsc === true ? `${whole * 1000}/1001` : String(whole);
}

/**
 * Renders, a few seconds after the code stops changing, every effect on the
 * project's timeline whose render isn't of its code now. Called on every
 * change to the project or its effects; cheap when there's nothing to do.
 */
/**
 * What runs before a project's effects are rendered (by name): what an effect
 * is given from the timeline made again where it changed (effect_inputs.ts:
 * the picture beneath it), so its code, and so its render, is of what's there.
 * `only`: those effects alone. `redraw`: effects drawn again whatever their
 * render (one an export found gone or unreadable, `remake`), so what they're
 * given is made even where their render is of their code.
 */
export const beforeRenders = new Map<string, (app: App, project: string, only?: ReadonlySet<string>, redraw?: ReadonlySet<string>) => Promise<void>>();

/**
 * V2's cloud's fonts read once since Edit started (after its sign-in is back):
 * a render's key has the fonts its page uses, and with none read yet an effect
 * drawn in a library font looked changed at every start, its render replaced
 * by the clear still and its cloud copy dropped, then made again (Nov 13 audit).
 */
let fontsRead: Promise<void> | null = null;
function cloudFontsRead(app: App): Promise<void> {
  fontsRead ??= accounts
    .tokenWhenReady()
    .catch(() => null)
    .then(() => fonts.refreshCloud(app.store, true))
    .then(
      () => {},
      () => {},
    );
  return fontsRead;
}

/** Each step a stage of whatever made the project ready (a render pass's job, an export's or a tool's wait), its failure said as before. */
async function readyToRender(app: App, project: string, only?: ReadonlySet<string>): Promise<void> {
  await ifItTook("the cloud's fonts", () => cloudFontsRead(app), true);
  // Code here older than the render another computer made comes down first: never drawn again over it.
  await ifItTook("effects' code from the cloud", () => bringDown(app, project).catch(() => []));
  // The fonts its effects name and haven't, fetched by the computer editing it before their keys are read (#107): drawn
  // as asked, never in a stand-in, and sent up with the project's fonts for every other computer.
  if (editingHere(app, project)) {
    const live = app.store.get(project);
    const names = only === undefined ? (live === null ? [] : onTimeline(live.project)) : [...only];
    await ifItTook("fonts its effects name", () => fetchNamedFonts(app.store, project, names)).catch((error: unknown) => diag.warn("effects", `${project}: fonts its effects name: ${diag.messageOf(error)}`));
  }
  await ifItTook("render keys", () => rekey(app, project)).catch((error: unknown) => diag.warn("effects", `${project}: its renders' keys: ${diag.messageOf(error)}`));
  // Its own fonts kept in the cloud by the computer editing it, those from before they were kept there among them.
  if (editingHere(app, project)) await ifItTook("fonts to the cloud", () => fonts.keepUp(app.store, project)).catch((error: unknown) => diag.warn("effects", `${project}: its fonts didn't go to the cloud: ${diag.messageOf(error)}`));
  for (const [what, before] of beforeRenders) {
    await ifItTook(what, () => before(app, project, only)).catch((error: unknown) => diag.warn("effects", `${project}: before its renders (${what}): ${diag.messageOf(error)}`));
  }
}

/**
 * A project's renders against its code here, before anything is drawn: code
 * older than the render another computer made brought down (`bringDown`),
 * a render's key from before Nov 16 written anew (`rekey`), and a render
 * older than the code here swapped for the clear still (`standIn`). Judged
 * only once the fonts a key has are known (`cloudFontsRead`).
 */
export async function bringUpToDate(app: App, project: string): Promise<void> {
  await cloudFontsRead(app);
  await bringDown(app, project).catch(() => []);
  await rekey(app, project);
  await standIn(app, project);
}

export function renderSoon(app: App, project: string): void {
  bringUpToDate(app, project).catch((error: unknown) => diag.warn("effects", `${project}: its effects' clear pictures: ${diag.messageOf(error)}`));
  const waiting = settling.get(project);
  if (waiting !== undefined) clearTimeout(waiting);
  const timer = setTimeout(() => {
    settling.delete(project);
    // A pass of its own, under no one's span: the timer keeps the one current when it was set (trace.ts), long ended.
    trace.within(null, () => prepareAndRender(app, project));
  }, SETTLE_MS);
  timer.unref?.();
  settling.set(project, timer);
}

/**
 * Projects being made ready to render (`readyToRender`), and whether they
 * changed again meanwhile. One pass a project at a time: each change starting
 * its own pass piled them up in the one line what's beneath is made in (Nov 20:
 * Boyfriends' cleaned strips landing one after another queued pass on pass over
 * its 40 keylines, and no project's effect rendered for two hours).
 */
const preparing = new Map<string, { again: boolean }>();

function prepareAndRender(app: App, project: string): void {
  const running = preparing.get(project);
  if (running !== undefined) {
    running.again = true;
    return;
  }
  // Made ready and drawn by itself only where the project is being edited: its render is written into the project (an
  // export asked for here makes it ready and waits for it all the same, `waitForRenders`). Elsewhere what's beneath its
  // graphics was made again at every change that came down for nothing drawn after (Nov 28, the Mac: BERSERK, held by
  // nobody there, kept its graphics' footage exporting for hours and Gen Alpha's export went at half speed beside it).
  if (!editingHere(app, project)) return;
  const pass = { again: false };
  preparing.set(project, pass);
  // A job in the timings when an effect is to render (trace.ts): its steps (code brought down, keys, fonts, what's
  // beneath each graphic made again) and how many renders it starts. A pass with nothing to render writes nothing.
  const job = needed(app.store, project).some((one) => !one.fresh) ? trace.job("render", "effects made ready", { subject: project, title: app.store.get(project)?.project.name ?? project, quiet: true, parent: null }) : null;
  void trace
    .within(job, () => readyToRender(app, project))
    .then(() => {
      if (!editingHere(app, project)) {
        job?.end("cancelled", "the project isn't edited here now");
        return;
      }
      const due = needed(app.store, project).filter((one) => !one.fresh && one.current !== null);
      // Its code in the cloud before it's drawn: a render can take long, or never finish here. Not while a newer change
      // is still settling (it landed while this pass made ready): the pass that change starts keeps it (PR #14's CodeRabbit review).
      if (!settling.has(project)) for (const effect of due) void keepVersion(app, project, effect.name, effect.current!.key, "settled");
      const starting = startable(app.store, project, due);
      // Each a job of its own on the project, not under this pass's (a few ms, where a render takes minutes).
      for (const effect of starting) renderNow(app, project, effect.name).catch(() => {});
      job?.set({ renders: starting.length }).end();
    })
    .catch((error: unknown) => {
      job?.fail(error);
      diag.warn("effects", `${project}: its renders didn't start: ${diag.messageOf(error)}`);
    })
    .finally(() => {
      preparing.delete(project);
      if (pass.again) prepareAndRender(app, project);
    });
}

/** What the agent is told of an effect's render: null while the effect isn't on the timeline (nothing renders it then). */
export function renderLine(app: App, project: string, name: string): string | null {
  const effect = needed(app.store, project).find((one) => one.name === name);
  if (effect === undefined) return null;
  const fontsLine = fontsMissingLine(fontsMissing(app.store, project, name));
  const withFonts = (line: string) => (fontsLine === "" ? line : `${line} ${fontsLine}`);
  if (effect.fresh) return withFonts("Its render is of this code: that's what plays and exports.");
  const state = effect.current === null ? null : renderState(project, name, effect.current.key);
  // A failure said here isn't said again with the next message (`untoldFailures`).
  if (effect.current !== null && state?.startsWith("its render failed") === true) untold.delete(id(project, name, effect.current.key));
  return withFonts(state === null ? "Its render follows a few seconds after the code stops changing; until then the viewer plays the code live, and Edit's frames (render_frame, contact_sheet) draw it live from its code." : `Its render: ${state}.`);
}

/** Whether `project` has timeline effects that are unrendered, not currently queued/running, and not failed (#53). */
function hasStrandedRenders(app: App, project: string): boolean {
  return needed(app.store, project).some((one) => !one.fresh && one.current !== null && renderState(project, one.name, one.current.key) === null);
}

/** Projects whose unqueued renders are currently being started by `ensureRendering` (prevents duplicate kick-offs). */
const ensuring = new Set<string>();

/**
 * Starts (or re-queues) unrendered effects for `project` (`edit render`, `edit wait render`, end-of-turn check; #53).
 * Marks the project worked on here so renders can be placed, runs `readyToRender`, clears passing/network failures for
 * explicitly requested effects, and queues all `startable` unrendered effects.
 */
async function startRendersHeld(
  app: App,
  project: string,
  effectName?: string,
  opts: { retryFailed?: boolean; force?: boolean } = { retryFailed: true },
): Promise<{ started: string[]; rendering: string[]; fresh: string[]; failed: { name: string; state: string }[]; fonts_missing?: { name: string; fonts: string[] }[]; placed_here?: boolean; placement?: string }> {
  const inScope = () => needed(app.store, project).filter((one) => effectName === undefined || one.name === effectName);
  let scoped = inScope();
  if (effectName !== undefined && scoped.length === 0) throw new ApiError(400, `the ${effectName} effect isn't on the timeline`);
  // Forced (#87: a render that came out wrong was "current", with no way to draw it again but a change to its code):
  // drawn again here from its code, whatever is made of it here, in the cache or in the cloud, and put up in place of
  // the copy there. What plays now plays on until the new one is placed.
  const forced = new Set<string>();
  if (opts.force === true) {
    await askedHere(app, project);
    if (!editingHere(app, project)) throw new ApiError(409, "this project is being edited on another computer: render it there");
    for (const one of scoped) {
      if (one.current === null || renders.has(id(project, one.name, one.current.key))) continue;
      redrawing.add(id(project, one.name, one.current.key));
      failed.delete(id(project, one.name, one.current.key));
      forced.add(one.name);
    }
    scoped = inScope();
  }
  // Every render current: the fonts they name and haven't fetched first, which makes one to draw again when one comes (#107).
  if (scoped.every((one) => one.fresh) && editingHere(app, project)) {
    await fetchNamedFonts(app.store, project, scoped.map((one) => one.name));
    scoped = inScope();
  }
  const fresh = scoped.filter((one) => one.fresh).map((one) => one.name);
  const todo = scoped.filter((one) => !one.fresh || forced.has(one.name));
  // Fonts an effect names and hasn't, after Edit fetched what Google Fonts has (#107): drawn in a stand-in, said here.
  const withFonts = <T extends object>(answer: T): T & { fonts_missing?: { name: string; fonts: string[] }[]; placed_here?: boolean; placement?: string } => {
    const missing = inScope().map((one) => ({ name: one.name, fonts: fontsMissing(app.store, project, one.name) })).filter((one) => one.fonts.length > 0);
    const withMissing = missing.length === 0 ? answer : { ...answer, fonts_missing: missing };
    // A lock nobody holds is taken by `askedHere` before renders start. One another computer holds is never taken from
    // them: said in the command's answer, as the renders can't be saved into the edit here (#146).
    const placed = editingHere(app, project);
    return placed ? withMissing : { ...withMissing, placed_here: false, placement: "renders are drawn and uploaded here, but can't be saved into the edit while another computer holds its lock; run edit take <project> --lock to take it, or run edit render again once they let go" };
  };
  if (todo.length === 0) return withFonts({ started: [], rendering: [], fresh, failed: [] });
  await askedHere(app, project);
  const only = effectName === undefined ? undefined : new Set([effectName]);
  await readyToRender(app, project, only);
  const after = needed(app.store, project).filter((one) => (!one.fresh || forced.has(one.name)) && (effectName === undefined || one.name === effectName));
  const started: string[] = [];
  const rendering: string[] = [];
  const failedOut: { name: string; state: string }[] = [];
  for (const one of after) {
    if (one.current === null) {
      failedOut.push({ name: one.name, state: "made on another computer and never rendered there" });
      continue;
    }
    const key = id(project, one.name, one.current.key);
    if (renders.has(key)) {
      rendering.push(one.name);
      continue;
    }
    if (opts.retryFailed === true) failed.delete(key);
    else {
      const state = renderState(project, one.name, one.current.key);
      if (state !== null && (state.startsWith("its render failed") || state.startsWith("not made yet"))) {
        failedOut.push({ name: one.name, state });
        continue;
      }
    }
  }
  const toStart = after.filter((one) => one.current !== null && !renders.has(id(project, one.name, one.current.key)) && !failedOut.some((f) => f.name === one.name));
  for (const one of startable(app.store, project, toStart)) {
    started.push(one.name);
    renderNow(app, project, one.name).catch(() => {});
  }
  return withFonts({ started, rendering, fresh, failed: failedOut });
}

/**
 * Starts (or re-queues) unrendered effects for `project` (`edit render`, `edit wait render`, end-of-turn check; #53).
 * The asking counts as work waiting on the graphics from before the lock is asked for until the renders are queued:
 * right after an export the cloud loop is about to let the project's lock go, and without this it could release the
 * lock again in the gap between taking it here and the first render registering as work, deleting the worked-on mark
 * with it and making the render answer "edited on another computer" (#122).
 */
export async function startRenders(
  app: App,
  project: string,
  effectName?: string,
  opts: { retryFailed?: boolean; force?: boolean } = { retryFailed: true },
): Promise<{ started: string[]; rendering: string[]; fresh: string[]; failed: { name: string; state: string }[]; fonts_missing?: { name: string; fonts: string[] }[]; placed_here?: boolean; placement?: string }> {
  exportWaits.set(project, (exportWaits.get(project) ?? 0) + 1);
  try {
    return await startRendersHeld(app, project, effectName, opts);
  } finally {
    leaveWait(project);
  }
}

/**
 * Non-blocking kick-off for stranded unqueued renders (`edit wait render` and end-of-turn check, #53). Deduplicated
 * per project so repeated polls never stack up passes.
 */
export function ensureRendering(app: App, project: string, effectName?: string): void {
  const key = effectName === undefined ? project : `${project}/${effectName}`;
  if (ensuring.has(key)) return;
  ensuring.add(key);
  void startRenders(app, project, effectName, { retryFailed: false })
    .catch((error: unknown) => diag.warn("effects", `${project}: starting waiting renders: ${diag.messageOf(error)}`))
    .finally(() => ensuring.delete(key));
}

/** Each effect on the timeline: rendered from its code as it is (`fresh`), else what its render is doing (`edit wait render`, waits.ts). */
export function renderStates(app: App, project: string): { name: string; fresh: boolean; state: string | null; note?: string }[] {
  return needed(app.store, project).map((one) => {
    const note = one.current === null ? undefined : renderNotes.get(id(project, one.name, one.current.key));
    return { name: one.name, fresh: one.fresh, state: one.current === null ? null : renderState(project, one.name, one.current.key), ...(note === undefined ? {} : { note }) };
  });
}

/** What an effect's render is doing, for the agent and the person: null when there's nothing to say. */
export function renderState(project: string, name: string, key: string): string | null {
  const running = renders.get(id(project, name, key));
  if (running !== undefined) {
    // One render draws at a time: another's holds the place (this one's turn may come again, its frames kept).
    const ahead = holding;
    if (ahead !== null && !underWay(running)) {
      const behind = ahead.project === project ? `waiting behind the ${ahead.name} effect's render` : `waiting behind the render for ${ahead.title}`;
      return running.frames > 0 ? `${behind} (${running.drawn} of ${running.frames} frames drawn)` : behind;
    }
    if (running.heldWhy !== undefined) return `held back: ${running.heldWhy}`;
    if (running.placing === true || running.phase === "placing") return "placing its rendered video in the edit";
    if (running.phase === "preparing" || running.frames === 0) return "preparing (opening its pages and reading what it needs)";
    const still = running.progressedAt === undefined ? 0 : Date.now() - running.progressedAt;
    if (still >= STALLED_MS) return `stalled: no frame finished for ${Math.round(still / 60_000)} min (${running.drawn} of ${running.frames} frames drawn)`;
    if (running.frames > 0) return `rendering, ${running.drawn} of ${running.frames} frames`;
    return "rendering";
  }
  const failure = failureOf(id(project, name, key));
  if (failure?.kind === "network") return `not made yet: the connection dropped while it rendered (${failure.said.replace(/[.\s]+$/u, "")}); nothing in its code to fix, it renders again by itself once Edit's relay answers`;
  if (failure === undefined) return null;
  // Without its last full stop: the line it's in ends with one (`renderLine`).
  return noWebgl(failure.said) ? `its render failed: ${failure.said.replace(/[.\s]+$/u, "")}. ${NO_WEBGL_LINE.replace(/\.$/u, "")}` : `its render failed: ${failure.said}`;
}

/** How long after its editor's last heartbeat or the agent's last tool call a project still counts as worked on here. */
const WORKED_ON_MS = 2 * 60_000;

/** Whether someone is working on `project` here now: its editor open, an agent turn, or a tool called on it lately. */
function workedOnHere(app: App, project: string): boolean {
  if (opened.workedOnLately(project, WORKED_ON_MS)) return true;
  const agents = app.agents as { runningProjects?: () => string[] } | undefined;
  try {
    return agents?.runningProjects?.().includes(project) === true;
  } catch {
    return false;
  }
}

/** A render's frames drawn a second: its own so far this run, else this computer's last (export_speeds.ts), else unknown. */
function drawRate(home: string, render: Render, now = Date.now()): number | null {
  let made = render.made;
  let spent = render.spent;
  if (render === holding && render.began !== undefined && render.from !== undefined) {
    made += Math.max(0, render.drawn - render.from);
    spent += now - render.began;
  }
  if (made >= 10 && spent >= 2_000) return made / (spent / 1000);
  const known = speeds.read(home);
  return (render.map === true ? known.map_fps : known.graphic_fps) ?? null;
}

/** The scheduler's copy of a drawing render's progress, for agent-slot waits that name what they're behind. */
function noteRenderHeavy(home: string, render: Render, now = Date.now()): void {
  if (render.frames <= 0) return;
  const rate = drawRate(home, render, now);
  scheduler.updateHeavy(`render:${render.project}:${render.name}`, { progress: render.drawn / render.frames, ...(rate !== null && rate > 0 ? { eta_s: Math.round((render.frames - render.drawn) / rate) } : {}) });
}

/** Where an effect's render is: what it's doing, its frames, and its seconds left when it can tell (#31). */
export interface Progress {
  effect: string;
  /** "rendering", "waiting behind …'s render", "queued", "failed: …", "never rendered here". */
  state: string;
  drawn?: number;
  frames?: number;
  eta_s?: number;
}

/** No frame finished for this long while a render holds the slot reads as stalled, not as rendering normally. */
const STALLED_MS = 10 * 60_000;

function progressOf(home: string, render: Render, now = Date.now()): Progress {
  const ahead = holding;
  const behind = ahead !== null ? (ahead.project === render.project ? `waiting behind the ${ahead.name} effect's render` : `waiting behind the render for ${ahead.title}`) : "queued";
  let state: string;
  let moving = false;
  if (underWay(render)) {
    if (render.placing === true || render.phase === "placing") state = "placing its rendered video in the edit";
    else if (render.phase === "preparing" || render.frames === 0) state = "preparing (opening its pages and reading what it needs)";
    else {
      const still = render.progressedAt === undefined ? 0 : now - render.progressedAt;
      state = still >= STALLED_MS ? `stalled: no frame finished for ${Math.round(still / 60_000)} min` : "rendering";
      moving = still < STALLED_MS;
    }
  } else if (render.heldWhy !== undefined) {
    // Memory or the machine's heavy-work budget, not an anonymous queue (#123): the hold says what ends it.
    state = `held back: ${render.heldWhy}`;
  } else if (render.gaveWay !== undefined) {
    // One that gave its turn up says so (its chunks kept, it goes on from them): two renders taking turns read as stuck (#73).
    state = `gave way to ${render.gaveWay.to}, ${behind}`;
  } else {
    state = render.phase === "preparing" ? "preparing (checking whether it is made already)" : behind;
  }
  const out: Progress = { effect: render.name, state };
  if (render.frames > 0) {
    out.drawn = render.drawn;
    out.frames = render.frames;
    // Time left only while frames are moving now: a queued or stalled render's old rate is not a wall-clock ETA (#123).
    if (moving) {
      const rate = drawRate(home, render, now);
      if (rate !== null && rate > 0) out.eta_s = Math.round((render.frames - render.drawn) / rate);
    }
  }
  noteRenderHeavy(home, render, now);
  return out;
}

/**
 * The effects shown at timeline `frames` of `project` whose render isn't of their code here yet: Edit's frames
 * (render_frame, contact_sheet, an export) draw what's under them, or their last render, in their place. Said with
 * the picture, never left for the agent to find out (Dec 1, #31: for 25 minutes every frame and contact sheet showed
 * case-papers' cut-ins without the graphic, and the first sheet looked as if the effect had been deleted).
 */
export function pendingAt(app: App, project: string, frames: readonly number[]): Progress[] {
  const live = app.store.get(project);
  if (live === null || frames.length === 0) return [];
  const shown = graphicsAt(app.store, live.project, frames);
  const out: Progress[] = [];
  for (const effect of needed(app.store, project)) {
    if (effect.fresh || !shown.has(effect.name)) continue;
    if (effect.current === null) {
      out.push({ effect: effect.name, state: "made on another computer and never rendered there" });
      continue;
    }
    const running = renders.get(id(project, effect.name, effect.current.key));
    out.push(running !== undefined ? progressOf(app.store.home, running) : { effect: effect.name, state: renderState(project, effect.name, effect.current.key) ?? "starts a few seconds after its code stops changing" });
  }
  return out;
}

/** `pendingAt` in a sentence for the agent, or null when every effect shown is drawn from its code. */
export function pendingLine(pending: readonly Progress[]): string | null {
  if (pending.length === 0) return null;
  const each = pending.map((one) => {
    const frames = one.frames !== undefined ? ` (${one.drawn ?? 0} of ${one.frames} frames${one.eta_s !== undefined ? `, about ${minutesOf(one.eta_s)} left` : ""})` : "";
    return `${one.effect}: ${one.state}${frames}`;
  });
  return `NOT DRAWN YET: ${each.join("; ")}. This picture shows what's under ${pending.length === 1 ? "that effect" : "those effects"} (or an older render) in ${pending.length === 1 ? "its" : "their"} place. Call again with wait_for_effects: true to wait for ${pending.length === 1 ? "it" : "them"}, or see ${pending.length === 1 ? "it" : "them"} now with look_at_effect.`;
}

const minutesOf = (seconds: number) => (seconds < 90 ? `${Math.max(1, Math.round(seconds))} s` : `${Math.round(seconds / 60)} min`);

/** Every effect render here, for `edit jobs` (jobs.ts `show`): the one drawing, then those waiting, with progress and time left. */
function shownRenders(home: string): jobs.Shown[] {
  const now = Date.now();
  return [...renders.values()]
    .sort((a, b) => Number(underWay(b)) - Number(underWay(a)))
    .map((render) => {
      const progress = progressOf(home, render);
      const frames = progress.frames !== undefined ? `, ${progress.drawn} of ${progress.frames} frames` : "";
      const left = progress.eta_s !== undefined ? `, about ${minutesOf(progress.eta_s)} left` : "";
      const step = `${render.name}: ${progress.state}${frames}${left}`;
      return { key: `effect:${render.project}:${render.name}`, kind: "effect", project: render.project, state: underWay(render) ? "running" : "queued", step, ...(progress.eta_s === undefined ? {} : { eta_s: progress.eta_s }), updated_ms: now };
    });
}

/**
 * What the agent is told with the person's next message of a V2 project's
 * effects whose render of their code as it is failed for the code's sake (a
 * passing failure Edit tries again itself; a full disk is the person's): each
 * failure once, and none of code that has changed since. Read once a turn
 * goes (media_tools.messageContext).
 */
export function untoldFailures(app: App, project: string): string[] {
  const out: string[] = [];
  for (const effect of needed(app.store, project)) {
    if (effect.fresh || effect.current === null) continue;
    const said = untold.get(id(project, effect.name, effect.current.key));
    if (said !== undefined) out.push(`The ${effect.name} effect's render failed: ${said.replace(/[.\s]+$/u, "")}. Fix its code, then check it with look_at_effect.`);
  }
  for (const render of [...untold.keys()]) if (render.startsWith(`${project}/`)) untold.delete(render);
  return out;
}

/** The longest an export waits for what comes before its renders (what's beneath each graphic), however short its own limit. */
const PREPARE_MS = 20 * 60_000;

/**
 * What comes before the renders, waited for no longer than the export would wait and never past its Cancel: this wait
 * had neither, so a step that never came back held the share at "waiting" with nothing said (Nov 23, 14:10 and 14:29).
 */
async function preparedFor(work: Promise<void>, limitMs: number, signal?: AbortSignal): Promise<void> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let onAbort = () => {};
  const late = new Promise<"late">((resolve) => {
    timer = setTimeout(() => resolve("late"), Math.max(limitMs, PREPARE_MS));
    timer.unref?.();
  });
  const aborted = new Promise<"cancelled">((resolve) => {
    onAbort = () => resolve("cancelled");
    if (signal?.aborted === true) onAbort();
    else signal?.addEventListener("abort", onAbort, { once: true });
  });
  // One given up on still ends by itself, in the log if it fails.
  work.catch(() => {});
  try {
    const ended = await Promise.race([work.then(() => "ready" as const), late, aborted]);
    if (ended === "cancelled") throw new Error("cancelled while waiting for its graphics");
    if (ended === "late") throw new Error("Its graphics are still rendering: export again in a minute or two.");
  } finally {
    clearTimeout(timer);
    signal?.removeEventListener("abort", onAbort);
  }
}

/**
 * Waits (up to `limitMs`) for every effect on the timeline to be rendered from
 * its code as it is, starting any render that isn't under way: an export never
 * goes out with a still, or an older version, where an effect is. An error
 * says which effect and why. With `range` (an export of those frames) only the
 * graphics it shows: a 65-second export waited on "interview-audio (then 5
 * more)", a quarter of an hour of graphics after the part it was of (Nov 23).
 */
export async function waitForRenders(app: App, project: string, limitMs: number, signal?: AbortSignal, range?: readonly [number, number] | { frames: readonly number[] } | null): Promise<void> {
  const until = Date.now() + limitMs;
  exportWaits.set(project, (exportWaits.get(project) ?? 0) + 1);
  // Asked here: the project is worked on here, so its renders may land in it (cloud_projects.ts `asked`, #43), its lock
  // taken for them when nobody holds it (no window open: `askedHere`).
  try {
    await askedHere(app, project);
  } catch (error) {
    leaveWait(project);
    throw error;
  }
  // Every render it waits on is waited on from now (render_turns.ts: it goes ahead of renders nobody waits on, another
  // project's long one giving way at its next chunk), started now if it isn't under way.
  const held: (() => void)[] = [];
  let abortWait = () => {};
  // Its asker's Cancel (a share's) ends the wait, and lets go of the renders it put ahead of others (the Nov 21 audit).
  const aborted = new Promise<"cancelled">((resolve) => {
    abortWait = () => resolve("cancelled");
    if (signal?.aborted === true) abortWait();
    else signal?.addEventListener("abort", abortWait, { once: true });
  });
  try {
    // In rounds, lowest lane first: a graphic drawn over another starts once that one has landed (`startable`), its
    // picture of what's beneath made then. A round for each graphic at most, and what's still not drawn then is refused
    // by the export itself (`notReady`).
    const rounds = needed(app.store, project).length + 2;
    for (let round = 0; round < rounds; round++) {
      // Asked again each round: its lock may have come since (an export asked as the project opened).
      if (round > 0) await askedHere(app, project);
      const live = app.store.get(project);
      const only = range == null || live === null ? undefined
        : "frames" in range ? graphicsAt(app.store, live.project, range.frames)
        : graphicsIn(app.store, live.project, range);
      await trace.step("made ready", () => preparedFor(readyToRender(app, project, only), limitMs, signal), { silent: true, attrs: { round: round + 1 } });
      const todo = needed(app.store, project).filter((effect) => !effect.fresh && (only === undefined || only.has(effect.name)));
      if (todo.length === 0) return;
      for (const effect of todo) {
        if (effect.current === null) throw new Error(`The ${effect.name} effect was made on another computer and never rendered there: open the project there to render it.`);
      }
      // Those that only now need drawing (one over a graphic that has just landed) are on its steps too.
      const noted = waitedOn.get(project);
      if (noted !== undefined) for (const effect of todo) if (!noted.includes(effect.name)) noted.push(effect.name);
      const waits: { effect: (typeof todo)[number]; done: Promise<void> }[] = [];
      for (const effect of startable(app.store, project, todo)) {
        held.push(waitOn(project, effect.name));
        const done = renderNow(app, project, effect.name);
        // Said when its turn in the loop below comes; one failing before then isn't a rejection nobody heard.
        done.catch(() => {});
        waits.push({ effect, done });
      }
      for (const { effect, done } of waits) {
        const left = until - Date.now();
        // Each render it waits on a wait of its own, with the render's job (`edit timeline <it>`), nested under this one
        // when it started it.
        const job = effect.current === null ? undefined : renders.get(id(project, effect.name, effect.current.key))?.span;
        const timedOut = await trace.wait(`the ${effect.name} effect's render`, () => Promise.race([done.then(() => false), Bun.sleep(Math.max(0, left)).then(() => true), aborted]), { silent: true, ...(job === undefined ? {} : { attrs: { render: job.id } }) });
        if (timedOut === "cancelled") throw new Error("cancelled while waiting for its graphics");
        if (timedOut) {
          const state = renderState(project, effect.name, effect.current!.key);
          if (state !== null && state.startsWith("waiting behind")) throw new Error(`The ${effect.name} effect is ${state}: export again once it's done.`);
          throw new Error(`The ${effect.name} effect is still rendering${state !== null && state.startsWith("rendering,") ? ` (${state.slice("rendering, ".length)})` : ""}: export again in a minute or two.`);
        }
      }
      for (const done of held.splice(0)) done();
    }
  } finally {
    signal?.removeEventListener("abort", abortWait);
    for (const done of held) done();
    leaveWait(project);
  }
}

/** Graphics kept waited on between a share's tries, by project (`keepWaitedOn`): what lets them go. */
const between = new Map<string, () => void>();

/**
 * A share that waits by itself for its graphics between its tries (reviews.ts: its 20-minute wait ended with them
 * still rendering, its next try 1 to 30 minutes on) keeps them waited on meanwhile, so they stay ahead of renders
 * nobody waits on. Let go of at once they used to be: for the gap, another project's backlog or the edit open beside
 * it took the slot, and the share's graphics went at a fraction of it (#73, Dec 4: nggty's review sat at 0% from
 * 13:29 to past 14:44). Ends with `stopKeeping` or the function returned: reviews.ts ties that to the share's row
 * (jobs.ts `whileLive`: its row ending any way, or replaced), and to its next try ending any way but waiting on them
 * again; a restart forgets it.
 */
export function keepWaitedOn(app: App, project: string): () => void {
  stopKeeping(project);
  const names = waitedOn.get(project) ?? needed(app.store, project).filter((effect) => !effect.fresh).map((effect) => effect.name);
  if (names.length === 0) return () => {};
  const held = names.map((name) => waitOn(project, name));
  const release = () => {
    for (const done of held) done();
  };
  between.set(project, release);
  // This hold let go of, never one kept for the project since.
  return () => {
    if (between.get(project) !== release) return;
    between.delete(project);
    release();
  };
}

/** What `keepWaitedOn` held for `project` let go of (nothing held: nothing). */
export function stopKeeping(project: string): void {
  between.get(project)?.();
  between.delete(project);
}

/** One graphic an export or share waits on, as `edit export --wait`, `edit wait review` and `edit jobs` say it (#73). */
export interface Prerequisite {
  name: string;
  /** rendering/preparing/stalled: holds the slot; gave way: had it and let it go at a chunk's end, its chunks kept; queued: waiting; held back: starts once what holds it ends. */
  state: "done" | "rendering" | "preparing" | "stalled" | "gave way" | "queued" | "held back" | "failed" | "not started";
  /** Why it isn't drawing now, in a few words (null while it draws or is done). */
  why: string | null;
  drawn: number;
  frames: number;
  /** Its own frames a second across its turns here, once it has drawn some; null before. */
  fps: number | null;
  /** Whether someone waits on it now (an export's or a share's wait, or one kept between a share's tries). */
  waited: boolean;
}

/** What an export of `project` waits on before it starts: its graphics, each with where it is and why. */
export interface GraphicsWait {
  graphics: Prerequisite[];
  /** Seconds left, only from these renders' own measured rates, and only while the slot is theirs alone; else null. */
  eta_s: number | null;
}

/**
 * The graphics an export or share of `project` waits on (`noteWait`) and where each is, or null when it waits on none.
 * No time is guessed: the whole's time left is said only when every graphic still to draw has drawn at its own measured
 * pace here and no other project's render shares the slot (the time a render waits for its turn can't be measured
 * ahead).
 */
export function graphicsWait(app: App, project: string, now = Date.now()): GraphicsWait | null {
  const names = waitedOn.get(project);
  if (names === undefined || names.length === 0) return null;
  const effects = needed(app.store, project);
  const live = app.store.get(project);
  const fps = live === null ? 30 : rateOf(live.project);
  const graphics: Prerequisite[] = [];
  for (const name of names) {
    const effect = effects.find((one) => one.name === name);
    if (effect === undefined) continue;
    const render = effect.current === null ? undefined : renders.get(id(project, name, effect.current.key));
    const frames = render !== undefined && render.frames > 0 ? render.frames : Math.max(1, Math.ceil(effect.media.duration * fps - 1e-6));
    const waited = waitedFor.has(`${project}/${name}`);
    const base = { name, frames, waited };
    if (effect.fresh) {
      graphics.push({ ...base, state: "done", why: null, drawn: frames, fps: null });
      continue;
    }
    if (render === undefined) {
      const failure = effect.current === null ? undefined : failureOf(id(project, name, effect.current.key));
      if (failure !== undefined) graphics.push({ ...base, state: "failed", why: failure.said, drawn: 0, fps: null });
      else if (effect.current === null) graphics.push({ ...base, state: "failed", why: "made on another computer and never rendered there", drawn: 0, fps: null });
      else {
        const below = live === null ? [] : graphicsBelow(live.project, name).filter((other) => names.includes(other) && effects.find((one) => one.name === other)?.fresh === false);
        graphics.push(drawsBeneath(app.store, project, name) && below.length > 0 ? { ...base, state: "held back", why: `drawn over ${below.join(", ")}: starts once ${below.length === 1 ? "it lands" : "they land"}`, drawn: 0, fps: null } : { ...base, state: "not started", why: "starts with the export's next look at its graphics", drawn: 0, fps: null });
      }
      continue;
    }
    let made = render.made;
    let spent = render.spent;
    if (render === holding && render.began !== undefined && render.from !== undefined) {
      made += Math.max(0, render.drawn - render.from);
      spent += now - render.began;
    }
    const own = made >= 10 && spent >= 2_000 ? Math.round((made / (spent / 1000)) * 10) / 10 : null;
    const drawn = Math.min(render.drawn, frames);
    if (underWay(render)) {
      const still = render.progressedAt === undefined ? 0 : now - render.progressedAt;
      if (render.placing === true || render.phase === "placing") graphics.push({ ...base, state: "rendering", why: "placing its rendered video in the edit", drawn, fps: own });
      else if (render.phase === "preparing" || render.frames === 0) graphics.push({ ...base, state: "preparing", why: "opening its pages and reading what it needs", drawn, fps: own });
      else if (still >= STALLED_MS) graphics.push({ ...base, state: "stalled", why: `no frame finished for ${Math.round(still / 60_000)} min`, drawn, fps: own });
      else graphics.push({ ...base, state: "rendering", why: null, drawn, fps: own });
      continue;
    }
    if (render.heldWhy !== undefined) {
      graphics.push({ ...base, state: "held back", why: render.heldWhy, drawn, fps: own });
      continue;
    }
    const ahead = holding === null ? null : holding.project === project ? `the ${holding.name} effect's render` : `${holding.title}'s render`;
    if (render.gaveWay !== undefined) {
      graphics.push({ ...base, state: "gave way", why: `gave way ${minutesOf((now - render.gaveWay.at) / 1000)} ago to ${render.gaveWay.to}${ahead === null ? "" : `; ${ahead} draws now`}; goes on from frame ${drawn}`, drawn, fps: own });
      continue;
    }
    graphics.push({ ...base, state: "queued", why: ahead === null ? "next for the render slot" : `waiting behind ${ahead}`, drawn, fps: own });
  }
  if (graphics.length === 0) return null;
  const left = graphics.filter((one) => one.state !== "done");
  const others = [...renders.values()].some((render) => render.project !== project);
  const measured = left.length > 0 && left.every((one) => one.fps !== null && one.fps > 0 && one.state !== "failed" && one.waited);
  const eta_s = left.length === 0 ? 0 : measured && !others ? Math.round(left.reduce((sum, one) => sum + (one.frames - one.drawn) / one.fps!, 0)) : null;
  return { graphics, eta_s };
}

/** `graphicsWait` in a line for the CLI and the agent: "waiting on 3 graphics (1 done): court-e rendering 2747/2925 at 1.9 fps; …". */
export function graphicsWaitLine(wait: GraphicsWait): string {
  const done = wait.graphics.filter((one) => one.state === "done").length;
  const each = wait.graphics
    .filter((one) => one.state !== "done")
    .map((one) => `${one.name} ${one.state} ${one.drawn}/${one.frames}${one.fps === null ? "" : ` at ${one.fps} fps`}${one.why === null ? "" : ` (${one.why})`}`);
  const left = wait.eta_s === null || wait.eta_s === 0 ? "" : ` · about ${minutesOf(wait.eta_s)} left`;
  return `waiting on ${wait.graphics.length} graphic${wait.graphics.length === 1 ? "" : "s"}${done > 0 ? ` (${done} done)` : ""}: ${each.join("; ")}${left}`;
}

/** An export's wait on `project`'s graphics ended (`exportWaits`). */
function leaveWait(project: string): void {
  const left = (exportWaits.get(project) ?? 1) - 1;
  if (left > 0) exportWaits.set(project, left);
  else exportWaits.delete(project);
}

/**
 * Why an export of `project` (the edit it's of, as it was taken) from frame
 * `start` to `end` can't go out yet, or null: an effect it shows that has no
 * render, or whose render isn't of its code here. Checked on the edit the
 * export is made of (exports.ts `start`), whichever way it was asked for, so
 * none goes out with a clear still or an older version where an effect is.
 */
export function notReady(store: Store, project: Project, start = 0, end = Number.POSITIVE_INFINITY): string | null {
  const shown = new Set(project.clips.filter((clip) => (clip.type === "video" || clip.type === "audio") && clip.start < end && clip.start + clip.duration > start).map((clip) => (clip as { media: string }).media));
  const effects = list(store, project.id);
  for (const media of project.media) {
    const name = media.effect;
    if (name === undefined || name === null || !shown.has(media.id)) continue;
    const current = effects.find((one) => one.name === name) ?? null;
    if (typeof media.effect_key !== "string") {
      return current === null ? `The ${name} effect was made on another computer and never rendered there: open the project there to render it.` : `The ${name} effect is still rendering: export again in a minute or two.`;
    }
    if (current !== null && !sameCode(project.id, name, media.effect_key, current)) return `The ${name} effect is still rendering: export again in a minute or two.`;
  }
  return null;
}

/** The Edit the effects run in (`start`): an export reaches the renders through it (`remake`). */
let appHere: App | null = null;

/**
 * An effect's render an export of `project` found gone, or couldn't read
 * (`unreadable`): Edit's own file, so it's made again here (or brought back
 * from this computer's copy of it) and the export carries on from the chunks
 * it made, never sending the person to download it again (Sphe's M4, Nov 17:
 * "Edit can't read that video … import it again" for cutfx-10's render, 9
 * minutes into an export). Only a render of the code here: code changed
 * since is a new render, which the export says it waits for.
 */
export async function remake(project: string, name: string, key: string, unreadable: boolean): Promise<void> {
  const app = appHere;
  if (app === null) throw new Error(`the ${name} effect's render can't be made on this computer now`);
  const live = app.store.get(project);
  if (live === null) throw new Error("the project is gone");
  const media = live.project.media.find((one) => one.effect === name);
  if (media === undefined) throw new Error(`the ${name} effect isn't in the edit any more: export again`);
  const file = `${name}-${key}.mp4`;
  const out = join(rendersDir(app.store, project), file);
  const cached = effectCloud.cachePath(app.store.cacheDir(), effectCloud.keyOf(project, file));
  if (unreadable) {
    // Whichever copy it read: the same file linked in both places, or one of them. Drawn again from the code below.
    diag.warn("effects", `${project}: ${name}'s render ${file} couldn't be read by an export; drawing it again`);
    fs.rmSync(out, { force: true });
    fs.rmSync(cached, { force: true });
  } else if (media.effect_key === key) {
    // Here after all, where the edit has it now: the export reads it from there.
    if (fs.existsSync(media.path)) return;
    // The cache's copy of it: linked back where the edit reads it.
    if (media.path === out && effectCloud.bringBack(app.store.cacheDir(), project, file, out)) return;
  }
  const current = list(app.store, project).find((one) => one.name === name) ?? null;
  if (current === null) throw new Error(`the ${name} effect's render isn't on this computer and its code isn't either: open the project where it was made`);
  if (!sameCode(project, name, key, current)) throw new Error(`The ${name} effect is still rendering: export again in a minute or two.`);
  // An export waits on it: it goes first, and lands in the project it's asked here for.
  await askedHere(app, project);
  // Drawn again though its render is of its code: what it's given from the timeline (what's beneath it) is made first,
  // as it isn't for a render that's current (effect_inputs.ts `beneath`, the #43 review).
  const one = new Set([name]);
  for (const [what, before] of beforeRenders) {
    await trace.step(what, () => before(app, project, one, one), { silent: true }).catch((error: unknown) => diag.warn("effects", `${project}: before ${name}'s render again (${what}): ${diag.messageOf(error)}`));
  }
  const done = waitOn(project, name);
  try {
    await renderNow(app, project, name);
  } finally {
    done();
  }
}

/** Whether a file of a project's renders (`<name>-<key>.frames`, `.partial.mp4`) is a render's under way or waiting to go on (effect_cloud.ts's sweep leaves it). */
function rendering(project: string, file: string): boolean {
  for (const render of renders.values()) if (render.project === project && file.startsWith(`${render.name}-${render.key}.`)) return true;
  return false;
}
effectCloud.renderingNow.is = rendering;

/** What the start began and ends later, for its timings (serve.ts): every project's effects brought down from the cloud. */
export const atStart = { broughtDown: Promise.resolve() };

/**
 * From Edit's start: every change to a project made the new way (a clip of an
 * effect placed, a file of one saved) brings its renders up to date, and the
 * ones left undone when Edit last closed are made.
 */
export function start(app: App): void {
  appHere = app;
  // `edit jobs cancel effect:<project>:<name>`: that render stopped where it is (#46: every key listed cancels).
  jobs.show(
    () => shownRenders(app.store.home),
    (key) => {
      const render = /^effect:([^:]+):(.+)$/u.exec(key);
      return render !== null && cancelRender(render[1]!, render[2]!) > 0 ? {} : null;
    },
  );
  changed = (project) => renderSoon(app, project);
  // A project opened again here, nothing changed in it: what wasn't drawn while another computer (or nobody) held it is
  // drawn now (Nov 16, the M4: an effect brought down after its project was closed again never rendered on reopening).
  // What was looked for in V2's cloud while another computer edited it is asked again (PR #14's Codex review: code
  // settled there, never rendered, was otherwise not asked for until a restart).
  // Its renders' code kept too once it has caught up with the cloud's (PR #14's Codex review: a project opened without
  // its lock skipped that on start, and nothing kept it after).
  cloudProjects.hooks.held = (project, wasOurs) => {
    if (!wasOurs) tookOver(project);
    if (app.store.get(project) === null) return;
    watch(app.store, project);
    renderSoon(app, project);
    void bringDown(app, project)
      .catch(() => [])
      .then(() => keepRendered(app, project));
  };
  app.store.subscribe((event) => {
    if (event.type !== "project" || typeof event.id !== "string" || event.origin === "effects") return;
    watch(app.store, event.id);
    renderSoon(app, event.id);
  });
  // Only watch and sync projects actively edited on this computer at boot; all other projects
  // lazily watch and bring down their effects on open (`held`), render, or export.
  const active = app.store.list().filter((summary) => editingHere(app, summary.id));
  for (const summary of active) {
    watch(app.store, summary.id);
    renderSoon(app, summary.id);
  }
  atStart.broughtDown = accounts
    .tokenWhenReady()
    .catch(() => null)
    .then(async () => {
      await Promise.all(
        active.map(async (summary) => {
          await bringDown(app, summary.id);
          keepRendered(app, summary.id);
        }),
      );
    });
}

/** The effects already rendered from their code as it is kept in V2's cloud too, those from before it was (Nov 11) among them: what's there already isn't sent again. */
function keepRendered(app: App, project: string): void {
  // Only where it's edited: a computer watching another's edit kept its own older render over the code settled there
  // (PR #14's CodeRabbit review).
  if (!editingHere(app, project)) return;
  // Just taken over: only the effects brought up to the cloud's version since (one that couldn't be asked may be older).
  const catching = catchingUp.get(project);
  for (const effect of needed(app.store, project)) {
    if (catching !== undefined && !catching.has(effect.name)) continue;
    if (effect.fresh && effect.current !== null) void keepVersion(app, project, effect.name, effect.current.key);
  }
}
