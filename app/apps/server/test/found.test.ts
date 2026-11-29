// found.ts: a file's boxes from the finder (by frame, in its pixels) as the
// track text_blur.ts and the model's masks read: each run pinned to its first
// and last frame, a caption read a few pixels off from frame to frame one still
// box, a mark that glides moving between its steps, captions told from labels
// by slot; the seconds to take out (joined, widened, never longer than a
// piece); what counts as looked at; and the judge's answer read.

import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import * as fs from "node:fs";
import { dirname, join } from "node:path";

import * as found from "../src/found.ts";
import { boxAt } from "../src/text_blur.ts";
import { slotsOf } from "../src/text_track.ts";
import { fixtureHome } from "./helpers/home.ts";
import { MockServer } from "./mocks/server.ts";

const file = (masks: found.Mask[], covered: [number, number][] = [[0, 60]]): found.Found => ({ version: 1, width: 1000, height: 500, fps: 10, covered, masks });

/** Every slot's box at frame `frame` of a track (as text_blur.ts `boxesOf` reads it). */
const at = (track: ReturnType<typeof found.samplesOf>, frame: number, fps = 10) =>
  Object.fromEntries([...slotsOf(track)].flatMap(([slot, samples]) => {
    const box = boxAt(samples, frame / fps);
    return box === null ? [] : [[slot, box.map((value) => Math.round(value * 1000) / 1000)]];
  }));

test("a run is there from its first frame to its last and on no frame beside them", () => {
  const track = found.samplesOf(file([[20, 29, 100, 400, 500, 450, "subtitle"]]), 0, 6);
  expect(at(track, 19)).toEqual({});
  expect(at(track, 20)).toEqual({ c0: [0.1, 0.8, 0.5, 0.9] });
  expect(at(track, 29)).toEqual({ c0: [0.1, 0.8, 0.5, 0.9] });
  expect(at(track, 30)).toEqual({});
  // Far from it too (a gap between two reads is never filled with the box at its far end).
  expect(at(track, 5)).toEqual({});
  expect(at(track, 55)).toEqual({});
});

test("a caption read a few pixels off from one frame to the next is one still box; the next caption is its own", () => {
  const track = found.samplesOf(
    file([
      [20, 22, 100, 400, 500, 450, "subtitle"],
      [23, 25, 96, 398, 506, 452, "subtitle"],
      [26, 28, 102, 401, 498, 449, "subtitle"],
      // Another line right after, much narrower.
      [29, 40, 300, 400, 420, 450, "subtitle"],
    ]),
    0,
    6,
  );
  const whole = [0.096, 0.796, 0.506, 0.904];
  expect(at(track, 20)).toEqual({ c0: whole });
  expect(at(track, 24)).toEqual({ c0: whole });
  expect(at(track, 28)).toEqual({ c0: whole });
  expect(at(track, 29)).toEqual({ c0: [0.3, 0.8, 0.42, 0.9] });
  expect(at(track, 40)).toEqual({ c0: [0.3, 0.8, 0.42, 0.9] });
  expect(at(track, 41)).toEqual({});
});

test("a label and a caption on at once are each their own slot, and only the caption's is a caption", () => {
  const track = found.samplesOf(
    file([
      [0, 599, 800, 20, 950, 60, "label"],
      [20, 29, 100, 400, 500, 450, "subtitle"],
      [25, 35, 100, 300, 500, 350, "note"],
    ]),
    0,
    6,
  );
  expect(at(track, 10)).toEqual({ l0: [0.8, 0.04, 0.95, 0.12] });
  expect(at(track, 27)).toEqual({ c0: [0.1, 0.8, 0.5, 0.9], c1: [0.1, 0.6, 0.5, 0.7], l0: [0.8, 0.04, 0.95, 0.12] });
  expect(at(track, 33)).toEqual({ c1: [0.1, 0.6, 0.5, 0.7], l0: [0.8, 0.04, 0.95, 0.12] });
  expect(Object.keys(at(track, 27)).filter(found.isCaption)).toEqual(["c0", "c1"]);
});

