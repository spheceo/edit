// Edit V2's effect renders kept to what an edit can use (effect_cloud.ts):
// two in the cloud an effect, one copy on the disk, none for what's gone.

import { afterAll, beforeEach, expect, spyOn, test } from "bun:test";
import fs from "node:fs";
import os from "node:os";
import { join } from "node:path";

import * as cloud from "../src/cloud.ts";
import { previewable } from "../src/cloud_playback.ts";
import * as effectCloud from "../src/effect_cloud.ts";

function home(): string {
  return fs.mkdtempSync(join(os.tmpdir(), "edit-effect-cloud-"));
}

/** Just enough of an App: its store's home and cache. */
function appAt(dir: string) {
  return { store: { home: dir, cacheDir: () => join(dir, "cache") } } as never;
}

// Nothing named by the project unless a test says (effects.ts sets the real one: the project's body here and in the cloud).
const stillNamed = effectCloud.hooks.stillNamed;
beforeEach(() => {
  effectCloud.hooks.stillNamed = async () => new Set();
});
afterAll(() => {
  effectCloud.hooks.stillNamed = stillNamed;
});

test("a render's key is its project's own, which only that project's renders match", () => {
  const key = effectCloud.keyOf("p1-2", "call-map-a-0123456789ab.mp4");
  expect(key).toBe("edit/exports/p1-2/effect-call-map-a-0123456789ab.mp4");
  expect(effectCloud.isRender("p1-2", key)).toBe(true);
  expect(effectCloud.isRender("p1-3", key)).toBe(false);
  // Footage and the project's own exports are never one.
  expect(effectCloud.isRender("p1-2", "edit/originals/sha256/ab/call-map-a")).toBe(false);
  expect(effectCloud.isRender("p1-2", "edit/exports/p1-2/final.mp4")).toBe(false);
  expect(effectCloud.isRender("p1-2", "edit/exports/p1-2/effect-x/y.mp4")).toBe(false);
  expect(effectCloud.effectOf(key)).toBe("call-map-a");
  // The viewer streams it as it does footage; never another export of the project, nor playback's or results'.
  expect(previewable(key)).toBe(true);
  expect(previewable("edit/exports/p1-2/final.mp4")).toBe(false);
  expect(previewable("edit/exports/playback/effect-x.mp4")).toBe(false);
});

