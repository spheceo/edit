// broll.ts's tests, and the B-roll pieces on the stub: map pages, stand-ins,
// smoothing, stills and transcripts.

import * as fs from "node:fs";
import * as os from "node:os";
import { join } from "node:path";

import { expect, test } from "bun:test";

import type { App } from "../src/app.ts";
import * as broll from "../src/broll.ts";
import { outlineIn, urlencode } from "../src/broll.ts";
import { isImagePath } from "../src/media.ts";
import type { Project, VideoClip } from "../src/model.ts";
import { mediaCache } from "../src/tools.ts";
import { smoothedInfo } from "../src/slowed_media.ts";
import { serialize } from "../src/transcribe.ts";
import { fixtureHome, write } from "./helpers/home.ts";

const ffmpeg = Bun.which("ffmpeg");
const ffprobe = Bun.which("ffprobe");

test("places_are_encoded_for_the_search", () => {
  expect(urlencode("Kent Police, WA & co")).toBe("Kent+Police%2C+WA+%26+co");
});

test("building_outlines_are_read", () => {
  const found = {
    destinations: [
      {
        primary: { structureType: "POINT" },
        containingPlaces: [
          {
            structureType: "BUILDING",
            displayPolygon: { type: "Polygon", coordinates: [[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 0.0]]] },
          },
        ],
      },
    ],
  };
  expect(outlineIn(found)?.length).toBe(4);
  expect(outlineIn({ destinations: [] })).toBeNull();
});

test("images_are_recognised", () => {
  expect(isImagePath("/x/Still.PNG")).toBe(true);
  expect(isImagePath("/x/clip.mp4")).toBe(false);
});

function makeFile(args: string[], out: string): void {
  const made = Bun.spawnSync([ffmpeg!, "-hide_banner", "-loglevel", "error", "-y", ...args, out]);
  expect(made.exitCode).toBe(0);
}

test("a map's place and building are looked up once (each a billed Google call), failures asked again", async () => {
  const { app, cleanup } = fixtureHome("map-lookups");
  try {
    let asked = 0;
    const ask = async () => { asked += 1; return [1, 2, "Somewhere"] as [number, number, string]; };
    expect(await broll.lookedUp(app, "geocode 1 Main St", ask)).toEqual([1, 2, "Somewhere"]);
    expect(await broll.lookedUp(app, "geocode 1 Main St", ask)).toEqual([1, 2, "Somewhere"]);
    expect(asked).toBe(1);
    const none = async () => { asked += 1; return null; };
    await broll.lookedUp(app, "outline 1,2", none);
    await broll.lookedUp(app, "outline 1,2", none);
    expect(asked).toBe(3);
  } finally {
    cleanup();
  }
});

async function withTranscript(app: App, dir: string): Promise<import("../src/model.ts").Media> {
  const media = { id: "m", name: "bodycam", path: `${dir}/bodycam.mp4`, kind: "video" as const, duration: 60, width: 1920, height: 1080, fps: 30, has_audio: true };
  write(
    app.media.paths(media.path).transcript,
    serialize({
      model: "scribe_v2",
      language: "eng",
      words: [
        { text: "Stop", start: 1.0, end: 1.3, speaker: "speaker_0" },
        { text: "right", start: 1.35, end: 1.6, speaker: "speaker_0" },
        { text: "there.", start: 1.65, end: 2.0, speaker: "speaker_0" },
        { text: "Okay.", start: 3.0, end: 3.3, speaker: "speaker_1" },
        { text: "Later.", start: 9.0, end: 9.4 },
      ],
      speakers: { speaker_0: "Officer" },
    }),
  );
  return media;
}

test("a media's words come as phrases by speaker, or word by word", async () => {
  const { app, cleanup, dir } = fixtureHome("media-transcript");
  try {
    const media = await withTranscript(app, dir);
    expect(await broll.mediaTranscript(app, media, 0, Number.MAX_VALUE, false)).toBe(
      "[1.00–2.00s] (Officer) Stop right there.\n[3.00–3.30s] (speaker_1) Okay.\n[9.00–9.40s] Later.\n",
    );
    expect(await broll.mediaTranscript(app, media, 1.2, 3, true)).toBe("1.35–1.60 right\n1.65–2.00 there.");
    expect(await broll.mediaTranscript(app, media, 20, 30, false)).toBe("nothing is said in bodycam between 20.0s and 30.0s");
    await expect(broll.mediaTranscript(app, { ...media, has_audio: false }, 0, 1, false)).rejects.toThrow("bodycam has no sound");
  } finally {
    cleanup();
  }
});