test("a mark that glides moves between its steps", () => {
  const track = found.samplesOf(
    file([
      [10, 12, 100, 100, 200, 150, "mark"],
      [13, 15, 110, 100, 210, 150, "mark"],
      [16, 18, 120, 100, 220, 150, "mark"],
    ]),
    0,
    6,
  );
  expect(at(track, 10)).toEqual({ m0: [0.1, 0.2, 0.2, 0.3] });
  expect(at(track, 13)).toEqual({ m0: [0.11, 0.2, 0.21, 0.3] });
  expect(at(track, 18)).toEqual({ m0: [0.12, 0.2, 0.22, 0.3] });
  expect(at(track, 19)).toEqual({});
});

test("the seconds to take out: stretches a second apart joined, a quarter second wider, cut to what's shown, none over a piece", () => {
  const one = file([
    [100, 119, 0, 0, 10, 10, "subtitle"], // 10–12 s
    [125, 139, 0, 0, 10, 10, "subtitle"], // 12.5–14 s: joined
    [300, 309, 0, 0, 10, 10, "label"], // 30–31 s: its own
  ]);
  expect(found.spansOf(one, [[0, 60]])).toEqual([
    [9.75, 14.25],
    [29.75, 31.25],
  ]);
  // Only what the timeline shows.
  expect(found.spansOf(one, [[11, 13]])).toEqual([[11, 13]]);
  expect(found.spansOf(one, [[20, 25]])).toEqual([]);
  // A label on for two minutes: pieces of 30 s at most.
  const long = found.spansOf(file([[0, 1199, 0, 0, 10, 10, "label"]], [[0, 120]]), [[0, 120]]);
  expect(long.length).toBe(4);
  expect(long.every(([a, b]) => b - a <= found.LONGEST_S + 1e-6)).toBe(true);
  expect(long[0]![0]).toBe(0);
  expect(long.at(-1)![1]).toBe(120);
});

test("what the finder looked at: its shown stretches and a second past each", () => {
  const one = file([], [[10, 20], [40, 50]]);
  expect(found.covers(one, [[10, 20]])).toBe(true);
  expect(found.covers(one, [[9.5, 20.5], [41, 42]])).toBe(true);
  expect(found.covers(one, [[10, 30]])).toBe(false);
  expect(found.covers(one, [[60, 61]])).toBe(false);
});

test("the judge's answer is read out of whatever is round it, unknown words left out", () => {
  expect(found.readVerdicts('Here you go:\n{"0": "overlay", "1": "scene", "2": "camera", "3": "banana", "07": "unclear"}\nDone.')).toEqual({ "0": "overlay", "1": "scene", "2": "camera", "7": "unclear" });
  expect(found.readVerdicts("no idea")).toEqual({});
  expect(found.readVerdicts("{not json}")).toEqual({});
});

// Nov 26, mandalorian under WSL: its card is /dev/dxg, not /dev/nvidiactl, so the finder installed there was counted
// as missing.
test("an NVIDIA card counts under WSL as on Linux's own driver, and the finder is here only with its venv and a card", async () => {
  const { nvidiaHere } = await import("../src/local_gpu.ts");
  const { finderHere } = found;
  const os = await import("node:os");
  const venv = `${os.homedir()}/.local/share/edit-finder/venv/bin/python`;
  const only = (...paths: string[]) => (path: string) => paths.includes(path);
  expect(nvidiaHere("linux", only("/dev/nvidiactl"))).toBe(true);
  expect(nvidiaHere("linux", only("/dev/dxg"))).toBe(true);
  expect(nvidiaHere("linux", only())).toBe(false);
  expect(nvidiaHere("darwin", only("/dev/dxg"))).toBe(false);
  expect(finderHere("linux", only("/dev/dxg", venv))).toBe(true);
  expect(finderHere("linux", only("/dev/dxg"))).toBe(false);
  expect(finderHere("linux", only(venv))).toBe(false);
});

