// What a coded effect is given from the timeline (effect_inputs.ts): a point
// tracked through the footage under it, as data in its folder, and the
// picture beneath it, rendered there and made again when it changes. On the
// real engine (its tracker and export), when it's built.

import { afterAll, beforeAll, expect, spyOn, test } from "bun:test";
import fs from "node:fs";
import os from "node:os";
import { join } from "node:path";
import * as vm from "node:vm";

import { registerEffectTools } from "../src/effect_tools.ts";
import { stableStringify } from "../src/stable.ts";
import * as effects from "../src/effects.ts";
import { beneath, beneathKey, beneathSlot, start as startInputs } from "../src/effect_inputs.ts";
import { dispatch } from "../src/mcp/index.ts";
import * as nativeIndex from "../src/native/index.ts";
import { findAddon, useNative, wrap, type Native } from "../src/native/index.ts";
import * as tools from "../src/tools.ts";
import { fixtureHome } from "./helpers/home.ts";

const addon = findAddon();
let before: Native | null = null;

beforeAll(() => {
  registerEffectTools();
});

afterAll(() => {
  if (addon !== null) useNative(before);
});

function hq(name: string) {
  const home = fixtureHome(name);
  const id = home.app.store.create("Inputs", { width: 1280, height: 720, fps: 30 }).project.id;
  // After the home is made (it puts the stub in place): the real engine.
  const previous = useNative(wrap(require(addon!) as Native));
  before ??= previous;
  (require(addon!) as Native).init({ home: home.app.store.home, cacheDir: home.app.store.cacheDir(), ffmpeg: tools.ffmpeg(), ffprobe: tools.ffprobe(), log: () => {} });
  return { ...home, id };
}

async function call(app: ReturnType<typeof fixtureHome>["app"], project: string, name: string, args: Record<string, unknown>) {
  return ((await dispatch(app, { id: 1, method: "tools/call", params: { name, arguments: args } }, project)) as { result: { content: { text?: string }[]; isError: boolean } }).result;
}

/** Footage of a white square crossing a dark textured frame, left to right over 4 s (x = 100 + 200·t, y = 300). */
function crossing(dir: string): string {
  const out = join(dir, "crossing.mp4");
  const made = Bun.spawnSync([
    tools.ffmpeg(), "-hide_banner", "-loglevel", "error", "-y",
    "-f", "lavfi", "-i", "nullsrc=s=1280x720:d=4:r=30,geq=lum='40+20*sin(X/9)*sin(Y/7)':cb=128:cr=128",
    "-f", "lavfi", "-i", "color=white:s=80x80:d=4:r=30",
    "-filter_complex", "[0:v][1:v]overlay=x='100+200*t':y=300:shortest=1,format=yuv420p",
    "-c:v", "libx264", "-preset", "veryfast", "-crf", "16", out,
  ]);
  if (made.exitCode !== 0) throw new Error(made.stderr.toString());
  return out;
}