test.skipIf(ffmpeg === null || ffprobe === null)("a slowed clip is smoothed into new footage at 1x, once", async () => {
  const { app, cleanup, dir } = fixtureHome("smooth");
  try {
    const source = `${dir}/clip.mp4`;
    makeFile(["-f", "lavfi", "-i", "testsrc=size=160x90:rate=30:duration=2", "-pix_fmt", "yuv420p"], source);
    const live = app.store.create("p", { width: 320, height: 180, fps: 30 });
    const project = structuredClone(live.project) as Project;
    project.media = [{ id: "m1", name: "clip.mp4", path: source, kind: "video", duration: 2, width: 160, height: 90, fps: 30, has_audio: false }];
    const clip: VideoClip = {
      id: "c1",
      track: project.tracks[0]!.id,
      start: 0,
      duration: 30,
      color: "blue",
      fade_in: 0,
      fade_out: 0,
      type: "video",
      media: "m1",
      source_in: 0.5,
      speed: 0.5,
      transform: { x: 0, y: 0, scale: 1, rotation: 0 },
      opacity: 1,
    };
    project.clips = [clip];
    await app.store.replace(project.id, null, project, "test");
    await expect(broll.smoothSlowMotion(app, project.id, "nope")).rejects.toThrow("no clip nope");
    const done = (await broll.smoothSlowMotion(app, project.id, "c1")) as { clip: string; media: string; seconds: number };
    expect(done).toEqual({ clip: "c1", media: done.media, seconds: 1 });
    const saved = app.store.get(project.id)!.project;
    const smoothed = saved.clips[0] as VideoClip;
    expect(smoothed.speed).toBe(1);
    expect(smoothed.source_in).toBe(0);
    const made = saved.media.find((item) => item.id === smoothed.media)!;
    expect(made.name).toMatch(/^clip-0\.50x-[0-9a-f]{12}\.mp4$/);
    expect(fs.existsSync(made.path)).toBe(true);
    // The baked-in factor is on the media, still visible now that the clip reads 1×.
    expect(smoothedInfo(made)).toEqual({ of: "m1", source_in: 0.5, speed: 0.5 });
    // One rendered before the marker is still known by its name, so it can't be compounded either.
    expect(smoothedInfo({ ...made, markers: undefined })).toEqual({ of: null, source_in: 0, speed: 0.5 });
    // Even at 1× it is never smoothed again: that answer would tell the agent to slow the baked copy first.
    await expect(broll.smoothSlowMotion(app, project.id, "c1")).rejects.toThrow("already has 0.5× slow motion baked into it");
    // Slowed again by hand, smoothing it is refused by name rather than compounded.
    await app.store.update(project.id, "test", (edited) => {
      (edited.clips[0] as VideoClip).speed = 0.85;
    });
    await expect(broll.smoothSlowMotion(app, project.id, "c1")).rejects.toThrow("already has 0.5× slow motion baked into it");
    await app.store.update(project.id, "test", (edited) => {
      (edited.clips[0] as VideoClip).speed = 1;
    });
    // A plan that slows the baked copy again is refused before anything is saved.
    const { apply } = await import("../src/edit_plan.ts");
    const again = structuredClone(saved) as Project;
    expect(() => apply(again, [{ op: "update", select: { ids: ["c1"] }, patch: { speed: 0.85 } }])).toThrow(
      "already has 0.5× slow motion baked into it; slowing it again compounds it",
    );
    expect((again.clips[0] as VideoClip).speed).toBe(1);
  } finally {
    cleanup();
  }
});

