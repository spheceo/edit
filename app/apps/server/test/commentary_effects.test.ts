// The team's named effects on N3on's v1 (M, Oct 26): the player pull-back, the counter, the clean text pop.

import { expect, test } from "bun:test";
import { counter, player, text } from "../src/commentary_graphics.ts";
import { clip, media, project } from "./helpers/model.ts";

test("the full-screen video pulls back into the YouTube page as one camera, still playing", () => {
  const p = project("player");
  p.media.push(media({ id: "v", name: "V", kind: "video", path: "/v.mp4", duration: 60, width: 1920, height: 1080, has_audio: false }));
  p.clips.push(clip({ id: "full", type: "video", media: "v", track: "v1", start: 0, duration: 200 }));
  const made = player(p, { clip: "full", at: 30, title: "N3ON X YE - DONDA 2 RELEASE", channel: "N3ON", subscribers: "1.2M" });
  const v = p.clips.find((c) => c.id === "full")!;
  const scale = v.keyframes!.scale!;
  // Full frame until the pull-back, down to the player's size, and smoothly back to full frame by its end.
  expect(scale[0]!.value).toBeCloseTo(1);
  expect(Math.min(...scale.map((k) => k.value))).toBeLessThan(0.7);
  expect(scale.at(-1)!.value).toBeCloseTo(1);
  expect(scale.at(-1)!.frame).toBe(199);
  // back: false holds the page to the cut.
  const held = project("held");
  held.media.push(media({ id: "v", name: "V", kind: "video", path: "/v.mp4", duration: 60, width: 1920, height: 1080, has_audio: false }));
  held.clips.push(clip({ id: "full", type: "video", media: "v", track: "v1", start: 0, duration: 200 }));
  player(held, { clip: "full", at: 30, title: "t", channel: "c", back: false });
  expect(held.clips.find((c) => c.id === "full")!.keyframes!.scale!.at(-1)!.value).toBeLessThan(0.7);
  expect((made.clips as string[]).length).toBeGreaterThan(3);
  expect(() => player(p, { clip: "full", at: 195, title: "t", channel: "c" })).toThrow("inside the clip");
});

test("a counter climbs fast and lands on its number", () => {
  const p = project("count");
  const made = counter(p, { start: 0, end: 90, from: 57, to: 35632, frames: 40 }).clips as string[];
  const texts = made.map((id) => p.clips.find((c) => c.id === id)!).map((c) => (c.type === "text" ? c.text : ""));
  expect(texts[0]).toBe("57");
  expect(texts.at(-1)).toBe("35,632");
});

test("a phrase pops up whole, after the blur behind it, its red piece scaling about the phrase's middle", () => {
  const p = project("pop");
  const made = text(p, { text: "MOST HATED", red: ["HATED"], blur: true, start: 0, end: 90 }).clips as string[];
  const words = made.map((id) => p.clips.find((c) => c.id === id)!).filter((c) => c.type === "text");
  expect(words.every((c) => c.start === 5)).toBe(true);
  const [most, hated] = words;
  // Both start pulled in toward the middle and spread to their places together.
  expect(most!.keyframes!.x![0]!.value).toBeGreaterThan(most!.type === "text" ? most!.transform.x : 0);
  expect(hated!.keyframes!.x![0]!.value).toBeLessThan(hated!.type === "text" ? hated!.transform.x : 0);
});
