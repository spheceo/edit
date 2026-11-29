// What cut-ins are made of: B-roll picked from the source footage
// (looked through and read, not just the timeline), slowed down smoothly,
// stills turned into footage, and 3D map views of the places a story happens,
// from Google's photorealistic 3D map drawn in the local Chrome.
//
// The files it makes are named by `fingerprint` (hash.ts, Rust's
// DefaultHasher), so those already on disk are found again.

import * as fs from "node:fs";
import * as os from "node:os";

import type { App } from "./app.ts";
import { parseTranscript } from "./captions_core.ts";
import * as diag from "./diag.ts";
import * as jobs from "./jobs.ts";
import { notReady as effectsNotReady, remake as remakeEffectRender, waitForRenders as waitForEffectRenders } from "./effects.ts";
import { copyFile, ioMessage } from "./files.ts";
import { isBug } from "./guard.ts";
import { fingerprint } from "./hash.ts";
import { probe as probeFile } from "./media.ts";
import { Semaphore } from "./semaphore.ts";
import type { Clip, Media, Probe, Project, VideoClip } from "./model.ts";
import { gpuChecked, headlessBinary, headlessCommand, headlessEnv } from "./chrome_devtools.ts";
import { canonical, fileName, fileStem, isFile, join, withExtension } from "./paths.ts";
import * as progress from "./progress.ts";
import { repinPlaceLabels } from "./graphics.ts";
import { clipMedia, clipOf, fps as fpsOf, freshId, mediaOf } from "./project.ts";
import * as relay from "./relay.ts";
import { compareStrings, display, fixed, serdeParse, trim } from "./rust.ts";
import * as seams from "./seams.ts";
import * as seats from "./seats.ts";
import type { Store } from "./store.ts";
import { stableStringify } from "./stable.ts";
import { type Rife, rife, smooth as smoothWithRife } from "./rife.ts";
import * as tools from "./tools.ts";
import { NO_WORDS } from "./hearing_log.ts";
import { hearsAll, type Transcript } from "./transcribe.ts";
import mapPageText from "./map_page.html" with { type: "text" };

/**
 * The map page: Google's Photorealistic 3D Tiles (through the relay, which
 * holds the key) drawn by CesiumJS, graded darker with a vignette and the
 * place marked in glowing red. When the tiles are in, it posts the picture
 * back to its own address. (Bun types an .html import as a bundle; as text it's the file.)
 */
export const MAP_PAGE = mapPageText as unknown as string;

/** Identifies Edit to the services it calls. */
const USER_AGENT = "edit-video-editor/0.1 (+https://github.com/spheceo/edit)";

/**
 * The map drawing's version, kept with each map (`look` in its measured
 * JSON). Raise it when a fix makes earlier maps wrong: an export draws a map
 * of an older look again by itself and moves its place label with it, where
 * before every project's agent had to be sent to do it (Oct 21's marker fix:
 * eight maps over three projects, about 40 minutes of turns).
 * 1: markers on their places.
 */
export const MAP_LOOK = 1;
/** When look 1 (commit 691916c) went in: a map measured before it and not saying its look is look 0. */
const MAP_LOOK_1_MS = 1_792_572_512_000;

/** How long things take (tests shorten the waits). */
export const timing = {
  sleep: (ms: number) => Bun.sleep(ms),
  now: () => performance.now(),
  /** Optical flow gives up after this. */
  smoothLimitMs: 120_000,
  /**
   * How long map_view waits for a moving shot's first frame and building
   * track; after that a dark frame stands in for it and the agent goes on
   * (E2, Oct 31: told to call again, an agent asked for the same three maps
   * seven times each while they queued on a busy Mac, an hour of turns).
   */
  mapReadyWaitMs: 60_000,
  /**
   * How long a map page may take in all: a moving shot waits on tiles for
   * every frame, and a busy 8 GB Mac took 1.9 s a frame (Oct 21's 600-frame
   * Franklin Ave shot, 1,232 s), so it's generous; stalling is what ends one.
   */
  mapRenderLimitMs: (frames: number) => (150 + 5 * frames) * 1000,
  /**
   * A map page with nothing new for this long has stalled and is stopped (its
   * frames are kept). Slow isn't stalled: each restart costs a minute of
   * loading (its map session is the shared one: relay.ts `sharedRoot`).
   */
  mapStallMs: 150_000,
  /** How often a map render is looked at for progress. */
  mapPollMs: 5_000,
};

type Json = unknown;

/**
 * Runs FFmpeg to the end; its exit status and stderr. `background` work
 * (smoothing) is stopped (SIGSTOP) while an export runs and continued after,
 * so it never takes the CPU from an export; the time limit only counts the
 * time it ran.
 */
async function ffmpeg(
  args: string[],
  timeoutMs: number | null = null,
  background = false,
): Promise<{ ok: boolean; stderr: string; timedOut: boolean }> {
  let child: Bun.Subprocess<"ignore", "ignore", "pipe">;
  try {
    child = Bun.spawn([tools.ffmpeg(), ...args], { stdin: "ignore", stdout: "ignore", stderr: "pipe" });
  } catch (error) {
    throw new Error(`ffmpeg: ${diag.messageOf(error)}`);
  }
  let timedOut = false;
  let ran = 0;
  let paused = false;
  let last = Date.now();
  const tick = setInterval(() => {
    const now = Date.now();
    if (!paused) ran += now - last;
    last = now;
    if (timeoutMs !== null && ran >= timeoutMs) {
      timedOut = true;
      if (paused) child.kill("SIGCONT");
      child.kill();
      return;
    }
    const stop = background && exportsRunning();
    if (stop !== paused) {
      child.kill(stop ? "SIGSTOP" : "SIGCONT");
      paused = stop;
    }
  }, 250);
  try {
    const [stderr, code] = await Promise.all([new Response(child.stderr).text(), child.exited]);
    return { ok: code === 0 && !timedOut, stderr, timedOut };
  } finally {
    clearInterval(tick);
    if (paused) child.kill("SIGCONT");
  }
}

/** Whether an export is running (the server sets it; background FFmpeg waits for it). */
let exportsRunning: () => boolean = () => false;
export function pauseForExports(running: () => boolean): void {
  exportsRunning = running;
}

/** A media file's words, transcribing it first if needed. */
export async function transcript(app: App, media: Media): Promise<Transcript> {
  if (!media.has_audio) throw new Error(`${media.name} has no sound`);
  const path = media.path;
  app.media.transcribe(path, true);
  const started = timing.now();
  for (;;) {
    const status = app.media.status(path);
    if (status.transcript === "ready") {
      let text: string;
      try {
        text = fs.readFileSync(app.media.paths(path).transcript, "utf8");
      } catch (error) {
        throw new Error(ioMessage(error));
      }
      return parseTranscript(text);
    }
    // Waiting (the transcription plan out of credit) won't be heard in this wait either: said now, not after 15 minutes.
    if (status.transcript === "failed" || status.transcript === "waiting") {
      throw new Error(`couldn't transcribe ${media.name}: ${status.transcript_error ?? ""}`);
    }
    if (timing.now() - started > 15 * 60 * 1000) throw new Error(`transcribing ${media.name} is taking too long`);
    await timing.sleep(2000);
  }
}

/**
 * What's said in a media file between `from` and `to` (its own seconds), as
 * phrases with their times and who says them, or word by word (`words`) for
 * timing something to an exact word.
 */
export async function mediaTranscript(app: App, media: Media, from: number, to: number, words: boolean): Promise<string> {
  let said = await transcript(app, media);
  // A local-first source without free words has words only where the edit keeps it (media.ts `localWholeOf`): the
  // agent asking for another stretch of it is what has Scribe hear that stretch, that stretch only, once.
  const asked: [number, number] = [Math.max(0, from), Math.min(to, media.duration > 0 ? media.duration : to)];
  if (said.rough === NO_WORDS && asked[1] > asked[0] && !hearsAll(said, [asked]) && (await app.media.refine(media.path, [asked]))) said = await transcript(app, media);
  const inSpan = said.words.filter((word) => word.start >= from && word.start < to);
  const nothing = () => `nothing is said in ${media.name} between ${fixed(from, 1)}s and ${fixed(to, 1)}s`;
  if (words) {
    const out = inSpan.map((word) => `${fixed(word.start, 2)}–${fixed(word.end, 2)} ${word.text}`);
    return out.length === 0 ? nothing() : out.join("\n");
  }
  let out = "";
  let phrase: { start: number; speaker: string | null; words: string; end: number } | null = null;
  const flush = () => {
    if (phrase !== null) {
      const who = phrase.speaker === null ? "" : ` (${phrase.speaker})`;
      out += `[${fixed(phrase.start, 2)}–${fixed(phrase.end, 2)}s]${who} ${phrase.words}\n`;
      phrase = null;
    }
  };
  for (const word of inSpan) {
    const voice = word.speaker ?? null;
    const speaker = voice === null ? null : (said.speakers !== undefined && Object.hasOwn(said.speakers, voice) ? said.speakers[voice]! : voice);
    const current = phrase as { start: number; speaker: string | null; words: string; end: number } | null;
    const breaks = current === null || word.start - current.end > 0.8 || current.speaker !== speaker;
    if (breaks) {
      flush();
      phrase = { start: word.start, speaker, words: word.text, end: word.end };
    } else if (current !== null) {
      current.words += ` ${word.text}`;
      current.end = word.end;
    }
  }
  flush();
  return out === "" ? nothing() : out;
}

// ---------------------------------------------------------------------------
// Smooth slow motion

/** What a smoothing render was made from: media, in point and speed (a clip's position, scale or keyframes can change meanwhile). */
function sourceOf(clip: Clip): string | null {
  return clip.type === "video" ? JSON.stringify([clip.media, clip.source_in, clip.speed]) : null;
}

