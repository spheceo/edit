// picture-qa's checks: zooms capped by source resolution (#161), creator-added text kept out of B-roll (#160),
// the rendered-frame scan's pixel findings (#136), and stills sweep/grid planning (#180).

import { beforeAll, expect, test } from "bun:test";

import { sweepPlan, timeLabel } from "../src/cli_stills.ts";
import { apply } from "../src/edit_plan.ts";
import { capZoom, capZooms, holds } from "../src/framing.ts";
import type { VideoClip } from "../src/model.ts";
import { creatorTextRanges } from "../src/onscreen.ts";
import { blackArea, edgeBar, filterSourceDark, frameDifference, sampleWindows, scanIssues, timelineIssues, windowSkipped, type PixelFinding } from "../src/picture_scan.ts";
import { clip, media, project, stubNative } from "./helpers/model.ts";

beforeAll(() => stubNative());

const videoClip = (fields: Record<string, unknown>): VideoClip =>
  clip({ type: "video", track: "v1", start: 0, duration: 300, media: "m1", source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1, ...fields }) as VideoClip;

test("a zoom and its scale keys are capped at what the source resolution holds", () => {
  const p = project("zoom");
  p.media.push(media({ id: "m1", name: "tape", path: "/t.mp4", kind: "video", duration: 60, width: 720, height: 480 }));
  const own = videoClip({
    id: "c1",
    transform: { x: 0, y: 0, scale: 2.5, rotation: 0 },
    keyframes: { scale: [{ frame: 0, value: 2.2, ease: "linear" }, { frame: 100, value: 2.8, ease: "linear" }] },
  });
  p.clips.push(own);
  const most = holds(p, p.media[0]!);
  expect(most).toBeCloseTo(1.368, 3);
  const capped = capZoom(p, own)!;
  expect(capped).toMatchObject({ clip: "c1", media: "m1", to: most });
  expect(own.transform.scale).toBeCloseTo(2.5 * (most / 2.8), 4);
  expect(own.keyframes!.scale!.map((key) => key.value)).toEqual([2.2 * (most / 2.8), 2.8 * (most / 2.8)].map((value) => Math.round(value * 10000) / 10000));
  expect(Math.max(...own.keyframes!.scale!.map((key) => key.value))).toBeCloseTo(most, 4);
  expect(capZoom(p, own)).toBeNull();
});

test("apply_edit_plan caps a zoom it places and reports it", () => {
  const p = project("zoom-plan");
  p.media.push(media({ id: "m1", name: "tape", path: "/t.mp4", kind: "video", duration: 60, width: 720, height: 480 }));
  const result = apply(p, [{ op: "add", clip: { type: "video", track: "v1", start: 0, duration: 300, media: "m1", source_in: 0, transform: { x: 0, y: 0, scale: 2.5, rotation: 0 } } }]);
  const own = p.clips[0] as VideoClip;
  expect(own.transform.scale).toBeCloseTo(holds(p, p.media[0]!), 5);
  expect(result.zoomCapped.map((one) => one.clip)).toEqual([own.id]);
  expect(capZooms(p)).toEqual([]);
});

test("creator-added text ranges catch intro cards and large captions but not small HUD text", () => {
  const ranges = creatorTextRanges({
    0: [{ b: [0.2, 0.32, 0.8, 0.46], t: "MY CASE FILE" }],
    4: [{ b: [0.02, 0.03, 0.16, 0.06], t: "07/08/2021" }],
    20: [{ b: [0.25, 0.78, 0.75, 0.83], t: "I was there" }],
    21: [{ b: [0.25, 0.78, 0.75, 0.83], t: "and I saw it" }],
    30: [{ b: [0.82, 0.82, 0.92, 0.92], t: "LOGO" }],
  });
  expect(ranges.map((one) => [one.from, one.to])).toEqual([[0, 1], [20, 22]]);
  expect(ranges[1]!.text).toContain("I was there");
});

const gray = (value: number, width = 160, height = 90) => new Uint8Array(width * height).fill(value);

