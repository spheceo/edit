// Bringing files into a project : probed,
// sent to the cloud in cloud mode (the original goes to R2 as its master, masters.ts, and footage is
// edited from its proxy), added as media once per path, optionally laid at
// the end of the timeline, and then their previews, loudness analysis and, for
// footage in a project with no script, the transcript and the watcher.

import * as fs from "node:fs";

import type { App } from "./app.ts";
import * as cloud from "./cloud.ts";
import * as cloudMedia from "./cloud_media.ts";
import * as diag from "./diag.ts";
import * as masters from "./masters.ts";
import * as trace from "./trace.ts";
import { NeedsPerson, NoRoom, surely } from "./failure.ts";
import * as outages from "./outages.ts";
import * as folderAccess from "./folder_access.ts";
import * as media from "./media.ts";
import type { Clip, ClipColor, Media, Project } from "./model.ts";
import { fileName, join } from "./paths.ts";
import { duration, fps, freshId, mediaOf } from "./project.ts";
import { cloudEnabled } from "./relay.ts";
import * as localFirst from "./local_first.ts";
import * as seams from "./seams.ts";
import * as storage from "./storage.ts";
import * as uploads from "./uploads.ts";

export { expandHome } from "./paths.ts";
export type { Made } from "./seams.ts";

/** How import hands a file to the cloud (`cloud_media.importLocal`); replaceable in tests. */
export const hooks = {
  importLocal: (cache: string, path: string, probe: media.Probe, name: string, as?: cloudMedia.As): Promise<seams.Made> =>
    seams.cloudMedia.importLocal(cache, path, probe, name, as),
  /** A local-first project's video (local_first.ts `importFile`). */
  importHere: (home: string, cache: string, path: string, probe: media.Probe, name: string, as?: cloudMedia.As): Promise<seams.Made> => localFirst.importFile(home, cache, path, probe, name, as),
};

/**
 * A video from outside Edit as the file the cloud stores (masters.ts, Dec 6): its master, made here and checked, with
 * the source's hash kept as what it's known by (`sha256:<hex>` of the file as it came, so the same file imported again
 * is the same footage) and the source sent up behind beside it. Footage the registry already holds as it came (before
 * masters) is imported as it always was; footage it holds as a master is that master, brought here (a local-first
 * project asks nothing of the cloud: a master made here before is used, else one is made). Null `as`'s file: the
 * source stored as it came (`masters.plan`'s skip).
 */
async function masterOf(app: App, id: string, path: string, probe: media.Probe, name: string, local: boolean): Promise<{ path: string; probe: media.Probe; as: cloudMedia.As }> {
  const cache = app.store.cacheDir();
  const hex = await trace.step("hash", () => cloudMedia.sha256File(path));
  const asCame = `edit/originals/sha256/${hex}/${cloudMedia.segment(name)}`;
  if (!local) {
    // Not answering (the cloud out): the master's made all the same; the import's own ask waits for the cloud after it.
    const record = await cloudMedia.getRecord(`sha256:${hex}`).catch(() => null);
    if (record !== null && cloudEnabledKey(record.originalKey)) {
      if (!masters.isMasterKey(record.originalKey)) return { path, probe, as: { hex, key: record.originalKey } };
      if (cloudMedia.readyOriginal(record) !== null) {
        const at = cloudMedia.localPath(cache, record.originalKey);
        if (!isFile(at)) await trace.step("master down", () => cloudMedia.fetchKey(record.originalKey, at));
        return { path: at, probe: await media.probe(at), as: { hex, key: record.originalKey } };
      }
    }
  }
  const out = cloudMedia.localPath(cache, masters.masterKeyOf(asCame));
  const workingKey = local ? localFirst.workingKey(`sha256:${hex}`) : null;
  const workingOut = workingKey !== null ? cloudMedia.localPath(cache, workingKey) : undefined;
  const landed = await trace.step("master", () =>
    masters.land({
      source: `sha256:${hex}`,
      originalKey: asCame,
      file: path,
      name,
      out,
      own: false,
      keep: true,
      home: app.store.home,
      cache,
      project: id,
      ...(workingOut === undefined ? {} : { workingOut }),
    }),
  );
  if (landed === null) return { path, probe, as: { hex, key: asCame } };
  return { path: landed.path, probe: await media.probe(landed.path), as: { hex, key: landed.key } };
}

/** A registry key fit to use (cloud.ts `validKey`). */
const cloudEnabledKey = (key: unknown): key is string => typeof key === "string" && cloud.validKey(key);