/**
 * One smoothing render at a time, in a lane of its own: it never holds the
 * media processor's slot (`backgroundSlots`), so an import's previews don't
 * wait behind minutes of optical flow. Serializing it also prevents
 * duplicate requests from writing the same cached file.
 */
const smoothingSlots = new Semaphore(1);

/** Clips being smoothed in the background, by project. */
const smoothing = new Map<string, Set<string>>();

/** A cloud project's new media goes up in the background (cloud_media `backfill_soon`, which does nothing for other projects). */
function backfillSoon(app: App, projectId: string): void {
  if (!relay.cloudEnabled()) return;
  try {
    seams.cloudMedia.backfillSoon(app, projectId);
  } catch (error) {
    diag.warn("cloud", `backfill ${projectId}: ${diag.messageOf(error)}`);
  }
}

/**
 * Slows a slowed clip smoothly: the stretch of its media it plays is rendered
 * at its speed with new frames made between the real ones (motion
 * interpolation, like After Effects' pixel-motion frame blending), and the
 * clip plays that at normal speed. Same timing, no stutter.
 */
/**
 * A cut found at two frames a second (`seats.cutsOf`), to the frame: the
 * biggest scene change FFmpeg sees within half a second of it. None there
 * means no cut (a bodycam turning changes as much between two samples half a
 * second apart, and no frame of it is a new scene); the rough time stands
 * only when FFmpeg couldn't look.
 */
export async function exactCut(source: string, rough: number): Promise<number | null> {
  const from = Math.max(rough - 0.6, 0);
  const remote = tools.isUrl(source) ? ["-protocol_whitelist", tools.protocols(source), ...tools.urlArgs(source)] : [];
  const found = await ffmpeg(["-hide_banner", "-loglevel", "info", ...remote, "-ss", fixed(from, 3), "-t", "1.2", "-i", source, "-an",
    "-vf", "scale=160:-2,select='gte(scene,0.25)',metadata=print", "-f", "null", "-"], 30_000, true);
  let best: [number, number] | null = null;
  let at: number | null = null;
  for (const line of found.stderr.split("\n")) {
    const time = /pts_time:([\d.]+)/u.exec(line); if (time) at = Number(time[1]);
    const score = /lavfi\.scene_score=([\d.]+)/u.exec(line);
    if (score && at !== null && (best === null || Number(score[1]) > best[1])) best = [from + at, Number(score[1])];
  }
  if (best !== null) return best[0];
  return found.ok && !found.timedOut ? null : rough;
}

export async function smoothSlowMotion(app: App, projectId: string, clipId: string): Promise<Json> {
  const live = app.store.get(projectId);
  if (live === null) throw new Error("no such project");
  const project = live.project;
  const found = clipOf(project, clipId);
  if (found === undefined) throw new Error(`no clip ${clipId}`);
  const clip = structuredClone(found) as Clip;
  if (clip.type !== "video") throw new Error("only video clips can be slowed smoothly");
  const speed = clip.speed;
  if (speed >= 0.999) throw new Error(`${clipId} plays at ${display(speed)}×; slow it first (speed below 1, e.g. 0.5)`);
  const source = mediaOf(project, clip.media);
  if (source === undefined) throw new Error("the clip's media is missing");
  const fps = fpsOf(project);
  // Interpolation loses a few frames at the ends: render a little more than
  // the clip plays, so the result always covers it at 1×.
  const length = (clip.duration / fps + 0.25) * speed;
  // A cut in the footage inside that stretch: interpolating across it morphs
  // one scene into the next (the team, N3on v1: "with how we're slowing
  // footage down, it kind of causes this weird morph between clips"). A clip
  // played across one is refused; one ending at a cut renders up to it and
  // holds its last frame for the extra.
  let cuts = seats.cachedCuts(source.path);
  if (cuts === null) {
    try { cuts = await seats.cutsOf(source.path); } catch { cuts = []; }
  }
  // Those are found at two frames a second: the ones that stand alone (not a
  // camera moving) near this stretch, to the frame.
  const near = seats.lone(cuts).filter((cut) => cut > clip.source_in - 0.6 && cut < clip.source_in + length + 0.6);
  cuts = (await Promise.all(near.map((cut) => exactCut(source.path, cut)))).filter((cut) => cut !== null);
  const played = clip.source_in + (clip.duration / fps) * speed;
  const crossed = cuts.find((cut) => cut > clip.source_in + 0.02 && cut < played - 0.02);
  if (crossed !== undefined) throw new CrossesCut(`${clipId} plays across a cut in its footage ${fixed(crossed - clip.source_in, 2)} s in: split it at the cut (or trim it to one side) before smoothing; smoothing across a cut morphs one scene into the next`);
  const tail = cuts.find((cut) => cut >= played - 0.02 && cut < clip.source_in + length);
  const stop = tail === undefined ? length : Math.max(tail - clip.source_in - 0.04, 0.1);
  const dir = join(app.store.uploadsDir(projectId), "smooth");
  try {
    fs.mkdirSync(dir, { recursive: true });
  } catch (error) {
    throw new Error(ioMessage(error));
  }
  const stem = fileStem(source.name) ?? "clip";
  // Read once for the whole job, so its key, its note and what makes it agree.
  const gpu = app.native.smoothSupported() ? null : rife(app.store.home);
  const smoother = currentSmoother(app, gpu);
  const key = fingerprint([
    // VideoToolbox's frame rate conversion where the Mac has it: another render than FFmpeg's.
    smoother,
    app.native.mediaKey(source.path),
    `${project.settings.width}x${project.settings.height}`,
    source.path,
    fixed(clip.source_in, 4),
    fixed(length, 4),
    fixed(speed, 4),
    display(fps),
    // Held at a cut: another render than one interpolated into the next scene.
    ...(tail === undefined ? [] : [`held-at-${fixed(stop, 4)}`]),
  ]);
  const out = join(dir, `${stem}-${fixed(speed, 2)}x-${key}.mp4`);
  noteRender(app.store.home, fileName(out) ?? out, { smoother, source: source.id, source_in: clip.source_in, speed });
  if (!isFile(out)) {
    // A few renders at a time (see `smoothingSlots`); the rest wait their turn.
    const slot = await smoothingSlots.acquire();
    // Its turn came, and each stage below (each up to `smoothLimitMs`) notes the row as moving (Nov 21).
    const moving = () => jobs.beat(app.store.home, jobs.keyOf("smooth", projectId, clipId));
    moving();
    let local: string | null = null;
    try {
      {
        const partial = join(dir, `${stem}-${key}.partial.mp4`);
        // Never two renders into one file: a second ask waits for the first.
        if (isFile(out)) return await swapInSmooth(app, projectId, clip, out, fps);
        // A queued request may already be obsolete. Do not spend minutes on it.
        const now = app.store.get(projectId);
        if (now === null) throw new Error("project vanished");
        const current = clipOf(now.project, clipId);
        if (current === undefined) throw new Superseded("clip was removed before smoothing");
        if (sourceOf(current) !== sourceOf(clip) || current.duration > clip.duration) {
          throw new Superseded(`${clipId} changed before smoothing started; skipped`);
        }
        const { width, height } = project.settings;
        // A cloud media's path is the loopback stream: VideoToolbox opens only
        // files ("No video track") and optical flow over HTTP ran out its time
        // on every shot of the N3on commentary, hogging the CPU for 87 minutes.
        // So the stretch is cut to a local file first, and removed after.
        let input = source.path;
        let inputIn = clip.source_in;
        if (tools.isUrl(source.path) || tail !== undefined) {
          const cutTo = join(dir, `${stem}-${key}.source.mp4`);
          local = cutTo;
          const remote = tools.isUrl(source.path) ? ["-protocol_whitelist", tools.protocols(source.path), ...tools.urlArgs(source.path)] : [];
          const hold = tail === undefined ? [] : ["-vf", `tpad=stop_mode=clone:stop_duration=${fixed(length - stop + 0.1, 3)}`];
          const cut = await diag.timeOnAsync("broll", "smooth: fetch stretch", source.name, () =>
            ffmpeg(
              ["-hide_banner", "-loglevel", "error", "-y", ...remote,
                "-ss", fixed(clip.source_in, 4), "-t", fixed(stop, 4), "-i", source.path, ...hold,
                "-an", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "12", "-threads", "2", cutTo],
              timing.smoothLimitMs,
              true,
            ),
          );
          if (cut.timedOut || !cut.ok) throw new Error(`couldn't read the stretch to smooth: ${cut.timedOut ? "timed out" : tools.lastLine(cut.stderr)}; kept the original slowed clip`);
          input = cutTo;
          inputIn = 0;
        }
        // VideoToolbox's frame rate conversion first (the GPU and Neural
        // Engine: 6 s of slowed bodycam in 8 s, FFmpeg's minterpolate 54 s),
        // FFmpeg's when it can't (an older macOS, a rotated phone video).
        moving();
        if (app.native.smoothSupported()) {
          try {
            const bitrate = Math.max(4_000_000, Math.round((20_000_000 * width * height) / (1920 * 1080) * (fps / 30)));
            await diag.timeOnAsync("broll", "smooth: VideoToolbox", source.name, () =>
              app.native.smoothSlowMotion(input, inputIn, length, speed, fps, width, height, bitrate, partial),
            );
            fs.renameSync(partial, out);
            return await swapInSmooth(app, projectId, clip, out, fps);
          } catch (error) {
            if (isBug(error)) throw error;
            fs.rmSync(partial, { force: true });
            diag.warn("broll", `smoothing ${source.name} on VideoToolbox: ${diag.messageOf(error)}; FFmpeg's optical flow instead`);
          }
        }
        // RIFE on Linux's GPU where there's one (rife.ts), FFmpeg's when it fails: the one its key was made for, never
        // one found since (rife.ts looks for it once, in the first seconds after start: a job begun before that is
        // FFmpeg's from its key to its file).
        moving();
        if (gpu !== null) {
          try {
            await diag.timeOnAsync("broll", "smooth: RIFE", source.name, () =>
              smoothWithRife(gpu, input, inputIn, length, speed, fps, width, height, partial, join(dir, `${stem}-${key}.frames`), timing.smoothLimitMs),
            );
            fs.renameSync(partial, out);
            return await swapInSmooth(app, projectId, clip, out, fps);
          } catch (error) {
            if (isBug(error)) throw error;
            fs.rmSync(partial, { force: true });
            diag.warn("broll", `smoothing ${source.name} with RIFE: ${diag.messageOf(error)}; FFmpeg's optical flow instead`);
          }
        }
        moving();
        const filter = `scale=w='min(${width},iw)':h='min(${height},ih)':force_original_aspect_ratio=decrease:force_divisible_by=2,setpts=PTS/${fixed(speed, 6)},minterpolate=fps=${display(fps)}:mi_mode=mci:mc_mode=aobmc:me_mode=bidir:vsbmc=1,format=yuv420p`;
        const made = await ffmpeg(
          [
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-threads",
            "2",
            "-filter_threads",
            "1",
            "-ss",
            fixed(inputIn, 4),
            "-t",
            fixed(length, 4),
            "-i",
            input,
            "-an",
            "-vf",
            filter,
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "15",
            ...tools.seekable(fps),
            "-threads",
            "2",
            "-movflags",
            "+faststart",
            partial,
          ],
          timing.smoothLimitMs,
          true,
        );
        if (made.timedOut) {
          fs.rmSync(partial, { force: true });
          throw new Error("optical flow exceeded 120 seconds; kept the original slowed clip");
        }
        if (!made.ok) {
          fs.rmSync(partial, { force: true });
          throw new Error(`couldn't slow it smoothly: ${trim(made.stderr)}`);
        }
        try {
          fs.renameSync(partial, out);
        } catch (error) {
          throw new Error(ioMessage(error));
        }
      }
    } finally {
      if (local !== null) fs.rmSync(local, { force: true });
      slot();
    }
  }
  return swapInSmooth(app, projectId, clip, out, fps);
}

