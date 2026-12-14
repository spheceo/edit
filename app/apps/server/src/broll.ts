// What cut-ins are made of: B-roll picked from the source footage
// (looked through and read, not just the timeline), slowed down smoothly,
// place lookup / building outlines for V2 map effects, and export graphic waits.
//
// The files it makes are named by `fingerprint` (hash.ts, Rust's
// DefaultHasher), so those already on disk are found again.

import * as fs from "node:fs";

import type { App } from "./app.ts";
import { parseTranscript } from "./captions_core.ts";
import * as diag from "./diag.ts";
import * as jobs from "./jobs.ts";
import { notReady as effectsNotReady, remake as remakeEffectRender, waitForRenders as waitForEffectRenders } from "./effects.ts";
import { ioMessage } from "./files.ts";
import { isBug } from "./guard.ts";
import { fingerprint } from "./hash.ts";
import { probe as probeFile } from "./media.ts";
import { Semaphore } from "./semaphore.ts";
import type { Clip, Media, Project, VideoClip } from "./model.ts";
import { fileName, fileStem, isFile, join } from "./paths.ts";
import * as progress from "./progress.ts";
import { clipOf, fps as fpsOf, freshId, mediaOf } from "./project.ts";
import * as relay from "./relay.ts";
import { compareStrings, display, fixed, serdeParse, trim } from "./rust.ts";
import * as seams from "./seams.ts";
import * as seats from "./seats.ts";
import { markSmoothed, smoothedInfo, type Smoothed } from "./slowed_media.ts";
import type { Store } from "./store.ts";
import { type Rife, rife, smooth as smoothWithRife } from "./rife.ts";
import * as tools from "./tools.ts";
import { NO_WORDS } from "./hearing_log.ts";
import { hearsAll, type Transcript } from "./transcribe.ts";

/** Identifies Edit to the services it calls. */
const USER_AGENT = "edit-video-editor/0.1 (+https://github.com/spheceo/edit)";

/** How long things take (tests shorten the waits). */
export const timing = {
  sleep: (ms: number) => Bun.sleep(ms),
  now: () => performance.now(),
  /** Optical flow gives up after this. */
  smoothLimitMs: 120_000,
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
  if (found.type !== "video") throw new Error("only video clips can be slowed smoothly");
  const clip = structuredClone(found) as VideoClip;
  const speed = clip.speed;
  const source = mediaOf(project, clip.media);
  if (source === undefined) throw new Error("the clip's media is missing");
  const baked = smoothedInfo(source);
  if (baked !== null) {
    const original = baked.of === null ? "its original media" : `${baked.of}, the original it was rendered from`;
    throw new Error(`${source.name} already has ${display(baked.speed)}× slow motion baked into it; slowing it again compounds it. Use ${original} instead`);
  }
  if (speed >= 0.999) throw new Error(`${clipId} plays at ${display(speed)}×; slow it first (speed below 1, e.g. 0.5)`);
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
  // Read once for the whole job, so its key and what makes it agree.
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
async function swapInSmooth(app: App, projectId: string, rendered: VideoClip, out: string, fps: number): Promise<Json> {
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
    const madeFrom: Smoothed = { of: rendered.media, source_in: rendered.source_in, speed: rendered.speed };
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
    const made = project.media.find((media) => media.id === smooth);
    if (made !== undefined) markSmoothed(made, madeFrom);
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
  return [...(smoothing.get(projectId) ?? []), ...refused].sort(compareStrings);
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
  const busy = () => (smoothing.get(projectId)?.size ?? 0) > 0;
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

/** How long an export waits for graphics still rendering. */
export const MAP_EXPORT_WAIT = 600_000;

/** Whether a media file is a legacy V1 moving map shot stand-in (kept for older projects). */
export function isMapStandIn(path: string): boolean {
  const name = fileName(path);
  return name !== null && name.startsWith("map-") && name.endsWith("-first.jpg");
}

/**
 * Why an export of `project` from frame `start` to `end` can't go out yet, or null:
 * a coded effect with no render of its code (effects.ts `notReady`).
 */
export function exportReady(store: Store, project: Project, start: number, end: number): string | null {
  return effectsNotReady(store, project, start, end);
}

/** An effect's render an export found gone or couldn't read, made again or brought back (effects.ts `remake`). */
export function remakeEffect(projectId: string, name: string, key: string, unreadable: boolean): Promise<void> {
  return remakeEffectRender(projectId, name, key, unreadable);
}

/** Waits (up to `limitMs`) for a project's coded effects to finish rendering before an export. */
export async function waitForMaps(app: App, projectId: string, limitMs: number, signal?: AbortSignal, range?: readonly [number, number] | null): Promise<void> {
  const cancelled = () => {
    if (signal?.aborted === true) throw new Error("cancelled while waiting for its graphics");
  };
  cancelled();
  await waitForEffectRenders(app, projectId, limitMs, signal, range);
  cancelled();
}

/** For tests: background smoothing state. */
export const state = { smoothing };
