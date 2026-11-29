// broll.ts's tests, and the B-roll pieces on the stub: map pages, stand-ins,
// smoothing, stills and transcripts.

import * as fs from "node:fs";
import * as os from "node:os";
import { join } from "node:path";

import { expect, test } from "bun:test";

import type { App } from "../src/app.ts";
import * as broll from "../src/broll.ts";
import { frameName, framesHad, outlineIn, ryu, rustJson, urlencode } from "../src/broll.ts";
import { baseRouter, respond } from "../src/http/server.ts";
import { importPaths, placeAtEnd } from "../src/import.ts";
import { isImagePath } from "../src/media.ts";
import { addTrack } from "../src/project.ts";
import { routes } from "../src/media_tools.ts";
import type { Project, VideoClip } from "../src/model.ts";
import { mediaCache } from "../src/tools.ts";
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

test("whole_frames_are_resumed_from", () => {
  const { dir, cleanup } = fixtureHome("map-frames");
  try {
    write(`${dir}/${frameName(0)}`, new Uint8Array([0xff, 0xd8, 1, 2, 0xff, 0xd9]));
    // Cut off mid-write (no end marker), and a gap.
    write(`${dir}/${frameName(1)}`, new Uint8Array([0xff, 0xd8, 1, 2]));
    write(`${dir}/${frameName(3)}`, new Uint8Array([0xff, 0xd8, 0xff, 0xd9]));
    expect(framesHad(dir, 5)).toEqual([0, 3]);
  } finally {
    cleanup();
  }
});

test("the map page takes its config", () => {
  expect(typeof broll.MAP_PAGE).toBe("string");
  expect(broll.MAP_PAGE).toContain("const C = __CONFIG__;");
});

test("map configs are written as serde_json writes them (their files are named by it)", () => {
  expect(ryu(170)).toBe("170.0");
  expect(ryu(0.12)).toBe("0.12");
  expect(ryu(-25)).toBe("-25.0");
  expect(ryu(0)).toBe("0.0");
  expect(ryu(47.6062)).toBe("47.6062");
  expect(ryu(1e15)).toBe("1000000000000000.0");
  expect(ryu(1e16)).toBe("1e16");
  expect(ryu(1.5e-7)).toBe("1.5e-7");
  expect(ryu(0.0001)).toBe("0.0001");
  expect(ryu(123456789012345680)).toBe("1.2345678901234568e17");
});

function makeFile(args: string[], out: string): void {
  const made = Bun.spawnSync([ffmpeg!, "-hide_banner", "-loglevel", "error", "-y", ...args, out]);
  expect(made.exitCode).toBe(0);
}

/**
 * A moving map shot's stand-in (its first frame) becomes the footage when
 * the render is done: same media id, so clips placed on it play the shot;
 * until then it's listed as pending and exports wait.
 */