/**
 * How long one import waits for Edit's cloud to come back when a file can't reach it, before that file is said to have
 * failed (Dec 5, 13:00–13:28 UTC, the accounts site's 500s: a voice-over's 36 takes all failed in the same second,
 * "couldn't go to the cloud: … the sign-in is being renewed", and the voice-over gave up). Under the agent's wait for a
 * tool call (~5 min); an import's own job waits longer in the job table (script.ts `followOn`). Tests change `ms`.
 */
export const cloudWait = { ms: 4 * 60_000 };

/**
 * A file that couldn't come in: the path it was given as, what stopped it (the error itself, so its kind is known:
 * failure.ts), and its words as they are in `errors`.
 */
export interface Failed {
  path: string;
  error: unknown;
  said: string;
}

/**
 * What an import did: the project's rev after it, the media ids added (or found), what couldn't come in, and the same
 * file by file with its error (Nov 21, audit I4: only the words were kept, so a Drive import couldn't tell a dropped
 * line, to try again, from a file only the person can change).
 */
export type Imported = [rev: number, added: string[], errors: string[], failed?: Failed[]];

/**
 * Footage imports going now (New project, the chat, the file browser): no row of their own, so counted here for as
 * long as `importPaths` runs, hash, lookup and the proxy's first piece (the rest of it is made behind the answer in an
 * `upload` row of its own: cloud_media.ts `piecesBehind`, Nov 21). busy.ts reads it: the Mac is kept awake for it and
 * a restart from afar sees it (Nov 20: it could idle-sleep mid-encode).
 */
let going = 0;
export const importingNow = (): boolean => going > 0;

export async function importPaths(
  app: App,
  id: string,
  paths: string[],
  place: boolean,
  origin: string,
): Promise<Imported> {
  going += 1;
  try {
    // In the timings (Dec 2): a stage of the work that asked (a script import's excerpts, a turn's tool call), else a
    // job of its own (`edit timings --category import`), said in the log when it fails or takes 2 s or more.
    const under = trace.current();
    if (under !== null && !under.ended) return await under.step("import files", () => importNow(app, id, paths, place, origin), { silent: true, attrs: { files: paths.length } });
    const job = trace.job("import", "file import", { subject: id, title: app.store.get(id)?.project.name ?? id, quiet: true, attrs: { files: paths.length } });
    try {
      const done = await trace.within(job, () => importNow(app, id, paths, place, origin));
      if (done[2].length > 0) job.set({ failed: done[2].length });
      job.end();
      return done;
    } catch (error) {
      job.fail(error);
      throw error;
    }
  } finally {
    going -= 1;
  }
}