function pixel(path: string, time: number, x: number, y: number): number[] {
  return [...Bun.spawnSync([tools.ffmpeg(), "-v", "error", "-ss", String(time), "-i", path, "-frames:v", "1", "-vf", `format=rgb24,crop=1:1:${x}:${y}`, "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]).stdout];
}

test.skipIf(addon === null)("a point tracked through the footage is written into the effect's folder, frame by frame, where it is on screen", async () => {
  const { app, cleanup, id } = hq("effect-track");
  try {
    const footage = crossing(fs.mkdtempSync(join(os.tmpdir(), "edit-track-")));
    await app.store.update(id, "test", (project) => {
      project.media.push({ id: "m1", name: "crossing", path: footage, kind: "video", duration: 4, width: 1280, height: 720, fps: 30, has_audio: false });
      project.tracks.push({ id: "t1", kind: "video", name: "V1", hidden: false, muted: false, locked: false } as unknown as (typeof project.tracks)[number]);
      project.clips.push({ id: "c1", type: "video", track: "t1", start: 0, duration: 120, media: "m1", source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 } } as unknown as (typeof project.clips)[number]);
    });
    const dir = effects.folder(app.store, id, "spark");
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(join(dir, "scene.html"), "<p>spark</p>");
    // The square at 1 s: 300–380 across, 300–380 down.
    const answer = await call(app, id, "effect_track", { name: "spark", time: 1, points: [{ name: "square", box: [300, 300, 380, 380] }] });
    expect(answer.isError).toBe(false);
    expect(answer.content[0]!.text).toContain("window.tracks.track.at(name, t)");
    const script = fs.readFileSync(join(dir, "track.track.js"), "utf8");
    // Run as the page would, then read it back.
    const window: { tracks?: Record<string, { frames: number; fps: number; at: (name: string, t: number) => { x: number; y: number; w: number; h: number } }> } = {};
    vm.runInNewContext(script, { window });
    const data = window.tracks!.track!;
    expect(data.frames).toBe(120);
    for (const t of [0.5, 1, 2, 3]) {
      const at = data.at("square", t);
      // Its centre: 140 + 200·t across, 340 down, within a few pixels.
      expect(Math.abs(at.x - (140 + 200 * t))).toBeLessThan(6);
      expect(Math.abs(at.y - 340)).toBeLessThan(6);
      expect(Math.abs(at.w - 80)).toBeLessThan(2);
    }
    expect((await call(app, id, "effect_track", { name: "spark", time: 9, points: [{ name: "square", box: [0, 0, 10, 10] }] })).content[0]!.text).toContain("no footage at 9.00 s");
  } finally {
    cleanup();
  }
}, 120_000);

test.skipIf(addon === null)("the picture beneath an effect is rendered into its folder, and made again when what's beneath changes", async () => {
  const { app, cleanup, id } = hq("effect-beneath");
  try {
    await app.store.update(id, "test", (project) => {
      project.media.push({ id: "m2", name: "glass", path: "/nowhere/glass.png", kind: "image", duration: 2, width: 1280, height: 720, fps: 0, has_audio: false, effect: "glass" });
      project.tracks.push({ id: "t1", kind: "video", name: "V1", hidden: false, muted: false, locked: false } as unknown as (typeof project.tracks)[number]);
      project.tracks.push({ id: "t2", kind: "video", name: "V2", hidden: false, muted: false, locked: false } as unknown as (typeof project.tracks)[number]);
      project.clips.push({ id: "c0", type: "solid", track: "t1", start: 0, duration: 90, fill: [0, 0, 1, 1], opacity: 1 } as unknown as (typeof project.clips)[number]);
      // The effect over 1–2 s.
      project.clips.push({ id: "c1", type: "video", track: "t2", start: 30, duration: 30, media: "m2", source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 } } as unknown as (typeof project.clips)[number]);
    });
    const dir = effects.folder(app.store, id, "glass");
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(join(dir, "scene.html"), "<p>glass</p>");
    const answer = await call(app, id, "effect_beneath", { name: "glass" });
    expect(answer.isError).toBe(false);
    const video = join(dir, "beneath.mp4");
    const length = Number(Bun.spawnSync(["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", video]).stdout.toString());
    expect(Math.abs(length - 1)).toBeLessThan(0.1);
    const blue = pixel(video, 0.5, 640, 360);
    expect(blue[2]).toBeGreaterThan(200);
    expect(blue[0]! + blue[1]!).toBeLessThan(40);
    // Asked again with nothing changed: as it was.
    expect((await call(app, id, "effect_beneath", { name: "glass" })).content[0]!.text).toContain("already of what's there now");
    // What's beneath changes: made again before the effect's next render (what every export runs first).
    await app.store.update(id, "test", (project) => {
      const solid = project.clips.find((one) => one.id === "c0") as unknown as { fill: number[] };
      solid.fill = [1, 0, 0, 1];
    });
    await effects.waitForRenders(app, id, 1).catch(() => {});
    const red = pixel(video, 0.5, 640, 360);
    expect(red[0]).toBeGreaterThan(200);
    expect(red[1]! + red[2]!).toBeLessThan(40);
    // Not placed: nothing beneath it to give.
    await app.store.update(id, "test", (project) => {
      project.clips = project.clips.filter((one) => one.id !== "c1");
    });
    expect((await call(app, id, "effect_beneath", { name: "glass" })).content[0]!.text).toContain("isn't on the timeline");
  } finally {
    cleanup();
  }
}, 120_000);

test.skipIf(addon === null)("what's beneath an effect longer than the footage under it is made of that footage's frames alone, at a rate the encoder takes", async () => {
  // Nov 22, the Linux prod Edit: a 5.9 s title card over the last 8 frames of a shot, its beneath sized on the 5.9 s,
  // asked 940 Mbit/s of NVENC, refused ("Invalid Level") at every start.
  const { app, cleanup, id } = hq("effect-beneath-short");
  try {
    await app.store.update(id, "test", (project) => {
      project.media.push({ id: "m2", name: "title-card", path: "/nowhere/title.png", kind: "image", duration: 6, width: 1280, height: 720, fps: 0, has_audio: false, effect: "title-card" });
      project.tracks.push({ id: "t1", kind: "video", name: "V1", hidden: false, muted: false, locked: false } as unknown as (typeof project.tracks)[number]);
      project.tracks.push({ id: "t2", kind: "video", name: "V2", hidden: false, muted: false, locked: false } as unknown as (typeof project.tracks)[number]);
      project.clips.push({ id: "c0", type: "solid", track: "t1", start: 0, duration: 128, fill: [0, 0, 1, 1], opacity: 1 } as unknown as (typeof project.clips)[number]);
      project.clips.push({ id: "c1", type: "video", track: "t2", start: 120, duration: 177, media: "m2", source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 } } as unknown as (typeof project.clips)[number]);
    });
    const dir = effects.folder(app.store, id, "title-card");
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(join(dir, "scene.html"), "<p>title</p>");
    const answer = await call(app, id, "effect_beneath", { name: "title-card" });
    expect(answer.content[0]!.text).not.toContain("Nothing was written");
    expect(answer.isError).toBe(false);
    const frames = Bun.spawnSync(["ffprobe", "-v", "error", "-count_frames", "-select_streams", "v", "-show_entries", "stream=nb_read_frames", "-of", "csv=p=0", join(dir, "beneath.mp4")]).stdout.toString().trim();
    expect(Number(frames)).toBe(8);
  } finally {
    cleanup();
  }
}, 120_000);

