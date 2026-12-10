// onscreen.ts's tests: calls to action on screen and B-roll across a cut, from the caches.

import { afterEach, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";

import type { Clip, Project } from "../src/model.ts";
import { useNative, wrap, type Native, type ScreenText } from "../src/native/index.ts";
import { createStub } from "../src/native/stub.ts";
import { couldNotRead, issues, resetFailures } from "../src/onscreen.ts";
import { join } from "../src/paths.ts";
import { newProject, REUSE_LABEL } from "../src/project.ts";

const SETTINGS = { width: 1920, height: 1080, fps: 30 };
let before: Native | null = null;
afterEach(() => {
  useNative(before);
});

/** An addon whose caches say `text` (second → what's on screen) and whose files' cuts are `cuts`. */
function addon(text: Record<number, ScreenText[]>, cuts: number[] | null, extra: { faces?: Record<number, [number, number, number, number][]>; censors?: Record<number, [number, number, number, number][]> } = {}): string {
  const cache = fs.mkdtempSync(join(os.tmpdir(), "edit-onscreen-"));
  if (cuts !== null) fs.writeFileSync(join(cache, "cuts-v1.json"), JSON.stringify(cuts));
  fs.writeFileSync(join(cache, "source-censor-v1.json"), JSON.stringify({ seconds: extra.censors ?? {} }));
  const noFaces: Record<number, [number, number, number, number][]> = Object.fromEntries(Array.from({ length: 1400 }, (_, index) => [index, []]));
  const faceCache = { ...noFaces, ...(extra.faces ?? {}) };
  const raw = createStub() as unknown as Record<string, unknown>;
  raw.stub = false;
  raw.mediaCache = () => cache;
  raw.screenTextCached = () => text;
  raw.screenTextDetect = async () => text;
  raw.facesCached = () => faceCache;
  raw.facesDetect = async () => faceCache;
  before = useNative(wrap(raw as unknown as Native));
  return cache;
}

function project(clips: Clip[]): Project {
  const p = newProject("p", "courtroom", SETTINGS);
  p.media.push({ id: "m1", name: "hearing.mp4", path: "/h.mp4", kind: "video", duration: 600, width: 1920, height: 1080, fps: 30, has_audio: true });
  p.clips.push(...clips);
  return p;
}

const video = (id: string, start: number, duration: number, source_in: number, speed = 1, name?: string): Clip =>
  ({
    id, track: "v1", start, duration, color: "blue", fade_in: 0, fade_out: 0, type: "video", media: "m1",
    source_in, speed, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1, ...(name === undefined ? {} : { name }),
  }) as Clip;

// Corrupt Cop's: "SUBSCRIBED" bottom left at 208–213 s of the file.
const SUBSCRIBED: Record<number, ScreenText[]> = Object.fromEntries(
  Array.from({ length: 20 }, (_, i) => 200 + i).map((second) => [
    second,
    second >= 208 && second <= 213 ? [{ b: [0.177, 0.874, 0.32, 0.911], t: "SUBSCRIBED" }] : [{ b: [0.27, 0.19, 0.3, 0.21], t: "BLK" }],
  ]),
);

test("a channel's subscribe button on screen is flagged with the box to blur, until a blur covers it", () => {
  addon(SUBSCRIBED, []);
  const p = project([video("c1", 0, 600, 200)]);
  const found = issues(p);
  expect(found.pending).toEqual([]);
  // 208–214 s of the file is frames 240–420; the box in project pixels from the centre.
  expect(found.issues).toEqual([{ kind: "source_cta", clip: "c1", start: 240, end: 420, text: "SUBSCRIBED", blur_box: [-483, 424, 275, 40] }]);
  p.clips.push({
    id: "b1", track: "v1", start: 0, duration: 600, color: "blue", fade_in: 0, fade_out: 0, type: "adjustment",
    blur: { radius: 40, x: -480, y: 425, width: 320, height: 80, feather: 10, shape: "rect" }, opacity: 1,
  } as Clip);
  expect(issues(p).issues).toEqual([]);
});

test("a B-roll shot across a cut in its footage is flagged; one between cuts, or not B-roll, isn't", () => {
  addon({}, [135.1, 300]);
  // 132 s at half speed for 210 frames: 132–135.5 s, across the cut at 135.1 (frame 186).
  const across = project([video("c121", 0, 210, 132, 0.5, "Cut-in 3 · B-roll: shot 3")]);
  expect(issues(across).issues.filter((one) => (one as { kind: string }).kind === "broll_crosses_cut")).toEqual([
    { kind: "broll_crosses_cut", clip: "c121", at: 186, cut_seconds: 135.1 },
  ]);
  expect(issues(project([video("c2", 0, 150, 136, 0.5, "Cut-in 3 · B-roll: shot 3")])).issues).toEqual([]);
  expect(issues(project([video("c3", 0, 210, 132, 0.5)])).issues).toEqual([]);
});

test("a courtroom's B-roll cut up inside one camera picture is flagged; a held shot, a new picture or another style isn't", () => {
  addon({}, [200]);
  const recut = (clips: Clip[], style = "courtroom") => {
    const p = project(clips);
    p.style = style as Project["style"];
    return issues(p).issues.filter((one) => (one as { kind: string }).kind === "broll_recut");
  };
  // Two seconds on the judge, then the attorney a few seconds on, both before the feed's cut at 200 s.
  const judge = video("c1", 0, 60, 120, 1, "Cut-in 2 · B-roll: the judge");
  const attorney = video("c2", 60, 90, 125, 1, "Cut-in 2 · B-roll: the attorney");
  expect(recut([judge, attorney])).toEqual([
    { kind: "broll_recut", clip: "c2", start: 60, after: "c1", seconds: 2, fix: expect.any(String) },
  ]);
  // Held 6 s and 5 s: a change of person, not a re-cut.
  expect(recut([video("c1", 0, 180, 120, 1, "Cut-in 2 · B-roll: a"), video("c2", 180, 150, 130, 1, "Cut-in 2 · B-roll: b")])).toEqual([]);
  // The feed cuts between them (another camera): a new picture.
  expect(recut([judge, video("c2", 60, 90, 210, 1, "Cut-in 2 · B-roll: the attorney")])).toEqual([]);
  // A bodycam's B-roll moves: not a courtroom's rule.
  expect(recut([judge, attorney], "bodycam")).toEqual([]);
});

test("the uploader's own large captions are flagged in B-roll, not in ordinary footage", () => {
  const typed: Record<number, ScreenText[]> = Object.fromEntries(
    Array.from({ length: 8 }, (_, index) => [30 + index, [{ b: [0.25, 0.72, 0.75, 0.8], t: "I typed this myself" }]]),
  );
  addon(typed, []);
  const broll = issues(project([video("c1", 0, 120, 30, 1, "Cut-in 1 · B-roll: shot 1")])).issues.filter((one) => (one as { kind: string }).kind === "broll_creator_text");
  expect(broll).toEqual([
    { kind: "broll_creator_text", clip: "c1", start: 0, source_in: 30, source_out: 34, text: "I typed this myself", fix: expect.any(String) },
  ]);
  expect(issues(project([video("c2", 0, 120, 30)])).issues.filter((one) => (one as { kind: string }).kind === "broll_creator_text")).toEqual([]);
});

test("footage not read yet is pending", () => {
  // Cuts cached: the warm read finishes inside the test instead of holding a scan slot into the next one.
  addon({}, []);
  expect(issues(project([video("c1", 0, 60, 10, 1, "Cut-in 1 · B-roll: shot 1")])).pending).toEqual(["hearing.mp4"]);
});

// The 18-Year-Old comp's Lola tape: its uploader's subtitles, two lines low and centred, new words every second or two; a camera timestamp and a channel credit beside them.
const SUBTITLED: Record<number, ScreenText[]> = Object.fromEntries(
  Array.from({ length: 12 }, (_, i) => 100 + i).map((second) => [
    second,
    [
      { b: [0.4, 0.88, 0.6, 0.92], t: ["I ran away and I", "me and my mom got", "I have a one marijuana", "I don't know what the"][Math.floor(second / 3) % 4]! },
      { b: [0.6, 0.93, 0.7, 0.97], t: `07/08/2021 18:${String(second % 60).padStart(2, "0")}` },
      { b: [0.2, 0.9, 0.4, 0.94], t: "Rottweiler Investigations" },
    ],
  ]),
);

/** One of our subtitles over frames [start, end). */
const ours = (start: number, end: number): Clip =>
  ({ id: `s${start}`, track: "v2", start, duration: end - start, color: "cyan", fade_in: 0, fade_out: 0, type: "text", name: "Subtitle · Officer", text: "Get out.", style: {}, transform: { x: 0, y: 432, scale: 1, rotation: 0 }, opacity: 1 }) as unknown as Clip;

test("another channel's subtitles burned into the footage, under ours, are flagged to be cleaned, never cropped past (#67), until they're off it", () => {
  addon(SUBTITLED, []);
  const p = project([video("c1", 0, 300, 100), ours(30, 90)]);
  const burned = (one: Project) => issues(one).issues.filter((issue) => (issue as { kind: string }).kind === "burned_subtitles");
  expect(burned(p)).toEqual([
    {
      kind: "burned_subtitles", media: "hearing.mp4", start: 0, end: 300, seconds: 10, band_top: 0.88, clips: ["c1"],
      fix: "the footage has burned-in subtitles: call clean_footage (method \"auto\" adapts by scene exposure and detail; override any spot with ranges like \"0:48-0:55=smooth\" or \"=keep\") on the ranges this edit plays; never scale up or crop past them, which costs the picture its resolution",
    },
  ]);
  // Ours left off there: theirs are the subtitles, one set.
  expect(burned(project([video("c1", 0, 300, 100)]))).toEqual([]);
  // Theirs blurred over (burned_in "cover").
  const blur = { id: "b", track: "v3", start: 0, duration: 300, color: "blue", fade_in: 0, fade_out: 0, type: "adjustment", grade: {}, blur: { radius: 35, x: 0, y: 420, width: 1400, height: 160, feather: 10, shape: "rect" }, opacity: 1 } as unknown as Clip;
  expect(burned(project([video("c1", 0, 300, 100), ours(30, 90), blur]))).toEqual([]);
  // Already placed off the frame (an older edit): left alone.
  const fixed = project([{ ...video("c1", 0, 300, 100), transform: { x: 0, y: 81, scale: 1.149, rotation: 0 } } as Clip, ours(30, 90)]);
  expect(burned(fixed)).toEqual([]);
  // A finished video of ours, reused whole, has our own subtitles burned in.
  const reused = project([video("c1", 0, 300, 100), ours(30, 90)]);
  reused.script = { blocks: [{ id: "b1", kind: "footage", label: REUSE_LABEL, media: "m1" }] } as unknown as Project["script"];
  expect(burned(reused)).toEqual([]);
  // A timestamp and a credit alone aren't subtitles.
  addon(Object.fromEntries(Object.entries(SUBTITLED).map(([second, lines]) => [second, lines.slice(1)])), []);
  expect(burned(project([video("c1", 0, 300, 100), ours(30, 90)]))).toEqual([]);
});

test("cuts every half second (a bodycam walking) aren't cuts; one standing alone is", async () => {
  const { lone } = await import("../src/seats.ts");
  expect(lone([0.5, 1.5, 2, 3, 3.5, 5.5, 6, 6.5, 30, 44.5, 45.5])).toEqual([30]);
});

test("a file whose picture can't be read isn't waited on as still being read (Nov 22: the end-of-turn check waited its whole minute on one)", async () => {
  const cache = addon({}, null);
  const raw = createStub() as unknown as Record<string, unknown>;
  raw.stub = false;
  raw.mediaCache = () => cache;
  raw.screenTextCached = () => null;
  raw.screenTextDetect = async () => {
    throw new Error("Invalid data found when processing input");
  };
  raw.facesCached = () => Object.fromEntries(Array.from({ length: 1400 }, (_, index) => [index, []]));
  raw.facesDetect = async () => ({});
  useNative(wrap(raw as unknown as Native));
  try {
    const p = project([video("c1", 0, 300, 0)]);
    expect(issues(p).pending).toEqual(["hearing.mp4"]);
    for (let tries = 0; !couldNotRead(p.media[0]!) && tries < 100; tries++) await Bun.sleep(5);
    expect(couldNotRead(p.media[0]!)).toBe(true);
    // Not pending now, on every look while it's fresh.
    expect(issues(p).pending).toEqual([]);
    expect(issues(p).pending).toEqual([]);
  } finally {
    resetFailures();
  }
});

// #78: "screenTextCached ← issues ← auditedGently", 85 to 94% of holds of 7 to 8 s: each clip read its file's caches
// again (a file read and its JSON parsed on the server's thread). Each file's are read once an audit now.
test("an edit cut into hundreds of clips of one file reads that file's caches once", () => {
  addon(SUBSCRIBED, []);
  let reads = 0;
  const raw = createStub() as unknown as Record<string, unknown>;
  raw.stub = false;
  raw.mediaCache = () => {
    const cache = fs.mkdtempSync(join(os.tmpdir(), "edit-onscreen-"));
    fs.writeFileSync(join(cache, "source-censor-v1.json"), JSON.stringify({ seconds: {} }));
    return cache;
  };
  raw.screenTextCached = () => (reads++, SUBSCRIBED);
  raw.facesCached = () => Object.fromEntries(Array.from({ length: 1400 }, (_, index) => [index, []]));
  useNative(wrap(raw as unknown as Native));
  const clips = Array.from({ length: 300 }, (_, i) => video(`c${i}`, i * 2, 2, 200 + (i % 20), 1, "Cut-in 1 · B-roll: shot"));
  const blurs = Array.from({ length: 500 }, (_, i) => ({ id: `b${i}`, track: "v2", start: i, duration: 1, color: "blue", fade_in: 0, fade_out: 0, type: "adjustment", blur: { radius: 40, x: 5000, y: 5000, width: 10, height: 10, feather: 10, shape: "rect" }, opacity: 1 }) as unknown as Clip);
  const p = project([...clips, ...blurs]);
  p.tracks.push({ ...p.tracks[0]!, id: "v2" });
  const found = issues(p);
  expect(reads).toBe(1);
  // The same calls to action found as one clip of it would.
  expect(found.issues.filter((one) => (one as { kind: string }).kind === "source_cta").length).toBeGreaterThan(0);
});

const cover = (id: string, box: { x: number; y: number; width: number; height: number }, name = "Face blur", purpose?: "child" | "face" | "logo" | "label"): Clip =>
  ({
    id, track: "v2", start: 0, duration: 300, color: "blue", fade_in: 0, fade_out: 0, type: "adjustment", name,
    blur: { radius: 35, ...box, feather: 12, shape: "ellipse", ...(purpose === undefined ? {} : { purpose }) }, opacity: 1,
  }) as Clip;

test("a child-sized face uncovered is flagged; a logo cover never counts, a child-purpose cover does", () => {
  // At source 100–101 s: a face only 5% of the frame high, treated as a possible child by the conservative heuristic.
  addon({}, [], { faces: { 200: [[0.45, 0.3, 0.5, 0.35]], 201: [[0.45, 0.3, 0.5, 0.35]] } });
  const p = project([video("c1", 0, 300, 100)]);
  p.tracks.push({ ...p.tracks[0]!, id: "v2" });
  const childFlags = (one: Project) => issues(one).issues.filter((issue) => (issue as { kind: string }).kind === "child_uncovered");
  expect(childFlags(p)).toMatchObject([{ kind: "child_uncovered", clip: "c1", start: 0 }]);

  // A watermark/logo blur over the same spot is never mistaken for the child's cover.
  p.clips.push(cover("logo", { x: -48, y: -189, width: 120, height: 80 }, "Logo blur · uploader"));
  expect(childFlags(p)).toHaveLength(1);
  const logo = p.clips.find((one) => one.id === "logo")!;
  if (logo.type === "adjustment") logo.blur!.purpose = "child";
  expect(childFlags(p)).toEqual([]);
});

test("an adult-sized face under a logo or overwide cover is flagged; a tight face-purpose cover isn't", () => {
  addon({}, [], { faces: { 200: [[0.45, 0.2, 0.55, 0.4]], 201: [[0.45, 0.2, 0.55, 0.4]] } });
  const p = project([video("c1", 0, 300, 100)]);
  p.tracks.push({ ...p.tracks[0]!, id: "v2" });
  const adultFlags = (one: Project) => issues(one).issues.filter((issue) => (issue as { kind: string }).kind === "adult_covered");
  expect(adultFlags(p)).toEqual([]);
  p.clips.push(cover("mark", { x: 0, y: -108, width: 250, height: 270 }, "Logo blur · channel", "logo"));
  expect(adultFlags(p)).toMatchObject([{ kind: "adult_covered", clip: "c1", start: 0 }]);
  const mark = p.clips.find((one) => one.id === "mark")!;
  if (mark.type === "adjustment") mark.blur!.purpose = "face";
  expect(adultFlags(p)).toEqual([]);
});

test("the source's own flat censor box is surfaced until a proper non-logo cover replaces it", () => {
  const box: [number, number, number, number] = [0.4, 0.4, 0.6, 0.6];
  addon({}, [], { censors: { 100: [box], 101: [box] } });
  const p = project([video("c1", 0, 300, 100)]);
  p.tracks.push({ ...p.tracks[0]!, id: "v2" });
  const censorFlags = (one: Project) => issues(one).issues.filter((issue) => (issue as { kind: string}).kind === "source_censor");
  expect(censorFlags(p)).toEqual([
    { kind: "source_censor", clip: "c1", start: 0, end: 60, cover_box: [0, 0, 384, 216], fix: expect.any(String) },
  ]);
  p.clips.push(cover("replacement", { x: 0, y: 0, width: 410, height: 240 }, "Face blur", "face"));
  expect(censorFlags(p)).toEqual([]);
});

test("tracker-lost stretches kept on the clip are flagged in timeline frames", () => {
  addon({}, []);
  const lost = cover("tracked", { x: 0, y: 0, width: 100, height: 100 }, "Face blur", "face");
  lost.start = 100;
  lost.duration = 90;
  lost.track_lost = [[5.2, 20.2]];
  const found = issues(project([lost])).issues.filter((one) => (one as { kind: string }).kind === "track_lost");
  expect(found).toEqual([
    { kind: "track_lost", clip: "tracked", start: 105, end: 121, seconds: 0.5, fix: expect.any(String) },
  ]);
});

test("the censor scan finds a flat dark rectangle that persists, not one-frame noise", async () => {
  const { censorBoxesInFrames } = await import("../src/onscreen.ts");
  const wide = 96;
  const high = 54;
  const frameSize = wide * high * 3;
  const frames = Buffer.alloc(frameSize * 3);
  let seed = 7;
  const noise = () => {
    seed = (seed * 1103515245 + 12345) & 0x7fffffff;
    return seed % 256;
  };
  for (let frame = 0; frame < 3; frame++) {
    for (let at = 0; at < wide * high; at++) {
      const offset = frame * frameSize + at * 3;
      // Colourful high-frequency noise: nothing low-chroma and flat.
      frames[offset] = noise();
      frames[offset + 1] = noise();
      frames[offset + 2] = noise();
    }
    // A black redaction rectangle, x 30–50 of 96 and y 20–32 of 54.
    for (let y = 20; y < 32; y++) {
      for (let x = 30; x < 50; x++) {
        const offset = frame * frameSize + (y * wide + x) * 3;
        frames[offset] = 20;
        frames[offset + 1] = 20;
        frames[offset + 2] = 20;
      }
    }
  }
  // One frame's rectangle different place: not persistent there, so only the
  // matching box is kept.
  for (let y = 5; y < 10; y++) {
    for (let x = 5; x < 15; x++) {
      const offset = 2 * frameSize + (y * wide + x) * 3;
      frames[offset] = 20;
      frames[offset + 1] = 20;
      frames[offset + 2] = 20;
    }
  }
  const found = censorBoxesInFrames(frames, wide, high);
  for (const second of [0, 1, 2]) {
    const box = found[second]![0]!;
    // The scan keeps the flat interior inside the anti-aliased edge (within a couple of small-frame pixels).
    expect(Math.abs(box[0] - 0.312)).toBeLessThan(0.025);
    expect(Math.abs(box[1] - 0.37)).toBeLessThan(0.04);
    expect(Math.abs(box[2] - 0.521)).toBeLessThan(0.025);
    expect(Math.abs(box[3] - 0.593)).toBeLessThan(0.04);
  }
  expect(JSON.stringify(found)).not.toContain("0.052");
});