/** The smoother renders are made with now: a new one makes every older render stale. */
function currentSmoother(app: App, gpu: Rife | null = app.native.smoothSupported() ? null : rife(app.store.home)): string {
  if (app.native.smoothSupported()) return "vt-frame-rate-conversion-v2";
  return gpu !== null ? "rife-v4.6-v1" : "bounded-optical-flow-v2";
}

/** Whether slowed shots smooth in seconds here (VideoToolbox on a Mac, RIFE on Linux's GPU), so they're smoothed unless asked not to. */
export function smoothsFast(app: App): boolean {
  return app.native.smoothSupported() || rife(app.store.home) !== null;
}

/** Where a smoothed render came from and what made it, by its file name. */
interface Render { smoother: string; source: string; source_in: number; speed: number }

function rendersFile(home: string): string {
  return join(home, "smooth-renders.json");
}

function renders(home: string): Record<string, Render> {
  try {
    return JSON.parse(fs.readFileSync(rendersFile(home), "utf8")) as Record<string, Render>;
  } catch {
    return {};
  }
}

function noteRender(home: string, name: string, render: Render): void {
  const all = renders(home);
  all[name] = render;
  try {
    fs.writeFileSync(rendersFile(home), JSON.stringify(all));
  } catch (error) {
    diag.warn("broll", `noting smoothed render ${name}: ${ioMessage(error)}`);
  }
}

/**
 * Clips showing a render an older smoother made on this machine, put back to
 * the slowed footage it came from and smoothed again: VideoToolbox's renders
 * before Nov 5 had every made frame far darker than the real ones, a flicker
 * four frames in five. Where a render came from, and what made it, is in this
 * machine's `smooth-renders.json`, so only renders made here are touched. A
 * render with no note here was made on another Mac (or before an install):
 * until Nov 15 it was traced by its name and first frame and smoothed again on
 * every Mac that opened the project, each rewriting the edit and saving it to
 * the cloud with no one editing (a cold Cops Realize on dev: ~20 revisions and
 * a conflicted copy). Returns the clips smoothed again.
 */
export async function smoothStaleAgain(app: App, projectId: string): Promise<string[]> {
  const live = app.store.get(projectId);
  if (live === null || !app.native.smoothSupported()) return [];
  const smoother = currentSmoother(app);
  const notes = renders(app.store.home);
  const project = live.project;
  const back: { clip: string; media: string; source_in: number; speed: number }[] = [];
  for (const clip of project.clips) {
    if (clip.type !== "video" || Math.abs(clip.speed - 1) > 1e-6) continue;
    const note = notes[mediaOf(project, clip.media)?.name ?? ""];
    if (note === undefined || note.smoother === smoother || mediaOf(project, note.source) === undefined) continue;
    // Its stretch: the render's own offset into it, at the speed it was made.
    back.push({ clip: clip.id, media: note.source, source_in: note.source_in + clip.source_in * note.speed, speed: note.speed });
  }
  if (back.length === 0) return [];
  await app.store.update(projectId, "agent", (draft) => {
    for (const one of back) {
      const clip = clipOf(draft, one.clip) as VideoClip | undefined;
      if (clip === undefined) continue;
      clip.media = one.media;
      clip.source_in = one.source_in;
      clip.speed = one.speed;
    }
  });
  diag.info("broll", `${projectId}: smoothing ${back.length} clip(s) again, made by an older smoother`);
  return smoothInBackground(app, projectId, back.map((one) => one.clip));
}

/** A clip that changed or went away before its smoothing landed: skipped, never a failure (it filled the log, Oct 28). */
class Superseded extends Error {}

/** A slowed clip played across a cut in its footage: refused until it's split or trimmed. */
class CrossesCut extends Error {}

/**
 * Clips refused for playing across a cut, by project: the clip as it was
 * then and why. Each plan that keeps the clip asks for it again, and it was
 * looked at and refused again each time, 16 s of work for the same answer,
 * and never told to the agent (JJ's Mac, Nov 5: c3939, 17 times). Now it's
 * asked again only once the clip has changed, and the agent's reports say
 * why it isn't smooth (smoothingPending).
 */
const refusedSmoothing = new Map<string, Map<string, { shape: string; why: string }>>();

const shapeOf = (clip: Clip): string => (clip.type === "video" ? `${clip.media}|${clip.source_in}|${clip.duration}|${clip.speed}` : "");

/**
 * Puts a smoothed render in place of the slowed stretch it was made from,
 * unless the clip has changed since (re-trimmed, re-timed, other media): the
 * render no longer matches it then, and it must be smoothed again.
 */
async function swapInSmooth(app: App, projectId: string, rendered: Clip, out: string, fps: number): Promise<Json> {
  const changed = () => new Superseded(`${rendered.id} changed while smoothing; kept the current clip`);
  const before = app.store.get(projectId);
  if (before === null) throw new Error("project vanished");
  const now = clipOf(before.project, rendered.id);
  if (now === undefined) throw new Superseded("the clip went away");
  if (sourceOf(now) !== sourceOf(rendered) || now.duration > rendered.duration) throw changed();
  const probe = await probeFile(out);
  const [, done] = await app.store.update(projectId, "agent", (project) => {
    const clip = clipOf(project, rendered.id);
    if (clip === undefined) throw new Superseded("the clip went away");
    if (sourceOf(clip) !== sourceOf(rendered) || clip.duration > rendered.duration) throw changed();
    let smooth = project.media.find((media) => media.path === out)?.id;
    if (smooth === undefined) {
      smooth = freshId(project, "m");
      project.media.push({
        id: smooth,
        name: fileName(out) ?? "",
        path: out,
        kind: probe.kind,
        duration: probe.duration,
        width: probe.width,
        height: probe.height,
        fps: probe.fps,
        has_audio: probe.has_audio,
      });
    }
    const video = clip as VideoClip;
    video.media = smooth;
    video.source_in = 0.0;
    video.speed = 1.0;
    return { clip: rendered.id, media: smooth, seconds: clip.duration / fps };
  });
  app.media.ensure(out, probe);
  // A cloud project's copy of it goes up in the background.
  backfillSoon(app, projectId);
  return done;
}

/**
 * The clips of a project still being smoothed in the background (and, given
 * the project, those refused for crossing a cut, with why). Map shots
 * still rendering (and any whose render failed) come after them, by media:
 * "m7 (map view rendering)".
 */
export function smoothingPending(projectId: string, project?: Project): string[] {
  // Given the project, the clips refused for crossing a cut that are still as they were, and why.
  const refused =
    project === undefined
      ? []
      : [...(refusedSmoothing.get(projectId)?.entries() ?? [])].flatMap(([clip, { shape, why }]) => {
          const now = clipOf(project, clip);
          return now !== undefined && shapeOf(now) === shape ? [`${clip} (not smoothed: ${why})`] : [];
        });
  const pending = [...(smoothing.get(projectId) ?? []), ...refused].sort(compareStrings);
  const maps = [...(mapsPending.get(projectId)?.values() ?? [])]
    .map((map) =>
      map.error === null
        ? `${map.media} (map view rendering)`
        : `${map.media} (map view failed: ${map.error}; map_view again with the same arguments carries on from its frames)`,
    )
    .sort(compareStrings);
  return [...pending, ...maps];
}

/**
 * Smooths slowed clips without waiting: each swaps in when its render is
 * done (a few render at once). A clip already being smoothed is left to it.
 * Returns the clips started.
 */
