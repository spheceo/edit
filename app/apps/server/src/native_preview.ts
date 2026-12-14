// What Edit.app's native preview decodes each picture from (its window draws
// the viewer's picture with the engine: crates/edit-window/src/preview.rs).
//
// - Every cloud preview comes down whole, four at a time, into the copy Edit
//   already serves from (`cloud_media.localPath`), in playhead order. Asking
//   here marks the project as the window's (player.ts), so the page player's
//   smooth-playback render stays off for it on this Mac.
// - Playing, the window mixes the edit's sound itself (crates/edit-engine/src/player.rs),
//   so each heard media's sound file is named too: a made preview's sound
//   (`preview.m4a`), a cloud preview's whole copy here (its sound is in it; a
//   sound file's own copy, fetched whole like a picture's), else the footage or
//   the loopback stream, which FFmpeg reads.
// - Until a whole copy lands, the picture is the server's loopback stream: a
//   jump moves its whole copy to the front (`local_previews.hurry`), and as
//   each lands the page hears it (`native-sources`) and asks again. When the
//   cache cleaner evicts a copy handed out here (cache_cleanup.ts), the page
//   hears it (`native-sources`) and asks again.

import type { App } from "./app.ts";
import * as cloud from "./cloud.ts";
import * as cloudMedia from "./cloud_media.ts";
import { PLAYBACK_ROUTE } from "./cloud_playback.ts";
import { json } from "./http/errors.ts";
import { fetchWhole, onLanded, previewBytes } from "./local_previews.ts";
import type { Project } from "./model.ts";
import { isFile } from "./paths.ts";
import * as player from "./player.ts";
import * as localFirst from "./local_first.ts";

/** Seconds `from..to` of a streamed source in a file here: kept in the response shape for the native window. */
export interface NativeExcerpt {
  from: number;
  to: number;
  path: string;
}

/** The local files each project's window was last told to read (`evicted` looks here). */
const handed = new Map<string, Set<string>>();

/**
 * The cloud previews each project's window was last told to stream while their
 * whole copies come down. As one lands its pages hear it (`native-sources`, at
 * most once in `LANDED_GAP_MS`) and ask again.
 */
const streaming = new Map<string, Set<string>>();
const LANDED_GAP_MS = 300;
const RETRY_MS = 10 * 60_000;
const telling = new Map<string, ReturnType<typeof setTimeout>>();
let landedApp: App | null = null;
onLanded((key) => {
  for (const [id, keys] of streaming) if (keys.delete(key)) tell(id);
});
// A local-first working copy made here replaced its stand-in: each window handed the original reads the copy instead.
localFirst.hooks.landed = (_cache, original) => {
  if (landedApp !== null) evicted(landedApp, original);
};

/** Project `id`'s pages hear that something the window reads landed (`native-sources`), at most once in `LANDED_GAP_MS`. */
function tell(id: string): void {
  const app = landedApp;
  if (app === null || telling.has(id)) return;
  telling.set(
    id,
    setTimeout(() => {
      telling.delete(id);
      app.store.emit({ type: "native-sources", id });
    }, LANDED_GAP_MS),
  );
}

/** Sound copies checked in R2: keys being checked now, and keys absent lately (retried after `RETRY_MS`). */
const soundChecking = new Set<string>();
const soundAbsent = new Map<string, number>();

/**
 * Fetches `original`'s sound copy (`edit/sound/…`, ~1% of the original) behind the first ask when R2 already has it
 * (made by an export or smooth playback). Once it lands, `onLanded` notifies `projectId`'s window to mix locally
 * instead of streaming audio over loopback.
 */
function fetchSoundBehind(cache: string, original: string | undefined, projectId: string): void {
  if (original === undefined || original === "" || !cloud.enabled()) return;
  const sKey = cloudMedia.soundKey(original);
  const copy = cloudMedia.localPath(cache, sKey);
  if (isFile(copy) || soundChecking.has(sKey)) return;
  if (Date.now() - (soundAbsent.get(sKey) ?? 0) < RETRY_MS) return;
  soundChecking.add(sKey);
  void cloud
    .head(sKey)
    .then(
      (there) => {
        soundChecking.delete(sKey);
        if (there === null) {
          soundAbsent.set(sKey, Date.now());
          return;
        }
        let keys = streaming.get(projectId);
        if (keys === undefined) {
          keys = new Set();
          streaming.set(projectId, keys);
        }
        keys.add(sKey);
        fetchWhole(sKey, copy, there.size);
      },
      () => {
        soundChecking.delete(sKey);
      },
    );
}