test.skipIf(addon === null)("what's beneath an effect, opened on another computer (its own paths, its own port), isn't made again over its mark: the effect's code and its render stay as they were (kenobi, Nov 17)", async () => {
  const { app, cleanup, id } = hq("effect-beneath-elsewhere");
  try {
    const scratchDir = fs.mkdtempSync(join(os.tmpdir(), "edit-beneath-"));
    const still = (name: string) => {
      const out = join(scratchDir, name);
      const made = Bun.spawnSync([tools.ffmpeg(), "-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "color=blue:s=1280x720:d=1", "-frames:v", "1", out]);
      if (made.exitCode !== 0) throw new Error(made.stderr.toString());
      return out;
    };
    const cloud = { source: "sha256:0b1e", original: "edit/originals/sha256/0b1e/blue.png", proxy: "edit/originals/sha256/0b1e/blue.png", size: 100 };
    await app.store.update(id, "test", (project) => {
      project.media.push({ id: "m1", name: "blue", path: still("here.png"), kind: "image", duration: 3, width: 1280, height: 720, fps: 0, has_audio: false, cloud } as (typeof project.media)[number]);
      project.media.push({ id: "m2", name: "glass", path: "/nowhere/glass.png", kind: "image", duration: 1, width: 1280, height: 720, fps: 0, has_audio: false, effect: "glass" });
      project.tracks.push({ id: "t1", kind: "video", name: "V1", hidden: false, muted: false, locked: false } as unknown as (typeof project.tracks)[number]);
      project.tracks.push({ id: "t2", kind: "video", name: "V2", hidden: false, muted: false, locked: false } as unknown as (typeof project.tracks)[number]);
      project.clips.push({ id: "c0", type: "video", track: "t1", start: 0, duration: 90, media: "m1", source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 } } as unknown as (typeof project.clips)[number]);
      project.clips.push({ id: "c1", type: "video", track: "t2", start: 30, duration: 30, media: "m2", source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 } } as unknown as (typeof project.clips)[number]);
    });
    const dir = effects.folder(app.store, id, "glass");
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(join(dir, "scene.html"), "<p>glass</p>");
    expect((await call(app, id, "effect_beneath", { name: "glass" })).isError).toBe(false);
    const mark = fs.readFileSync(join(dir, ".beneath.json"), "utf8");
    const key = effects.list(app.store, id)[0]!.key;
    // Rendered from that code: its media says so, as the cloud's copy would.
    await app.store.update(id, "test", (project) => {
      project.media.find((one) => one.id === "m2")!.effect_key = key;
    });
    // Another computer: the same footage under a path of its own (cloud_media's resolver gives each its own), and no
    // video beneath (it's never kept in the cloud).
    await app.store.update(id, "test", (project) => {
      project.media.find((one) => one.id === "m1")!.path = still("there.png");
    });
    fs.rmSync(join(dir, "beneath.mp4"));
    await call(app, id, "effect_beneath", { name: "glass" });
    expect(fs.existsSync(join(dir, "beneath.mp4"))).toBe(true);
    expect(fs.readFileSync(join(dir, ".beneath.json"), "utf8")).toBe(mark);
    expect(effects.list(app.store, id)[0]!.key).toBe(key);

    // A mark worded by an older Edit on another computer (its key of that computer's paths), its render of this code:
    // taken as what's beneath now, nothing changed.
    const foreign = JSON.stringify({ key: "0f0f0f0f0f0f0f0f" });
    fs.writeFileSync(join(dir, ".beneath.json"), foreign);
    const foreignKey = effects.list(app.store, id)[0]!.key;
    await app.store.update(id, "test", (project) => {
      project.media.find((one) => one.id === "m2")!.effect_key = foreignKey;
    });
    expect((await call(app, id, "effect_beneath", { name: "glass" })).content[0]!.text).toContain("already of what's there now");
    expect(fs.readFileSync(join(dir, ".beneath.json"), "utf8")).toBe(foreign);
    expect(effects.list(app.store, id)[0]!.key).toBe(foreignKey);
    // What's beneath really changes: made again, and its mark with it (a new render follows).
    await app.store.update(id, "test", (project) => {
      (project.clips.find((one) => one.id === "c0") as unknown as { speed: number }).speed = 0.5;
    });
    await call(app, id, "effect_beneath", { name: "glass" });
    expect(fs.readFileSync(join(dir, ".beneath.json"), "utf8")).not.toBe(foreign);
    expect(effects.list(app.store, id)[0]!.key).not.toBe(foreignKey);
  } finally {
    cleanup();
  }
}, 120_000);

