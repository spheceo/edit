import { expect, test } from "vitest";
import { bandsOf } from "../review";
import type { ReviewNote } from "../types";

test("done notes band what changed; open ones their words; replies nothing", () => {
  const note = (over: Partial<ReviewNote>): ReviewNote => ({
    id: "n",
    reviewId: "r",
    version: 1,
    anchor: { kind: "text", blockId: "p1", start: 0, end: 2, quote: "He" },
    text: "Cut",
    author: "Ana",
    status: "open",
    changedRanges: [],
    attempted: false,
    createdAt: 0,
    updatedAt: 0,
    ...over,
  });
  const bands = bandsOf([
    note({ id: "a" }),
    note({ id: "b", status: "done", changedRanges: [{ blockId: "p2", start: 3, end: 8 }] }),
    note({ id: "c", parentId: "a" }),
  ]);
  expect(bands.get("p1")).toEqual([{ start: 0, end: 2, notes: ["a"], kind: "open" }]);
  expect(bands.get("p2")).toEqual([{ start: 3, end: 8, notes: ["b"], kind: "fix" }]);
});
