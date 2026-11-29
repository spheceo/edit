// YouTube Shorts (the `shorts` style): one video's highlights cut to 45–60
// seconds in a 9:16 frame, reframed on the subject (reframe.ts), with the
// house subtitles and a song under it. The team, Oct 29: "find the highlights
// and cut it down to around 45 to 60 seconds … make it a 9:16 format … the
// same subtitles as we do right now for the body cam. The music is a bit
// different." Here: the Short's music, fetched from a YouTube link the team
// gives (their picks aren't in the Drive library), and the audit's checks for
// a Short, which replace the police edits' (no teaser, map or outro here).

import * as fs from "node:fs";

import type { App } from "./app.ts";
import * as diag from "./diag.ts";
import { BLUR_PLATE } from "./framing.ts";
import { fillsFrame, framingAt } from "./frames_fill.ts";
import { importPaths } from "./import.ts";
import * as library from "./library.ts";
import { ORIGIN } from "./mcp/index.ts";
import { registerTool, text } from "./mcp/registry.ts";
import type { Clip, Project } from "./model.ts";
import { join } from "./paths.ts";
import { clipEnd, duration as durationOf, footageMedia, fps as fpsOf, mediaOf, trackOf } from "./project.ts";
import { f32 } from "./rust.ts";
import * as seams from "./seams.ts";
import * as faces from "./faces.ts";
import { isEffect, onChannel, shows } from "./house_effects.ts";
import * as tools from "./tools.ts";
import * as youtube from "./youtube.ts";

/** A Short's length (seconds): the team's 45–60, with a little give either side. */
export const SHORTEST = 40;
export const LONGEST = 62;

/**
 * A song from a YouTube link as an audio media of the project (its sound
 * only, AAC), for the Short's music. Downloaded once per video on this Mac.
 */
export async function importMusic(app: App, projectId: string, url: string): Promise<{ media: string; name: string; seconds: number }> {
  const id = youtube.videoId(url);
  if (id === null) throw new Error("give the song as a YouTube link");
  const dir = join(app.store.cacheDir(), "music", id);
  const video = await youtube.download(app.store.home, id, dir, () => {});
  const name = video.name.replace(/\.[^.]+$/, "").replace(/[^\p{L}\p{N} ._-]+/gu, " ").trim().slice(0, 80) || id;
  const uploads = app.store.uploadsDir(projectId);
  fs.mkdirSync(uploads, { recursive: true });
  const out = join(uploads, `${name}.m4a`);
  if (!fs.existsSync(out)) {
    await tools.run([tools.ffmpeg(), "-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i", video.path, "-vn", "-c:a", "aac", "-b:a", "192k", out]);
  }
  const [, added, errors] = await importPaths(app, projectId, [out], false, ORIGIN);
  const media = added[0];
  if (media === undefined) throw new Error(`couldn't import the song: ${errors.join("; ")}`);
  const found = app.store.get(projectId)?.project.media.find((one) => one.id === media);
  return { media, name, seconds: found?.duration ?? 0 };
}

/**
 * The song under the whole Short: from `from` seconds into it, `under` LU
 * under the footage's speech (a bed: 20), fading over the last second.
 */
async function placeUnder(app: App, projectId: string, media: string, name: string, from: number, under: number): Promise<string> {
  const project = app.store.get(projectId)?.project;
  if (project === undefined) throw new Error("no such project");
  const song = mediaOf(project, media)!;
  const seconds = durationOf(project) / fpsOf(project);
  if (seconds <= 0) throw new Error("the timeline is empty: cut the Short first, then place the song");
  const speech = await library.footageLoudness(project);
  const measured = await library.loudness(song.path, from, Math.min(seconds, song.duration - from));
  const volume = Math.min(Math.max(speech - under - measured, -40), 12);
  const placed = await seams.editing.placeSound(app.store, projectId, media, name, [], [0], { volume_db: f32(volume), seconds: Math.min(seconds, song.duration - from), lead: null, fade_out: 1, color: "green" });
  // From a later point in the song: its clip starts there.
  if (from > 0) {
    await app.store.update(projectId, ORIGIN, (edited) => {
      for (const clip of edited.clips) if (clip.type === "audio" && clip.media === media && clip.start === 0) clip.source_in = from;
    });
  }
  return `${placed}; the speech is ${speech.toFixed(1)} LUFS, the song ${measured.toFixed(1)}, so ${volume.toFixed(1)} dB puts it ${under} LU under`;
}

registerTool("import_music", async ({ app, args, projectId }) => {
  const url = typeof args.url === "string" ? args.url.trim() : "";
  if (url === "") throw new Error("url is required: the song's YouTube link");
  const song = await diag.timeAsync("shorts", "import music", () => importMusic(app, projectId, url));
  if (args.place === false) return text(`imported ${song.name} as media ${song.media} (${Math.round(song.seconds)} s, sound only)`);
  const from = typeof args.from === "number" && args.from >= 0 ? args.from : 0;
  const under = typeof args.under_speech === "number" ? args.under_speech : 20;
  const placed = await placeUnder(app, projectId, song.media, song.name, from, under);
  return text(`imported ${song.name} (media ${song.media}) and laid it under the whole Short: ${placed}`);
});

