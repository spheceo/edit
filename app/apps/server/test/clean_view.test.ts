// What of a footage the edit shows, for its clean (#66), and what was made from it (#63): clean_view.ts, and the
// parts of clean.ts that read it.

import { expect, test } from "bun:test";

import { playedUncleaned, unshown, usedRanges } from "../src/clean.ts";
import { coversOf, piecesOf, seenRect, viewsOf, type View } from "../src/clean_view.ts";
import type { CleanDetection } from "../src/native/index.ts";
import type { Project } from "../src/model.ts";
import { stillSource } from "../src/stills.ts";
import { clip, media, project, stubNative } from "./helpers/model.ts";

stubNative();

const footage = (id = "m9") => media({ id, name: `${id}.mp4`, path: `/f/${id}.mp4`, kind: "video", duration: 3600, width: 1920, height: 1080, fps: 30 });
const zoomed = (fields: Record<string, unknown> = {}) => clip({ id: "a", track: "v1", start: 0, duration: 300, type: "video", media: "m9", source_in: 100, transform: { x: 0, y: 76, scale: 1.4, rotation: 0 }, ...fields });

function withClips(...clips: ReturnType<typeof clip>[]): Project {
  const p = project();
  p.media.push(footage("m9"), footage("top"));
  p.clips.push(...clips);
  return p;
}

const near = (rect: number[], want: number[]) => rect.forEach((value, index) => expect(value).toBeCloseTo(want[index]!, 3));

test("a zoomed clip shows the box of its source the renderer draws in the frame, 2% wider each side (mjso6)", () => {
  const p = withClips(zoomed());
  // scale 1.4, y +76 on 1080p: source x 0.143–0.857, y 0.093–0.807 in the frame.
  near(seenRect(p, p.clips[0]!, p.media[0]), [0.1429 - 0.02, 0.0926 - 0.02, 0.8571 + 0.02, 0.8069 + 0.02]);
  // A crop cuts off more of its picture; unzoomed, the whole picture.
  const cropped = withClips(zoomed({ crop: { left: 0.3, right: 0, top: 0, bottom: 0.4 } }));
  near(seenRect(cropped, cropped.clips[0]!, cropped.media[0]), [0.28, 0.0726, 0.8771, 0.62]);
  const plain = withClips(clip({ id: "a", track: "v1", start: 0, duration: 300, type: "video", media: "m9", source_in: 0 }));
  near(seenRect(plain, plain.clips[0]!, plain.media[0]), [0, 0, 1, 1]);
});

test("a framing that moves shows all it passes through; anything not worked out exactly is the whole picture", () => {
  // A push-in from 1.0 to 1.4, 76 px down: the widest is the 1.0's, its bottom 76 px off the frame.
  const push = withClips(zoomed({ keyframes: { scale: [{ frame: 0, value: 1, ease: "in_out" }, { frame: 299, value: 1.4, ease: "in_out" }] } }));
  near(seenRect(push, push.clips[0]!, push.media[0]), [0, 0, 1, 1 - 76 / 1080 + 0.02]);
  const turned = withClips(zoomed({ transform: { x: 0, y: 76, scale: 1.4, rotation: 3 } }));
  expect(seenRect(turned, turned.clips[0]!, turned.media[0])).toEqual([0, 0, 1, 1]);
  const shaken = withClips(zoomed({ transform: { x: 0, y: 76, scale: 1.4, rotation: 0, shake: 6 } }));
  expect(seenRect(shaken, shaken.clips[0]!, shaken.media[0])).toEqual([0, 0, 1, 1]);
  const bezier = withClips(zoomed({ keyframes: { y: [{ frame: 0, value: 76, ease: "in_out", handle_out: { speed: 3, influence: 0.9 } }, { frame: 200, value: 0, ease: "in_out" }] } }));
  expect(seenRect(bezier, bezier.clips[0]!, bezier.media[0])).toEqual([0, 0, 1, 1]);
  const unknownSize = withClips(zoomed());
  unknownSize.media[0]!.width = 0;
  expect(seenRect(unknownSize, unknownSize.clips[0]!, unknownSize.media[0])).toEqual([0, 0, 1, 1]);
});

const subs: CleanDetection = { kind: "subs", id: "subs1", hash: "s1", text: "words", bbox: [200, 920, 1700, 1060], frame: [1920, 1080], pixels: [], spans: [{ start: 100, end: 104, bbox: [200, 920, 1700, 1060] }, { start: 2000, end: 2004, bbox: [200, 930, 1700, 1060] }] };
// Mostly off the top-left corner but for its edge, in the margin: it stays.
const cam: CleanDetection = { kind: "text", id: "text1", hash: "t1", text: "CAM 11", bbox: [40, 20, 260, 115], frame: [1920, 1080], pixels: [], spans: [] };
const corner: CleanDetection = { kind: "text", id: "text2", hash: "t2", text: "REC", bbox: [20, 10, 200, 60], frame: [1920, 1080], pixels: [], spans: [] };
const logo: CleanDetection = { kind: "logo", id: "logo1", hash: "l1", text: "", bbox: [900, 300, 1100, 400], frame: [1920, 1080], pixels: [], spans: [] };