/** A streamed media's sound on this Mac: its original here, else its sound copy (`soundKey`). */
function soundHere(cache: string, original: string | undefined): string | null {
  if (original === undefined || original === "") return null;
  const here = cloudMedia.localOriginal(cache, original);
  if (here !== null) return here;
  const copy = cloudMedia.localPath(cache, cloudMedia.soundKey(original));
  return isFile(copy) ? copy : null;
}

/**
 * Each picture media's file for the native preview: its made preview, else
 * its footage; a cloud one's whole preview here, else its footage when that's
 * here, else this server's loopback stream of the preview (and the whole file
 * fetched behind it). With the media cache, where waveforms' levels are.
 */
export async function nativeSources(app: App, project: Project): Promise<Response> {
  const cache = app.store.cacheDir();
  const sources: Record<string, string> = {};
  const sounds: Record<string, string> = {};
  const excerpts: Record<string, NativeExcerpt[]> = {};
  // What each media named here is in the edit these were made from (its kind and file): the page's own edit can be
  // behind this one, and a source it hasn't the media for yet is left out there (playback.ts `nativeSourcesFor`).
  const of: Record<string, string> = {};
  player.markNative(project.id);
  landedApp = app;
  const shown = new Set(project.clips.flatMap((clip) => (clip.type === "video" ? [clip.media] : [])));
  const heard = new Set(project.clips.flatMap((clip) => (clip.type === "audio" ? [clip.media] : [])));
  const streamed = new Set<string>();
  const firstUse = new Map<string, number>();
  for (const clip of project.clips) {
    if (clip.type !== "video" && clip.type !== "audio") continue;
    firstUse.set(clip.media, Math.min(firstUse.get(clip.media) ?? Infinity, clip.start));
  }
  const inPlayheadOrder = [...project.media].sort((a, b) => (firstUse.get(a.id) ?? Infinity) - (firstUse.get(b.id) ?? Infinity));
  for (const media of inPlayheadOrder) {
    const sound = media.kind === "audio" || (media.kind === "video" && media.has_audio);
    if (media.kind !== "video" && media.kind !== "image" && !sound) continue;
    of[media.id] = `${media.kind}:${media.path}`;
    const key = cloudMedia.streamKey(media.cloud, "proxy");
    if (key !== null) {
      const local = cloudMedia.localPath(cache, key);
      // A local-first working copy not made yet: the original's own path, so the made copy is read once it lands (local_first.ts).
      const standing = localFirst.windowReads(cache, media);
      let source: string;
      if (standing !== null) source = standing;
      else if (isFile(local)) source = local;
      else if (isFile(media.path)) source = media.path;
      else {
        source = `http://127.0.0.1:${app.port}${PLAYBACK_ROUTE}?key=${encodeURIComponent(key)}`;
        if (shown.has(media.id) || heard.has(media.id)) {
          fetchWhole(key, local, previewBytes(media, key));
          streamed.add(key);
        }
      }
      if (media.kind !== "audio") sources[media.id] = source;
      if (sound) {
        if (source.startsWith("http")) {
          const localSound = soundHere(cache, media.cloud?.original);
          if (localSound === null && heard.has(media.id)) fetchSoundBehind(cache, media.cloud?.original, project.id);
          sounds[media.id] = localSound ?? source;
        } else {
          sounds[media.id] = source;
        }
      }
      continue;
    }
    const paths = app.media.paths(media.path);
    const made = isFile(paths.proxyDone);
    if (media.kind !== "audio") sources[media.id] = media.kind === "video" && made && isFile(paths.proxy) ? paths.proxy : media.path;
    if (sound) sounds[media.id] = made && isFile(paths.audio) ? paths.audio : media.path;
  }
  const files = new Set<string>([...Object.values(sources), ...Object.values(sounds)].filter((source) => !source.startsWith("http")));
  handed.set(project.id, files);
  if (streamed.size > 0) streaming.set(project.id, streamed);
  else streaming.delete(project.id);
  return json({ cache, sources, sounds, excerpts, of, coming: streamed.size > 0 });
}

/**
 * The cache's cleaner took `path` (a file or a folder): each project whose
 * window was told to read something there hears it (`native-sources`), and
 * its page asks for its sources again.
 */
export function evicted(app: App, path: string): void {
  for (const [id, files] of handed) {
    if ([...files].some((file) => file === path || file.startsWith(`${path}/`))) {
      handed.delete(id);
      app.store.emit({ type: "native-sources", id });
    }
  }
}

/** For tests. */
export function reset(): void {
  player.reset();
  handed.clear();
  streaming.clear();
  for (const timer of telling.values()) clearTimeout(timer);
  telling.clear();
  soundChecking.clear();
  soundAbsent.clear();
}
