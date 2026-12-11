// The render farm's chunk primitives (export_farm.ts): what a chunk is keyed by on any machine, the chunk cache's
// budget, where chunks and snapshots go in R2, a snapshot read back only as it was frozen, and a channel's watermark
// carried so a farm's chunk is keyed and drawn as a local export of it is. Nothing here renders.
import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import * as fs from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import type { App } from "../src/app.ts";
import { validKey } from "../src/cloud.ts";
import { assemble, cacheBytes, chunkFile, chunkObject, drawn, encodersHere, loadSnapshot, planChunks, portableContents, prerenderBatches, snapshotObject, trimCache } from "../src/export_farm.ts";
import { contentOf, contentsOf, notePicture } from "../src/exports.ts";
import { withWatermark } from "../src/channel_marks.ts";
import { jsonForSerde } from "../src/rust.ts";
import { freshNative, scratch as scratchHome } from "./helpers/home.ts";
import type { Media, Project } from "../src/model.ts";

test("idle rendering skips the cached hour between changed chunks and bounds each batch", () => {
  const frames = [0, 108000, 108030, 108060].map((from) => ({ from, to: from + 30 }));
  expect([...prerenderBatches(frames, 2)]).toEqual([frames.slice(0, 1), frames.slice(1, 3), frames.slice(3)]);
  expect([...prerenderBatches([], 2)]).toEqual([]);
});

const ORIGINAL = "edit/originals/sha256/ab12/a b.mp4";
const cloud = { source: "sha256:ab12", original: ORIGINAL, proxy: "edit/proxies/sha256/ab12.mp4", size: 1000 };

function media(fields: Partial<Media>): Media {
  return { id: "m1", name: "a.mp4", path: "/nowhere/a.mp4", kind: "video", duration: 60, width: 1920, height: 1080, fps: 30, has_audio: true, ...fields } as Media;
}

function scratch(name: string): string {
  return fs.mkdtempSync(join(tmpdir(), `edit-farm-${name}-`));
}

test("a chunk is keyed the same on any machine: footage by its cloud source, as the export reading its original keys it", () => {
  // Planned where the edit plays from a proxy here; rendered where it's read through the original's URL.
  const planned = media({ cloud, path: "/cache/cloud/proxies/sha256/ab12.mp4" });
  const rendered = media({ cloud, path: `https://acct.r2.example/bucket/${ORIGINAL.replace(" ", "%20")}?X-Amz-Signature=1` });
  const project = { media: [planned, media({ id: "g", effect: "subs-01", effect_key: "c50d", stacked_alpha: true }), media({ id: "own", path: "/home/x/own.mp4" })] } as unknown as Project;
  const contents = portableContents(project);
  expect(contents.m1).toBe(contentOf(rendered, () => null)!);
  expect(contents.g).toBe(contentOf(project.media[1]!, () => null)!);
  // A file only this machine has isn't named: it's keyed by its file, and never sent elsewhere.
  expect(contents.own).toBeUndefined();
});

test("chunks and snapshots go where the relay lets Edit write, a snapshot under its project", () => {
  expect(validKey(chunkObject("0123456789abcdef0123456789abcdef", "mp4"))).toBe(true);
  const snapshot = snapshotObject("p1794436996566-38", "a".repeat(64));
  expect(validKey(snapshot)).toBe(true);
  // One prefix for every snapshot (an R2 lifecycle rule expires them), by project (the relay lets who may open it read it).
  expect(snapshot).toBe(`edit/farm-snapshots/p1794436996566-38/${"a".repeat(64)}.json`);
  expect(encodersHere()).toContain("sw-x264");
});

test("the chunk cache keeps to its budget: half-written leftovers go, then the least recently used", async () => {
  const cache = scratch("trim");
  const dir = join(cache, "render-chunks");
  fs.mkdirSync(dir, { recursive: true });
  const now = Date.now();
  const put = (name: string, bytes: number, ageMs: number) => {
    const path = join(dir, name);
    fs.writeFileSync(path, Buffer.alloc(bytes));
    const at = new Date(now - ageMs);
    fs.utimesSync(path, at, at);
    return path;
  };
  const old = put("aa.mp4", 400, 3 * 3600_000);
  const middle = put("bb.mp4", 400, 2 * 3600_000);
  const fresh = put("cc.mp4", 400, 60_000);
  const left = put("dd.123-0.partial.mp4", 100, 2 * 3600_000);
  const writing = put("ee.123-1.partial.mp4", 100, 1000);
  const removed = await trimCache(cache, 800, now);
  expect(removed).toBe(500);
  expect([old, middle, fresh, left, writing].map((path) => fs.existsSync(path))).toEqual([false, true, true, false, true]);
  expect(await cacheBytes(cache)).toBe(900);
  expect(chunkFile(cache, "cc", "mp4")).toBe(fresh);
  fs.rmSync(cache, { recursive: true, force: true });
});

