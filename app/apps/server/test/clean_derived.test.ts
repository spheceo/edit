// A project clean cleans only what the edit shows and what was made from the footage, grabs its stills again from
// the cleaned copy, gives its effects their footage again from it, says what else is stale (#63, #66), and a cancel
// the engine missed is said to it again (#66).

import { expect, test } from "bun:test";
import * as fs from "node:fs";

import { cleanProjectMedia, frameReappears, staleNote } from "../src/clean.ts";
import * as effects from "../src/effects.ts";
import * as jobs from "../src/jobs.ts";
import { join } from "../src/paths.ts";
import * as tools from "../src/tools.ts";
import { fixtureHome, write } from "./helpers/home.ts";
import { clip, media } from "./helpers/model.ts";

const ok = (request: { input: string; output: string }) => {
  fs.copyFileSync(request.input, request.output);
  return { output: request.output, width: 1920, height: 1080, fps: 30, duration: 20, detections: [], stats: { math: 0, texture: 0, smooth: 0, inpaint: 0, kept: 0 }, chunks_total: 2, chunks_reused: 0, chunks_cleaned: 1, chunks_copied: 1 };
};

async function footage(dir: string): Promise<string> {
  const path = join(dir, "source.mp4");
  await tools.run([tools.ffmpeg(), "-y", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=gray:s=64x36:r=30:d=20", "-c:v", "libx264", "-pix_fmt", "yuv420p", path]);
  return path;
}

test("a clean leaves out what the zoom crops off, cleans what effects and stills took, and grabs the stills again", async () => {
  const f = fixtureHome("clean-derived");
  try {
    const id = f.store.create("Cleaning", { width: 1920, height: 1080, fps: 30 }).project.id;
    const path = await footage(f.dir);
    const freeze = join(f.dir, "freeze 5.00s from m.png");
    await tools.run([tools.ffmpeg(), "-y", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=red:s=64x36", "-frames:v", "1", freeze]);
    write(join(effects.root(f.store, id), "desk", ".sources.json"), JSON.stringify({ "footage.mp4": { media: "m", from: 12, to: 15 } }));
    await f.store.update(id, "test", (project) => {
      project.media.push(media({ id: "m", name: "source", path, kind: "video", duration: 20, width: 1920, height: 1080, fps: 30 }));
      project.media.push(media({ id: "s", name: "freeze 5.00s from m.png", path: freeze, kind: "image", duration: 5, width: 64, height: 36 }));
      project.media.push(media({ id: "e", name: "desk", path: freeze, kind: "image", duration: 5, width: 64, height: 36, effect: "desk" }));
      // Zoomed 1.4, 76 px down: the subtitles' band never shows.
      project.clips.push(clip({ id: "a", track: "v1", start: 0, duration: 60, type: "video", media: "m", source_in: 1, transform: { x: 0, y: 76, scale: 1.4, rotation: 0 } }));
      project.clips.push(clip({ id: "b", track: "v1", start: 60, duration: 60, type: "video", media: "s", source_in: 0 }));
      project.clips.push(clip({ id: "c", track: "v1", start: 120, duration: 60, type: "video", media: "e", source_in: 0 }));
    });
    const band: [number, number, number, number] = [200, 930, 1700, 1060];
    f.native.cleanDetect = async () => ({
      detections: [
        { kind: "subs", id: "subs1", hash: "h", text: "x", bbox: band, frame: [1920, 1080], pixels: [], spans: [{ start: 1, end: 3, bbox: band }] },
        { kind: "logo", id: "logo1", hash: "l", text: "", bbox: [900, 300, 1100, 400], frame: [1920, 1080], pixels: [], spans: [] },
      ],
      width: 1920,
      height: 1080,
      fps: 30,
      duration: 20,
    });
    const asked: { used?: unknown; options: { keep?: string[] } }[] = [];
    f.native.cleanVideo = async (request: { input: string; output: string; used?: unknown; options: { keep?: string[] } }) => {
      asked.push(request);
      return ok(request);
    };
    const grabbed: number[] = [];
    f.native.saveStill = async (_media: unknown, time: number, out: string) => {
      grabbed.push(time);
      await tools.run([tools.ffmpeg(), "-y", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=blue:s=64x36", "-frames:v", "1", out]);
    };
    const [item] = await cleanProjectMedia(f.app, id, { media: "m" });
    // The clip's 1–3 s, then the still's frame and the effect's 12–15 s.
    expect(asked[0]!.used).toEqual([[1, 3], [4.95, 5.05], [12, 15]]);
    expect(asked[0]!.options.keep).toEqual(["subs1"]);
    expect(grabbed).toEqual([5]);
    const project = f.store.get(id)!.project;
    const still = project.clips.find((one) => one.id === "b") as { media: string };
    const fresh = project.media.find((one) => one.id === still.media)!;
    expect(fresh.name).toBe(`freeze 5.00s from ${item!.cleanedMediaId}.png`);
    expect(project.media.some((one) => one.id === "s")).toBe(false);
    expect(item!.notes).toEqual([
      "subs1: not visible in the edit (cropped by zoom), skipped",
      `moved onto ${item!.cleanedMediaId}: a`,
      `s "freeze 5.00s from m.png": grabbed again from the cleaned footage as ${fresh.id}, its 1 clip moved onto it`,
      `effect desk (e): its footage.mp4 (m 0:12.0–0:15.0) given again from the cleaned ${item!.cleanedMediaId}; it renders again by itself`,
    ]);
    // The effect's footage is the cleaned copy's now, under its own name, and nothing is stale.
    const sources = JSON.parse(fs.readFileSync(join(effects.root(f.store, id), "desk", ".sources.json"), "utf8"));
    expect(sources["footage.mp4"]).toEqual({ media: item!.cleanedMediaId, from: 12, to: 15 });
    expect(fs.existsSync(join(effects.root(f.store, id), "desk", "footage.mp4"))).toBe(true);
    expect(staleNote(project, project.media.find((one) => one.id === "e")!, effects.root(f.store, id))).toBe("");
    expect(staleNote(project, fresh, effects.root(f.store, id))).toBe("");
  } finally {
    f.cleanup();
  }
}, 60_000);

test("a clean whose every clip is covered by an opaque clip above cleans nothing", async () => {
  const f = fixtureHome("clean-covered");
  try {
    const id = f.store.create("Cleaning", { width: 1920, height: 1080, fps: 30 }).project.id;
    const path = await footage(f.dir);
    await f.store.update(id, "test", (project) => {
      project.media.push(media({ id: "m", name: "source", path, kind: "video", duration: 20, width: 1920, height: 1080, fps: 30 }));
      project.media.push(media({ id: "o", name: "other", path, kind: "video", duration: 20, width: 1920, height: 1080, fps: 30 }));
      project.clips.push(clip({ id: "a", track: "v1", start: 10, duration: 60, type: "video", media: "m", source_in: 1 }));
      project.clips.push(clip({ id: "b", track: "v2", start: 0, duration: 100, type: "video", media: "o", source_in: 0 }));
    });
    f.native.cleanDetect = async () => ({ detections: [{ kind: "logo", id: "logo1", hash: "l", text: "", bbox: [900, 300, 1100, 400], frame: [1920, 1080], pixels: [], spans: [] }], width: 1920, height: 1080, fps: 30, duration: 20 });
    let cleaned = 0;
    f.native.cleanVideo = async (request: { input: string; output: string }) => {
      cleaned += 1;
      return ok(request);
    };
    const [item] = await cleanProjectMedia(f.app, id, { media: "m" });
    expect(cleaned).toBe(0);
    expect(item!.notes?.at(-1)).toBe("nothing of it shows in the edit (every clip is covered by one above): not cleaned");
  } finally {
    f.cleanup();
  }
}, 60_000);

test("a cancel the engine hadn't registered yet is said to it again until the run ends", async () => {
  const f = fixtureHome("clean-cancel");
  try {
    const id = f.store.create("Cleaning", { width: 64, height: 36, fps: 30 }).project.id;
    const path = await footage(f.dir);
    await f.store.update(id, "test", (project) => {
      project.media.push(media({ id: "m", name: "source", path, kind: "video", duration: 20, width: 64, height: 36, fps: 30 }));
      project.clips.push(clip({ id: "a", track: "v1", start: 0, duration: 60, type: "video", media: "m", source_in: 1 }));
    });
    f.native.cleanDetect = async () => ({ detections: [{ kind: "logo", id: "logo1", hash: "l", text: "", bbox: [10, 10, 30, 20], frame: [64, 36], pixels: [], spans: [] }], width: 64, height: 36, fps: 30, duration: 20 });
    // The engine registers the run's cancel only after a while (queued for a worker): a cancel before is lost there.
    let registered = false;
    let stop!: () => void;
    const stopped = new Promise<void>((done) => (stop = done));
    let told = 0;
    f.native.cleanCancel = () => {
      told += 1;
      if (registered) stop();
      return registered;
    };
    f.native.cleanVideo = async () => {
      await Bun.sleep(1200);
      registered = true;
      await stopped;
      throw new Error("cancelled");
    };
    const run = cleanProjectMedia(f.app, id, { media: "m" });
    await Bun.sleep(200);
    expect(jobs.cancelShown(f.app, jobs.keyOf("clean", id))).not.toBeNull();
    await expect(run).rejects.toThrow("cancelled");
    expect(told).toBeGreaterThan(1);
  } finally {
    f.cleanup();
  }
}, 30_000);


test("the post-clean reappearance check tells an untouched frame from a removed mark", () => {
  const w = 32;
  const h = 24;
  const bbox: [number, number, number, number] = [8, 8, 24, 16];
  const before = new Uint8Array(w * h * 3).fill(80);
  const same = new Uint8Array(before);
  const cleaned = new Uint8Array(before);
  for (let y = 8; y < 16; y++) {
    for (let x = 8; x < 24; x++) {
      const i = (y * w + x) * 3;
      before[i] = before[i + 1] = before[i + 2] = 230;
      same[i] = same[i + 1] = same[i + 2] = 228;
      cleaned[i] = cleaned[i + 1] = cleaned[i + 2] = 82;
    }
  }
  expect(frameReappears(before, same, w, h, bbox).reappears).toBe(true);
  expect(frameReappears(before, cleaned, w, h, bbox).reappears).toBe(false);
});