export function smoothInBackground(app: App, projectId: string, clipIds: string[]): string[] {
  const started: string[] = [];
  const project = app.store.get(projectId)?.project ?? null;
  const refused = refusedSmoothing.get(projectId);
  for (const clipId of clipIds) {
    const now = project === null ? undefined : clipOf(project, clipId);
    const before = refused?.get(clipId);
    if (before !== undefined) {
      if (now !== undefined && shapeOf(now) === before.shape) continue;
      refused!.delete(clipId);
    }
    let clips = smoothing.get(projectId);
    if (clips === undefined) {
      clips = new Set();
      smoothing.set(projectId, clips);
    }
    if (clips.has(clipId)) continue;
    clips.add(clipId);
    started.push(clipId);
    const shape = now === undefined ? "" : shapeOf(now);
    const job = jobs.begin(app.store.home, "smooth", projectId, { clip: clipId }, clipId);
    progress.begin("smooth", projectId, clipId);
    void (async () => {
      let ok = false;
      try {
        await diag.timeAsync("agent", "smooth slow motion (background)", async () => {
          try {
            await smoothSlowMotion(app, projectId, clipId);
            ok = true;
          } catch (error) {
            if (error instanceof CrossesCut && shape !== "") {
              const kept = refusedSmoothing.get(projectId) ?? new Map<string, { shape: string; why: string }>();
              kept.set(clipId, { shape, why: error.message.replace(`${clipId} `, "") });
              refusedSmoothing.set(projectId, kept);
            }
            // The edit moved on (the clip cut or changed), or it plays across a
            // cut and the agent's reports say so: nothing to smooth, not a failure.
            if (!(error instanceof Superseded) && !(error instanceof CrossesCut)) throw error;
            diag.info("agent", `not smoothing ${clipId} in ${projectId}: ${error.message}`);
          }
        });
      } catch (error) {
        diag.warn("agent", `smoothing ${clipId} in ${projectId}: ${diag.messageOf(error)}`);
      }
      jobs.end(app.store.home, job);
      progress.end("smooth", projectId, clipId, ok);
      const pending = smoothing.get(projectId);
      if (pending !== undefined) {
        pending.delete(clipId);
        if (pending.size === 0) smoothing.delete(projectId);
      }
      // One clip smooths at a time (`smoothingSlots`), each up to a few minutes: the ones still waiting their turn
      // moved up the queue, and say so (Nov 21: a dozen clips queued were reported still after 15 minutes).
      for (const [project, clips] of smoothing) for (const clip of clips) jobs.beat(app.store.home, jobs.keyOf("smooth", project, clip));
    })();
  }
  return started;
}

/**
 * Waits (up to `limit`) until a project's background smoothing is done, so
 * an export renders the smooth shots. Returns false if it timed out.
 */
export async function waitForSmoothing(projectId: string, limitMs: number, signal?: AbortSignal): Promise<boolean> {
  const started = timing.now();
  const busy = () => (smoothing.get(projectId)?.size ?? 0) > 0 || mapsRendering(projectId);
  while (busy()) {
    if (signal?.aborted === true) throw new Error("cancelled while waiting for the slowed shots");
    if (timing.now() - started > limitMs) return false;
    await timing.sleep(500);
  }
  return true;
}

// ---------------------------------------------------------------------------
// Map views

/** A URL's answer as text (curl -sS --max-time 30, so any status's body). */
async function fetchText(url: string): Promise<string> {
  try {
    // The relay's geocoding asks for this Edit's sign-in; other pages get none.
    const signed = url.startsWith(`${relay.url()}/`) ? (await relay.signedHeaders()) : {};
    const response = await fetch(url, {
      headers: { "user-agent": USER_AGENT, ...signed },
      signal: AbortSignal.timeout(30_000),
    });
    return await response.text();
  } catch (error) {
    throw new Error(`couldn't reach ${url.split("?")[0] ?? url}: ${diag.messageOf(error)}`);
  }
}

/**
 * Where a place is, from Google's geocoding through the relay (only Google's
 * may be shown with its tiles): lat, lon and its full address.
 */
/**
 * A map lookup asked before (each one a billed Google call), else asked now:
 * kept by what was asked in `<cache>/map-lookups-v1.json`, so the same
 * map_view again finds its render without asking Google first (the audit,
 * Oct 23). Only answers are kept: a failure or no building is asked again.
 */
export async function lookedUp<T>(app: App, key: string, ask: () => Promise<T | null>): Promise<T | null> {
  const path = join(app.store.cacheDir(), "map-lookups-v1.json");
  let kept: Record<string, unknown> = {};
  try {
    kept = JSON.parse(fs.readFileSync(path, "utf8")) as Record<string, unknown>;
  } catch {
    kept = {};
  }
  if (Object.hasOwn(kept, key)) return kept[key] as T;
  const answer = await ask();
  if (answer === null) return null;
  try {
    const now = (() => {
      try {
        return JSON.parse(fs.readFileSync(path, "utf8")) as Record<string, unknown>;
      } catch {
        return {};
      }
    })();
    now[key] = answer;
    const temp = `${path}.${process.pid}.tmp`;
    fs.writeFileSync(temp, JSON.stringify(now));
    fs.renameSync(temp, path);
  } catch {
    // Asked again next time.
  }
  return answer;
}

async function geocode(place: string): Promise<[number, number, string]> {
  const url = `${relay.url()}/v1/geocode?address=${urlencode(place)}`;
  let found: Record<string, unknown>;
  try {
    found = serdeParse(await fetchText(url)) as Record<string, unknown>;
  } catch (error) {
    if (error instanceof SyntaxError) throw new Error(`unexpected answer from the map search: ${error.message}`);
    throw error;
  }
  const status = typeof found?.status === "string" ? found.status : null;
  if (status === "ZERO_RESULTS") throw new Error(`couldn't find "${place}" on the map; try a fuller address`);
  if (status !== "OK") {
    const said = [found?.error_message, found?.error, status].find((value) => typeof value === "string") as string | undefined;
    throw new Error(`the map search failed: ${said ?? "no answer"}`);
  }
  const first = (Array.isArray(found.results) ? found.results[0] : null) as Record<string, unknown> | null | undefined;
  const location = ((first?.geometry as Record<string, unknown> | undefined)?.location ?? null) as Record<string, unknown> | null;
  const lat = location?.lat;
  const lng = location?.lng;
  if (typeof lat !== "number") throw new Error("no latitude");
  if (typeof lng !== "number") throw new Error("no longitude");
  return [lat, lng, typeof first?.formatted_address === "string" ? first.formatted_address : place];
}

/**
 * The outline (lon, lat ring) of the building at a point, from Google, asked
 * once and kept: "no building here" kept too (a street, a field: a coded
 * effect's map asked again on every page and paid each time, Nov 13 audit);
 * a failure to ask isn't, so it's asked again next time.
 */
async function buildingOutline(app: App, lat: number, lon: number): Promise<[number, number][] | null> {
  try {
    const found = await lookedUp(app, `outline-v2 ${display(lat)},${display(lon)}`, async () => ({
      ring: outlineIn(serdeParse(await fetchText(`${relay.url()}/v1/outline?lat=${display(lat)}&lon=${display(lon)}`))),
    }));
    return found?.ring ?? null;
  } catch {
    return null;
  }
}

/**
 * A place for a coded effect's map (effect_map.ts): where it is, its address
 * and its building's outline (null when Google has none), each asked of Google
 * once and kept (`lookedUp`). "lat, lon" is taken as it is.
 */
export async function findPlace(app: App, place: string): Promise<{ lat: number; lon: number; address: string; outline: [number, number][] | null }> {
  const given = /^\s*(-?\d+(?:\.\d+)?)\s*,\s*(-?\d+(?:\.\d+)?)\s*$/.exec(place);
  const [lat, lon, address] = given !== null ? [Number(given[1]), Number(given[2]), place.trim()] : (await lookedUp(app, `geocode ${place}`, () => geocode(place)))!;
  const outline = await buildingOutline(app, lat, lon);
  return { lat, lon, address, outline };
}

/**
 * The first building's outer ring in a destinations answer: the place
 * itself if it is a building, else the building that holds it.
 */
export function outlineIn(found: unknown): [number, number][] | null {
  const destinations = (found as { destinations?: unknown } | null)?.destinations;
  if (!Array.isArray(destinations) || destinations.length === 0) return null;
  const destination = destinations[0] as Record<string, unknown> | null;
  const containing = destination?.containingPlaces;
  const places = [destination?.primary, ...(Array.isArray(containing) ? containing : [])];
  for (const place of places as (Record<string, unknown> | null | undefined)[]) {
    if (place?.structureType !== "BUILDING") continue;
    const polygon = place.displayPolygon as Record<string, unknown> | undefined;
    const coordinates = polygon?.coordinates as unknown[] | undefined;
    let ring: unknown;
    if (polygon?.type === "Polygon") ring = Array.isArray(coordinates) ? coordinates[0] : undefined;
    else if (polygon?.type === "MultiPolygon") {
      const first = Array.isArray(coordinates) ? coordinates[0] : undefined;
      ring = Array.isArray(first) ? first[0] : undefined;
    } else continue;
    if (!Array.isArray(ring)) continue;
    const points: [number, number][] = [];
    for (const point of ring as unknown[]) {
      if (Array.isArray(point) && typeof point[0] === "number" && typeof point[1] === "number") points.push([point[0], point[1]]);
    }
    if (points.length >= 4) return points;
  }
  return null;
}

/** A place for the map search's query: unreserved bytes as they are, spaces as +, the rest %XX. */
export function urlencode(text: string): string {
  let out = "";
  for (const byte of new TextEncoder().encode(text)) {
    const char = String.fromCharCode(byte);
    if (/[A-Za-z0-9\-_.~]/.test(char)) out += char;
    else if (byte === 0x20) out += "+";
    else out += `%${byte.toString(16).toUpperCase().padStart(2, "0")}`;
  }
  return out;
}