test("a snapshot is read back only as it was frozen, and only its own chunks are assembled", async () => {
  const cache = scratch("snapshot");
  const app = { store: { cacheDir: () => cache, home: cache } } as unknown as App;
  const snapshot = { version: 2, build: "test", name: "t", project: { id: "p", media: [], clips: [] }, options: {}, plan: { start: 0, end: 900, width: 1920, height: 1080, audio: true }, fps: 30, encoder: "sw-x264", extension: "mp4", chunks: [{ key: "k1", from: 0, to: 450 }, { key: "k2", from: 450, to: 900 }], contents: {}, extra: {} };
  const text = JSON.stringify(snapshot);
  const hash = createHash("sha256").update(text).digest("hex");
  fs.mkdirSync(join(cache, "farm-snapshots"), { recursive: true });
  fs.writeFileSync(join(cache, "farm-snapshots", `${hash}.json`), text);
  const key = snapshotObject("p", hash);
  expect((await loadSnapshot(app, key)).chunks.map((one) => one.key)).toEqual(["k1", "k2"]);
  await expect(assemble(app, key, ["k1"], new AbortController().signal)).rejects.toThrow("those aren't this export's chunks");
  // Changed on the disk: refused (and forgotten), never rendered from.
  fs.writeFileSync(join(cache, "farm-snapshots", `${hash}.json`), text.replace("k2", "k3"));
  await expect(loadSnapshot(app, key)).rejects.toThrow("came back different");
  expect(fs.existsSync(join(cache, "farm-snapshots", `${hash}.json`))).toBe(false);
  fs.rmSync(cache, { recursive: true, force: true });
});

test("a channel's watermark rides in the snapshot: the farm draws and keys its chunks exactly as a local export of the channel does", async () => {
  const { dir, cleanup } = scratchHome("farm-watermark");
  try {
    const home = join(dir, "home");
    const cache = join(home, "cache");
    const native = freshNative(home);
    // The channel's uploaded picture, here already (channel_marks.ts `uploadFile`), and its mark.
    const bytes = new TextEncoder().encode("a channel's logo");
    const sha = createHash("sha256").update(bytes).digest("hex");
    fs.mkdirSync(join(cache, "watermarks"), { recursive: true });
    fs.writeFileSync(join(cache, "watermarks", `${sha}.png`), bytes);
    const mark = `up/si/${sha}.png`;
    native.probe = async () => ({ kind: "image", duration: 0, width: 400, height: 200, fps: 0, has_audio: false });
    native.exportPlan = () => ({ plan: { start: 0, end: 300, width: 1920, height: 1080, audio: true }, fps: 30 }) as never;
    // The engine's split, faked: one chunk keyed by what's on screen (the project's media by content, else by file).
    const seen: { json: string; contents: Record<string, string> }[] = [];
    native.exportChunks = async (input) => {
      seen.push({ json: input.project.json, contents: input.contents ?? {} });
      const project = JSON.parse(input.project.json) as Project;
      const key = createHash("sha256").update(JSON.stringify(project.media.map((one) => input.contents?.[one.id] ?? `file:${one.path}`))).digest("hex").slice(0, 32);
      return { encoder: input.options.encoder ?? "hw-videotoolbox", extension: "mp4", chunks: [{ key, start: input.plan.start, end: input.plan.end }] } as never;
    };
    const { newProject } = await import("../src/project.ts");
    const edit = newProject("p1", "Case", { width: 1920, height: 1080, fps: 30 });
    edit.channel = "si";
    edit.media.push(media({ cloud, path: "/cache/proxies/a.mp4" }));
    edit.clips.push({ id: "c1", track: "v1", type: "video", name: "a", color: "blue", start: 0, duration: 300, fade_in: 0, fade_out: 0, media: "m1", source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1 } as never);
    const app = { store: { get: () => ({ project: edit, rev: 1 }), home, cacheDir: () => cache }, native, library: {} } as unknown as App;
    // Its own encoder: no cloud needed to plan it here.
    const planned = await planChunks(app, "p1", { extra: { watermark: mark } }, "hw-videotoolbox");
    expect(planned.snapshotKey.startsWith("edit/farm-snapshots/p1/")).toBe(true);
    const snapshot = await loadSnapshot(app, planned.snapshotKey);
    // The edit kept as it is (the registry lays the watermark again on assembly), the mark to lay, and what it adds.
    expect(snapshot.project.media.map((one) => one.id)).toEqual(["m1"]);
    expect(snapshot.extra.watermark).toBe(mark);
    expect(snapshot.watermark).toMatchObject({ object: `edit/farm-snapshots/p1/${sha}.png`, sha256: sha });
    // Drawn back, it's exactly the timeline channel_marks.ts lays over the edit, which the engine keyed.
    const local = withWatermark(edit, snapshot.plan, snapshot.watermark!.media, [[snapshot.plan.start, snapshot.plan.end]]);
    // (The snapshot is kept with sorted keys: the same project to the engine.)
    expect(JSON.parse(jsonForSerde(drawn(snapshot)))).toEqual(JSON.parse(jsonForSerde(local)));
    expect(JSON.parse(seen[0]!.json)).toEqual(JSON.parse(jsonForSerde(local)));
    // Keyed by the picture's bytes: a local export's contents (exports.ts) and a worker's copy elsewhere agree.
    const id = snapshot.watermark!.media.id;
    expect(snapshot.contents[id]).toBe(`picture:${sha}:400x200`);
    expect(contentsOf(local, () => null)[id]).toBe(snapshot.contents[id]!);
    const elsewhere = join(dir, "other-machine.png");
    fs.writeFileSync(elsewhere, bytes);
    notePicture(elsewhere, sha);
    expect(portableContents(drawn(snapshot, elsewhere))[id]).toBe(snapshot.contents[id]!);
    expect(contentOf(media({ id: "x", kind: "image", path: join(dir, "unknown.png"), width: 400, height: 200 }), () => null)).toBeNull();
    // The same edit with no watermark is another export: other chunks.
    const plain = await planChunks(app, "p1", {}, "hw-videotoolbox");
    expect(plain.chunks[0]!.key).not.toBe(planned.chunks[0]!.key);
    expect((await loadSnapshot(app, plain.snapshotKey)).watermark).toBeUndefined();
  } finally {
    cleanup();
  }
});
