// The render farm's chunk primitives (export_farm.ts): what a chunk is keyed by on any machine, the chunk cache's
// budget, where chunks and snapshots go in R2, and a snapshot read back only as it was frozen. Nothing here renders.
import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import * as fs from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import type { App } from "../src/app.ts";
import { validKey } from "../src/cloud.ts";
import { assemble, cacheBytes, chunkFile, chunkObject, encodersHere, loadSnapshot, portableContents, snapshotObject, trimCache } from "../src/export_farm.ts";
import { contentOf } from "../src/exports.ts";
import type { Media, Project } from "../src/model.ts";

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
  expect(snapshot.startsWith("edit/exports/p1794436996566-38/")).toBe(true);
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
  const snapshot = { version: 1, build: "test", name: "t", project: { id: "p", media: [], clips: [] }, options: {}, plan: { start: 0, end: 900, width: 1920, height: 1080, audio: true }, fps: 30, encoder: "sw-x264", extension: "mp4", chunks: [{ key: "k1", from: 0, to: 450 }, { key: "k2", from: 450, to: 900 }], extra: {} };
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
