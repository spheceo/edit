import { expect, test } from "bun:test";

import type { Part } from "@edit/types/script";

import { changed, editorLines, range, type Block } from "../../src/script/blocks.ts";
import { parseTime } from "../../src/script/paragraphs.ts";

const block = (id: string, text: string): Block => ({ id, kind: "narration", text });

test("marks the words that changed", () => {
  expect(changed([block("a", "He said he was home all night.")], [block("a", "He swore he was home all night.")])).toEqual([{ blockId: "a", start: 3, end: 8 }]);
});

test("marks a new block whole and a removed one where it was", () => {
  const ranges = changed([block("a", "One."), block("b", "Two."), block("c", "Three.")], [block("a", "One."), block("c", "Three."), block("d", "Four.")]);
  expect(ranges).toContainEqual({ blockId: "d", start: 0, end: 5 });
  expect(ranges).toContainEqual({ blockId: "c", start: 0, end: 0 });
  expect(ranges).toHaveLength(2);
});

test("marks words taken out with an empty range", () => {
  expect(changed([block("a", "He was at the old home.")], [block("a", "He was at home.")])).toEqual([{ blockId: "a", start: 10, end: 10 }]);
  // "was," became "was": that word changed.
  expect(changed([block("a", "He was, he said, at home.")], [block("a", "He was at home.")])).toEqual([{ blockId: "a", start: 3, end: 6 }]);
});

test("counts offsets as JavaScript does", () => {
  // "é" is one unit, "😀" two.
  expect(changed([block("a", "😀 café old")], [block("a", "😀 café new")])).toEqual([{ blockId: "a", start: 8, end: 11 }]);
});

test("prints ranges as the Doc does", () => {
  const parts: Part[] = [
    { title: "One", startMs: 0, durationMs: 60_000, audio: false },
    { title: "Two", startMs: 60_000, durationMs: 60_000, audio: true },
  ];
  expect(range(5_400, 20_900, [])).toBe("0:05–0:20");
  expect(range(65_000, 90_000, parts)).toBe("Audio 0:05–0:30");
  expect(range(3_725_000, 3_730_000, [])).toBe("1:02:05–1:02:10");
});

test("every note for the editor goes to Edit", () => {
  const note = "Find, under 'streamed with Kanye West': clip of him introducing Kanye\nedit: a blue waveform under the call\n";
  expect(editorLines([note])).toEqual(["edit: Find, under 'streamed with Kanye West': clip of him introducing Kanye", "edit: a blue waveform under the call"]);
});

test("reads times", () => {
  expect(parseTime("1:43")).toBe(103_000);
  expect(parseTime("01:43.5")).toBe(103_500);
  expect(parseTime("1:00:00")).toBe(3_600_000);
  expect(parseTime("19.00")).toBeNull();
  expect(parseTime("1:7")).toBeNull();
  expect(parseTime("1:75")).toBeNull();
});