async function importNow(app: App, id: string, paths: string[], place: boolean, origin: string): Promise<Imported> {
  const probed: [string, media.Probe][] = [];
  const errors: string[] = [];
  const failed: Failed[] = [];
  const fail = (path: string, error: unknown, said: string) => {
    errors.push(said);
    failed.push({ path, error, said });
  };
  // The path each probed file was given as (a converted one is probed at its conversion).
  const givenAs = new Map<string, string>();
  const names = new Map<string, string>();
  // Footage on a drive, or in Downloads or Desktop: macOS may ask the person first, and a sync look at it below
  // would hold the whole server while it asks. Asked off the event loop; the import waits for the answer.
  await trace.wait("the folders' access", () => folderAccess.reach(paths));
  for (const given of paths) {
    let path: string;
    try {
      path = fs.realpathSync(given);
    } catch {
      const said = `${given} is not a supported local media file`;
      fail(given, new NeedsPerson(said), said);
      continue;
    }
    const file = isFile(path);
    if (file && media.isMediaPath(path)) {
      // Footage or sound: as it is.
    } else if (file && media.isImagePath(path)) {
      // Photos stay images.
    } else if (file) {
      // Any other file (Oct 31): a picture, video or sound converted beside the project's media;
      // anything else kept as one of its files (the agent reads them with read_upload).
      let dir: string;
      try {
        dir = app.store.uploadsDir(id);
      } catch (error) {
        fail(given, error, diag.messageOf(error));
        continue;
      }
      const how = await uploads.plan(path, join(dir, "converted"));
      if ("file" in how) {
        const name = fileName(path) ?? "file";
        const files = join(dir, "files");
        fs.mkdirSync(files, { recursive: true });
        // Copied off the server's thread (Nov 21: it can be a video of gigabytes in a format Edit converts, and from
        // another disk copyFileSync was a minute in which Edit answered nothing). Never over a file of the same name,
        // even one another import is copying meanwhile: the next free name instead.
        let kept = join(files, name);
        for (let n = 2; ; n++) {
          try {
            await fs.promises.copyFile(path, kept, fs.constants.COPYFILE_EXCL);
            break;
          } catch (error) {
            if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error;
            kept = join(files, name.replace(/(\.[^.]+)?$/, (ext) => ` ${n}${ext}`));
          }
        }
        uploads.remember(dir, { at: Date.now(), name, media: null, file: kept });
        continue;
      }
      // Named as it came (its media folder says what it became).
      if (how.from !== undefined) names.set(how.media, fileName(path) ?? fileName(how.media) ?? "media");
      path = how.media;
    } else {
      const said = `${path} is not a supported local media file`;
      fail(given, new NeedsPerson(said), said);
      continue;
    }
    try {
      probed.push([path, await trace.step("probe", () => media.probe(path))]);
      givenAs.set(path, given);
    } catch (error) {
      // A file that can't be read as media is the person's (another file), unless what stopped the look is known to
      // pass (the disk, a sign-in): unrecognised words count as passing elsewhere, and a damaged file would be
      // tried again four times over twenty minutes before anyone was told.
      const said = diag.messageOf(error);
      fail(given, surely(error) === null ? new NeedsPerson(said) : error, said);
    }
  }
  const nameOf = (path: string) => names.get(path) ?? fileName(path) ?? path;
  // The proxies about to be made here, before any is (storage.ts `admit`): projects not in work make room first, and
  // only then is the import refused, with the numbers, rather than a proxy failing on a full disk part-way.
  if (cloudEnabled()) {
    const short = storage.admit(app.store.cacheDir(), proxiesBytes(probed.map(([, probe]) => probe)), "This import", "import it again");
    if (short !== null) throw new NoRoom(proxiesBytes(probed.map(([, probe]) => probe)), short);
  }
  const items: seams.Made[] = [];
  // Footage local while the project is in work (local_first.ts): chosen at its first import, its videos kept here.
  const local = cloudEnabled() && probed.some(([, probe]) => probe.kind === "video") && (await localFirst.settle(app, id));
  // Whether this import has waited for the cloud yet (`cloudWait`), and whether it came back: one wait an import.
  let cloudWaited: boolean | null = null;
  for (const [path, probe] of probed) {
    const name = nameOf(path);
    if (!cloudEnabled()) {
      items.push({ path, name, probe, cloud: null });
      continue;
    }
    // Footage from outside Edit goes in as its master (masters.ts); the person's file is only read.
    let stored: { path: string; probe: media.Probe; as?: cloudMedia.As } = { path, probe };
    if (probe.kind === "video" && masters.fromOutside(origin)) {
      try {
        stored = await masterOf(app, id, path, probe, name, local);
      } catch (error) {
        fail(givenAs.get(path) ?? path, error, `${name} couldn't be imported: its master: ${diag.messageOf(error)}`);
        continue;
      }
    }
    if (local && probe.kind === "video") {
      try {
        items.push(await trace.timed("cloud", "cloud: import here", "import here", path, () => hooks.importHere(app.store.home, app.store.cacheDir(), stored.path, stored.probe, name, stored.as)));
      } catch (error) {
        fail(givenAs.get(path) ?? path, error, `${name} couldn't be imported: ${diag.messageOf(error)}`);
      }
      continue;
    }
    // Cloud mode: the original goes to R2 and footage is edited from its
    // proxy (`cloud_media`); the file on disk is left as it is.
    const send = () => trace.timed("cloud", "cloud: import", "import", path, () => hooks.importLocal(app.store.cacheDir(), stored.path, stored.probe, name, stored.as));
    try {
      items.push(await send());
    } catch (error) {
      // The cloud out for now (the sign-in, the relay, R2): waited for once, at most `cloudWait.ms`, then tried again;
      // the files after it go once it's back, or fail at once if it didn't come back in that time.
      let last = error;
      if (cloudWaited === null && surely(error) === "passing" && outages.cloudOut()) {
        diag.warn("import", `${name} couldn't go to the cloud (${diag.messageOf(error)}): waiting up to ${diag.human(cloudWait.ms)} for it to come back`);
        cloudWaited = await trace.wait("the cloud to come back", () => outages.cloudBack(cloudWait.ms));
        if (cloudWaited) {
          try {
            items.push(await send());
            continue;
          } catch (again) {
            last = again;
          }
        }
      }
      fail(givenAs.get(path) ?? path, last, `${name} couldn't go to the cloud: ${diag.messageOf(last)}`);
    }
  }
  const [rev, added] = await addMedia(app, id, items, errors, place, origin);
  return [rev, added, errors, failed];
}

