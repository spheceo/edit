import type { ExportStep } from "@edit/types/export_steps";
import { describe, expect, it } from "vitest";

import { aboutLeft, leftWords, rowsOf } from "./export-steps";

const graphic = (state: ExportStep["state"], label: string, left: number | null, over: Partial<ExportStep> = {}): ExportStep => ({ kind: "graphic", state, label, progress: state === "current" ? 0.92 : null, left_s: left, ...over });
const rest = (state: ExportStep["state"], left: number | null): ExportStep[] => [
  { kind: "video", state, label: "1:48:29", progress: state === "current" ? 0.4 : null, left_s: left },
  { kind: "save", state: "waiting", label: "~/Downloads/Edit", progress: null, left_s: 0 },
];
/** Design B's example: five graphics, two done, the third drawing, two to come. */
const FIVE: ExportStep[] = [graphic("done", "0:12", 0), graphic("done", "5:40", 0), graphic("current", "41:12", 4, { what: "map" }), graphic("waiting", "50:02", 15), graphic("waiting", "1:02:10", 25), ...rest("waiting", 180)];

describe("an export's steps as rows", () => {
  // The one under way says its time left beside its percent (Sphe, Nov 21: "I have no idea of progress").
  it("folds the done graphics and those to come, names the one under way by its place with its percent and time left, and times the rest", () => {
    expect(rowsOf(FIVE).map((row) => [row.state, row.text, row.right])).toEqual([
      ["done", "Graphics 1–2", "done"],
      ["current", "Graphic 3 of 5 · the map at 41:12", "92% · a moment"],
      ["waiting", "Graphics 4–5", "~40 s"],
      ["waiting", "Video · 1:48:29", "~3 min"],
      ["waiting", "Save to ~/Downloads/Edit", "a moment"],
    ]);
  });

  it("says a lone graphic by what and where it is, and a time only with a basis for all of a row", () => {
    const one = rowsOf([graphic("current", "0:40", null, { what: "map", progress: 0.1 }), ...rest("waiting", null)]);
    expect(one.map((row) => [row.text, row.right])).toEqual([
      ["The map at 0:40", "10%"],
      ["Video · 1:48:29", null],
      ["Save to ~/Downloads/Edit", "a moment"],
    ]);
    expect(rowsOf([graphic("current", "0:10", 3), graphic("waiting", "0:20", 10), graphic("waiting", "0:30", null)])[1]!.right).toBeNull();
  });

  // Only what was measured (Nov 21): a done step's time where its start and end were seen, else "done"; one under way
  // with no percent its time so far; never a number made up.
  it("says a done step's time and a running step's time so far when the server measured them, and nothing it didn't", async () => {
    const { tookWords } = await import("./export-steps");
    const share: ExportStep[] = [
      { kind: "video", state: "done", label: "37:32", progress: null, left_s: 0, took_s: 408 },
      { kind: "copy", state: "current", label: "", progress: null, left_s: 50, elapsed_s: 65 },
      { kind: "upload", state: "waiting", label: "", progress: null, left_s: 30 },
    ];
    expect(rowsOf(share).map((row) => row.right)).toEqual(["6 min 48 s", "1 min 5 s so far", "~30 s"]);
    expect(rowsOf([{ ...share[0]!, took_s: undefined }, { ...share[1]!, elapsed_s: undefined }, share[2]!]).map((row) => row.right)).toEqual(["done", "~50 s", "~30 s"]);
    expect([52, 60, 408, 3725].map(tookWords)).toEqual(["52 s", "1 min", "6 min 48 s", "1 h 2 min"]);
  });

  it("lays out a share's steps: the review copy and the upload in place of the save", () => {
    const share: ExportStep[] = [
      { kind: "video", state: "done", label: "12:04", progress: null, left_s: 0 },
      { kind: "copy", state: "current", label: "", progress: null, left_s: 20 },
      { kind: "upload", state: "waiting", label: "", progress: null, left_s: 95 },
    ];
    expect(rowsOf(share).map((row) => [row.state, row.text, row.right])).toEqual([
      ["done", "Video · 12:04", "done"],
      ["current", "Review copy", "~20 s"],
      ["waiting", "Upload to the review link", "~2 min"],
    ]);
  });

  it("says times plainly and never below nothing", () => {
    expect([leftWords(null), leftWords(4), leftWords(38), leftWords(170), leftWords(5 * 3600 + 20 * 60)]).toEqual([null, "a moment", "~40 s", "~3 min", "~5 h 20 min"]);
    expect([aboutLeft(240), aboutLeft(42), aboutLeft(3), aboutLeft(null)]).toEqual(["About 4 min left", "About 40 s left", "Almost done", null]);
  });
});
