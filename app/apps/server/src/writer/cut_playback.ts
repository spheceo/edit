// A script's cut rendered, for the phone (Sphe, Dec 9: a 4-hour script took 22 s to open on the phone, which built
// the cut itself over the joined proxy and had to read its 65 MB index first). The cut is made a project here, in
// memory: the joined proxy its one footage, each footage clip a range of it in play order, each cut-in a black,
// silent gap of its length (the phone draws its card over it, as the desktop's monitor does, so a narration
// reworded changes nothing seen). It goes through smooth playback's own render (playback_render.ts, key
// `script-<id>`): the same chunks, so a revision renders only the chunks around what changed; the same HLS while it
// renders; the same file once it's whole.
//
//   GET  /api/writer/scripts/{id}/playback            the render's status: playback_render.ts `Status`, its
//                                                     `project_rev` the script's revision now
//   POST /api/writer/scripts/{id}/playback {frame?}   watch it: renders it unless the render shows this cut already;
//                                                     `frame` (the cut's) is made first
//   GET  /api/writer/scripts/{id}/playback/file?v=    the whole render, as an edit's (never a path ending in `.mp4`:
//                                                     Cloudflare drops the Range of one and reads the whole file first)
//   GET  /api/writer/scripts/{id}/playback/live.m3u8?rev=&from=, …/playback/hls/{rev}/{key}.ts   HLS, as an edit's
//   GET  /api/writer/scripts/{id}/cut?rev=            the cut's clock (`Cut`): each clip's frames in the render and
//                                                     its stretch of the footage, for the revision a render shows
//   event {type: "script-playback", id, status}       on each change of the status, and on every save of a script
//                                                     someone watches (its `project_rev`)
//
// A clip's frames are worked out from the milliseconds before it (`cutOf`), so hundreds of clips never drift from
// the desktop's clock by more than half a frame. Commentaries (their footage is several files) aren't rendered yet.
//
// Rendered only when watched: asked for by a viewer, then again after each save while someone has watched it in the
// last half hour (`WANTED_MS`); after a writer job's saves once the job ends (the phone shows the live turn
// meanwhile), after a person's own changes once they settle (`hooks.settleMs`). Never put in R2: a render is this
// computer's. A script whose proxy is only in the cloud (made on another computer) has it brought here first, as a
// share does (cloud.ts `fetchPreview`), outside the render's one place: its sound has no copy in the cloud to mix
// from, and read through the network every clip's sound would be decoded over it (playback_render.ts, Nov 5). One the
// cloud names but doesn't have (its key gone) or never had is made again here from its recording
// (storage.ts `remakePreview`), and goes up with the next push.

import * as fs from "node:fs";

import type { Script } from "@edit/types/writer";

import type { App } from "../app.ts";
import * as diag from "../diag.ts";
import { ApiError, bad, json, notFound } from "../http/errors.ts";
import type { Router } from "../http/router.ts";
import type { Media, Project } from "../model.ts";
import { native } from "../native/index.ts";
import { readState, writeAtomic } from "../files.ts";
import { isFile, join } from "../paths.ts";
import * as playback from "../playback_render.ts";
import { SCRIPT_KEY, type Viewer } from "../playback_stream.ts";
import { clipFrom } from "../clips.ts";
import { freshId, newProject } from "../project.ts";
import * as can from "./can.ts";
import * as cloud from "./cloud.ts";
import * as jobs from "./jobs.ts";
import * as storage from "./storage.ts";
import * as store from "./store.ts";

/** The proxy's rate (media.ts encodes every writer proxy at 30 fps), and so the render's. */
export const FPS = 30;
/** A script watched this recently is rendered again after a save. */
export const WANTED_MS = 30 * 60_000;

/** One item of the cut on the render's clock: frames `[start_frame, end_frame)`, and a footage clip's stretch of the joined footage (ms). */
export interface CutClip {
  id: string;
  kind: "footage" | "cut-in";
  start_frame: number;
  end_frame: number;
  source_start_ms: number | null;
  source_end_ms: number | null;
}

/** The cut's clock at revision `rev`: `frames` long at `fps`, its clips in play order. */
export interface Cut {
  rev: number;
  fps: number;
  frames: number;
  clips: CutClip[];
}