test.skipIf(ffmpeg === null || ffprobe === null)("map_footage_swaps_in_for_its_first_frame", async () => {
  const { app, cleanup, home } = fixtureHome("map-swap");
  const { mapsPending } = broll.state;
  try {
    const project = app.store.create("map", { width: 1920, height: 1080, fps: 30 }).project.id;
    const maps = `${home}/maps`;
    fs.mkdirSync(maps, { recursive: true });
    const first = `${maps}/map-k-first.jpg`;
    const out = `${maps}/map-k.mp4`;
    makeFile(["-f", "lavfi", "-i", "color=c=red:s=320x180", "-frames:v", "1"], first);
    makeFile(["-f", "lavfi", "-i", "color=c=blue:s=320x180:r=30:d=2", "-pix_fmt", "yuv420p"], out);
    const [, added] = await importPaths(app, project, [first], false, "agent");
    const media = added[0]!;
    await app.store.update(project, "test", (edited) => placeAtEnd(edited, media));
    mapsPending.set(project, new Map([[first, { media, error: null }]]));
    expect(broll.smoothingPending(project)).toEqual([`${media} (map view rendering)`]);
    await expect(broll.waitForMaps(app, project, 600)).rejects.toThrow("still rendering");
    expect(await broll.waitForSmoothing(project, 600)).toBe(false);

    // A render that failed: the export refuses the stand-in and says why.
    mapsPending.get(project)!.get(first)!.error = "tiles refused";
    await expect(broll.waitForMaps(app, project, 0)).rejects.toThrow("tiles refused");
    // Cut short (Edit closed mid-render: nothing pending any more).
    const standIn = mapsPending.get(project)!;
    mapsPending.delete(project);
    await expect(broll.waitForMaps(app, project, 0)).rejects.toThrow("cut short");
    for (const map of standIn.values()) map.error = null;
    mapsPending.set(project, standIn);

    await broll.swapInMap(app, project, first, out);

    const live = app.store.get(project)!.project;
    const swapped = live.media.find((item) => item.id === media)!;
    expect(swapped.path).toBe(fs.realpathSync(out));
    expect(swapped.kind).toBe("video");
    expect(Math.abs(swapped.duration - 2.0)).toBeLessThan(0.1);
    expect(live.clips.some((clip) => "media" in clip && clip.media === media)).toBe(true);
    expect(broll.smoothingPending(project)).toEqual([]);
    await broll.waitForMaps(app, project, 0);

    // A render that failed is listed (with what to do) but holds nothing up.
    mapsPending.set(project, new Map([["elsewhere.jpg", { media: "m9", error: "tiles refused" }]]));
    expect(broll.smoothingPending(project)[0]!.startsWith("m9 (map view failed: tiles refused")).toBe(true);
    await broll.waitForMaps(app, project, 0);
    expect(await broll.waitForSmoothing(project, 0)).toBe(true);
    mapsPending.delete(project);
  } finally {
    cleanup();
  }
});

/**
 * An export starts a map whose render stalled, failed or was cut short again
 * by itself (from its job file and kept frames), instead of refusing it and
 * waiting for the agent to call map_view again (Oct 21).
 */
test.skipIf(ffmpeg === null || ffprobe === null)("an export starts a stuck map again by itself", async () => {
  const { app, cleanup, home } = fixtureHome("map-resume");
  const { mapsPending, mapRenders } = broll.state;
  const project = app.store.create("map", { width: 1920, height: 1080, fps: 30 }).project.id;
  try {
    const dir = `${home}/maps`;
    fs.mkdirSync(dir, { recursive: true });
    const first = `${dir}/map-r-first.jpg`;
    makeFile(["-f", "lavfi", "-i", "color=c=red:s=320x180", "-frames:v", "1"], first);
    const [, added] = await importPaths(app, project, [first], false, "agent");
    const media = added[0]!;
    await app.store.update(project, "test", (edited) => placeAtEnd(edited, media));
    // No job file: refused as before, saying what to do.
    await expect(broll.waitForMaps(app, project, 0)).rejects.toThrow("cut short");
    // With one, it's started again (here it joins a render already under way, so no Chrome opens).
    expect(broll.standInJob(first)).toBe(`${dir}/map-r.job.json`);
    write(broll.standInJob(first), JSON.stringify({ key: "r", config: '{"frames":12}', width: 1920, height: 1080, fps: 30, frames: 12, dir }));
    mapRenders.set("r", { ready: { done: false } as never, projects: new Set(), failed: null });
    await expect(broll.waitForMaps(app, project, 0)).rejects.toThrow("still rendering");
    expect(mapRenders.get("r")!.projects.has(project)).toBe(true);
    expect(broll.smoothingPending(project)).toEqual([`${media} (map view rendering)`]);
    // Its stand-in gone from the project: nothing to start.
    expect(broll.resumeMap(app, "elsewhere", first)).toBe(false);
  } finally {
    mapRenders.delete("r");
    mapsPending.delete(project);
    cleanup();
  }
});

