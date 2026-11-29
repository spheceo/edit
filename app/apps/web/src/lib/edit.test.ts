import { produce } from "immer";
import { describe, expect, it } from "vitest";

import { presetHandles, sample, segmentSpeed, validateProject } from "./edit";
import type { Clip, Keyframe, Project } from "./types";

const video = (id: string, start: number, duration: number, extra: Partial<Clip> = {}): Clip =>
  ({
    id,
    track: "v1",
    start,
    duration,
    color: "blue",
    fade_in: 0,
    fade_out: 0,
    type: "video",
    media: "m1",
    source_in: 0,
    speed: 1,
    transform: { x: 0, y: 0, scale: 1, rotation: 0 },
    opacity: 1,
    ...extra,
  }) as Clip;

function project(clips: Clip[]): Project {
  return {
    version: 1,
    id: "p",
    name: "t",
    style: "bodycam",
    settings: { width: 1920, height: 1080, fps: 30 },
    media: [{ id: "m1", name: "a.mp4", path: "/a.mp4", kind: "video", duration: 100, width: 1920, height: 1080, fps: 30, has_audio: true }],
    tracks: [
      { id: "v1", kind: "video", hidden: false, muted: false, locked: false },
      { id: "v2", kind: "video", hidden: false, muted: false, locked: false },
      { id: "a1", kind: "audio", hidden: false, muted: false, locked: false },
    ],
    clips,
    next_id: 10,
  };
}

it("takes every script file edit-core takes: Drive, YouTube, a post, a finished video, a shared master", () => {
  const files = ["1H9hY3w4LjzWlSAqY8hfp3I5Ft5PP0X9Y", "youtube:MeT7tyZqfiw", "post:aHR0cHM6Ly93d3cuaW5zdGFncmFtLmNvbS9wL0RVNnE5V2VFalJYLw", "feedback:9YYjQzHWrP9lh4nJWSs8DA", "review:p1793003918016-1/8", `sha256:${"a".repeat(64)}`];
  for (const file of files) {
    const p = project([]);
    p.script = { source: null, blocks: [{ kind: "footage", url: "", file, start: 1, end: 2, label: "" }] } as unknown as Project["script"];
    expect(validateProject(p), file).toBeNull();
  }
  for (const file of ["post:https://x.com/a", "post:", "../x", "youtube:short"]) {
    const p = project([]);
    p.script = { source: null, blocks: [{ kind: "footage", url: "", file, start: 1, end: 2, label: "" }] } as unknown as Project["script"];
    expect(validateProject(p), file).not.toBeNull();
  }
});

describe("timeline operations", () => {
  it("validation catches overlaps", () => {
    const base = project([video("a", 0, 30), video("b", 40, 30)]);
    expect(validateProject(base)).toBeNull();
    const broken = produce(base, (draft) => void (draft.clips[0].duration = 50));
    expect(validateProject(broken)).toMatch(/overlap/);
  });
});

describe("one colour per person (edit-core's validate_people)", () => {
  const cast = (color: string, clipColor: [number, number, number, number], role = "officer") =>
    ({
      ...project([{ id: "t1", track: "v1", type: "text", text: "Hi", start: 0, duration: 10, fade_in: 0, fade_out: 0, person: "p1", style: { color: clipColor } } as unknown as Clip]),
      people: [{ id: "p1", name: "Officer", label: "Officer", role, color, names: [] }],
    }) as unknown as Project;
  it("refuses a white person and a clip out of its person's colour", () => {
    expect(validateProject(cast("#3366ff", [0.2, 0.4, 1, 1]))).toBeNull();
    expect(validateProject(cast("#ffffff", [1, 1, 1, 1]))).toContain("can't be white");
    expect(validateProject(cast("#eeeeee", [0.933, 0.933, 0.933, 1]))).toContain("can't be white");
    expect(validateProject(cast("#3366ff", [1, 0, 0, 1]))).toContain("recolour the person");
    const nobody = cast("#3366ff", [0.2, 0.4, 1, 1]);
    nobody.people = [];
    expect(validateProject(nobody)).toContain("isn't in the cast");
  });
  it("lets a bystander, a witness or a source's narrator be white, as edit-core does (Mom Leaves 5 Kids' bystander, the Cop video's news reporter)", () => {
    expect(validateProject(cast("#f3ecdf", [0.953, 0.925, 0.875, 1], "bystander"))).toBeNull();
    expect(validateProject(cast("#ffffff", [1, 1, 1, 1], "witness"))).toBeNull();
    expect(validateProject(cast("#ffffff", [1, 1, 1, 1], "narrator"))).toBeNull();
    expect(validateProject(cast("#f3ecdf", [0.953, 0.925, 0.875, 1], "suspect"))).toContain("only a bystander's, a witness's or a narrator's");
  });
});

describe("keyframe curves (mirrors edit-core eval tests)", () => {
  const key = (frame: number, value: number, ease: Keyframe["ease"], extra: Partial<Keyframe> = {}): Keyframe => ({ frame, value, ease, ...extra });

  it("follows the presets", () => {
    expect(sample([key(0, 0, "linear"), key(30, 90, "linear")], 10)).toBeCloseTo(30, 2);
    expect(sample([key(0, 0, "in_out"), key(30, 100, "linear")], 15)).toBeCloseTo(50, 2);
    expect(sample([key(0, 0, "hold"), key(10, 10, "linear")], 9)).toBe(0);
    expect(segmentSpeed(key(0, 0, "linear"), key(20, 100, "linear"), 7)).toBeCloseTo(5, 3);
  });

  it("lets handles shape a segment", () => {
    const fast = [key(0, 0, "linear", { handle_out: { speed: 10, influence: 0.3 } }), key(20, 100, "linear", { handle_in: { speed: 0, influence: 0.5 } })];
    expect(sample(fast, 4)!).toBeGreaterThan(30);
    expect(segmentSpeed(fast[0], fast[1], 0.001)).toBeCloseTo(10, 1);
    expect(segmentSpeed(fast[0], fast[1], 19.999)).toBeCloseTo(0, 1);
    // Explicit handles equal to a preset's give the preset's curve.
    const [out, inn] = presetHandles("in_out", 5);
    const explicit = [key(0, 0, "in_out", { handle_out: out }), key(20, 100, "linear", { handle_in: inn })];
    const preset = [key(0, 0, "in_out"), key(20, 100, "linear")];
    for (const frame of [2, 7, 13, 18]) expect(sample(explicit, frame)).toBeCloseTo(sample(preset, frame)!, 4);
  });
});