/** The joined footage as the render reads it. */
export interface Proxy {
  path: string;
  width: number;
  height: number;
  /** Seconds. */
  duration: number;
  has_audio: boolean;
}

/** A script's render's key among the renders. */
export const keyOf = (id: string): string => `${SCRIPT_KEY}${id}`;

/** The cut's clock: each clip ends on the frame nearest the milliseconds before its end, so nothing drifts. */
export function cutOf(script: Pick<Script, "clips" | "revision">): Cut {
  let ms = 0;
  let frame = 0;
  const clips = script.clips.map((clip): CutClip => {
    ms += Math.max(0, clip.endMs - clip.startMs);
    const end = Math.round((ms * FPS) / 1000);
    const footage = clip.kind !== "cut-in";
    const one: CutClip = { id: clip.id, kind: footage ? "footage" : "cut-in", start_frame: frame, end_frame: end, source_start_ms: footage ? clip.startMs : null, source_end_ms: footage ? clip.endMs : null };
    frame = end;
    return one;
  });
  return { rev: script.revision, fps: FPS, frames: frame, clips };
}

/**
 * The cut as a project named `key`: the proxy's picture and sound for each footage clip, linked, on one track each;
 * a black solid for each cut-in, so a cut ending on one still runs to its end. The proxy's own size, so nothing is
 * scaled.
 */
export function cutProject(key: string, cut: Cut, proxy: Proxy): Project {
  // Named by its key whatever the script's title: a new title changes nothing seen.
  const project = newProject(key, key, { width: proxy.width, height: proxy.height, fps: FPS });
  const picture = project.tracks.find((track) => track.kind === "video")!.id;
  const sound = project.tracks.find((track) => track.kind === "audio")!.id;
  const media: Media = { id: freshId(project, "m"), name: "Footage", path: proxy.path, kind: "video", duration: proxy.duration, width: proxy.width, height: proxy.height, fps: FPS, has_audio: proxy.has_audio };
  project.media.push(media);
  for (const clip of cut.clips) {
    const duration = clip.end_frame - clip.start_frame;
    if (duration <= 0) continue;
    if (clip.kind === "cut-in") {
      project.clips.push(clipFrom({ id: freshId(project, "c"), type: "solid", track: picture, start: clip.start_frame, duration, fill: [0, 0, 0, 1] }));
      continue;
    }
    const source = (clip.source_start_ms ?? 0) / 1000;
    const link = freshId(project, "l");
    project.clips.push(clipFrom({ id: freshId(project, "c"), type: "video", track: picture, start: clip.start_frame, duration, media: media.id, source_in: source, link }));
    if (proxy.has_audio) project.clips.push(clipFrom({ id: freshId(project, "c"), type: "audio", track: sound, start: clip.start_frame, duration, media: media.id, source_in: source, link }));
  }
  return project;
}

/** What's rendered of a script now: its revision, its cut as a project and its clock, from which script file and proxy. */
interface Live {
  id: string;
  rev: number;
  project: Project;
  cut: Cut;
  /** The script file and proxy it was made from (size and time): either changed, it's made again. */
  from: string;
}

/** Each script's cut, by key, made when asked for or saved while watched. */
const lives = new Map<string, Live>();
/** The cuts renders show, by key and revision (the render's, the one before it, the one coming): what `/cut?rev=` answers, kept beside the render (`<key>.cuts.json`) so a restart still knows. */
const shown = new Map<string, Map<number, Cut>>();
/** The proxies' sizes and sound, by path, size and time. */
const probes = new Map<string, Promise<Proxy>>();
/** When each script was last asked for by a viewer, and by whom. */
const wanted = new Map<string, { at: number; viewer: Viewer }>();
/** Proxies being brought from the cloud, by script: for which revision and script file, how far, and what was asked meanwhile. */
const fetching = new Map<string, { rev: number; from: string; done: number; total: number; error: string | null; frame?: number; viewer?: Viewer }>();
/** A person's changes settling before the cut renders again, by script. */
const settling = new Map<string, ReturnType<typeof setTimeout>>();