test("what no clip shows is left out of the run and said; what one does stays; the saved options are untouched", () => {
  const p = withClips(zoomed());
  const { views } = viewsOf(p, new Set(["m9"]));
  const notes: string[] = [];
  const asked = { method: "auto" as const, keep: [], custom_regions: [{ bbox: [0.1, 0.85, 0.9, 0.98] as [number, number, number, number] }, { bbox: [0.4, 0.4, 0.6, 0.6] as [number, number, number, number], start: 500, end: 600 }, { bbox: [0.4, 0.4, 0.6, 0.6] as [number, number, number, number], id: "face" }] };
  const run = unshown(asked, [subs, cam, corner, logo], views, { width: 1920, height: 1080 }, notes);
  expect(run.keep).toEqual(["subs1", "text2"]);
  expect(run.custom_regions).toEqual([asked.custom_regions[2]!]);
  expect(asked.keep).toEqual([]);
  expect(notes).toEqual([
    "subs1: not visible in the edit (cropped by zoom), skipped",
    "text2: not visible in the edit (cropped by zoom), skipped",
    "custom1 (0.1,0.85,0.9,0.98): not visible in the edit (cropped by zoom), skipped",
    "custom2 (0.4,0.4,0.6,0.6): not visible in the edit (not on screen where it plays), skipped",
  ]);
  // Seen whole by something made from the footage at the subtitle's second (a still): the subtitle stays in.
  const still: View = { from: 2001, to: 2001.1, rect: [0, 0, 1, 1] };
  expect(unshown(asked, [subs], [...views, still], { width: 1920, height: 1080 }, []).keep).toEqual([]);
});

test("a stretch wholly covered by an opaque full-frame clip above isn't played; a see-through or smaller one hides nothing", () => {
  // m9 plays 100–110 s; top covers its frames 90–210 (3–7 s of it).
  const cover = (fields: Record<string, unknown> = {}) => clip({ id: "t", track: "v2", start: 90, duration: 120, type: "video", media: "top", source_in: 0, ...fields });
  const plain = clip({ id: "a", track: "v1", start: 0, duration: 300, type: "video", media: "m9", source_in: 100 });
  const covered = withClips(plain, cover());
  const pieces = piecesOf(covered, covered.clips[0]!, coversOf(covered));
  expect(pieces.map((one) => [one.from, one.to].map((value) => Math.round(value * 1000) / 1000))).toEqual([[100, 103.033], [106.967, 110]]);
  expect(usedRanges(covered, "m9").map((range) => range.map((value) => Math.round(value * 1000) / 1000))).toEqual([[100, 103.033], [106.967, 110]]);
  for (const fields of [{ opacity: 0.6 }, { transform: { x: 0, y: 0, scale: 0.5, rotation: 0 } }, { crop: { left: 0.1, right: 0, top: 0, bottom: 0 } }, { blend: "screen" }, { keyframes: { opacity: [{ frame: 0, value: 1, ease: "linear" }] } }, { track: "v1", start: 400 }]) {
    const p = withClips(plain, cover(fields));
    expect(usedRanges(p, "m9")).toEqual([[100, 110]]);
  }
  // Its fades show what's beneath.
  const faded = withClips(plain, cover({ fade_in: 30 }));
  expect(usedRanges(faded, "m9")[0]![1]).toBeCloseTo(104.033, 2);
  // A picture may be see-through, and a hidden track hides nothing.
  const image = withClips(plain, cover());
  image.media[1]!.kind = "image";
  expect(usedRanges(image, "m9")).toEqual([[100, 110]]);
  const hidden = withClips(plain, cover());
  hidden.tracks[1]!.hidden = true;
  expect(usedRanges(hidden, "m9")).toEqual([[100, 110]]);
});

test("a cleaned copy's clip covered where it isn't clean isn't footage to clean again until it's uncovered", () => {
  const p = withClips(clip({ id: "a", track: "v1", start: 0, duration: 300, type: "video", media: "c", source_in: 100 }), clip({ id: "t", track: "v2", start: 150, duration: 300, type: "video", media: "top", source_in: 0 }));
  p.media.push({ ...footage("c"), cleaned_from: "m9", cleaned_ranges: [[98, 106]] });
  expect(playedUncleaned(p)).toEqual([]);
  p.clips.pop();
  expect(playedUncleaned(p)).toEqual(["m9"]);
});

test("what was made from a footage is cleaned after what its clips play, and a still's name says where it's from", () => {
  const p = withClips(zoomed());
  expect(usedRanges(p, "m9", [[2000, 2010], [5, 6]])).toEqual([[100, 110], [5, 6], [2000, 2010]]);
  expect(stillSource("Keri Mazzuca freeze 3694.70s from m6.png")).toEqual({ label: "Keri Mazzuca freeze", time: 3694.7, crop: null, from: "m6" });
  expect(stillSource("post 12.00s 10-20-300x200 from m908.png")).toEqual({ label: "post", time: 12, crop: { x: 10, y: 20, width: 300, height: 200 }, from: "m908" });
  // One grabbed before names said: no source.
  expect(stillSource("Keri Mazzuca freeze 3694.70s.png")?.from).toBeNull();
  expect(stillSource("photo.png")).toBeNull();
});