/** About how much the proxies of these files take (`cloudMedia.bitrateFor`, the sound at 160 kbit/s). */
export function proxiesBytes(probes: media.Probe[]): number {
  let total = 0;
  for (const probe of probes) {
    if (probe.kind !== "video") continue;
    const seconds = Math.max(probe.duration, 0);
    total += (seconds * (cloudMedia.bitrateFor(probe.width, probe.height) + (probe.has_audio ? 160_000 : 0))) / 8;
  }
  return Math.ceil(total);
}

/** Adds already-made media (a cloud excerpt's proxy and where it is on R2). */
export function importMade(app: App, id: string, items: seams.Made[], place: boolean, origin: string): Promise<Imported> {
  return addMedia(app, id, items, [], place, origin);
}

/**
 * Files Edit makes itself (a bundled sound, a house graphic) as media of a
 * project being edited in memory (a plan, saved once with everything else):
 * probed (and sent to the cloud in cloud mode, like any import), added unless
 * the project has them already. Returns each one's media id, and the new ones
 * to hand to `houseMediaSaved` once the project is saved.
 */
export async function houseMedia(app: App, project: Project, paths: string[]): Promise<[string[], seams.Made[]]> {
  const ids: string[] = [];
  const made: seams.Made[] = [];
  for (const path of paths) {
    const existing = project.media.find((item) => item.path === path);
    if (existing !== undefined) {
      ids.push(existing.id);
      continue;
    }
    const probe = await media.probe(path);
    const name = fileName(path) ?? path;
    const item = cloudEnabled()
      ? await hooks.importLocal(app.store.cacheDir(), path, probe, name)
      : { path, name, probe, cloud: null };
    const mediaId = freshId(project, "m");
    project.media.push(mediaFrom(mediaId, item));
    ids.push(mediaId);
    made.push(item);
  }
  return [ids, made];
}

/** After a project with `houseMedia` in it is saved: their previews and analysis. */
export function houseMediaSaved(app: App, made: seams.Made[]): void {
  for (const { path, probe } of made) {
    if (probe.has_audio) app.media.warmLoudness(path);
    app.media.ensure(path, probe);
  }
}

function mediaFrom(id: string, item: seams.Made): Media {
  const out: Media = {
    id,
    name: item.name,
    path: item.path,
    kind: item.probe.kind,
    duration: item.probe.duration,
    width: item.probe.width,
    height: item.probe.height,
    fps: item.probe.fps,
    has_audio: item.probe.has_audio,
  };
  if (item.cloud !== null) out.cloud = item.cloud;
  return out;
}

async function addMedia(
  app: App,
  id: string,
  items: seams.Made[],
  errors: string[],
  place: boolean,
  origin: string,
): Promise<Imported> {
  const [live, added] = await app.store.update(id, origin, (project) => {
    const added: string[] = [];
    // A subtitled video in the making (footage into an empty project with no
    // script): the project takes the footage's own rate where it can, so its
    // export shows every frame once (23.976 footage at 30 fps repeats every
    // fourth frame; at 24, one frame in 1001).
    const first = items.find((item) => item.probe.kind === "video");
    if (place && project.clips.length === 0 && (project.script === undefined || project.script === null) && origin !== "voice" && origin !== "script" && first !== undefined) {
      const rate = footageRate(first.probe.fps);
      project.settings.fps = rate.fps;
      if (rate.ntsc) project.settings.ntsc = true;
      else delete project.settings.ntsc;
    }
    for (const item of items) {
      const existing = project.media.find((other) => other.path === item.path);
      let mediaId: string;
      if (existing !== undefined) {
        mediaId = existing.id;
      } else {
        mediaId = freshId(project, "m");
        project.media.push(mediaFrom(mediaId, item));
      }
      if (place) placeAtEnd(project, mediaId);
      added.push(mediaId);
    }
    return added;
  });
  // Footage brought into a project with no script: its words are the first thing the agent needs (to cut a long
  // file down, or to subtitle all of it). A long file's first words are free (first_hearing.ts: YouTube's captions
  // or Apple's) and need no names, so they're had now; Scribe hears only what the agent keeps (kept_hearing.ts).
  // Footage with no free words is heard by Scribe now only once the case's names are in (names.ts): heard without
  // them, it was heard again when the research came, which made Oct 21's 13.5 hours of footage cost 62 hours.
  // (A script's import hears its own footage; voice-overs have theirs.)
  // A link pasted in a chat (links.ts) is heard whole by Scribe there, once it's in.
  const noScript = (live.project.script === undefined || live.project.script === null) && origin !== "voice" && origin !== "script" && origin !== "link";
  const names = noScript ? seams.research.knownNames(app, live.project) : [];
  const transcribing: string[] = [];
  for (const { path, probe } of items) {
    if (noScript && probe.kind === "video" && probe.has_audio) {
      app.media.transcribe(path, true, names, false, names.length === 0);
      transcribing.push(path);
    }
    if (probe.has_audio) app.media.warmLoudness(path);
    app.media.ensure(path, probe);
  }
  if (noScript && names.length === 0 && items.some(({ probe }) => probe.kind === "video" && probe.has_audio)) {
    diag.info("media", `${id}: no research for the case's names yet; footage with no free words is heard by Scribe when the subtitles ask, with them`);
  }
  if (transcribing.length > 0) {
    // Then the watcher, in the background, once the words are in: asking for
    // the subtitles later finds its answers cached.
    void (async () => {
      const started = Date.now();
      while (Date.now() - started < 3600 * 1000) {
        if (!transcribing.some((path) => app.media.status(path).transcript === "working")) break;
        await Bun.sleep(3000);
      }
      try {
        seams.watch.watchInBackground(app, id);
      } catch (error) {
        diag.warn("watch", `${id}: ${diag.messageOf(error)}`);
      }
    })();
  }
  return [live.rev, added, errors];
}