test("an effect keeps the render in use and the one before it; older ones go from the cloud and the cache", async () => {
  const dir = home();
  const app = appAt(dir);
  const removed: string[][] = [];
  const before = effectCloud.hooks.remove;
  effectCloud.hooks.remove = async (keys) => void removed.push(keys);
  try {
    const key = (n: number) => effectCloud.keyOf("p1", `board-${String(n).padStart(12, "0")}.mp4`);
    // A copy of the first in this computer's cache.
    const cached = effectCloud.cachePath(join(dir, "cache"), key(1));
    fs.mkdirSync(join(cached, ".."), { recursive: true });
    fs.writeFileSync(cached, "x");
    await effectCloud.inUse(app, "p1", "board", key(1));
    await effectCloud.inUse(app, "p1", "board", key(2));
    expect(removed).toEqual([]);
    await effectCloud.inUse(app, "p1", "board", key(3));
    expect(removed).toEqual([[key(1)]]);
    expect(fs.existsSync(cached)).toBe(false);
    // Made on another computer: the render it replaced is said at the swap, and the one before that here goes.
    effectCloud.replaced(dir, "p1", "board", key(4));
    await effectCloud.inUse(app, "p1", "board", key(5));
    expect(removed.at(-1)).toEqual([key(2), key(3)]);
    // Another effect's are its own.
    await effectCloud.inUse(app, "p1", "titles", effectCloud.keyOf("p1", "titles-000000000001.mp4"));
    expect(removed.length).toBe(2);
    // A delete that failed is tried again with the next render.
    effectCloud.hooks.remove = async () => {
      throw new Error("offline");
    };
    await effectCloud.inUse(app, "p1", "board", key(6));
    effectCloud.hooks.remove = async (keys) => void removed.push(keys);
    await effectCloud.inUse(app, "p1", "board", key(7));
    expect(removed.at(-1)).toEqual([key(4), key(5)]);
    // A deleted project's: all of them, and the ones it used.
    await effectCloud.forgetProject(app, "p1", [key(9), "edit/originals/sha256/ab/x", null]);
    expect(new Set(removed.at(-1))).toEqual(new Set([key(6), key(7), effectCloud.keyOf("p1", "titles-000000000001.mp4"), key(9)]));
  } finally {
    effectCloud.hooks.remove = before;
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("a render goes into the cache as the same file, and comes back from it rather than being drawn again", () => {
  const dir = home();
  try {
    const out = join(dir, "media", "p1", "effect-renders", "board-0123456789ab.mp4");
    fs.mkdirSync(join(out, ".."), { recursive: true });
    fs.writeFileSync(out, "render");
    const key = effectCloud.keyOf("p1", "board-0123456789ab.mp4");
    const cache = join(dir, "cache");
    expect(effectCloud.linkInto(out, cache, key)).toBe(true);
    const copy = effectCloud.cachePath(cache, key);
    expect(fs.statSync(copy).ino).toBe(fs.statSync(out).ino);
    fs.rmSync(out);
    expect(effectCloud.bringBack(cache, "p1", "board-0123456789ab.mp4", out)).toBe(true);
    expect(fs.readFileSync(out, "utf8")).toBe("render");
    expect(effectCloud.bringBack(cache, "p1", "board-ffffffffffff.mp4", join(dir, "nope.mp4"))).toBe(false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("render files no edit plays from go; one still playing from its file, and the one before it, stay", () => {
  const dir = home();
  try {
    const renders = (id: string) => join(dir, "media", id, "effect-renders");
    const file = (id: string, name: string, at = Date.now() - 2 * 3600_000) => {
      fs.mkdirSync(renders(id), { recursive: true });
      const path = join(renders(id), name);
      fs.writeFileSync(path, "x".repeat(10));
      fs.utimesSync(path, at / 1000, at / 1000);
      return path;
    };
    fs.mkdirSync(join(dir, "projects"), { recursive: true });
    const playing = file("p1", "local-000000000002.mp4");
    const before = file("p1", "local-000000000001.mp4");
    const upNow = file("p1", "board-000000000002.mp4");
    const gone = file("p1", "removed-000000000001.mp4");
    const fresh = file("p1", "board-000000000003.mp4", Date.now());
    const deleted = file("p9", "board-000000000001.mp4");
    fs.writeFileSync(
      join(dir, "projects", "p1.json"),
      JSON.stringify({
        media: [
          // Not up (signed out): plays from its file, and the one before it stays for an undo.
          { path: playing, effect: "local", cloud: null },
          // In the cloud: its files here are done with.
          { path: "http://127.0.0.1:7700/api/cloud/preview?key=x", effect: "board", cloud: { original: "x" } },
        ],
      }),
    );
    // An unreadable project keeps all of its.
    fs.writeFileSync(join(dir, "projects", "p2.json"), "{");
    const kept2 = file("p2", "board-000000000001.mp4");
    expect(effectCloud.sweepRenders(dir)).toEqual({ files: 3, bytes: 30 });
    for (const path of [playing, before, fresh, kept2]) expect(fs.existsSync(path)).toBe(true);
    for (const path of [upNow, gone, deleted]) expect(fs.existsSync(path)).toBe(false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("what a render that stopped left (its PNG frames, a join cut short) goes an hour on; a render under way or going on from them keeps its", () => {
  // Nov 16 audit: a failed render's frames stayed for good (only .mp4 files were swept), a gigabyte or more each.
  const dir = home();
  const before = effectCloud.renderingNow.is;
  try {
    const renders = join(dir, "media", "p1", "effect-renders");
    fs.mkdirSync(join(dir, "projects"), { recursive: true });
    fs.writeFileSync(join(dir, "projects", "p1.json"), JSON.stringify({ media: [] }));
    const old = Date.now() - 2 * 3600_000;
    const frames = (name: string, at: number) => {
      const path = join(renders, name);
      fs.mkdirSync(path, { recursive: true });
      fs.writeFileSync(join(path, "frame-00000.png"), "x".repeat(100));
      fs.utimesSync(join(path, "frame-00000.png"), at / 1000, at / 1000);
      fs.utimesSync(path, at / 1000, at / 1000);
      return path;
    };
    const failed = frames("board-0000000000aa.frames", old);
    const resuming = frames("board-0000000000bb.frames", old);
    const lately = frames("board-0000000000cc.frames", Date.now());
    const joined = join(renders, "board-0000000000aa.partial.mp4");
    fs.writeFileSync(joined, "x".repeat(50));
    fs.utimesSync(joined, old / 1000, old / 1000);
    effectCloud.renderingNow.is = (project, file) => project === "p1" && file.startsWith("board-0000000000bb.");
    expect(effectCloud.sweepRenders(dir)).toEqual({ files: 2, bytes: 150 });
    for (const path of [failed, joined]) expect(fs.existsSync(path)).toBe(false);
    for (const path of [resuming, lately]) expect(fs.existsSync(path)).toBe(true);
  } finally {
    effectCloud.renderingNow.is = before;
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("a render of the same code another computer made is brought down from the cloud, or copied from an effect of the same files", async () => {
  const dir = fs.mkdtempSync(join(os.tmpdir(), "edit-fetch-render-"));
  const app = { store: { home: dir, cacheDir: () => join(dir, "cache") } } as never;
  const there = new Set<string>([effectCloud.keyOf("p1", "court-b-0123456789ab.mp4")]);
  const copied: [string, string][] = [];
  const spies = [
    spyOn(cloud, "enabled").mockReturnValue(true),
    spyOn(cloud, "head").mockImplementation(async (key) => (there.has(key) ? { size: 5, etag: "e" } as never : null)),
    spyOn(cloud, "copy").mockImplementation(async (from, to) => {
      copied.push([from, to]);
      there.add(to);
      return 5;
    }),
    spyOn(cloud, "download").mockImplementation(async (key, dest) => {
      fs.mkdirSync(join(dest, ".."), { recursive: true });
      fs.writeFileSync(dest, key);
    }),
  ];
  try {
    const out = join(dir, "renders", "court-a-0123456789ab.mp4");
    // Its own isn't there; court-b's of the same code is: copied in the cloud, then brought down as its own.
    expect(await effectCloud.fetchRender(app, "p1", "court-a", "0123456789ab", ["court-b"], out)).toBe(true);
    const own = effectCloud.keyOf("p1", "court-a-0123456789ab.mp4");
    expect(copied).toEqual([[effectCloud.keyOf("p1", "court-b-0123456789ab.mp4"), own]]);
    expect(fs.readFileSync(out, "utf8")).toBe(own);
    // One file: the cache's copy is the render's.
    expect(fs.statSync(out).ino).toBe(fs.statSync(effectCloud.cachePath(join(dir, "cache"), own)).ino);
    // Known here, so it goes with the effect's older renders.
    expect(JSON.parse(fs.readFileSync(join(dir, "cloud", "effect-renders.json"), "utf8"))).toEqual({ p1: { "court-a": [own] } });
    // None of this code anywhere: drawn here.
    expect(await effectCloud.fetchRender(app, "p1", "court-c", "ffffffffffff", ["court-b"], join(dir, "renders", "court-c-ffffffffffff.mp4"))).toBe(false);
    // The cloud not reached: drawn here too, never an error.
    spyOn(cloud, "head").mockRejectedValue(new Error("could not reach the relay"));
    expect(await effectCloud.fetchRender(app, "p1", "court-d", "0123456789ab", [], join(dir, "renders", "court-d-0123456789ab.mp4"))).toBe(false);
  } finally {
    for (const spy of spies) spy.mockRestore();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("the render in use before a swap is kept beside the new one, never pushed out by an upload nobody placed", async () => {
  const dir = home();
  const app = appAt(dir);
  const removed: string[][] = [];
  const before = effectCloud.hooks.remove;
  effectCloud.hooks.remove = async (keys) => void removed.push(keys);
  try {
    const key = (n: number) => effectCloud.keyOf("p1", `board-${String(n).padStart(12, "0")}.mp4`);
    await effectCloud.inUse(app, "p1", "board", key(1));
    // Made where the project wasn't held, gone up and listed, never placed.
    effectCloud.replaced(dir, "p1", "board", key(2));
    // The swap here: the render in use until now said, then the new one in use.
    effectCloud.replaced(dir, "p1", "board", key(1));
    await effectCloud.inUse(app, "p1", "board", key(3));
    expect(removed).toEqual([[key(2)]]);
  } finally {
    effectCloud.hooks.remove = before;
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

// #111: mandalorian drew the BERSERK title card again under its own code and deleted the oldest render it knew, which
// the cloud's body still played: the published project's title card answered 404.
test("an old render the project's body still names stays in the cloud, and goes once nothing names it; one whose body can't be read waits", async () => {
  const dir = home();
  const app = appAt(dir);
  const removed: string[][] = [];
  const before = effectCloud.hooks.remove;
  effectCloud.hooks.remove = async (keys) => void removed.push(keys);
  try {
    const key = (n: number) => effectCloud.keyOf("p1", `title-card-${String(n).padStart(12, "0")}.mp4`);
    let named: ReadonlySet<string> | null = new Set([key(1)]);
    effectCloud.hooks.stillNamed = async () => named;
    await effectCloud.inUse(app, "p1", "title-card", key(1));
    await effectCloud.inUse(app, "p1", "title-card", key(2));
    await effectCloud.inUse(app, "p1", "title-card", key(3));
    expect(removed).toEqual([]);
    // The cloud unreachable: nothing goes.
    named = null;
    await effectCloud.inUse(app, "p1", "title-card", key(4));
    expect(removed).toEqual([]);
    // Its body moved on: the old ones go, still the newest two kept.
    named = new Set([key(4)]);
    await effectCloud.inUse(app, "p1", "title-card", key(5));
    expect(removed).toEqual([[key(1), key(2), key(3)]]);
  } finally {
    effectCloud.hooks.remove = before;
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("the render keys a project's body in the cloud names are read from it, again only when its revision changed", async () => {
  const { MockServer } = await import("./mocks/server.ts");
  const { exportsNamedInCloud } = await import("../src/cloud_projects.ts");
  const mock = MockServer.start();
  const restore = mock.useEnv({ EDIT_RELAY_TOKEN: "cloud-token" });
  try {
    expect(await exportsNamedInCloud("p7")).toEqual(new Set());
    const render = "edit/exports/p7/effect-title-card-f8de6b01aa38.mp4";
    mock.cloud.convex.saveElsewhere({ id: "p7", name: "BERSERK", media: [{ id: "m1", effect: "title-card", path: `http://127.0.0.1:7700/api/cloud/preview?key=${encodeURIComponent(render)}`, cloud: { original: render, proxy: render } }] }, "kenobi");
    expect(await exportsNamedInCloud("p7")).toEqual(new Set([render]));
    mock.cloud.convex.saveElsewhere({ id: "p7", name: "BERSERK", media: [] }, "kenobi");
    expect(await exportsNamedInCloud("p7")).toEqual(new Set());
  } finally {
    restore();
    mock.stop();
  }
});