/**
 * A map drawn with an older look (Oct 21: markers off their places) is drawn
 * again by the export itself: the same media id becomes the new drawing, and
 * its place label moves with the building, keyframes and all.
 */
test.skipIf(ffmpeg === null || ffprobe === null)("an export draws a map of an older look again and moves its label", async () => {
  const { app, cleanup } = fixtureHome("map-redo");
  const { mapsPending, mapRedos } = broll.state;
  const project = app.store.create("map", { width: 1920, height: 1080, fps: 30 }).project.id;
  try {
    const dir = `${app.store.uploadsDir(project)}/maps`;
    fs.mkdirSync(dir, { recursive: true });
    const config = '{"lat":1.0}';
    write(`${dir}/map-aaa.job.json`, JSON.stringify({ key: "aaa", config, width: 1920, height: 1080, fps: 30, frames: 0, dir }));
    // Look 0: the building measured 100 px left of where it is.
    write(`${dir}/map-aaa.json`, JSON.stringify({ building: [800, 400, 900, 500], look: 0 }));
    makeFile(["-f", "lavfi", "-i", "color=c=red:s=320x180", "-frames:v", "1"], `${dir}/map-aaa.png`);
    const [, added] = await importPaths(app, project, [`${dir}/map-aaa.png`], false, "agent");
    const media = added[0]!;
    await app.store.update(project, "test", (edited) => {
      placeAtEnd(edited, media);
      edited.clips.push({ id: "label", type: "text", name: "Place label", track: addTrack(edited, "video"), start: 0, duration: 30, color: "purple", fade_in: 0, fade_out: 8, text: "1 Main St", style: {} as never, transform: { x: -110, y: -150 } as never, animation: {} as never, opacity: 1, keyframes: { x: [{ frame: 10, value: -110, ease: "linear" }] } });
    });
    // The new drawing, made already (no Chrome here): its building where it really is.
    const key = (await import("../src/hash.ts")).fingerprint([config, "google-3d", broll.MAP_PAGE]);
    const out = `${dir}/map-${key}.png`;
    makeFile(["-f", "lavfi", "-i", "color=c=blue:s=320x180", "-frames:v", "1"], out);
    write(`${dir}/map-${key}.json`, JSON.stringify({ building: [900, 380, 1000, 480], look: broll.MAP_LOOK }));
    mapRedos.set(out, Promise.resolve());
    expect(broll.lookOf(`${dir}/map-aaa.json`)).toBe(0);
    expect(broll.redoOutdatedMaps(app, project)).toBe(1);
    await broll.waitForMaps(app, project, 10_000);
    const live = app.store.get(project)!.project;
    expect(live.media.find((one) => one.id === media)!.path).toBe(fs.realpathSync(out));
    const label = live.clips.find((clip) => clip.id === "label")!;
    expect(label.type === "text" && [label.transform.x, label.transform.y]).toEqual([-10, -170]);
    expect(label.keyframes!.x![0]!.value).toBe(-10);
    // Drawn with the current look now: nothing more to do.
    expect(broll.redoOutdatedMaps(app, project)).toBe(0);
  } finally {
    mapRedos.clear();
    mapsPending.delete(project);
    cleanup();
  }
});