const statOf = (path: string): string => {
  try {
    const stat = fs.statSync(path);
    return `${stat.size}-${Math.floor(stat.mtimeMs)}`;
  } catch {
    return "none";
  }
};

/** The proxy's size and sound, probed once per version of its file. */
function probe(path: string): Promise<Proxy> {
  const key = `${path}:${statOf(path)}`;
  let found = probes.get(key);
  if (found === undefined) {
    found = hooks.probe(path).then((given) => {
      if (!(given.width > 0 && given.height > 0)) throw new Error("its footage has no picture");
      return { path, width: given.width, height: given.height, duration: given.duration, has_audio: given.has_audio };
    });
    found.catch(() => probes.delete(key));
    probes.set(key, found);
  }
  return found;
}

/** Tests replace them. */
export const hooks = {
  probe: (path: string): Promise<{ width: number; height: number; duration: number; has_audio: boolean }> => native().probe(path),
  fetch: async (app: App, data: string, id: string, onProgress: (done: number, total: number) => void): Promise<string> => {
    try {
      return await cloud.fetchPreview(data, id, onProgress);
    } catch (error) {
      // Only when the cloud has none: one out of reach now is tried again when asked, not remade.
      if (!cloud.isGone(error) && cloud.fileKey(data, id, "proxy.mp4")?.key) throw error;
      diag.warn("writer", `${id.slice(0, 8)}: its preview isn't in the cloud (${diag.messageOf(error)}); made again here for its cut's render`);
      return await storage.remakePreview(app, data, id, onProgress);
    }
  },
  /** A person's own changes (trims, a clip moved) settle this long before the cut renders again (ms). */
  settleMs: 3_000,
};

const dataOf = (app: App): string => store.dataDir(app.store.home);

/** Why the script can't be rendered (a commentary, nothing cut yet), or null. */
function refusal(script: Script): string | null {
  if (script.sourceKind === "commentary" || script.commentary !== undefined) return "A commentary's cut isn't rendered yet: it plays from its sources.";
  if (!script.clips.some((clip) => clip.kind !== "cut-in" && clip.endMs > clip.startMs)) return "This script has no cut yet.";
  return null;
}

/**
 * The script's cut made now, from its file and proxy (`given`: the script as just saved). Null while its proxy comes
 * from the cloud: started here when it isn't coming yet, and again after it failed only when a viewer asks (`retry`).
 */
async function prepare(app: App, id: string, given?: Script, retry = false): Promise<Live | null> {
  const data = dataOf(app);
  if (!store.idOk(id)) throw notFound("Unknown script.");
  const dir = store.scriptDir(data, id);
  const file = join(dir, "script.json");
  if (!isFile(file)) throw notFound("That script is missing.");
  const key = keyOf(id);
  const proxyPath = store.proxyPath(dir);
  const here = isFile(proxyPath);
  const from = `${statOf(file)}:${statOf(proxyPath)}`;
  const known = lives.get(key);
  if (here && given === undefined && known !== undefined && known.from === from) return known;
  const coming = fetching.get(id);
  if (!here && given === undefined && coming !== undefined && coming.from === from && !(retry && coming.error !== null)) return null;
  const script = given ?? (await store.readAsync(dir));
  try {
    can.requireScript(script);
  } catch (error) {
    throw new ApiError(403, diag.messageOf(error));
  }
  const why = refusal(script);
  if (why !== null) throw bad(why);
  if (!here) {
    bringProxy(app, id, script.revision, from, retry);
    return null;
  }
  const proxy = await probe(proxyPath);
  const cut = cutOf(script);
  const live: Live = { id, rev: script.revision, project: cutProject(key, cut, proxy), cut, from };
  lives.set(key, live);
  remember(app, key, cut);
  return live;
}

const cutsFile = (app: App, key: string): string => playback.file(app, key).replace(/\.mp4$/u, ".cuts.json");

/** The cuts kept for `key`'s renders. */
function cutsOf(app: App, key: string): Map<number, Cut> {
  let kept = shown.get(key);
  if (kept === undefined) {
    const saved = readState(cutsFile(app, key)) as Cut[] | null | undefined;
    kept = new Map((Array.isArray(saved) ? saved : []).filter((cut) => typeof cut?.rev === "number" && Array.isArray(cut.clips)).map((cut) => [cut.rev, cut]));
    shown.set(key, kept);
  }
  return kept;
}