test.skipIf(ffmpeg === null || ffprobe === null)("a streamed cloud clip is cut to a local file before smoothing, and the cut removed", async () => {
  const { app, cleanup, dir } = fixtureHome("smooth-stream");
  const file = `${dir}/clip.mp4`;
  makeFile(["-f", "lavfi", "-i", "testsrc=size=160x90:rate=30:duration=2", "-pix_fmt", "yuv420p"], file);
  const server = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch: () => new Response(Bun.file(file)) });
  const native = app.native as { smoothSupported: () => boolean; smoothSlowMotion: (input: string, ...rest: unknown[]) => Promise<unknown> };
  const seen: [string, boolean][] = [];
  native.smoothSupported = () => true;
  native.smoothSlowMotion = async (input) => {
    seen.push([input, fs.existsSync(input)]);
    throw new Error("No video track");
  };
  try {
    const url = `http://127.0.0.1:${server.port}/api/cloud/preview?key=edit%2Fproxies%2Fclip.mp4`;
    const live = app.store.create("p", { width: 320, height: 180, fps: 30 });
    const project = structuredClone(live.project) as Project;
    project.media = [{ id: "m1", name: "clip.mp4", path: url, kind: "video", duration: 2, width: 160, height: 90, fps: 30, has_audio: false }];
    project.clips = [{
      id: "c1", track: project.tracks[0]!.id, start: 0, duration: 30, color: "blue", fade_in: 0, fade_out: 0,
      type: "video", media: "m1", source_in: 0.5, speed: 0.5, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1,
    } as VideoClip];
    await app.store.replace(project.id, null, project, "test");
    const done = (await broll.smoothSlowMotion(app, project.id, "c1")) as { seconds: number };
    expect(done.seconds).toBe(1);
    expect(seen).toHaveLength(1);
    expect(seen[0]![0].startsWith("http")).toBe(false);
    expect(seen[0]![1]).toBe(true);
    expect(fs.existsSync(seen[0]![0])).toBe(false);
  } finally {
    void server.stop(true);
    cleanup();
  }
});

test("a cut found at two frames a second is found again to the frame", async () => {
  const dir = fs.mkdtempSync(join(os.tmpdir(), "exact-cut-"));
  const file = join(dir, "cut.mp4");
  // A cut at 1.3667 s (41 frames of one picture, then another).
  const made = Bun.spawnSync(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=320x240:rate=30:duration=1.3667", "-f", "lavfi", "-i", "smptebars=size=320x240:rate=30:duration=2",
    "-filter_complex", "[0][1]concat=n=2:v=1[v]", "-map", "[v]", "-c:v", "libx264", file]);
  expect(made.exitCode).toBe(0);
  expect(Math.abs((await broll.exactCut(file, 1.5))! - 1.3667)).toBeLessThan(0.04);
  // Half a second of one moving picture: no frame of it is a new scene, so no cut.
  expect(await broll.exactCut(file, 0.7)).toBeNull();
  fs.rmSync(dir, { recursive: true, force: true });
});