const CHROMES = [
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  "/Applications/Chromium.app/Contents/MacOS/Chromium",
  "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
  // Google's .deb, then Debian's Chromium and Edge. Never Ubuntu's chromium-browser: a
  // snap, with its own /tmp, so the DevToolsActivePort a thumbnail render or an
  // evidence capture waits for in the profile Edit made is never seen.
  "/opt/google/chrome/chrome",
  "/usr/bin/google-chrome-stable",
  "/usr/bin/google-chrome",
  "/usr/bin/chromium",
  "/usr/bin/microsoft-edge",
];

/** Chrome on this machine, if any. */
export function chrome(): string | null {
  return CHROMES.find((path) => isFile(path)) ?? null;
}

/** Where this server answers (main sets it once it's listening); map pages open in Chrome against it. */
let listening: { host: string; port: number } | null = null;

/** Tells map renders where the server listens (`0.0.0.0` / `::` are reached as 127.0.0.1). */
export function setListening(host: string, port: number): void {
  listening = { host, port };
}

export function pageHost(app: App): string {
  const address = listening ?? { host: "127.0.0.1", port: app.port };
  const host =
    address.host === "0.0.0.0" || address.host === "::" || address.host === ""
      ? "127.0.0.1"
      : address.host.includes(":")
        ? `[${address.host}]`
        : address.host;
  return `${host}:${address.port}`;
}

/** A number serde_json writes as an f64 ("170.0"), as `config.to_string()` named the map's files by it. */
class F64 {
  constructor(readonly value: number) {}
}

/** ryu's shortest form, as serde_json writes an f64. */
export function ryu(x: number): string {
  if (!Number.isFinite(x)) return "null";
  if (x === 0) return Object.is(x, -0) ? "-0.0" : "0.0";
  const [mantissa, power] = x.toExponential().split("e") as [string, string];
  const negative = mantissa.startsWith("-");
  const digits = mantissa.replace("-", "").replace(".", "");
  const kk = Number(power) + 1;
  const length = digits.length;
  const k = kk - length;
  let out: string;
  if (k >= 0 && kk <= 16) out = `${digits}${"0".repeat(k)}.0`;
  else if (kk > 0 && kk <= 16) out = `${digits.slice(0, kk)}.${digits.slice(kk)}`;
  else if (kk > -5 && kk <= 0) out = `0.${"0".repeat(-kk)}${digits}`;
  else if (length === 1) out = `${digits}e${kk - 1}`;
  else out = `${digits[0]}.${digits.slice(1)}e${kk - 1}`;
  return negative ? `-${out}` : out;
}

/** `serde_json::Value::to_string` of a `json!` value: keys sorted, F64s as f64s. */
export function rustJson(value: unknown): string {
  if (value instanceof F64) return ryu(value.value);
  if (value === null || value === undefined) return "null";
  if (Array.isArray(value)) return `[${value.map(rustJson).join(",")}]`;
  if (typeof value === "object") {
    const keys = Object.keys(value as object).sort(compareStrings);
    return `{${keys.map((key) => `${JSON.stringify(key)}:${rustJson((value as Record<string, unknown>)[key])}`).join(",")}}`;
  }
  return JSON.stringify(value);
}

/** A map picture and what the page measured, or what went wrong. */
type MapShot = { ok: [Uint8Array, Json] } | { error: string };

/** A one-shot answer (tokio's oneshot): set once, waited on once. */
class Once<T> {
  private value: { set: true; value: T } | { set: false } = { set: false };
  private waiters: ((value: T) => void)[] = [];

  send(value: T): void {
    if (this.value.set) return;
    this.value = { set: true, value };
    for (const waiter of this.waiters.splice(0)) waiter(value);
  }

  get done(): boolean {
    return this.value.set;
  }

  wait(): Promise<T> {
    if (this.value.set) return Promise.resolve(this.value.value);
    return new Promise((resolve) => this.waiters.push(resolve));
  }
}

/** Map pages waiting to be opened, who is waiting for their picture, and where a moving shot's frames go. */
interface MapJob {
  page: string;
  done: Once<MapShot> | null;
  /** A moving shot's first frame is in and where the building is in every frame is known: what the page measured so far. */
  ready: Once<Json> | null;
  frames: string;
  /** When the page last sent something (a frame, the track): a page that stops sending has stalled. */
  progress?: number;
}

const mapJobs = new Map<string, MapJob>();

/** Who hears of each frame a moving shot's page sends, by its frames folder (its progress). */
const frameListeners = new Map<string, () => void>();

/** `GET /api/maps/{token}` */
export function mapPage(token: string): Response {
  const job = mapJobs.get(token);
  if (job === undefined) return new Response(null, { status: 404 });
  return new Response(job.page, { headers: { "content-type": "text/html; charset=utf-8" } });
}

/** `POST /api/maps/{token}/frame/{index}`: one frame of a moving shot (image/jpeg). */
export function mapFrame(token: string, index: number, body: Uint8Array): number {
  const job = mapJobs.get(token);
  const dir = job?.frames;
  if (job === undefined || dir === undefined) return 404;
  job.progress = timing.now();
  frameListeners.get(dir)?.();
  // Whole frames only: an attempt cut short is resumed from what's there.
  const partial = join(dir, `frame-${String(index).padStart(5, "0")}.partial`);
  const frame = join(dir, frameName(index));
  try {
    fs.writeFileSync(partial, body);
    fs.renameSync(partial, frame);
    return 204;
  } catch {
    return 500;
  }
}

export function frameName(index: number): string {
  return `frame-${String(index).padStart(5, "0")}.jpg`;
}

/** The frames of a moving shot already in `dir` (whole JPEGs), from an attempt that was cut short. */
export function framesHad(dir: string, count: number): number[] {
  const out: number[] = [];
  for (let index = 0; index < count; index++) {
    let bytes: Buffer;
    try {
      bytes = fs.readFileSync(join(dir, frameName(index)));
    } catch {
      continue;
    }
    const n = bytes.length;
    if (n >= 2 && bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[n - 2] === 0xff && bytes[n - 1] === 0xd9) out.push(index);
  }
  return out;
}

function parseOr(text: string | Uint8Array): Json {
  try {
    return serdeParse(typeof text === "string" ? text : new TextDecoder().decode(text));
  } catch {
    return null;
  }
}

/**
 * `POST /api/maps/{token}`: the picture (image/png) with what the page measured
 * (`x-map-info`, JSON); for a moving shot, once its frames are in, just what it
 * measured (application/json); or what went wrong (text).
 */
export function mapShot(token: string, headers: Headers, body: Uint8Array): number {
  // Tiles still coming in before the first frame: progress, so a slow first view isn't taken for a stalled render
  // (Nov 7, Sphe's Mac: Female Police Captain's map, every try killed at 150 s while its tiles came 2–4 s each).
  if (headers.get("x-map-phase") === "loading") {
    const job = mapJobs.get(token);
    if (job === undefined) return 404;
    job.progress = timing.now();
    return 204;
  }
  if (headers.get("x-map-phase") === "ready") {
    const job = mapJobs.get(token);
    const ready = job?.ready ?? null;
    if (job === undefined || ready === null) return 404;
    job.ready = null;
    job.progress = timing.now();
    ready.send(parseOr(body));
    return 204;
  }
  const job = mapJobs.get(token);
  const waiting = job?.done ?? null;
  if (job === undefined || waiting === null) return 404;
  job.done = null;
  const kind = headers.get("content-type") ?? "";
  const infoHeader = headers.get("x-map-info");
  const info = infoHeader === null ? null : parseOr(infoHeader);
  if (kind.startsWith("image/png")) waiting.send({ ok: [body, info] });
  else if (kind.startsWith("application/json")) waiting.send({ ok: [new Uint8Array(), parseOr(body)] });
  else waiting.send({ error: new TextDecoder().decode(body) });
  return 204;
}

let tokens = 0;

/**
 * Opens the map page in headless Chrome and waits for its picture (or, for a
 * moving shot, its frames in `frames`).
 */
async function renderMap(
  app: App,
  config: Record<string, unknown>,
  width: number,
  height: number,
  frames: string,
  ready: Once<Json> | null,
): Promise<[Uint8Array, Json]> {
  if (headlessBinary() === null) throw new Error("map views need Google Chrome (or Chromium) installed");
  // The page fetches its tiles from Edit's own server, which passes them on
  // with this Edit's sign-in; the config the map's key is made of keeps the
  // relay's own address, so maps rendered before stay cached.
  const text = rustJson({ ...config, relay: `http://${pageHost(app)}` });
  const token = fingerprint([text, `${performance.now()}-${tokens++}`, String(process.pid)]);
  const done = new Once<MapShot>();
  const page = MAP_PAGE.replaceAll("__CONFIG__", () => text.replaceAll("</", "<\\/"));
  const job: MapJob = { page, done, ready, frames, progress: timing.now() };
  mapJobs.set(token, job);
  const profile = join(os.tmpdir(), `edit-map-${token}`);
  let answer: MapShot;
  let child: Bun.Subprocess | null = null;
  try {
    // Headless, on the graphics card for the map's WebGL (`headlessCommand`).
    await gpuChecked();
    const command = headlessCommand(
      [
        "--hide-scrollbars",
        "--no-first-run",
        "--no-default-browser-check",
        "--mute-audio",
        // Room for the page at full size: headless windows lose some height
        // to the browser's own frame.
        `--window-size=${width + 64},${height + 200}`,
        `--user-data-dir=${profile}`,
        `http://${pageHost(app)}/api/maps/${token}`,
      ],
      { gpu: true },
    );
    if (command === null) throw new Error("no Chrome");
    child = Bun.spawn(command, { stdin: "ignore", stdout: "ignore", stderr: "ignore", env: headlessEnv(true) });
  } catch (error) {
    answer = { error: `chrome: ${diag.messageOf(error)}` };
  }
  if (child !== null) {
    // A moving shot waits on tiles for every frame: given up when it stops
    // sending frames, not for being slow.
    const count = typeof config.frames === "number" ? config.frames : 0;
    const limitMs = timing.mapRenderLimitMs(count);
    const started = timing.now();
    const finished = done.wait();
    let got: MapShot | null = null;
    let stalled = false;
    for (;;) {
      const tick = await Promise.race([finished, timing.sleep(timing.mapPollMs).then(() => undefined)]);
      if (tick !== undefined) {
        got = tick;
        break;
      }
      const now = timing.now();
      stalled = now - (job.progress ?? started) > timing.mapStallMs;
      if (stalled || now - started > limitMs) break;
    }
    child.kill();
    if (got === null && stalled && count > 0 && framesHad(frames, count).length > 0) {
      answer = { error: `the map stopped rendering (nothing new for ${Math.round(timing.mapStallMs / 1000)} s); its frames are kept` };
    } else if (got === null) answer = { error: "the map took too long to load" };
    else if ("error" in got) answer = { error: `the map didn't render: ${got.error}` };
    else answer = got;
  }
  mapJobs.delete(token);
  fs.rmSync(profile, { recursive: true, force: true });
  if ("error" in answer!) throw new Error(answer.error);
  return answer!.ok;
}