/** The cut of a revision kept for `/cut?rev=`: this one, and those its renders show. */
function remember(app: App, key: string, cut: Cut): void {
  const kept = cutsOf(app, key);
  const had = [...kept.keys()].join();
  kept.set(cut.rev, cut);
  const keep = new Set([cut.rev, ...playback.keptRevs(app, key)]);
  for (const rev of kept.keys()) if (!keep.has(rev)) kept.delete(rev);
  if ([...kept.keys()].join() === had) return;
  fs.mkdirSync(join(app.store.cacheDir(), "playback"), { recursive: true });
  writeAtomic(cutsFile(app, key), JSON.stringify([...kept.values()]));
}

/** The proxy brought from the cloud, once; what was asked meanwhile asked again once it's here. */
function bringProxy(app: App, id: string, rev: number, from: string, retry: boolean): void {
  const going = fetching.get(id);
  if (going !== undefined) Object.assign(going, { rev, from });
  if (going !== undefined && (going.error === null || !retry)) return;
  const state = { rev, from, done: 0, total: 0, error: null as string | null };
  fetching.set(id, state);
  let said = 0;
  diag.info("writer", `${id.slice(0, 8)}: its preview comes from the cloud for its cut's render`);
  void hooks
    .fetch(app, dataOf(app), id, (done, total) => {
      state.done = done;
      state.total = total;
      if (Date.now() - said < 1000) return;
      said = Date.now();
      say(app, id);
    })
    .then(async () => {
      const asked = fetching.get(id);
      fetching.delete(id);
      try {
        const live = await prepare(app, id);
        if (live !== null && asked?.viewer !== undefined) playback.request(app, keyOf(id), asked.frame, asked.viewer);
      } catch (error) {
        diag.warn("writer", `${id.slice(0, 8)}: its cut couldn't be made once its preview came: ${diag.messageOf(error)}`);
      }
      say(app, id);
    })
    .catch((error: unknown) => {
      state.error = `Its footage couldn't come here from the cloud: ${diag.messageOf(error)}`;
      diag.warn("writer", `${id.slice(0, 8)}: its preview couldn't come from the cloud for its cut's render: ${state.error}`);
      say(app, id);
    });
}

/** The status while the proxy comes (playback_render.ts `Status`'s shape): preparing, its bytes the first tenth; failed until asked again. */
function comingStatus(id: string): playback.Status {
  const state = fetching.get(id)!;
  const rev = state.rev;
  if (state.error !== null) return { state: "failed", rev, progress: 0, url: null, error: state.error, stream: false, note: null, hls: null, hls_start_frame: null, project_rev: rev };
  return { state: "waiting", rev, progress: state.total > 0 ? (0.1 * state.done) / state.total : 0, url: null, error: null, stream: false, note: "preparing", hls: null, hls_start_frame: null, project_rev: rev };
}

/** The script's status now: its render's, or its proxy's coming. */
function statusOf(app: App, id: string): playback.Status {
  if (fetching.has(id)) return comingStatus(id);
  return playback.status(app, keyOf(id));
}

function say(app: App, id: string): void {
  app.store.emit({ type: "script-playback", id, status: statusOf(app, id) });
}

/** A viewer asked for it (or looked at its render): its saves render it again for a while. */
function wantedBy(id: string, viewer: Viewer): void {
  wanted.set(id, { at: Date.now(), viewer });
}

/** Who watched the script within `WANTED_MS` (asked for it, or read its render), or null. */
function watcher(id: string): Viewer | null {
  const asked = wanted.get(id);
  const read = playback.lastRead(keyOf(id));
  const last = read !== null && (asked === undefined || read.at > asked.at) ? read : asked;
  return last !== undefined && last !== null && Date.now() - last.at < WANTED_MS ? last.viewer : null;
}