test("a record read before Nov 24 is read as the rules say now: a label that was a caption's goes, a logo stays", async () => {
  const { app, cleanup } = fixtureHome("found-older");
  try {
    const old = {
      version: 1,
      width: 1920,
      height: 1080,
      fps: 30,
      covered: [[0, 100]],
      masks: [...Array.from({ length: 25 }, (_, n): found.Mask => [n * 8, n * 8 + 7, 390, 905, 820, 980, "subtitle"]), [100, 160, 400, 910, 800, 970, "label"], [0, 2999, 1000, 910, 1400, 960, "label"]],
    };
    const file = join(app.store.cacheDir(), "cleaned", "found", "drive-before.v1.json");
    fs.mkdirSync(dirname(file), { recursive: true });
    fs.writeFileSync(file, JSON.stringify(old));
    const read = found.foundOf(app, "drive:before")!;
    expect(read.masks.some((m) => m[0] === 100 && m[6] === "label")).toBe(false);
    expect(read.masks).toContainEqual([0, 2999, 1000, 910, 1400, 960, "label"]);
    expect(read.masks.filter((m) => m[6] === "subtitle")).toHaveLength(25);
    // Still read, not scanned again: its coverage is what it was.
    expect(found.covers(read, [[0, 100]])).toBe(true);
    await found.settled();
  } finally {
    cleanup();
  }
});

test("a machine without the local finder reuses shared finder records", async () => {
  const mock = MockServer.start();
  const restore = mock.useEnv({ EDIT_RELAY_TOKEN: "cloud-token" });
  const { app, cleanup } = fixtureHome("found-shared");
  try {
    found.reset();
    expect(found.available()).toBe(false);
    const source = "drive:shared-finder";
    const hash = createHash("sha256").update(source).digest("hex").slice(0, 32);
    const shared = file([[20, 29, 100, 400, 500, 450, "subtitle"]]);
    mock.objects.set(`edit/cleaned/found/${hash}.v1.json`, Buffer.from(JSON.stringify({ found: shared })));
    await found.hydrate(app, [{ source, shown: [[10, 30]] }]);
    expect(found.foundOf(app, source)).toEqual(shared);
  } finally {
    found.reset();
    cleanup();
    restore();
    mock.stop();
  }
});

test("a wandering mark's boxes are cut to its words and a caption's margin, by where its sightings sit in them; another mark's box and a side at the picture's edge are left (Nov 29, At Work)", () => {
  // The mark's words 400×50 at (300, 200)–(700, 250), then at (300, 400)–(700, 450); its boxes reach 60 past them each side, the later ones cut by the picture's foot.
  const masks: found.Mask[] = [];
  const reads: number[][] = [];
  for (let f = 0; f < 300; f += 3) {
    const y = f < 150 ? 200 : 400;
    masks.push([f, f + 2, 240, y - 60, 760, Math.min(500, y + 50 + 60), "mark"]);
    if (f % 6 === 0) reads.push([f, 300, y, 700, y + 50]);
  }
  masks.push([0, 299, 10, 10, 90, 40, "mark"]);
  const parent = { marks: [{ key: "theirmark", kind: "roamer", n: 50, w: 400, h: 50, reads }] };
  const out = found.tightMarks(file(masks), parent);
  // Across: 0.3 of the words' height past them (15 px); down: 0.12 of it (6 px).
  expect(out.masks[0]).toEqual([0, 2, 285, 194, 715, 256, "mark"]);
  // Its foot at the picture's edge stays there.
  expect(out.masks[60]!.slice(2, 6)).toEqual([285, 394, 715, 500]);
  // Another mark of the file keeps its box; a record with no wandering mark is as it was.
  expect(out.masks.at(-1)).toEqual([0, 299, 10, 10, 90, 40, "mark"]);
  expect(found.tightMarks(file(masks), { marks: [] })).toEqual(file(masks));
  // Cut once, it's cut no more.
  expect(found.tightMarks(out, parent)).toEqual(out);
});
