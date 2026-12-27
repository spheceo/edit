import { describe, expect, it } from "vitest";

import example from "../../../../crates/edit-server/tests/fixtures/chapters.json";
import { chaptersInSpan, scriptChapters } from "./exporting";
import type { Project, Sections } from "./types";

describe("export", () => {
  // The server makes the finished edit's file before anyone asks (exports/ahead.rs), with the chapters this puts in it:
  // chapters.rs reads the same example.
  it("names the chapters the server does", () => {
    const part = (kind: string, start: number, end: number) => ({ kind, start, end, label: "" });
    const sections = {
      intro: [0, 600],
      intro_splits: 1,
      outro: [2700, 3000],
      parts: [part("intro", 0, 600), part("broll", 600, 750), part("story", 750, 1500), part("broll", 1500, 1650), part("story", 1650, 1700), part("broll", 1700, 1800), part("story", 1800, 2700), part("outro", 2700, 3000)],
    } as unknown as Sections;
    const chapters = chaptersInSpan(scriptChapters(example as unknown as Project, sections), [0, 3000], 30);
    expect(chapters).toEqual([
      { start: 0, title: "Intro" },
      { start: 600, title: "On May 3, 2021, a call came…" },
      { start: 1500, title: "What the officers found" },
      { start: 2700, title: "Outro" },
    ]);
  });

  it("keeps chapters YouTube accepts: from 0:00, at least 10 s apart, within the span", () => {
    const fps = 30;
    const chapters = [
      { start: 0, title: "Intro" },
      { start: 33 * fps, title: "On July 13, 2024, Kent police…" },
      { start: 38 * fps, title: "Too soon" },
      { start: 128 * fps, title: "The man trapped behind the wheel…" },
      { start: 1207 * fps, title: "Outro" },
    ];
    const whole = chaptersInSpan(chapters, [0, 1210 * fps], fps);
    expect(whole.map((chapter) => chapter.title)).toEqual(["Intro", "On July 13, 2024, Kent police…", "The man trapped behind the wheel…"]);
    expect(whole.map((chapter) => Math.round(chapter.start / fps))).toEqual([0, 33, 128]);
    // A span starting mid-chapter opens with that chapter at 0:00.
    const later = chaptersInSpan(chapters, [60 * fps, 300 * fps], fps);
    expect(later.map((chapter) => [Math.round(chapter.start / fps), chapter.title])).toEqual([
      [60, "On July 13, 2024, Kent police…"],
      [128, "The man trapped behind the wheel…"],
    ]);
  });
});