test.skipIf(ffmpeg === null)("a scene finder's cut with no new scene at any frame (a camera moving) doesn't stop smoothing", async () => {
  // JJ's Predator Son & Dad, Nov 6: about 25 slowed bodycam shots refused for "cuts" 0.5 s in.
  const { app, cleanup, dir } = fixtureHome("smooth-false-cut");
  try {
    const file = join(dir, "moving.mp4");
    const made = Bun.spawnSync(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=160x120:rate=30:duration=8", "-c:v", "libx264", file]);
    expect(made.exitCode).toBe(0);
    const live = app.store.create("p", { width: 160, height: 120, fps: 30 });
    const project = structuredClone(live.project) as Project;
    project.media = [{ id: "m1", name: "moving.mp4", path: file, kind: "video", duration: 8, width: 160, height: 120, fps: 30, has_audio: false }];
    project.clips = [{
      id: "c1", track: project.tracks[0]!.id, start: 0, duration: 60, color: "blue", fade_in: 0, fade_out: 0,
      type: "video", media: "m1", source_in: 3.5, speed: 0.5, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1,
    } as VideoClip];
    await app.store.replace(project.id, null, project, "test");
    // A "cut" at 4 s inside the shot, as the two-a-second scan can find one in moving footage.
    const cache = mediaCache(file)!;
    fs.mkdirSync(cache, { recursive: true });
    fs.writeFileSync(join(cache, "cuts-v1.json"), JSON.stringify([4]));
    expect(broll.smoothInBackground(app, project.id, ["c1"])).toEqual(["c1"]);
    expect(await broll.waitForSmoothing(project.id, 120_000)).toBe(true);
    const now = app.store.get(project.id)!.project;
    expect(broll.smoothingPending(project.id, now)).toEqual([]);
    const clip = now.clips.find((one) => one.id === "c1") as VideoClip;
    expect(clip.media).not.toBe("m1");
    expect(clip.speed).toBe(1);
  } finally {
    cleanup();
  }
}, 180_000);

test.skipIf(ffmpeg === null)("a slowed clip across a cut is refused once, said in the agent's reports, and looked at again only once it changes", async () => {
  const { app, cleanup, dir } = fixtureHome("smooth-cut");
  try {
    const file = join(dir, "cut.mp4");
    // A cut at 4 s: one picture, then another.
    const made = Bun.spawnSync(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=160x120:rate=30:duration=4", "-f", "lavfi", "-i", "smptebars=size=160x120:rate=30:duration=4",
      "-filter_complex", "[0][1]concat=n=2:v=1[v]", "-map", "[v]", "-c:v", "libx264", file]);
    expect(made.exitCode).toBe(0);
    const live = app.store.create("p", { width: 160, height: 120, fps: 30 });
    const project = structuredClone(live.project) as Project;
    project.media = [{ id: "m1", name: "cut.mp4", path: file, kind: "video", duration: 8, width: 160, height: 120, fps: 30, has_audio: false }];
    project.clips = [{
      id: "c1", track: project.tracks[0]!.id, start: 0, duration: 60, color: "blue", fade_in: 0, fade_out: 0,
      type: "video", media: "m1", source_in: 3.5, speed: 0.5, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1,
    } as VideoClip];
    await app.store.replace(project.id, null, project, "test");
    // The cut as the native scan finds it (the stub has none), kept where the scan keeps it.
    const cache = mediaCache(file)!;
    fs.mkdirSync(cache, { recursive: true });
    fs.writeFileSync(join(cache, "cuts-v1.json"), JSON.stringify([4]));
    expect(broll.smoothInBackground(app, project.id, ["c1"])).toEqual(["c1"]);
    expect(await broll.waitForSmoothing(project.id, 60_000)).toBe(true);
    const now = () => app.store.get(project.id)!.project;
    expect(broll.smoothingPending(project.id, now())).toEqual([expect.stringMatching(/^c1 \(not smoothed: plays across a cut in its footage 0\.\d+ s in: split it/u)]);
    // The next plan keeps it as it was: not looked at again.
    expect(broll.smoothInBackground(app, project.id, ["c1"])).toEqual([]);
    // Trimmed to one side of the cut: tried again, and no longer said.
    await app.store.update(project.id, "test", (draft) => {
      (draft.clips[0] as VideoClip).duration = 30;
    });
    expect(broll.smoothingPending(project.id, now())).toEqual([]);
    expect(broll.smoothInBackground(app, project.id, ["c1"])).toEqual(["c1"]);
    await broll.waitForSmoothing(project.id, 120_000);
  } finally {
    cleanup();
  }
}, 180_000);

// The Nov 21 audit: a share's graphics waits polled on after its Cancel until their 20 minutes were up.
test("an export's wait for its graphics ends at its asker's Cancel", async () => {
  const { app, store, cleanup } = fixtureHome("broll-wait-cancel");
  try {
    const id = store.create("Waits", { width: 64, height: 36, fps: 30 }).project.id;
    const stop = new AbortController();
    stop.abort();
    await expect(broll.waitForMaps(app, id, 60_000, stop.signal)).rejects.toThrow("cancelled");
    // Unasked, nothing changes: no graphics to wait for, so it's through.
    await broll.waitForMaps(app, id, 60_000);
  } finally {
    cleanup();
  }
});