/** After a save, or a job's end: the cut made again and, while someone watches it and no job is writing it, rendered. */
async function saved(app: App, id: string, given?: Script, settle = 0): Promise<void> {
  const viewer = watcher(id);
  if (viewer === null) return;
  let live: Live | null;
  try {
    live = await prepare(app, id, given);
  } catch (error) {
    diag.info("writer", `${id.slice(0, 8)}: its cut isn't rendered after its save: ${diag.messageOf(error)}`);
    return;
  }
  if (live === null) return;
  // Its revision said at once, in a few bytes: the phone knows what it plays is behind.
  say(app, id);
  if (jobs.running(id)) return;
  clearTimeout(settling.get(id));
  settling.delete(id);
  const go = () => {
    settling.delete(id);
    if (!jobs.running(id)) playback.request(app, keyOf(id), undefined, viewer);
  };
  if (settle <= 0) return go();
  const timer = setTimeout(go, settle);
  timer.unref?.();
  settling.set(id, timer);
}

// The renders' side of a script's cut: what it is now, and its status said as `script-playback`.
playback.sayScripts({
  live: (_app, key) => lives.get(key) ?? null,
  said: (app, key, status) => {
    const id = key.slice(SCRIPT_KEY.length);
    if (fetching.has(id)) return;
    const live = lives.get(key);
    if (live !== undefined) remember(app, key, live.cut);
    app.store.emit({ type: "script-playback", id, status });
  },
});

/** Follows saves and writer jobs: a watched script's cut renders again. */
export function start(app: App): void {
  store.savedListeners.add((script) => void saved(app, script.id, script, hooks.settleMs));
  jobs.endedListeners.add((id) => void saved(app, id));
}

async function asked(app: App, id: string, retry = false): Promise<Live | null> {
  return prepare(app, id, undefined, retry).catch((error: unknown) => {
    if (error instanceof ApiError) throw error;
    throw bad(diag.messageOf(error));
  });
}

export function routes(router: Router<App>): void {
  const base = "/api/writer/scripts/{id}";
  // Its chunks' routes, as an edit's: only for a script this person may see (its cut is made by then).
  playback.streamRoutes(router, base, keyOf, (_app, id) => {
    if (!lives.has(keyOf(id))) throw notFound("no smooth playback of that script here");
  });
  router
    .get(`${base}/playback`, async ({ app, params, door }) => {
      const id = params.id ?? "";
      await asked(app, id);
      wantedBy(id, playback.viewerOf(door));
      return json(statusOf(app, id));
    })
    .post(`${base}/playback`, async ({ app, params, request, door }) => {
      const id = params.id ?? "";
      const frame = await playback.askedFrame(request);
      const viewer = playback.viewerOf(door);
      wantedBy(id, viewer);
      const live = await asked(app, id, true);
      if (live === null) {
        Object.assign(fetching.get(id)!, { frame, viewer });
        return json(statusOf(app, id));
      }
      return json(playback.request(app, keyOf(id), frame, viewer));
    })
    .get(`${base}/playback/file`, async ({ app, params, request }) => {
      const id = params.id ?? "";
      if (!lives.has(keyOf(id))) await asked(app, id);
      return playback.servePlayback(app, keyOf(id), request);
    })
    // The address before Dec 9, for a phone still holding one.
    .get(`${base}/playback.mp4`, async ({ app, params, request }) => {
      const id = params.id ?? "";
      if (!lives.has(keyOf(id))) await asked(app, id);
      return playback.servePlayback(app, keyOf(id), request);
    })
    .get(`${base}/cut`, async ({ app, params, url }) => {
      const id = params.id ?? "";
      const live = await asked(app, id);
      const asking = url.searchParams.get("rev");
      if (asking === null) {
        if (live === null) throw new ApiError(409, "its footage is still coming: ask again once its playback is ready");
        return json(live.cut);
      }
      const cut = cutsOf(app, keyOf(id)).get(Number(asking));
      if (cut === undefined) throw new ApiError(410, "that revision's cut isn't kept: ask for the playback again");
      return json(cut);
    });
}

/** Tests: as a fresh run. */
export function resetForTests(): void {
  lives.clear();
  shown.clear();
  probes.clear();
  wanted.clear();
  fetching.clear();
  for (const timer of settling.values()) clearTimeout(timer);
  settling.clear();
}