/** How long an export waits for map shots still rendering. */
export const MAP_EXPORT_WAIT = 600_000;

/** A moving map shot being made in the background, by its key. */
interface MapRender {
  /** What the page measured once the first frame was in (or why it failed first). */
  ready: Once<{ ok: Json } | { error: string }>;
  /** Projects whose stand-in becomes the footage when it's done. */
  projects: Set<string>;
  /** Why it failed, once it has. */
  failed: string | null;
}

const mapRenders = new Map<string, MapRender>();
/** Background renders already given their one retry after running out of time. */
const retriedMaps = new Set<string>();

/** A map shot's stand-in in a project: its media, and why its render failed (null while it's still being made). */
interface MapPending {
  media: string;
  error: string | null;
}

/** Map stand-ins by project, by the stand-in's path. */
const mapsPending = new Map<string, Map<string, MapPending>>();

/** Whether any of a project's map shots is still being made. */
function mapsRendering(projectId: string): boolean {
  return [...(mapsPending.get(projectId)?.values() ?? [])].some((map) => map.error === null);
}

/** Whether a media file is a moving map shot's first frame standing in for it. */
export function isMapStandIn(path: string): boolean {
  const name = fileName(path);
  return name !== null && name.startsWith("map-") && name.endsWith("-first.jpg");
}

/**
 * Why an export of `project` (the edit as it was taken for the export) from
 * frame `start` to `end` can't go out yet, or null: a coded effect with no
 * render of its code (effects.ts `notReady`), or a map shot still its first
 * frame. Asked by exports.start of the edit itself, after whatever waiting
 * the caller did (`waitForMaps`).
 */
export function exportReady(store: Store, project: Project, start: number, end: number): string | null {
  const effect = effectsNotReady(store, project, start, end);
  if (effect !== null) return effect;
  const shown = new Set(project.clips.filter((clip) => clip.start < end && clip.start + clip.duration > start).map(clipMedia).filter((id): id is string => id !== null));
  if (project.media.some((media) => shown.has(media.id) && isMapStandIn(media.path))) return "A map view is still rendering: export again in a minute.";
  return null;
}

/** An effect's render an export found gone or couldn't read, made again or brought back (effects.ts `remake`). */
export function remakeEffect(projectId: string, name: string, key: string, unreadable: boolean): Promise<void> {
  return remakeEffectRender(projectId, name, key, unreadable);
}

/**
 * Waits (up to `limit`) for a project's map shots still being made, so an
 * export has the footage rather than its stand-in. An error says why it
 * can't: one still rendering after `limit`, or a stand-in on the timeline
 * whose render failed or was cut short (Edit closed): never exported as a
 * still by mistake.
 */
/** What else an export waits for before it starts, given the same limit (removal_schedule.ts: pieces of their text still being taken out). */
export const readyWaits: ((app: App, projectId: string, limitMs: number, signal?: AbortSignal) => Promise<void>)[] = [];

/** What an export goes without of what it would have waited for, said beside it (removal_schedule.ts: pieces RunPod won't rent machines for). */
export const readyNotes: ((project: Project) => string | null)[] = [];

/** The first of `readyNotes`' lines for `project` (null: it has everything it waits for). */
export function readyNote(project: Project): string | null {
  for (const note of readyNotes) {
    const said = note(project);
    if (said !== null) return said;
  }
  return null;
}

export async function waitForMaps(app: App, projectId: string, limitMs: number, signal?: AbortSignal, range?: readonly [number, number] | null): Promise<void> {
  // A coded effect (Edit V2) exports as its render, made from its code as it is: waited for here by every
  // export that can wait (the agent's, the button's, a share's, a retry's); exports.start refuses the edit it's
  // handed while one isn't (`exportReady`), so none goes out with a stand-in whichever way it came.
  const started = timing.now();
  // `signal`: a share's Cancel ends each wait (they polled on for their 20 minutes after it, the Nov 21 audit).
  const cancelled = () => {
    if (signal?.aborted === true) throw new Error("cancelled while waiting for its graphics");
  };
  // `range`: an export of those frames waits for the graphics it shows, not the whole video's.
  await waitForEffectRenders(app, projectId, limitMs, signal, range);
  cancelled();
  for (const wait of readyWaits) {
    await wait(app, projectId, limitMs, signal);
    cancelled();
  }
  // Each stand-in left without its footage is started again once, here,
  // rather than refused (Oct 21: three exports waited on agents to call
  // map_view again for maps that had stalled or run out of allowance).
  const restarted = new Set<string>();
  redoOutdatedMaps(app, projectId);
  let standIns: Media[];
  for (;;) {
    while (mapsRendering(projectId)) {
      cancelled();
      if (timing.now() - started > limitMs) {
        throw new Error(
          "a map view is still rendering; export again in a minute (get_project's smoothing lists it until it's done)",
        );
      }
      await timing.sleep(500);
    }
    const live = app.store.get(projectId);
    if (live === null) throw new Error("no such project");
    const project = live.project;
    const used = new Set(project.clips.map(clipMedia).filter((id): id is string => id !== null));
    standIns = project.media.filter((media) => used.has(media.id) && isMapStandIn(media.path));
    const again = standIns.filter((media) => !restarted.has(media.path) && isFile(standInJob(media.path)));
    if (again.length === 0) break;
    for (const media of again) {
      restarted.add(media.path);
      resumeMap(app, projectId, media.path);
    }
  }
  const pending = mapsPending.get(projectId);
  const stuck = standIns
    .map((media) => {
      const error = [...(pending?.values() ?? [])].find((map) => map.media === media.id)?.error ?? null;
      return error !== null ? `${media.id} (its render failed: ${error})` : `${media.id} (its render was cut short)`;
    });
  if (stuck.length > 0) {
    throw new Error(
      `the map view ${stuck.join(", ")} is still only its first frame; call map_view again with the same arguments (it carries on from the frames it has), then export`,
    );
  }
}

/**
 * Map Chromes an Edit that crashed mid-render left running: orphans (their
 * parent gone, so launchd's) with a map profile. One sat for two hours after
 * Bun crashed at 09:38 on Oct 21, a gigabyte the next renders needed on an
 * 8 GB Mac. Also this very process's own: under `bun --watch` (`just dev`) a
 * save reloads the server inside the same process, so a render cut short by
 * the reload keeps its parent and was never stopped (Oct 31: two sat 90 min
 * on the dev server, 700 MB while the Mac swapped 7 GB). Called when the
 * server starts, before it renders any map; another Edit's renders, parented
 * to it, are left alone.
 */
export function leftoverMaps(listing: string, self: number): number[] {
  const found: number[] = [];
  for (const line of listing.split("\n")) {
    const match = /^\s*(\d+)\s+(\d+)\s+(.*)$/.exec(line);
    if (match === null || !match[3]!.includes("--user-data-dir=") || !match[3]!.includes("edit-map-")) continue;
    const parent = Number(match[2]);
    if (parent === 1 || parent === self) found.push(Number(match[1]));
  }
  return found;
}

export function stopLeftoverMaps(): number {
  if (process.platform === "win32") return 0;
  const listed = Bun.spawnSync(["ps", "-Ao", "pid=,ppid=,command="], { stdout: "pipe", stderr: "ignore" });
  const orphans = leftoverMaps(listed.stdout.toString(), process.pid);
  for (const pid of orphans) {
    try {
      process.kill(pid);
    } catch {
      // Gone already.
    }
  }
  if (orphans.length > 0) diag.info("agent", `stopped ${orphans.length} map renders an earlier Edit left running`);
  return orphans.length;
}

/**
 * Map renders at once: each is a headless Chrome with the 3D map, a gigabyte
 * or so. Two on a Mac with 16 GB or more; one on 8 GB, where a second only
 * slows both (Oct 21: ~60 MB free while one rendered beside an agent and an export).
 */
export const MAP_RENDERS_AT_ONCE = os.totalmem() >= 16 * 2 ** 30 ? 2 : 1;
const mapSlot = new Semaphore(MAP_RENDERS_AT_ONCE);

const num = (value: unknown): number | null => (typeof value === "number" ? value : null);

/** The project's media that is the file `out` (by its path, or the name a map's file gives it), if any. */
export function existingMedia(app: App, projectId: string, out: string): string | null {
  const project = app.store.get(projectId)?.project;
  if (project === undefined) return null;
  const [path, name] = [canonical(out), fileName(out)];
  return project.media.find((media) => media.path === path || (name !== null && media.name === name))?.id ?? null;
}

/** A moving map shot to make. */
interface MapShotJob {
  key: string;
  config: Record<string, unknown>;
  width: number;
  height: number;
  fps: number;
  frames: number;
  dir: string;
}

