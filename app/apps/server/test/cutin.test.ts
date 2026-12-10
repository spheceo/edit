// Cut-ins never open on the tail of the shot before their own (#103): the fine
// opening scan finds the cut, shot picking trims past it, and the audit flags one left.

import { expect, test } from "bun:test";

import { openingGlimpseIssues, openingSceneCutInFrames, trimOpeningGlimpses } from "../src/cutin.ts";
import type { Clip } from "../src/model.ts";
import { newProject } from "../src/project.ts";

const SIZE = 64 * 36;

function frame(seed: number): number[] {
  // A textured frame, not a flat one (brightness is taken out before frames are compared).
  return Array.from({ length: SIZE }, (_, index) => (seed + index * 37 + (index % 17) * 11) % 251);
}

test("the opening scan sees a per-frame scene cut inside half a second", () => {
  const frames: number[] = [];
  for (let index = 0; index < 20; index++) frames.push(...frame(index < 10 ? 20 : 180));
  expect(openingSceneCutInFrames(Buffer.from(frames), 30)).toBeCloseTo(10 / 30, 5);
  // The same cut just after the opening window is not a glimpse and doesn't move the shot.
  expect(openingSceneCutInFrames(Buffer.from(frames), 30, 0.2)).toBeNull();
  const steady: number[] = [];
  for (let index = 0; index < 20; index++) steady.push(...frame(20 + (index % 2)));
  expect(openingSceneCutInFrames(Buffer.from(steady), 30)).toBeNull();
});

test("a shot opening on another scene is trimmed past its cut, and one left in is audited", async () => {
  const project = newProject("p", "cut-in", { width: 1920, height: 1080, fps: 30 });
  project.media.push({ id: "m", name: "broll", path: "/missing.mp4", kind: "video", duration: 60, width: 1920, height: 1080, fps: 30, has_audio: true });
  const scan = async () => 0.2;
  const shots = [{ media: "m", source_in: 10, duration: 4 }];
  expect(await trimOpeningGlimpses(project, shots, scan)).toBe(1);
  expect(shots[0]!.source_in).toBeCloseTo(10.233, 5);

  const video = project.tracks.find((track) => track.kind === "video")!.id;
  project.clips.push({ id: "b", track: video, start: 0, duration: 120, color: "blue", fade_in: 0, fade_out: 0, type: "video", media: "m", source_in: 20, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1, name: "B-roll" } as Clip);
  const issues = (await openingGlimpseIssues(project, scan)) as { kind: string; clip: string }[];
  expect(issues).toHaveLength(1);
  expect(issues[0]).toMatchObject({ kind: "broll_opening_glimpse", clip: "b" });
  expect((await openingGlimpseIssues(project, async () => null)) as unknown[]).toEqual([]);
});
test("a B-roll pick is trimmed past a leading creator title card, and one with creator text later is refused", async () => {
  const project = newProject("p", "creator-text", { width: 1920, height: 1080, fps: 30 });
  project.media.push({ id: "m", name: "upload", path: "/missing.mp4", kind: "video", duration: 60, width: 1920, height: 1080, fps: 30, has_audio: true });
  const noCut = async () => null;
  const leading = async () => ({ from: 10, to: 11, text: "MY INTRO" });
  const shots = [{ media: "m", source_in: 10, duration: 4 }];
  expect(await trimOpeningGlimpses(project, shots, noCut, leading)).toBe(1);
  expect(shots[0]!.source_in).toBeCloseTo(11.1, 5);
  const later = async () => ({ from: 12, to: 13, text: "typed by the uploader" });
  await expect(trimOpeningGlimpses(project, [{ media: "m", source_in: 10, duration: 4 }], noCut, later)).rejects.toThrow("uploader's own text");
});
