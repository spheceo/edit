// blur_size.ts's tests (#79): czs45's subtitle bands 1,100–2,473 px wide over 900 px subtitles, and zegcy's frame almost
// wholly blurred, are flagged by the audit; a band sized to its subtitles, a logo's box and a whole-frame backdrop
// blur aren't.

import { expect, test } from "bun:test";

import { blurSizeIssues } from "../src/blur_size.ts";
import type { Project } from "../src/model.ts";
import { fixtureHome } from "./helpers/home.ts";
import { clip } from "./helpers/model.ts";

const SETTINGS = { width: 1920, height: 1080, fps: 30 };

const blur = (project: Project, id: string, start: number, box: { x: number; y: number; width: number; height: number } | null) =>
  clip({
    id,
    type: "adjustment",
    track: project.tracks[1]!.id,
    name: `Logo blur · ${id}`,
    start,
    duration: 60,
    blur: { radius: 30, shape: "rect", ...(box ?? {}) },
  });

test("a blur far bigger than what it hides, and a stretch mostly blurred, are flagged; sized ones aren't", () => {
  const { store, cleanup } = fixtureHome("blur-size");
  try {
    const project = structuredClone(store.createAs("Cuffed", "bodycam", SETTINGS).project) as Project;
    {
      // Sized: a subtitle band for 900×150 subtitles, a corner logo, and a backdrop blur behind a card.
      project.clips.push(blur(project, "band", 0, { x: 0, y: 380, width: 1000, height: 180 }));
      project.clips.push(blur(project, "logo", 0, { x: 760, y: -440, width: 260, height: 110 }));
      project.clips.push(blur(project, "backdrop", 0, null));
    }
    expect(blurSizeIssues(project)).toEqual([]);

    {
      // Case 4's band: 2,473 × 540 px.
      project.clips.push(blur(project, "wide", 100, { x: 0, y: 270, width: 2473, height: 540 }));
      // Logo boxes stacked over most of one stretch.
      for (let k = 0; k < 6; k++) project.clips.push(blur(project, `stack${k}`, 300, { x: -700 + k * 280, y: 0, width: 300, height: 700 }));
    }
    const issues = blurSizeIssues(project);
    expect(issues.filter((one) => one.kind === "blur_too_big").map((one) => (one as { clip: string }).clip)).toEqual(["wide", "stack0", "stack1", "stack2", "stack3", "stack4", "stack5"]);
    const heavy = issues.filter((one) => one.kind === "blur_heavy");
    expect(heavy).toMatchObject([
      { start: 100, end: 160 },
      { start: 300, end: 360 },
    ]);
  } finally {
    cleanup();
  }
});