test.skipIf(addon === null)("a mark keyed before the tracks' order counted is taken as it is (no render again on the update), and a change of which lane is over which is seen from then on (Nov 18)", async () => {
  const { app, cleanup, id } = hq("effect-beneath-order");
  try {
    await app.store.update(id, "test", (project) => {
      project.media.push({ id: "m2", name: "glass", path: "/nowhere/glass.png", kind: "image", duration: 1, width: 1280, height: 720, fps: 0, has_audio: false, effect: "glass" });
      for (const track of ["t1", "t3", "t2"]) project.tracks.push({ id: track, kind: "video", name: track, hidden: false, muted: false, locked: false } as unknown as (typeof project.tracks)[number]);
      project.clips.push({ id: "c0", type: "solid", track: "t1", start: 0, duration: 90, fill: [0, 0, 1, 1], opacity: 1 } as unknown as (typeof project.clips)[number]);
      project.clips.push({ id: "c2", type: "solid", track: "t3", start: 0, duration: 90, fill: [1, 0, 0, 1], opacity: 0.5 } as unknown as (typeof project.clips)[number]);
      project.clips.push({ id: "c1", type: "video", track: "t2", start: 30, duration: 30, media: "m2", source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 } } as unknown as (typeof project.clips)[number]);
    });
    const dir = effects.folder(app.store, id, "glass");
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(join(dir, "scene.html"), "<p>glass</p>");
    expect((await call(app, id, "effect_beneath", { name: "glass" })).isError).toBe(false);
    // The mark as Edit worded it until now (version 2: no order of the tracks).
    const project = app.store.get(id)!.project;
    const clips = project.clips.filter((one) => one.track === "t1" || one.track === "t3");
    const old = JSON.stringify({ key: new Bun.CryptoHasher("sha256").update(stableStringify({ version: 2, settings: project.settings, start: 30, end: 60, clips, media: [] })).digest("hex").slice(0, 16) });
    fs.writeFileSync(join(dir, ".beneath.json"), old);
    expect((await call(app, id, "effect_beneath", { name: "glass" })).content[0]!.text).toContain("already of what's there now");
    expect(fs.readFileSync(join(dir, ".beneath.json"), "utf8")).toBe(old);
    // A lane put in under it with nothing in its span: nothing to make again.
    await app.store.update(id, "test", (project) => {
      project.tracks.splice(1, 0, { id: "t4", kind: "video", name: "t4", hidden: false, muted: false, locked: false } as unknown as (typeof project.tracks)[number]);
      project.clips.push({ id: "c3", type: "solid", track: "t4", start: 200, duration: 30, fill: [0, 1, 0, 1], opacity: 1 } as unknown as (typeof project.clips)[number]);
    });
    expect((await call(app, id, "effect_beneath", { name: "glass" })).content[0]!.text).toContain("already of what's there now");
    // The two lanes under it swapped: the red one under the blue now, so it's made again.
    await app.store.update(id, "test", (project) => {
      const [a, b] = [project.tracks.findIndex((one) => one.id === "t1"), project.tracks.findIndex((one) => one.id === "t3")];
      [project.tracks[a], project.tracks[b]] = [project.tracks[b]!, project.tracks[a]!];
    });
    expect((await call(app, id, "effect_beneath", { name: "glass" })).content[0]!.text).not.toContain("already of what's there now");
    expect(fs.readFileSync(join(dir, ".beneath.json"), "utf8")).not.toBe(old);
  } finally {
    cleanup();
  }
}, 120_000);