test("the pixel scan finds black frames, black rectangles and edge bars", () => {
  const width = 160, height = 90;
  const black = gray(0, width, height);
  const rectangle = gray(180, width, height);
  for (let y = 25; y < 78; y++) for (let x = 30; x < 125; x++) rectangle[y * width + x] = 0;
  const barred = gray(180, width, height);
  for (let y = 0; y < height; y++) for (let x = 0; x < 3; x++) barred[y * width + x] = 0;
  expect(blackArea(rectangle, width, height)!.share).toBeGreaterThan(0.3);
  expect(edgeBar(barred, width, height)).toMatchObject({ side: "left" });
  const frames = [
    { frame: 10, pixels: black, mean: 0, darkShare: 1 },
    { frame: 20, pixels: rectangle, mean: 100, darkShare: 0.4 },
    { frame: 30, pixels: barred, mean: 150, darkShare: 0.02 },
  ];
  const found = scanIssues(frames, width, height, []);
  expect(found.map((one) => one.kind)).toEqual(["rendered_black_frame", "rendered_black_area", "rendered_edge_bar"]);
});

test("the pixel scan finds a one-frame pop but not a cut", () => {
  const width = 160, height = 90;
  const a = gray(100, width, height);
  const b = gray(100, width, height);
  const c = gray(100, width, height);
  for (let y = 20; y < 70; y++) for (let x = 30; x < 100; x++) b[y * width + x] = 230;
  const at = (frame: number, pixels: Uint8Array) => ({ frame, pixels, mean: 100, darkShare: 0 });
  const found = scanIssues([at(0, a), at(1, b), at(2, c)], width, height, [{ frames: [0, 1, 2], graphic: false }]);
  expect(found.map((one) => one.kind)).toEqual(["rendered_frame_pop"]);
  const cut = gray(180, width, height);
  expect(frameDifference(a, cut)).toBeGreaterThan(0.9);
  const cutFound = scanIssues([at(0, a), at(1, b), at(2, cut)], width, height, [{ frames: [0, 1, 2], graphic: false }]);
  expect(cutFound).toEqual([]);
});

test("graphics under full-frame footage and unreadably small text are flagged", () => {
  const p = project("layers");
  p.media.push(media({ id: "m1", name: "footage", path: "/f.mp4", kind: "video", duration: 60, width: 1920, height: 1080 }));
  apply(p, [
    { op: "add", clip: { type: "video", track: "v2", start: 0, duration: 300, media: "m1", source_in: 0, transform: { x: 0, y: 0, scale: 1, rotation: 0 } } },
    { op: "add", clip: { type: "text", track: "v1", start: 0, duration: 120, text: "hidden", style: { size: 18 } } },
  ]);
  const found = timelineIssues(p);
  expect(found.map((one) => one.kind).sort()).toEqual(["graphic_under_footage", "small_text"]);
});

test("sample windows cover the timeline and graphic middles within the scan budget", () => {
  const p = project("samples");
  p.media.push(media({ id: "m1", name: "footage", path: "/f.mp4", kind: "video", duration: 600, width: 1920, height: 1080 }));
  p.media.push(media({ id: "fx", name: "map", path: "/fx.mp4", kind: "video", duration: 10, width: 1920, height: 1080, effect: "map" }));
  apply(p, [
    { op: "add", clip: { type: "video", track: "v1", start: 0, duration: 18000, media: "m1", source_in: 0, transform: { x: 0, y: 0, scale: 1, rotation: 0 } } },
    { op: "add", clip: { type: "video", track: "v2", start: 3000, duration: 300, media: "fx", source_in: 0, transform: { x: 0, y: 0, scale: 1, rotation: 0 } } },
  ]);
  const windows = sampleWindows(p);
  expect(windows.length).toBeLessThanOrEqual(8);
  expect(windows.some((one) => one.graphic && one.frames[1] === 3150)).toBe(true);
});

test("stills sweep picks graphic middles and interval frames, and reports graphic states", () => {
  const swept = sweepPlan(
    {
      settings: { fps: 30 },
      tracks: [{ id: "v1" }, { id: "v2", hidden: true }],
      media: [
        { id: "fx1", effect: "map", effect_key: "old", duration: 10 },
        { id: "fx2", effect: "hidden-card", effect_key: "new", duration: 5 },
        { id: "fx3", effect: "empty-card", effect_key: "new", duration: 0 },
      ],
      clips: [
        { type: "video", track: "v1", start: 0, duration: 9000, media: "m" },
        { type: "video", track: "v1", start: 300, duration: 120, media: "fx1" },
        { type: "video", track: "v2", start: 600, duration: 120, media: "fx2" },
        { type: "video", track: "v1", start: 900, duration: 120, media: "fx3" },
      ],
    },
    [
      { name: "map", key: "new", old: "old" },
      { name: "hidden-card", key: "new", old: "old" },
      { name: "empty-card", key: "new", old: "old" },
    ],
    2,
  );
  expect(swept.times).toContain(0);
  expect(swept.times).toContain(12);
  expect(swept.times).toContain(22);
  expect(swept.graphics).toEqual([
    { name: "empty-card", state: "empty", detail: "its render or clips have no duration" },
    { name: "hidden-card", state: "hidden", detail: "all 1 clip is on hidden tracks" },
  ]);
  expect(timeLabel({ time: 62.5 }, 30)).toBe("1:02.5");
  expect(timeLabel({ frame: 300 }, 30)).toBe("0:10");
});

