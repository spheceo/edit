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

test("a logo or label blur over a detected face, or over our own graphic underneath, is flagged; a face-purpose cover isn't", () => {
  const { store, native, cleanup } = fixtureHome("blur-overlaps");
  try {
    const project = structuredClone(store.createAs("Cuffed", "bodycam", SETTINGS).project) as Project;
    project.media.push({ id: "m", name: "bodycam.mp4", path: "/bodycam.mp4", kind: "video", duration: 60, width: 1920, height: 1080, fps: 30, has_audio: true });
    project.clips.push(
      clip({ id: "footage", type: "video", track: project.tracks[0]!.id, start: 0, duration: 300, media: "m", source_in: 0, speed: 1 }),
      blur(project, "mark", 0, { x: 0, y: -54, width: 260, height: 220 }),
    );
    // The face is centred there at every half-second sample the clip plays.
    native.facesCached = () => Object.fromEntries(Array.from({ length: 24 }, (_, index) => [index, [[0.45, 0.3, 0.55, 0.45]]]));
    const found = blurSizeIssues(project);
    expect(found.filter((one) => one.kind === "blur_over_face")).toMatchObject([{ clip: "mark", over: "footage" }]);

    // Explicitly a face cover: not a logo/label overlap.
    const faceCover = project.clips.find((one) => one.id === "mark")!;
    if (faceCover.type === "adjustment") faceCover.blur!.purpose = "face";
    expect(blurSizeIssues(project).filter((one) => one.kind === "blur_over_face")).toEqual([]);

    // Our text underneath a label cover is flagged; the same text above it is not.
    if (faceCover.type === "adjustment") faceCover.blur!.purpose = "label";
    project.clips.push(
      clip({
        id: "words", type: "text", track: project.tracks[0]!.id, start: 0, duration: 300, text: "THE HOUSE", transform: { x: 0, y: -54, scale: 1, rotation: 0 },
        style: { font: "Geist", weight: 700, size: 72, color: [1, 1, 1, 1] },
      }),
    );
    expect(blurSizeIssues(project).filter((one) => one.kind === "blur_over_graphic")).toMatchObject([{ clip: "mark", over: "words" }]);
    const words = project.clips.find((one) => one.id === "words")!;
    words.track = project.tracks[2]!.id;
    const mark = project.clips.find((one) => one.id === "mark")!;
    mark.track = project.tracks[1]!.id;
    expect(blurSizeIssues(project).filter((one) => one.kind === "blur_over_graphic")).toEqual([]);
  } finally {
    cleanup();
  }
});

test("blur checks read only overlapping sources once per audit, including missing detections", () => {
  const { store, native, cleanup } = fixtureHome("blur-reads");
  try {
    const project = structuredClone(store.createAs("Cuffed", "bodycam", SETTINGS).project) as Project;
    const reads: string[] = [];
    native.facesCached = (path) => {
      reads.push(path);
      return reads.length === 1 ? null : { 0: [[0.45, 0.3, 0.55, 0.45]] };
    };
    for (const id of ["before", "under"]) {
      project.media.push({ id, name: id, path: "/" + id, kind: "video", duration: 60, width: 1920, height: 1080, fps: 30, has_audio: true });
    }
    for (const start of [0, 60, 90]) {
      project.clips.push(clip({ id: "v" + start, type: "video", track: project.tracks[0]!.id, start, duration: start === 0 ? 60 : 30, media: start === 0 ? "before" : "under", source_in: 0, speed: 1 }));
    }
    project.clips.push(blur(project, "mark", 60, { x: 0, y: -54, width: 260, height: 220 }));
    expect(blurSizeIssues(project)).toEqual([]);
    expect(reads).toEqual(["/under"]);
    expect(blurSizeIssues(project)).toMatchObject([{ kind: "blur_over_face", over: "v60" }]);
    expect(reads).toEqual(["/under", "/under"]);
  } finally {
    cleanup();
  }
});

test("full-frame ellipse blur is flagged because it leaves corners sharp (#199)", () => {
  const { store, cleanup } = fixtureHome("blur-full-ellipse");
  try {
    const project = structuredClone(store.createAs("Cuffed", "bodycam", SETTINGS).project) as Project;
    project.clips.push(
      clip({
        id: "bg-oval",
        type: "adjustment",
        track: project.tracks[1]!.id,
        name: "Card BG",
        start: 0,
        duration: 60,
        blur: { radius: 24, shape: "ellipse", x: 0, y: 0, width: 1920, height: 1080 },
      }),
      clip({
        id: "bg-rect",
        type: "adjustment",
        track: project.tracks[1]!.id,
        name: "Card BG rect",
        start: 100,
        duration: 60,
        blur: { radius: 24, shape: "rect", x: 0, y: 0, width: 1920, height: 1080 },
      }),
    );
    const issues = blurSizeIssues(project);
    expect(issues).toMatchObject([{ kind: "blur_too_big", clip: "bg-oval" }]);
    expect(issues[0]!.fix).toContain('shape: "rect"');
  } finally {
    cleanup();
  }
});

test("logo/label blur leaving a gap at a footage edge (#198) or sitting over already-cleaned footage (#178) is flagged", () => {
  const { store, cleanup } = fixtureHome("blur-edge-and-cleaned");
  try {
    const project = structuredClone(store.createAs("Cuffed", "bodycam", SETTINGS).project) as Project;
    project.media.push(
      { id: "raw", name: "raw.mp4", path: "/raw.mp4", kind: "video", duration: 60, width: 1920, height: 1080, fps: 30, has_audio: true },
      { id: "clean", name: "clean.mp4", path: "/clean.mp4", kind: "video", duration: 60, width: 1920, height: 1080, fps: 30, has_audio: true, cleaned_from: "raw", cleaned_ranges: [[0, 60]] },
    );
    project.clips.push(
      // Footage clip starts at 100 and ends at 400; blur starts 15 frames late (e.g. after a cut-in glitch transition) and ends 10 frames early.
      clip({ id: "v-raw", type: "video", track: project.tracks[0]!.id, start: 100, duration: 300, media: "raw", source_in: 0, speed: 1 }),
      clip({ id: "b-gap", type: "adjustment", track: project.tracks[1]!.id, name: "Text blur", start: 115, duration: 275, blur: { radius: 24, shape: "rect", x: 0, y: 380, width: 800, height: 120, purpose: "label" } }),
      // Footage already cleaned by clean_footage, with a redundant Text blur left over it.
      clip({ id: "v-clean", type: "video", track: project.tracks[0]!.id, start: 500, duration: 200, media: "clean", source_in: 0, speed: 1 }),
      clip({ id: "b-clean", type: "adjustment", track: project.tracks[1]!.id, name: "Text blur", start: 500, duration: 200, blur: { radius: 24, shape: "rect", x: 0, y: 380, width: 800, height: 120, purpose: "label" } }),
    );
    const issues = blurSizeIssues(project);
    expect(issues.filter((i) => i.kind === "blur_edge_gap")).toMatchObject([
      { kind: "blur_edge_gap", clip: "b-gap", over: "v-raw", side: "in", start: 100, end: 115 },
      { kind: "blur_edge_gap", clip: "b-gap", over: "v-raw", side: "out", start: 390, end: 400 },
    ]);
    expect(issues.filter((i) => i.kind === "blur_over_cleaned")).toMatchObject([
      { kind: "blur_over_cleaned", clip: "b-clean", over: "v-clean", start: 500 },
    ]);
  } finally {
    cleanup();
  }
});
