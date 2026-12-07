// track_region's purpose and lost-stretch metadata (#102): a tracked face cover says what it is for, a logo cover is
// capped at the audit's sane size, and the frames the tracker lost stay on the clip for the audit instead of only in
// the tool's reply.

import { expect, test } from "bun:test";

import { followRegion } from "../src/captions.ts";
import { clipFrom } from "../src/clips.ts";
import type { Clip, Project } from "../src/model.ts";
import { fixtureHome } from "./helpers/home.ts";
import { clip } from "./helpers/model.ts";

const SETTINGS = { width: 1920, height: 1080, fps: 30 };

async function setup(name: string) {
  const fixture = fixtureHome(name);
  const id = fixture.store.create("p", SETTINGS).project.id;
  await fixture.store.update(id, "test", (project: Project) => {
    project.media.push({ id: "m", name: "bodycam.mp4", path: "/bodycam.mp4", kind: "video", duration: 60, width: 1920, height: 1080, fps: 30, has_audio: true });
    project.clips.push(
      clip({ id: "f", type: "video", track: "v1", start: 0, duration: 300, media: "m", source_in: 0, speed: 1 }),
      clip({ id: "b", type: "adjustment", track: "v2", start: 0, duration: 300, blur: { radius: 0 } }),
    );
  });
  fixture.native.trackAnchors = async () => ({
    samples: [1, 2, 3, 4].map((time) => ({ time, x: 960, y: 540, width: 100, height: 120 })),
    lost: [[4, 5], [2, 4]],
    cuts: [],
  });
  return { ...fixture, id };
}

test("track_region writes a blur's purpose, caps a logo/label box, and keeps lost stretches clip-locally", async () => {
  const { app, store, native, id, cleanup } = await setup("track-purpose");
  try {
    const summary = await followRegion(app, id, 1, [910, 480, 1010, 600], [], "b", "on", "blur", [0, 0], "child");
    expect(summary).toContain("lost it 2.00–4.00s");
    let tracked = store.get(id)!.project.clips.find((one) => one.id === "b")!;
    expect(tracked.type).toBe("adjustment");
    if (tracked.type === "adjustment") expect(tracked.blur?.purpose).toBe("child");
    // Neighbouring stretches are merged even when the tracker returns them out of order.
    expect(tracked.track_lost).toEqual([[60, 150]]);
    expect(tracked.keyframes?.["blur.x"]?.length).toBeGreaterThan(1);

    // A loose box the size of the picture never becomes a room-sized logo cover: the sanity cap is baked into it.
    native.trackAnchors = async () => ({
      samples: [1, 2, 3, 4].map((time) => ({ time, x: 960, y: 390, width: 1920, height: 500 })),
      lost: [],
      cuts: [],
    });
    const summaryLogo = await followRegion(app, id, 1, [0, 140, 1920, 640], [], "b", "on", "blur", [0, 0], "logo");
    expect(summaryLogo).toContain("now follows the box");
    tracked = store.get(id)!.project.clips.find((one) => one.id === "b")!;
    if (tracked.type === "adjustment") {
      expect(tracked.blur?.purpose).toBe("logo");
      expect(tracked.blur?.width).toBe(1440);
      expect(tracked.blur?.height).toBe(378);
    }
    // A clean re-track clears the stretches the earlier one lost.
    expect(tracked.track_lost).toBeUndefined();
  } finally {
    cleanup();
  }
});

test("clip serde reads purpose and track_lost, and old clips without them read unchanged", () => {
  const old = clipFrom({ id: "c", track: "v1", start: 0, duration: 10, type: "adjustment", blur: { radius: 20 } });
  expect(old.track_lost).toBeUndefined();
  if (old.type === "adjustment") expect(old.blur?.purpose).toBeUndefined();

  const kept = clipFrom({ id: "c", track: "v1", start: 0, duration: 10, type: "adjustment", blur: { radius: 20, purpose: "face" }, track_lost: [[3.5, 8]] });
  expect(kept.track_lost).toEqual([[3.5, 8]]);
  if (kept.type === "adjustment") expect(kept.blur?.purpose).toBe("face");
  expect(JSON.parse(JSON.stringify(kept)) as Clip).toMatchObject({ track_lost: [[3.5, 8]] });
  expect(() => clipFrom({ id: "c", track: "v1", start: 0, duration: 10, type: "adjustment", blur: { radius: 20, purpose: "watermark" } })).toThrow(/unknown variant/);
});
