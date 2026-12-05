// Nothing of ours under a blur, whoever laid it (Dec 5, #101): czs45's intro
// captions sat on V2/V3 under blur layers and its UNPOPULAR watermark blurs
// over the title card and key-line graphics, because the rule only ran after a
// plan and two caption tools. The store lays it on every save now.

import { afterEach, expect, test } from "bun:test";

import type { Project } from "../src/model.ts";
import { liftTextOverBlurs } from "../src/project.ts";
import { fixtureHome, type Fixture } from "./helpers/home.ts";
import { clip, media, project as newProject } from "./helpers/model.ts";

const level = (p: Project, id: string) => p.tracks.findIndex((track) => track.id === p.clips.find((one) => one.id === id)!.track);

/** Footage on v1, a caption on v2, a title graphic (a coded effect) on v2 after it, and a box blur on v3 over both. */
function laid(shape: "rect" | "ellipse"): Project {
  const p = newProject("blurs");
  p.media.push(media({ id: "f", name: "f.mp4", path: "/f.mp4", kind: "video", duration: 600, width: 1920, height: 1080 }));
  p.media.push(media({ id: "t", name: "title-card", path: "/t.mp4", kind: "video", duration: 10, width: 1920, height: 1080, effect: "title-card", effect_key: "k", stacked_alpha: true }));
  p.clips.push(clip({ id: "footage", type: "video", media: "f", track: "v1", start: 0, duration: 900, source_in: 0 }));
  p.clips.push(clip({ id: "caption", type: "text", name: "Caption · Officer", track: "v2", start: 0, duration: 90, text: "GET OUT OF THE CAR" }));
  p.clips.push(clip({ id: "title", type: "video", media: "t", track: "v2", start: 300, duration: 120, source_in: 0 }));
  p.clips.push(clip({ id: "blur", type: "adjustment", name: "Logo blur · UNPOPULAR", track: "v3", start: 0, duration: 900, blur: { radius: 30, x: 700, y: -400, width: 300, height: 120, shape } }));
  return p;
}

test("a caption and a graphic under a box blur go just above it; the footage stays under it", () => {
  const p = laid("rect");
  expect(liftTextOverBlurs(p)).toBe(2);
  expect(level(p, "caption")).toBeGreaterThan(level(p, "blur"));
  expect(level(p, "title")).toBeGreaterThan(level(p, "blur"));
  expect(level(p, "footage")).toBeLessThan(level(p, "blur"));
  // Once is enough.
  expect(liftTextOverBlurs(p)).toBe(0);
});

test("a face's blur (an ellipse) may sit over a graphic, never over words", () => {
  const p = laid("ellipse");
  expect(liftTextOverBlurs(p)).toBe(1);
  expect(level(p, "caption")).toBeGreaterThan(level(p, "blur"));
  expect(level(p, "title")).toBeLessThan(level(p, "blur"));
});

test("a graphic with footage over it is a backdrop and stays under", () => {
  const p = laid("rect");
  p.clips.push(clip({ id: "inset", type: "video", media: "f", track: "v3", start: 300, duration: 120, source_in: 0, transform: { x: 0, y: 0, scale: 0.5, rotation: 0 } }));
  p.clips.find((one) => one.id === "blur")!.track = p.tracks[3]!.id;
  liftTextOverBlurs(p);
  expect(level(p, "title")).toBeLessThan(level(p, "blur"));
});

let fixture: Fixture | null = null;
afterEach(() => {
  fixture?.cleanup();
  fixture = null;
});

test("the store lays it on every save: a blur added over a caption by any tool or by hand ends under it", async () => {
  fixture = fixtureHome("above-blurs");
  const id = fixture.store.create("blurs", { width: 1920, height: 1080, fps: 30 }).project.id;
  await fixture.store.update(id, "test", (project) => {
    project.media.push(media({ id: "f", name: "f.mp4", path: "/f.mp4", kind: "video", duration: 600, width: 1920, height: 1080 }));
    project.clips.push(clip({ id: "footage", type: "video", media: "f", track: "v1", start: 0, duration: 900, source_in: 0 }));
    project.clips.push(clip({ id: "caption", type: "text", name: "Caption · Officer", track: "v2", start: 0, duration: 90, text: "GET OUT OF THE CAR" }));
  });
  // A tool (or a person) lays a box blur on the top track, over the caption.
  await fixture.store.update(id, "test", (project) => {
    project.clips.push(clip({ id: "blur", type: "adjustment", name: "Logo blur · UNPOPULAR", track: "v3", start: 0, duration: 900, blur: { radius: 30, x: 700, y: -400, width: 300, height: 120, shape: "rect" } }));
  });
  const saved = fixture.store.get(id)!.project;
  expect(level(saved, "caption")).toBeGreaterThan(level(saved, "blur"));
  // A whole project saved by the page (commit) too.
  const moved = structuredClone(saved);
  moved.clips.find((one) => one.id === "caption")!.track = "v2";
  const live = await fixture.store.replace(id, null, moved, "page");
  expect(level(live.project, "caption")).toBeGreaterThan(level(live.project, "blur"));
});