// Dec 2, #43: kenobi made what's beneath five graphics of a finished edit it had only opened, each an export of footage
// streamed off the cloud, for renders it already had. Before a render it's made only when a render will be drawn.
test("what's beneath a graphic isn't made before its renders while its mark holds and its render is of its code; asked for, it is", async () => {
  const { app, cleanup } = fixtureHome("effect-beneath-not-needed");
  const id = app.store.create("Finished", { width: 1280, height: 720, fps: 30 }).project.id;
  try {
    await app.store.update(id, "test", (project) => {
      project.media.push({ id: "m2", name: "glass", path: "/nowhere/glass.mp4", kind: "video", duration: 1, width: 1280, height: 720, fps: 30, has_audio: false, effect: "glass" });
      project.tracks.push({ id: "t1", kind: "video", name: "t1", hidden: false, muted: false, locked: false } as unknown as (typeof project.tracks)[number]);
      project.tracks.push({ id: "t2", kind: "video", name: "t2", hidden: false, muted: false, locked: false } as unknown as (typeof project.tracks)[number]);
      project.clips.push({ id: "c0", type: "solid", track: "t1", start: 0, duration: 90, fill: [0, 0, 1, 1], opacity: 1 } as unknown as (typeof project.clips)[number]);
      project.clips.push({ id: "c1", type: "video", track: "t2", start: 30, duration: 30, media: "m2", source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 } } as unknown as (typeof project.clips)[number]);
    });
    const dir = effects.folder(app.store, id, "glass");
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(join(dir, "scene.html"), "<p>glass</p>");
    // Its mark says what's beneath now, and its render (made on the computer that finished it) is of its code.
    const key = beneathKey(app.store.get(id)!.project, "glass", (name, whole) => effects.codeNow(app.store, id, name, whole));
    fs.writeFileSync(join(dir, ".beneath.json"), JSON.stringify({ key }));
    await app.store.update(id, "test", (project) => void (project.media.find((one) => one.id === "m2")!.effect_key = effects.list(app.store, id)[0]!.key));
    expect(effects.rendersItsCode(app.store, id, "glass")).toBe(true);
    expect(await beneath(app, id, "glass", true)).toEqual({ made: false, seconds: 1 });
    expect(fs.existsSync(join(dir, "beneath.mp4"))).toBe(false);
    expect(fs.readFileSync(join(dir, ".beneath.json"), "utf8")).toBe(JSON.stringify({ key }));
    // Before its renders, the same; but drawn again whatever its render (an export found it gone or unreadable,
    // effects.ts `remake`), it's made first, never drawn over nothing (the #43 review).
    startInputs();
    const keep = effects.beforeRenders.get("beneath")!;
    const planned = spyOn(nativeIndex, "planOffThread").mockImplementation(async () => {
      throw new Error("planned");
    });
    try {
      await keep(app, id, new Set(["glass"]));
      expect(planned).not.toHaveBeenCalled();
      await keep(app, id, new Set(["glass"]), new Set(["glass"]));
      expect(planned).toHaveBeenCalledTimes(1);
    } finally {
      planned.mockRestore();
    }
  } finally {
    cleanup();
  }
});

// Nov 26, four Cuffed & Caught compilations on mandalorian: one slot for the whole computer had each edit's 25 to 30
// renders of what's beneath wait 2 to 3 min a call on the others'. Each project renders its own one at a time.
test("what's beneath renders one at a time in a project, and two projects don't wait on each other", async () => {
  const order: string[] = [];
  let open = () => {};
  const held = new Promise<void>((resolve) => (open = resolve));
  const first = beneathSlot("slot-a").with(async () => {
    order.push("a1 starts");
    await held;
    order.push("a1 ends");
  });
  const second = beneathSlot("slot-a").with(async () => void order.push("a2"));
  const other = beneathSlot("slot-b").with(async () => void order.push("b1"));
  await other;
  expect(order).toEqual(["a1 starts", "b1"]);
  open();
  await Promise.all([first, second]);
  expect(order).toEqual(["a1 starts", "b1", "a1 ends", "a2"]);
});