const jobOut = (job: MapShotJob) => join(job.dir, `map-${job.key}.mp4`);
/** What it was asked to make, kept so a render cut short or failed can be started again without the agent. */
const jobFile = (job: MapShotJob) => join(job.dir, `map-${job.key}.job.json`);
/** Keeps what a map was asked for (beside it, for good): to start it again, or draw it again with a newer look. */
function writeJob(job: MapShotJob): void {
  try {
    fs.writeFileSync(jobFile(job), JSON.stringify({ ...job, config: rustJson(job.config) }));
  } catch {
    // Only for starting or drawing it again.
  }
}

/** What the page measured, saying the look it was drawn with. */
function withLook(info: Json): Json {
  return typeof info === "object" && info !== null && !Array.isArray(info) ? { ...(info as object), look: MAP_LOOK } : info;
}

/** The look a map was drawn with, from its measured JSON (its time when it doesn't say); unknown counts as current. */
export function lookOf(measured: string): number {
  try {
    const kept = serdeParse(fs.readFileSync(measured, "utf8")) as Record<string, unknown> | null;
    if (typeof kept?.look === "number") return kept.look;
    return fs.statSync(measured).mtimeMs >= MAP_LOOK_1_MS ? 1 : 0;
  } catch {
    return MAP_LOOK;
  }
}

/** The job file of a moving shot's stand-in (`map-<key>-first.jpg`, or `map-<key>-wait-first.jpg` before its first frame is in). */
export const standInJob = (first: string) => first.replace(/(-wait)?-first\.jpg$/, ".job.json");
/** The dark frame standing in for a moving shot whose first frame isn't in yet. */
const waitOf = (first: string) => first.replace(/-first\.jpg$/, "-wait-first.jpg");
/** Its first frame, which stands in for it until it's done. */
const jobFirst = (job: MapShotJob) => join(job.dir, `map-${job.key}-first.jpg`);
const jobShots = (job: MapShotJob) => join(job.dir, `map-${job.key}.frames`);

/**
 * Starts the moving shot's render in the background (or joins the one under
 * way) for `projectId`, noted in jobs.json so a restart carries on with it.
 */
function startRender(app: App, job: MapShotJob, projectId: string): MapRender {
  let render = mapRenders.get(job.key);
  if (render === undefined) {
    const made: MapRender = { ready: new Once(), projects: new Set(), failed: null };
    render = made;
    mapRenders.set(job.key, made);
    void (async () => {
      try {
        await diag.timeAsync("agent", "map_view render (background)", () => renderMoving(app, job, made));
      } catch {
        // Logged by the timing; the stand-ins hear of it.
      }
      mapRenders.delete(job.key);
      frameListeners.delete(jobShots(job));
      // A render that only ran out of time (tiles slow to come on a busy Mac)
      // goes again once by itself, a minute later, from the frames it has: the
      // agent can't, without map_view's arguments (loop 7 R1: "I don't have them
      // any more, and guessing would start a new paid map session"). Its job
      // stays listed meanwhile (waiting), so a restart in that minute starts it
      // again; one that failed for good is kept as failed, with why; only a
      // finished render is crossed off.
      const again = made.failed !== null && /took too long|stopped rendering/u.test(made.failed) && !retriedMaps.has(job.key);
      for (const project of made.projects) {
        const key = jobs.keyOf("map", project, job.key);
        if (made.failed === null) jobs.end(app.store.home, key);
        else if (again) jobs.settle(app.store.home, key, "waiting", { step: "trying again in a minute" });
        else jobs.settle(app.store.home, key, "failed", { error: made.failed });
        progress.end("map", project, job.key, made.failed === null);
      }
      if (again) {
        retriedMaps.add(job.key);
        await timing.sleep(60_000);
        for (const project of made.projects) {
          const first = jobFirst(job);
          if (resumeMap(app, project, first)) diag.info("agent", `map ${job.key} for ${project}: its render ran out of time; going again by itself`);
          else jobs.settle(app.store.home, jobs.keyOf("map", project, job.key), "failed", { error: `${made.failed}; its stand-in or job file went before it could go again` });
        }
      }
    })();
  }
  if (!render.projects.has(projectId)) {
    render.projects.add(projectId);
    jobs.begin(app.store.home, "map", projectId, { first: jobFirst(job) }, job.key);
    progress.begin("map", projectId, job.key, job.frames);
  }
  return render;
}

/**
 * Starts again the moving shot whose stand-in is `first` in a project (its
 * render failed, stalled or was cut short by a restart), from the frames it
 * has, without the agent. Returns whether it's rendering: false when there's
 * no job file for it, or the project no longer has the stand-in.
 */
export function resumeMap(app: App, projectId: string, first: string): boolean {
  let job: MapShotJob;
  try {
    const kept = JSON.parse(fs.readFileSync(standInJob(first), "utf8")) as MapShotJob & { config: string };
    job = { ...kept, config: JSON.parse(kept.config) as Record<string, unknown> };
  } catch {
    return false;
  }
  const standIns = [canonical(jobFirst(job)), canonical(waitOf(jobFirst(job)))];
  const media = app.store.get(projectId)?.project.media.find((one) => standIns.includes(one.path));
  if (media === undefined) return false;
  const render = startRender(app, job, projectId);
  // Keyed as the render reports back (its failure, its swap).
  let maps = mapsPending.get(projectId);
  if (maps === undefined) {
    maps = new Map();
    mapsPending.set(projectId, maps);
  }
  maps.set(jobFirst(job), { media: media.id, error: render.failed });
  diag.info("agent", `map ${job.key} for ${projectId} started again from its frames`);
  return true;
}

/**
 * Makes a moving shot: the page's frames (resuming from those already
 * there), then the footage; the projects waiting on it get it in place of
 * its first frame. A failure keeps the frames for the next attempt.
 */
async function renderMoving(app: App, job: MapShotJob, render: MapRender): Promise<void> {
  let failure: string | null = null;
  try {
    const release = await mapSlot.acquire();
    try {
      const shots = jobShots(job);
      try {
        fs.mkdirSync(shots, { recursive: true });
      } catch (error) {
        throw new Error(ioMessage(error));
      }
      const config = { ...job.config, have: framesHad(shots, job.frames) };
      // Its frames are its progress (how long it has left: progress.ts).
      let had = config.have.length;
      frameListeners.set(shots, () => {
        had += 1;
        for (const project of render.projects) {
          progress.step("map", project, job.key, had, job.frames);
          // A frame made notes the row as moving (Nov 21): a long moving shot noted nothing from its start to its end, and was reported still after 15 minutes while it rendered.
          jobs.beat(app.store.home, jobs.keyOf("map", project, job.key));
        }
      });
      const early = new Once<Json>();
      const page = renderMap(app, config, job.width, job.height, shots, early);
      // Whichever comes first: the first frame and track, or the whole page.
      const first = await Promise.race([
        early.wait().then((measured) => ({ measured }) as const),
        page.then(
          (done) => ({ done }) as const,
          (error: unknown) => ({ failed: error }) as const,
        ),
      ]);
      const firstFrame = jobFirst(job);
      const standIn = (measured: Json) => {
        if (!isFile(firstFrame)) {
          try {
            copyFile(join(shots, frameName(0)), firstFrame);
          } catch (error) {
            throw new Error(`the map's first frame: ${ioMessage(error)}`);
          }
        }
        // What the page measured so far, beside the stand-in as it is beside the footage: place_label reads the track from either.
        try {
          fs.writeFileSync(withExtension(firstFrame, "json"), stableStringify(withLook(measured)));
        } catch {
          // Only for reuse.
        }
        render.ready.send({ ok: measured });
        // Projects given the dark frame get the first frame, their labels pinned to the building.
        for (const project of render.projects) void swapMedia(app, project, waitOf(firstFrame), firstFrame).catch((error: unknown) => diag.warn("agent", `map first frame into ${project}: ${diag.messageOf(error)}`));
      };
      const measuredEarly = "measured" in first ? first.measured : undefined;
      if (measuredEarly !== undefined) standIn(measuredEarly);
      let done: [Uint8Array, Json];
      if ("done" in first) done = first.done;
      else if ("failed" in first) throw first.failed;
      else done = await page;
      let info = done[1];
      // The track was measured up front; the final answer may not repeat it.
      if (measuredEarly !== undefined && typeof info === "object" && info !== null && !Array.isArray(info)) {
        const fields = info as Record<string, unknown>;
        const track = (measuredEarly as Record<string, unknown> | null)?.track;
        if (!("track" in fields) && track !== undefined) info = { ...fields, track };
      }
      if (measuredEarly === undefined) standIn(info);
      await framesVideo(shots, job.fps, jobOut(job));
      try {
        fs.writeFileSync(withExtension(jobOut(job), "json"), stableStringify(withLook(info)));
      } catch {
        // Only for reuse.
      }
      fs.rmSync(shots, { recursive: true, force: true });
    } finally {
      release();
    }
  } catch (error) {
    failure = diag.messageOf(error);
  }
  const projects = [...render.projects];
  const first = jobFirst(job);
  if (failure === null) {
    for (const project of projects) await swapInMap(app, project, first, jobOut(job));
    return;
  }
  if (!render.ready.done) render.ready.send({ error: failure });
  render.failed = failure;
  for (const project of projects) {
    const map = mapsPending.get(project)?.get(first);
    if (map !== undefined) map.error = failure;
  }
  throw new Error(failure);
}

/**
 * The finished footage in place of its first frame: the stand-in media
 * becomes the moving shot (same id), so every clip using it plays it.
 */
export async function swapInMap(app: App, projectId: string, first: string, out: string): Promise<void> {
  let failure: string | null = null;
  try {
    await swapMedia(app, projectId, first, out);
  } catch (error) {
    failure = diag.messageOf(error);
  }
  const maps = mapsPending.get(projectId);
  if (failure === null) {
    if (maps !== undefined) {
      maps.delete(first);
      if (maps.size === 0) mapsPending.delete(projectId);
    }
    return;
  }
  diag.warn("agent", `map footage ${out} into ${projectId}: ${failure}`);
  // Exports refuse the stand-in and say so, rather than wait on it.
  const map = maps?.get(first);
  if (map !== undefined) map.error = failure;
}

