// What's on screen in a first pass that the team had to fix by hand (Dec 5,
// #101): the video's own title starred like a swear ("COPS WENT BERSERK ON
// A****** PARENTS"), and a dip into the date title that went fully black for
// a frame, which reads as a dropped frame, and captions that slip off an edge
// as they rise in, turn or push.

import { beforeAll, expect, test } from "bun:test";

import { apply, DIP_DEEPEST } from "../src/edit_plan.ts";
import { unstarredIn } from "../src/house_words_pass.ts";
import type { TextClip } from "../src/model.ts";
import { isVideoTitle, starOnScreen } from "../src/subtitles.ts";
import { textOffFrame } from "../src/text_frame.ts";
import { clip, media, project as newProject, stubNative } from "./helpers/model.ts";

beforeAll(() => stubNative());

const TITLE = "Cops Went Berserk on Abusive Parents";

test("the video's own title is never starred on screen; a line that only shares a word with it is", () => {
  const p = newProject(TITLE);
  p.clips.push(clip({ id: "card", type: "text", name: "Title", track: "v2", start: 0, duration: 90, text: "COPS WENT BERSERK ON ABUSIVE PARENTS" }));
  p.clips.push(clip({ id: "line", type: "text", name: "Subtitle · Officer", track: "v2", start: 100, duration: 60, text: "That's abusive." }));
  starOnScreen(p, 0, 1000, false);
  const text = (id: string) => (p.clips.find((one) => one.id === id) as TextClip).text;
  expect(text("card")).toBe("COPS WENT BERSERK ON ABUSIVE PARENTS");
  expect(text("line")).not.toContain("abusive");
});

test("a title is the whole of it, or most of it; never a few of its words", () => {
  expect(isVideoTitle(TITLE, "COPS WENT BERSERK ON ABUSIVE PARENTS")).toBe(true);
  expect(isVideoTitle(TITLE, "Cops went berserk on abusive parents!")).toBe(true);
  expect(isVideoTitle(TITLE, "WENT BERSERK ON ABUSIVE PARENTS")).toBe(true);
  expect(isVideoTitle(TITLE, "abusive parents")).toBe(false);
  expect(isVideoTitle("Dead", "Dead")).toBe(false);
});

test("a graphic's code showing the title isn't told to star it; its other words are", () => {
  const code = `<div class="title">COPS WENT BERSERK ON ABUSIVE PARENTS</div><div>he was abusive</div>`;
  expect(unstarredIn(code, [], TITLE)).toEqual(unstarredIn(`<div>he was abusive</div>`));
  expect(unstarredIn(code, [], TITLE).length).toBeGreaterThan(0);
  expect(unstarredIn(`<div>COPS WENT BERSERK ON ABUSIVE PARENTS</div>`, [], TITLE)).toEqual([]);
  expect(unstarredIn(`<div>COPS WENT BERSERK ON ABUSIVE PARENTS</div>`).length).toBeGreaterThan(0);
});

test("a dip gets nearly black at its middle, never all the way", () => {
  const p = newProject("dip");
  p.media.push(media({ id: "f", name: "f.mp4", path: "/f.mp4", kind: "video", duration: 600, width: 1920, height: 1080 }));
  p.clips.push(clip({ id: "footage", type: "video", media: "f", track: "v1", start: 0, duration: 900, source_in: 0 }));
  apply(p, [{ op: "transition", kind: "dip", at: 300 }]);
  const keys = p.clips.find((one) => one.name === "Dip")!.keyframes!.opacity!;
  expect(Math.max(...keys.map((key) => key.value))).toBe(DIP_DEEPEST);
  expect(DIP_DEEPEST).toBeLessThan(1);
});

test("a caption that rises in or turns past the frame's edge is said; one inside it all the way isn't", () => {
  const p = newProject("edges");
  const caption = (id: string, y: number, extra: Record<string, unknown> = {}) =>
    clip({ id, type: "text", name: `Caption · ${id}`, track: "v2", start: 0, duration: 90, text: "AND HOLD YOU DOWN", style: { size: 70 }, transform: { x: 0, y, scale: 1, rotation: 0 }, ...extra });
  // Resting 500 px below the middle (its bottom at the frame's edge): inside. Rising in from 25 px lower: past it.
  p.clips.push(caption("still", 500), caption("rises", 500, { animation: { preset: "rise", duration: 12, stagger: 2 } }));
  // Low in the frame and turned 20°: its corner past the bottom edge, where it sat inside unturned.
  p.clips.push(caption("turned", 470, { transform: { x: 0, y: 470, scale: 1, rotation: 20 } }));
  // Pushed in by its own scale keys until it no longer fits across.
  p.clips.push(caption("pushed", 0, { keyframes: { scale: [{ frame: 0, value: 1, ease: "linear" }, { frame: 89, value: 3, ease: "linear" }] } }));
  const found = textOffFrame(p).map((one) => [one.clip, one.edge]);
  expect(found).toEqual([
    ["rises", "bottom"],
    ["turned", "bottom"],
    ["pushed", "left"],
  ]);
});