test("dark source picture compared at the frame is not flagged, while uncovered black stays", async () => {
  const p = project("dark-source");
  p.media.push(media({ id: "m1", name: "night", path: "/night.mp4", kind: "video", duration: 60, width: 1920, height: 1080 }));
  p.clips.push(videoClip({ id: "night", track: "v1", start: 0, duration: 300 }));
  const finding: PixelFinding = { kind: "rendered_black_frame", frame: 100, region: { x0: 0, y0: 0, x1: 1, y1: 1 }, mean: 5, darkShare: 1 };
  const darkReader = async () => ({ pixels: gray(10, 160, 90), width: 160, height: 90 });
  expect(await filterSourceDark(p, [finding], darkReader)).toEqual([]);
  const brightReader = async () => ({ pixels: gray(180, 160, 90), width: 160, height: 90 });
  expect(await filterSourceDark(p, [finding], brightReader)).toEqual([finding]);
  // Shifted partly off-frame, the black edge is not the source's own dark picture: it remains a finding.
  (p.clips[0] as VideoClip).transform = { x: 1000, y: 0, scale: 1, rotation: 0 };
  const edge: PixelFinding = { kind: "rendered_edge_bar", frame: 100, region: { x0: 0, y0: 0, x1: 0.04, y1: 1 }, mean: 4, darkShare: 1, side: "left" };
  expect(await filterSourceDark(p, [edge], darkReader)).toEqual([edge]);
});

test("transition windows, edit edges and cuts at the middle frame are not scanned as defects", () => {
  const p = project("transitions");
  p.media.push(media({ id: "m1", name: "footage", path: "/f.mp4", kind: "video", duration: 60, width: 1920, height: 1080 }));
  p.clips.push(videoClip({ id: "a", track: "v1", start: 0, duration: 100 }));
  p.clips.push(videoClip({ id: "b", track: "v1", start: 100, duration: 150 }));
  const cut: [number, number, number] = [99, 100, 101];
  expect(windowSkipped(p, { frames: cut, graphic: false })).toBe(true);
  const away: [number, number, number] = [149, 150, 151];
  expect(windowSkipped(p, { frames: away, graphic: false })).toBe(false);
  p.clips.push(clip({ id: "dip", type: "solid", name: "Dip", track: "v2", start: 144, duration: 12, fill: [0, 0, 0, 1], opacity: 1, fade_in: 0, fade_out: 0, keyframes: { opacity: [{ frame: 0, value: 0 }, { frame: 6, value: 0.92 }, { frame: 11, value: 0 }] } }));
  expect(windowSkipped(p, { frames: away, graphic: false })).toBe(true);
  expect(windowSkipped(p, { frames: [1, 2, 3], graphic: false })).toBe(true);
});

test("a dissolve or translucent footage over a graphic is not graphic_under_footage", () => {
  const p = project("dissolve-cover");
  p.media.push(media({ id: "m1", name: "footage", path: "/f.mp4", kind: "video", duration: 60, width: 1920, height: 1080 }));
  p.media.push(media({ id: "fx", name: "card", path: "/fx.mp4", kind: "video", duration: 10, width: 1920, height: 1080, effect: "card" }));
  p.clips.push(videoClip({ id: "graphic", track: "v1", start: 0, duration: 100, media: "fx" }));
  p.clips.push(videoClip({ id: "dissolve", track: "v2", start: 20, duration: 12, media: "m1", fade_in: 12 }));
  expect(timelineIssues(p).some((one) => one.kind === "graphic_under_footage")).toBe(false);
  (p.clips[1] as VideoClip).fade_in = 0;
  (p.clips[1] as VideoClip).keyframes = { opacity: [{ frame: 0, value: 0.4, ease: "linear" }, { frame: 11, value: 0.4, ease: "linear" }] };
  expect(timelineIssues(p).some((one) => one.kind === "graphic_under_footage")).toBe(false);
  (p.clips[1] as VideoClip).keyframes = { opacity: [{ frame: 0, value: 1, ease: "linear" }, { frame: 11, value: 1, ease: "linear" }] };
  expect(timelineIssues(p).some((one) => one.kind === "graphic_under_footage")).toBe(true);
});