async function swapMedia(app: App, projectId: string, first: string, out: string): Promise<void> {
  const probe = await probeFile(out);
  // As import keeps them; the dark frame of one whose first frame never came first.
  const outPath = canonical(out);
  const live = app.store.get(projectId);
  const standIn = [canonical(first), canonical(waitOf(first))].find((path) => live?.project.media.some((media) => media.path === path));
  if (live === null || standIn === undefined) return;
  const [, replaced] = await app.store.update(projectId, "agent", (project) => {
    const media = project.media.find((one) => one.path === standIn);
    if (!replaceMediaPath(project, standIn, outPath, probe)) return false;
    if (media !== undefined) repinPlaceLabels(project, media.id);
    return true;
  });
  if (replaced) {
    app.media.ensure(outPath, probe);
    // The footage (never the stand-in) goes up for a cloud project.
    backfillSoon(app, projectId);
  }
}

/** Points the media at `from` to the file at `to` instead (as `probe` read it). Returns whether there was any. */
export function replaceMediaPath(project: Project, from: string, to: string, probe: Probe): boolean {
  const name = fileName(to) ?? to;
  let replaced = false;
  for (const media of project.media) {
    if (media.path !== from) continue;
    media.path = to;
    media.name = name;
    media.kind = probe.kind;
    media.duration = probe.duration;
    media.width = probe.width;
    media.height = probe.height;
    media.fps = probe.fps;
    media.has_audio = probe.has_audio;
    // Another file now: whatever the stand-in had in the cloud isn't it.
    delete media.cloud;
    replaced = true;
  }
  return replaced;
}

/** A moving map shot's frames (`frame-00000.jpg`…) as footage at `fps`. */
async function framesVideo(frames: string, fps: number, out: string): Promise<void> {
  const partial = withExtension(out, "partial.mp4");
  const made = await ffmpeg([
    "-hide_banner",
    "-loglevel",
    "error",
    "-y",
    "-framerate",
    String(fps),
    "-i",
    join(frames, "frame-%05d.jpg"),
    "-vf",
    "format=yuv420p",
    "-c:v",
    "libx264",
    "-preset",
    "medium",
    "-crf",
    "14",
    ...tools.seekable(fps),
    "-an",
    "-movflags",
    "+faststart",
    partial,
  ]);
  if (!made.ok) {
    fs.rmSync(partial, { force: true });
    throw new Error(`couldn't make the map footage: ${trim(made.stderr)}`);
  }
  try {
    fs.renameSync(partial, out);
  } catch (error) {
    throw new Error(ioMessage(error));
  }
}

/** Maps being drawn again with the current look, by their new file. */
const mapRedos = new Map<string, Promise<void>>();

/**
 * Starts drawing again, in the background, every map on a project's timeline
 * drawn with an older look than `MAP_LOOK` (those with a job file: made since
 * Oct 21); exports wait for them like any map still rendering. Returns how many.
 */
export function redoOutdatedMaps(app: App, projectId: string): number {
  const project = app.store.get(projectId)?.project;
  if (project === undefined) return 0;
  const dir = join(app.store.uploadsDir(projectId), "maps");
  const used = new Set(project.clips.map(clipMedia).filter((id): id is string => id !== null));
  let started = 0;
  for (const media of project.media) {
    const named = /^map-([0-9a-f]+)\.(mp4|png)$/.exec(media.name ?? "");
    if (!used.has(media.id) || named === null) continue;
    const old = join(dir, `map-${named[1]}`);
    if (!isFile(`${old}.job.json`) || lookOf(`${old}.json`) >= MAP_LOOK) continue;
    if (redoMap(app, projectId, media.id, `${old}.job.json`, `${old}.json`)) started++;
  }
  return started;
}

function redoMap(app: App, projectId: string, mediaId: string, jobPath: string, oldMeasured: string): boolean {
  let kept: MapShotJob & { config: string };
  try {
    kept = JSON.parse(fs.readFileSync(jobPath, "utf8")) as MapShotJob & { config: string };
  } catch {
    return false;
  }
  // As map_view names it, so asking for the same view again finds it.
  const key = fingerprint([kept.config, "google-3d", MAP_PAGE]);
  if (key === kept.key) return false;
  const job: MapShotJob = { ...kept, key, config: JSON.parse(kept.config) as Record<string, unknown> };
  const out = job.frames > 0 ? jobOut(job) : join(job.dir, `map-${key}.png`);
  const pendingKey = `redo:${out}`;
  let maps = mapsPending.get(projectId);
  if (maps === undefined) {
    maps = new Map();
    mapsPending.set(projectId, maps);
  }
  if (maps.has(pendingKey)) return false;
  const pending: MapPending = { media: mediaId, error: null };
  maps.set(pendingKey, pending);
  writeJob(job);
  let drawing = mapRedos.get(out);
  if (drawing === undefined) {
    const made = diag.timeAsync("agent", "map_view redraw (background)", () => drawAgain(app, job, out));
    drawing = made;
    mapRedos.set(out, made);
    void made.then(
      () => mapRedos.delete(out),
      () => mapRedos.delete(out),
    );
  }
  diag.info("agent", `map ${kept.key} in ${projectId} is drawn again with the current look (${key})`);
  void drawing
    .then(() => swapRedone(app, projectId, mediaId, out, oldMeasured))
    .then(
      () => {
        maps.delete(pendingKey);
        if (maps.size === 0) mapsPending.delete(projectId);
      },
      (error: unknown) => {
        pending.error = diag.messageOf(error);
        diag.warn("agent", `map ${kept.key} in ${projectId} wasn't drawn again: ${pending.error}`);
      },
    );
  return true;
}

/** Draws a map again from its job (a moving shot carrying on from frames it has). */
async function drawAgain(app: App, job: MapShotJob, out: string): Promise<void> {
  if (isFile(out)) return;
  const release = await mapSlot.acquire();
  try {
    const shots = jobShots(job);
    fs.mkdirSync(shots, { recursive: true });
    const config = job.frames > 0 ? { ...job.config, have: framesHad(shots, job.frames) } : job.config;
    const [picture, info] = await renderMap(app, config, job.width, job.height, shots, null);
    if (job.frames > 0) await framesVideo(shots, job.fps, out);
    else fs.writeFileSync(out, picture);
    try {
      fs.writeFileSync(withExtension(out, "json"), stableStringify(withLook(info)));
    } catch {
      // Only for reuse.
    }
    fs.rmSync(shots, { recursive: true, force: true });
  } finally {
    release();
  }
}

/** The map drawn again in place of the old one (same media id), its place labels moved with the building. */
async function swapRedone(app: App, projectId: string, mediaId: string, out: string, oldMeasured: string): Promise<void> {
  const probe = await probeFile(out);
  const read = (path: string): Json => {
    try {
      return serdeParse(fs.readFileSync(path, "utf8"));
    } catch {
      return null;
    }
  };
  const [before, after] = [read(oldMeasured), read(withExtension(out, "json"))];
  const path = canonical(out);
  const [, replaced] = await app.store.update(projectId, "agent", (project) => {
    const media = project.media.find((one) => one.id === mediaId);
    if (media === undefined) return false;
    Object.assign(media, { path, name: fileName(out) ?? out, kind: probe.kind, duration: probe.duration, width: probe.width, height: probe.height, fps: probe.fps, has_audio: probe.has_audio });
    delete media.cloud;
    repinLabels(project, mediaId, before, after);
    return true;
  });
  if (replaced) {
    app.media.ensure(path, probe);
    backfillSoon(app, projectId);
  }
}

/**
 * Moves each place label over a map by how far its building moved between two
 * drawings of it (`before` and `after`, what each page measured), keyframes
 * and all, so a label pinned to the old marker stays on the new one.
 */
export function repinLabels(project: Project, mediaId: string, before: Json, after: Json): void {
  const fps = fpsOf(project);
  // The building's top middle on a footage frame, in canvas pixels.
  const at = (info: Json, frame: number): [number, number] | null => {
    const record = (typeof info === "object" && info !== null ? info : {}) as Record<string, unknown>;
    const track = Array.isArray(record.track) && record.track.length > 0 ? (record.track as unknown[]) : null;
    const box = track !== null ? track[Math.min(Math.max(frame, 0), track.length - 1)] : record.building;
    if (!Array.isArray(box)) return null;
    const [left, top, right] = box.map(num);
    return left == null || top == null || right == null ? null : [(left + right) / 2, top];
  };
  const done = new Set<string>();
  for (const map of project.clips) {
    if (map.type !== "video" || map.media !== mediaId) continue;
    const [mapStart, mapEnd] = [map.start, map.start + map.duration];
    for (const label of project.clips) {
      if (label.type !== "text" || label.name !== "Place label" || done.has(label.id)) continue;
      if (label.start >= mapEnd || label.start + label.duration <= mapStart) continue;
      done.add(label.id);
      const shift = (frame: number): [number, number] => {
        const footage = Math.round((((label.start + frame - mapStart) / fps) * (map.speed ?? 1) + (map.source_in ?? 0)) * fps);
        const [a, b] = [at(before, footage), at(after, footage)];
        return a === null || b === null ? [0, 0] : [b[0] - a[0], b[1] - a[1]];
      };
      const [dx, dy] = shift(0);
      label.transform.x += dx;
      label.transform.y += dy;
      for (const key of label.keyframes?.x ?? []) key.value += shift(key.frame)[0];
      for (const key of label.keyframes?.y ?? []) key.value += shift(key.frame)[1];
    }
  }
}

/** For tests: the state of map stand-ins and smoothing. */
export const state = { mapsPending, smoothing, mapRenders, mapJobs, mapRedos };