/**
 * The project rate for footage at `fps`: one it divides into evenly, never
 * more than 30 (twice the frames to render and export for no gain in a
 * subtitled video): 23.976 and 24 → 24, 25 and 50 → 25, the rest → 30.
 */
export function footageRate(fps: number): { fps: number; ntsc: boolean } {
  if (!Number.isFinite(fps) || fps <= 0) return { fps: 30, ntsc: false };
  // NTSC rates (×1000/1001) are kept: 23.976 is 23.976, not 24.
  const ntsc = (rate: number) => Math.abs(fps - (rate * 1000) / 1001) < 0.005;
  const near = (rate: number) => Math.abs(fps - rate) < 0.05 || Math.abs(fps - (rate * 1000) / 1001) < 0.05;
  if (near(24)) return { fps: 24, ntsc: ntsc(24) };
  if (near(25) || near(50)) return { fps: 25, ntsc: false };
  if (near(30)) return { fps: 30, ntsc: ntsc(30) };
  if (near(60)) return { fps: 30, ntsc: ntsc(60) };
  return { fps: 30, ntsc: false };
}

const COLORS: ClipColor[] = ["blue", "purple", "cyan", "green", "orange", "pink"];

/** Appends a media item after the last clip, linking picture and sound. */
export function placeAtEnd(project: Project, mediaId: string): void {
  const item = mediaOf(project, mediaId);
  if (item === undefined) return;
  const start = duration(project);
  const length = Math.max(Math.floor(item.duration * fps(project)), 1);
  const color = COLORS[Math.floor(project.clips.length / 2) % COLORS.length] ?? "blue";
  const videoTrack = project.tracks.find((track) => track.kind === "video")?.id;
  const audioTrack = project.tracks.find((track) => track.kind === "audio")?.id;
  const link = item.kind === "video" && item.has_audio ? freshId(project, "l") : undefined;
  if (item.kind !== "audio" && videoTrack !== undefined) {
    const clip: Clip = {
      id: freshId(project, "c"),
      track: videoTrack,
      start,
      duration: length,
      color,
      fade_in: 0,
      fade_out: 0,
      type: "video",
      media: item.id,
      source_in: 0,
      speed: 1,
      transform: { x: 0, y: 0, scale: 1, rotation: 0 },
      opacity: 1,
    };
    if (link !== undefined) clip.link = link;
    project.clips.push(clip);
  }
  if (item.has_audio && audioTrack !== undefined) {
    const clip: Clip = {
      id: freshId(project, "c"),
      track: audioTrack,
      start,
      duration: length,
      color: item.kind === "audio" ? "green" : color,
      fade_in: 0,
      fade_out: 0,
      type: "audio",
      media: item.id,
      source_in: 0,
      speed: 1,
      volume_db: 0,
    };
    if (link !== undefined) clip.link = link;
    project.clips.push(clip);
  }
}

function isFile(path: string): boolean {
  try {
    return fs.statSync(path).isFile();
  } catch {
    return false;
  }
}