function visibleClips(project: Project): Clip[] {
  return project.clips.filter((clip) => trackOf(project, clip.track)?.hidden !== true);
}

/** A picture on a lower track covers the frame through this clip's middle (the blurred plate behind blur_bars). */
function fillBehind(project: Project, clip: Clip): boolean {
  const level = (id: string) => project.tracks.findIndex((track) => track.id === id);
  const own = level(clip.track);
  const mid = clip.start + Math.floor(clip.duration / 2);
  return project.clips.some(
    (other) => other !== clip && other.type === "video" && level(other.track) < own && other.start <= mid && mid < clipEnd(other) && fillsFrame(project, other),
  );
}

/**
 * Whether a channel's v1-shorts-blur-bars (V1's blur_bars as an effect: the shot whole over its blurred copy, drawn
 * from the shot itself) covers the clip's middle on a track above it: the clip shows filled.
 */
function barsOver(project: Project, clip: Clip): boolean {
  const level = (id: string) => project.tracks.findIndex((track) => track.id === id);
  const mid = clip.start + Math.floor(clip.duration / 2);
  return project.clips.some((other) => level(other.track) > level(clip.track) && other.start <= mid && mid < clipEnd(other) && shows(project, other, ["shorts-blur-bars"]));
}

/** What the audit says about a Short (with its checks for every edit: gaps, footage run out). */
export function issues(project: Project): Record<string, unknown>[] {
  const out: Record<string, unknown>[] = [];
  const fps = fpsOf(project);
  const { width, height } = project.settings;
  const seconds = durationOf(project) / fps;
  if (height <= width) out.push({ kind: "short_not_vertical", fix: "a Short is 1080×1920: make a new Shorts project" });
  if (seconds < SHORTEST || seconds > LONGEST) {
    out.push({ kind: "short_length", seconds: Math.round(seconds * 10) / 10, fix: `cut it to 45–60 s of the video's highlights (it's ${Math.round(seconds)} s)` });
  }
  const clips = visibleClips(project);
  const footage = clips.filter(
    (clip): clip is Extract<Clip, { type: "video" }> =>
      clip.type === "video" && mediaOf(project, clip.media)?.kind === "video" && !(clip.name ?? "").startsWith(BLUR_PLATE) && !isEffect(project, clip),
  );
  for (const clip of footage) {
    // A whole picture over a blurred copy that fills the bars is filled (blur_bars). The plate is not a shot to reframe.
    if (!fillsFrame(project, clip)) {
      if (fillBehind(project, clip) || barsOver(project, clip)) continue;
      out.push({ kind: "short_unfilled", clip: clip.id, start: clip.start, fix: onChannel(project) ? "reframe it (fills the 9:16 frame and follows the subject), or v1-shorts-blur-bars over it to show it whole over its blurred copy" : "reframe it (fills the 9:16 frame and follows the subject)" });
      continue;
    }
    // The subject at the clip's middle, from the faces already found: off the frame's middle third and a half, the camera missed them.
    const media = mediaOf(project, clip.media)!;
    const found = faces.cached(media.path);
    if (found === null) continue;
    const middle = Math.floor(clip.duration / 2);
    const index = Math.round((clip.source_in + (middle / fps) * clip.speed) * 2);
    // Someone in the background at the edge is fine: only when none of the
    // main faces there is in the middle (the vanilla Short's arrest shot,
    // flagged for the officer behind her).
    const here = found.get(index) ?? [];
    if (here.length === 0) continue;
    const biggest = Math.max(...here.map((face) => face[3] - face[1]));
    const { x, scale } = framingAt(clip, middle);
    const fit = Math.min(width / media.width, height / media.height) * scale;
    const placed = here.filter((face) => face[3] - face[1] >= biggest * 0.6).map((face) => ((face[0] + face[2]) / 2 - 0.5) * media.width * fit + x);
    if (placed.every((at) => Math.abs(at) > width * 0.35)) {
      out.push({ kind: "short_subject_off", clip: clip.id, start: clip.start, fix: "the face there is at the frame's edge: reframe it again, or with centres where the subject is" });
    }
  }
  if (!clips.some((clip) => (clip.name ?? "").startsWith("Subtitle"))) {
    out.push({ kind: "short_unsubtitled", fix: "add_subtitles over the whole Short (the house subtitles)" });
  }
  const music = clips.filter((clip) => clip.type === "audio" && footageMedia(project, clip)?.kind === "audio" && !(clip.name ?? "").startsWith("Voice"));
  if (music.length === 0) out.push({ kind: "short_no_music", fix: "import_music one of the Shorts songs and lay it under the whole Short, low" });
  else if (Math.max(...music.map(clipEnd)) < durationOf(project) - fps) {
    out.push({ kind: "short_music_stops", fix: "the music ends before the Short does: run it to the end and fade it out over the last second" });
  }
  return out;
}