test("the map page, its frames and its picture come back through the routes", async () => {
  const { app, cleanup, dir } = fixtureHome("map-routes");
  const router = baseRouter();
  routes(router);
  const ask = (method: string, path: string, init: RequestInit = {}) => {
    const headers = new Headers(init.headers);
    headers.set("host", "127.0.0.1:7700");
    return respond(app, router, new Request(`http://127.0.0.1:7700${path}`, { method, ...init, headers }), null);
  };
  try {
    expect((await ask("GET", "/api/maps/none"))!.status).toBe(404);
    const frames = `${dir}/frames`;
    fs.mkdirSync(frames);
    let picture: unknown = null;
    let ready: unknown = null;
    const done = { send: (value: unknown) => (picture = value) };
    const early = { send: (value: unknown) => (ready = value) };
    broll.state.mapJobs.set("tok", { page: "<html>map</html>", done: done as never, ready: early as never, frames });
    const page = (await ask("GET", "/api/maps/tok"))!;
    expect(page.headers.get("content-type")).toBe("text/html; charset=utf-8");
    expect(await page.text()).toBe("<html>map</html>");
    const frame = (await ask("POST", "/api/maps/tok/frame/2", { headers: { "content-type": "image/jpeg" }, body: new Uint8Array([0xff, 0xd8, 0xff, 0xd9]) }))!;
    expect(frame.status).toBe(204);
    expect(framesHad(frames, 3)).toEqual([2]);
    expect((await ask("POST", "/api/maps/tok/frame/x", { body: "" }))!.status).toBe(400);
    // Tiles still coming in count as progress, and answer nothing else.
    const job = broll.state.mapJobs.get("tok")!;
    delete job.progress;
    expect((await ask("POST", "/api/maps/tok", { headers: { "x-map-phase": "loading" } }))!.status).toBe(204);
    expect(typeof job.progress).toBe("number");
    expect(picture).toBeNull();
    expect((await ask("POST", "/api/maps/gone", { headers: { "x-map-phase": "loading" } }))!.status).toBe(404);
    const phase = (await ask("POST", "/api/maps/tok", { headers: { "x-map-phase": "ready", "content-type": "application/json" }, body: '{"track":[[1,2,3,4]]}' }))!;
    expect(phase.status).toBe(204);
    expect(ready).toEqual({ track: [[1, 2, 3, 4]] });
    const shot = (await ask("POST", "/api/maps/tok", {
      headers: { "content-type": "image/png", "x-map-info": '{"building":[1,2,3,4]}' },
      body: new Uint8Array([137, 80, 78, 71]),
    }))!;
    expect(shot.status).toBe(204);
    expect(picture).toEqual({ ok: [new Uint8Array([137, 80, 78, 71]), { building: [1, 2, 3, 4] }] });
    // Answered once.
    expect((await ask("POST", "/api/maps/tok", { headers: { "content-type": "text/plain" }, body: "x" }))!.status).toBe(404);
  } finally {
    broll.state.mapJobs.delete("tok");
    cleanup();
  }
});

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

test("a finished map asked for again is the media it already is", async () => {
  const { app, cleanup } = fixtureHome("map-again");
  try {
    const id = app.store.create("map", { width: 1920, height: 1080, fps: 30 }).project.id;
    await app.store.update(id, "test", (project) => {
      // In a cloud project the map's path is its cloud copy; only its name is the file's.
      project.media.push({ id: "m7", name: "map-d5237a608b36.mp4", path: "/cache/cloud/proxies/sha256/53b4.mp4", kind: "video", duration: 8, width: 1920, height: 1080, fps: 30, has_audio: false });
    });
    expect(broll.existingMedia(app, id, "/home/media/p/maps/map-d5237a608b36.mp4")).toBe("m7");
    expect(broll.existingMedia(app, id, "/home/media/p/maps/map-5d85b0021f29.mp4")).toBeNull();
  } finally {
    cleanup();
  }
});

test("rustJson sorts keys at every depth", () => {
  expect(rustJson({ b: 1, a: [true, null, "x"], c: { z: 1, y: 2 } })).toBe('{"a":[true,null,"x"],"b":1,"c":{"y":2,"z":1}}');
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
    await expect(broll.smoothSlowMotion(app, project.id, "c1")).rejects.toThrow("c1 plays at 1×; slow it first (speed below 1, e.g. 0.5)");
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

test("leftover map Chromes: orphans and this process's own, never another Edit's", () => {
  const listing = [
    "  101     1 /Applications/Google Chrome.app/Contents/MacOS/Google Chrome --headless=new --user-data-dir=/tmp/edit-map-aa http://127.0.0.1:7700/api/maps/aa",
    "  102   500 /Applications/Google Chrome.app/Contents/MacOS/Google Chrome --headless=new --user-data-dir=/tmp/edit-map-bb http://127.0.0.1:7700/api/maps/bb",
    "  103   777 /Applications/Google Chrome.app/Contents/MacOS/Google Chrome --headless=new --user-data-dir=/tmp/edit-map-cc http://127.0.0.1:7710/api/maps/cc",
    "  104   500 /Applications/Google Chrome.app/Contents/MacOS/Google Chrome --headless=new --user-data-dir=/tmp/other http://example.com",
    "  105     1 /usr/bin/caffeinate -i",
  ].join("\n");
  expect(broll.leftoverMaps(listing, 500)).toEqual([101, 102]);
});

test("a place label on a cloud project's map, or its slowed copy, is pinned from the JSON its render keeps by name", async () => {
  // E3, Nov 1: once the map was up in the cloud its media pointed at the cloud copy, away from the JSON beside the render.
  const { mapMeasuredHere } = await import("../src/edit_tools.ts");
  const { applyWith } = await import("../src/edit_plan.ts");
  const { app, cleanup } = fixtureHome("map-label-cloud");
  try {
    const id = app.store.create("map", { width: 1920, height: 1080, fps: 30 }).project.id;
    const maps = join(app.store.uploadsDir(id), "maps");
    fs.mkdirSync(maps, { recursive: true });
    // The building moving right a pixel a frame, over 300 frames.
    fs.writeFileSync(join(maps, "map-d7db1a229fc4.json"), JSON.stringify({ track: Array.from({ length: 300 }, (_, i) => [1100 + i, 400, 1200 + i, 600]) }));
    await app.store.update(id, "test", (project) => {
      project.media.push({ id: "m1", name: "map-d7db1a229fc4.mp4", path: "/cache/cloud/proxies/sha256/ab.mp4", kind: "video", duration: 10, width: 1920, height: 1080, fps: 30, has_audio: false });
      project.media.push({ id: "m2", name: "map-d7db1a229fc4-0.5x-e51706aaae98.mp4", path: "/cache/cloud/proxies/sha256/cd.mp4", kind: "video", duration: 20, width: 1920, height: 1080, fps: 30, has_audio: false });
      project.clips.push({ id: "c1", type: "video", media: "m1", track: "v1", start: 0, duration: 300, source_in: 0, speed: 1, color: "blue", fade_in: 0, fade_out: 0, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1, volume_db: 0 } as never);
      project.clips.push({ id: "c2", type: "video", media: "m2", track: "v1", start: 300, duration: 600, source_in: 0, speed: 1, color: "blue", fade_in: 0, fade_out: 0, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1, volume_db: 0 } as never);
    });
    const project = app.store.checkout(id)!.project;
    expect(mapMeasuredHere(app, project, "m2")!.stretch).toBe(2);
    const assets = { shutter: null, mapMeasured: (media: string) => mapMeasuredHere(app, project, media) };
    const applied = applyWith(project, [
      { op: "place_label", text: "Solie Avenue", start: 100, end: 200, map: "c1" },
      { op: "place_label", text: "Solie Avenue", start: 500, end: 600, map: "c2" },
    ], assets);
    const [onMap, onSlowed] = (applied.results as string[]).map((made) => project.clips.find((one) => one.id === made)!) as VideoClip[];
    // 100 frames into the map the building's middle is 1250 - 960 = 290 px right; 200 frames into the half-speed copy is the map's frame 100 too.
    expect(Math.abs(onMap!.transform.x - 290)).toBeLessThan(1.01);
    expect(Math.abs(onSlowed!.transform.x - 290)).toBeLessThan(1.01);
  } finally {
    cleanup();
  }
});

test.skipIf(ffmpeg === null)("an older smoother's render made here is put back to its source and smoothed again; one made on another Mac is left as it is", async () => {
  const { app, cleanup, dir } = fixtureHome("smooth-stale");
  try {
    const source = join(dir, "src.mp4");
    expect(Bun.spawnSync(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=160x120:rate=30:duration=6", "-c:v", "libx264", source]).exitCode).toBe(0);
    const renders = [["src-0.80x-aaaa11.mp4", 2], ["src-0.80x-bbbb22.mp4", 4]] as const;
    for (const [name, from] of renders) {
      expect(Bun.spawnSync(["ffmpeg", "-v", "error", "-y", "-ss", String(from), "-i", source, "-t", "1", "-c:v", "libx264", join(dir, name)]).exitCode).toBe(0);
    }
    (app.native as { smoothSupported: () => boolean }).smoothSupported = () => true;
    // This machine made the first with an older smoother and noted it; the second it has no note of (another Mac's, Nov 15).
    fs.writeFileSync(join(app.store.home, "smooth-renders.json"), JSON.stringify({ [renders[0][0]]: { smoother: "vt-frame-rate-conversion-v1", source: "m1", source_in: 2, speed: 0.8 } }));
    const live = app.store.create("p", { width: 160, height: 120, fps: 30 });
    const project = structuredClone(live.project) as Project;
    const video = (id: string, name: string) => ({ id, name, path: join(dir, name), kind: "video", duration: 1, width: 160, height: 120, fps: 30, has_audio: false }) as Project["media"][number];
    project.media = [{ ...video("m1", "src.mp4"), duration: 6 }, video("m2", renders[0][0]), video("m3", renders[1][0])];
    const clip = (id: string, media: string, start: number, sourceIn: number) => ({
      id, track: project.tracks[0]!.id, start, duration: 15, color: "blue", fade_in: 0, fade_out: 0,
      type: "video", media, source_in: sourceIn, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1,
    }) as VideoClip;
    project.clips = [clip("c1", "m2", 0, 0.5), clip("c2", "m3", 15, 0.5)];
    await app.store.replace(project.id, null, project, "test");
    const rev = app.store.get(project.id)!.rev;
    expect(await broll.smoothStaleAgain(app, project.id)).toEqual(["c1"]);
    expect(await broll.waitForSmoothing(project.id, 120_000)).toBe(true);
    // Smoothed again from where it began (its own offset into the render, at the speed it was made): a new note says so.
    const notes = Object.values(JSON.parse(fs.readFileSync(join(app.store.home, "smooth-renders.json"), "utf8")) as Record<string, { smoother: string; source: string; source_in: number; speed: number }>);
    const redone = notes.find((note) => note.smoother !== "vt-frame-rate-conversion-v1")!;
    expect([redone.source, redone.speed]).toEqual(["m1", 0.8]);
    expect(Math.abs(redone.source_in - (2 + 0.5 * 0.8))).toBeLessThan(0.04);
    // The other Mac's render is as it was.
    const after = app.store.get(project.id)!;
    expect(after.rev).toBeGreaterThan(rev);
    expect(after.project.clips.find((one) => one.id === "c2")).toMatchObject({ media: "m3", source_in: 0.5, speed: 1 });
    // A project with only renders this machine has no note of isn't touched at all.
    const other = app.store.create("q", { width: 160, height: 120, fps: 30 });
    const second = structuredClone(other.project) as Project;
    second.media = [{ ...video("m1", "src.mp4"), duration: 6 }, video("m3", renders[1][0])];
    second.clips = [{ ...clip("c2", "m3", 0, 0.5), track: second.tracks[0]!.id }];
    await app.store.replace(second.id, null, second, "test");
    const secondRev = app.store.get(second.id)!.rev;
    expect(await broll.smoothStaleAgain(app, second.id)).toEqual([]);
    expect(app.store.get(second.id)!.rev).toBe(secondRev);
  } finally {
    cleanup();
  }
}, 180_000);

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
