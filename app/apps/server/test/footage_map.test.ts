import { expect, test } from "bun:test";
import * as fs from "node:fs";

import { cleanCache, evictProject } from "../src/cache_cleanup.ts";
import * as cloudMedia from "../src/cloud_media.ts";
import { footageHeld, footageWhere, machinesHook, noteFetchedFor, pull, pullFloorWarning, pullHooks, reset } from "../src/footage_map.ts";
import { ledger } from "../src/ledger.ts";
import * as storage from "../src/storage.ts";
import { forget, markOpened } from "../src/opened.ts";
import type { Project } from "../src/model.ts";
import { fixtureHome } from "./helpers/home.ts";
import { clip } from "./helpers/model.ts";

const DAY = 24 * 3600 * 1000;

/** A file of `bytes` at `path`, last written `daysAgo`. */
function put(path: string, bytes: number, daysAgo = 0): void {
  fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
  fs.writeFileSync(path, Buffer.alloc(bytes));
  const at = (Date.now() - daysAgo * DAY) / 1000;
  fs.utimesSync(path, at, at);
}

/** A project with two cloud sources, both on its timeline. */
async function twoSources(store: ReturnType<typeof fixtureHome>["store"], name: string): Promise<Project> {
  const live = store.create(name, { width: 1920, height: 1080, fps: 30 });
  const project = structuredClone(live.project);
  project.media = ["a", "b"].map((one) => ({
    id: one, name: `${one}.mp4`, path: `/nowhere/${name}-${one}.mp4`, kind: "video" as const, duration: 10, width: 2, height: 2, fps: 30, has_audio: true,
    cloud: { source: `drive:${name}${one}File01`, original: `edit/originals/drive/${name}${one}File01/${one}.mp4`, proxy: `edit/proxies/drive/${name}${one}File01.mp4`, size: 1000 },
  }));
  const track = project.tracks.find((one) => one.kind === "video")!.id;
  project.clips = [clip({ id: "c1", type: "video", track, start: 0, duration: 300, media: "a" }), clip({ id: "c2", type: "video", track, start: 300, duration: 300, media: "b" })];
  await store.replace(project.id, null, project, "test");
  return project;
}

test("what this machine holds of each project: originals and proxies once each, complete only with every source's original here", async () => {
  const { app, store, cleanup } = fixtureHome("footage-held");
  try {
    reset();
    const cache = store.cacheDir();
    const project = await twoSources(store, "held");
    const [a, b] = project.media;
    // a's original and proxy; b's proxy only.
    put(cloudMedia.localPath(cache, a!.cloud!.original), 1000);
    put(cloudMedia.localPath(cache, a!.cloud!.proxy!), 300);
    put(cloudMedia.localPath(cache, b!.cloud!.proxy!), 200);
    let held = await footageHeld(app);
    expect(held.projects[project.id]).toEqual({ bytes: 1500, complete: false });
    expect(held.totalBytes).toBe(1500);
    // Kept a minute: the heartbeat asks every 15 s.
    put(cloudMedia.localPath(cache, b!.cloud!.original), 1000);
    expect((await footageHeld(app)).projects[project.id]!.bytes).toBe(1500);
    reset();
    held = await footageHeld(app);
    expect(held.projects[project.id]).toEqual({ bytes: 2500, complete: true });
    // Footage a farm task brought down for a project this machine doesn't have counts for that project.
    put(cloudMedia.localPath(cache, "edit/originals/drive/farmFile01/x.mp4"), 4000);
    noteFetchedFor(cache, "p-elsewhere", ["edit/originals/drive/farmFile01/x.mp4"]);
    held = await footageHeld(app);
    expect(held.projects["p-elsewhere"]).toEqual({ bytes: 4000, complete: true });
    expect(held.totalBytes).toBe(6500);
  } finally {
    reset();
    cleanup();
  }
});

test("which machines hold a project's footage comes from their heartbeats, the most first, never a kicked one", async () => {
  const saved = machinesHook.list;
  try {
    machinesHook.list = async () => [
      { machineId: "m1", label: "Sphe's M4", lastSeen: 10, footage: { projects: { p1: { bytes: 5, complete: false } }, totalBytes: 5 } },
      { machineId: "m2", label: "edit-farm-1", kind: "boat", lastSeen: 20, footage: { projects: { p1: { bytes: 9, complete: true } }, totalBytes: 9 } },
      { machineId: "m3", label: "lost laptop", status: "kicked", lastSeen: 30, footage: { projects: { p1: { bytes: 99, complete: true } }, totalBytes: 99 } },
      { machineId: "m4", label: "", lastSeen: 40, footage: null },
    ];
    expect(await footageWhere("p1", "/nonexistent")).toEqual([
      { machine: "edit-farm-1", bytes: 9, complete: true, lastSeen: 20 },
      { machine: "Sphe's M4", bytes: 5, complete: false, lastSeen: 10 },
    ]);
    expect(await footageWhere("p2", "/nonexistent")).toEqual([]);
  } finally {
    machinesHook.list = saved;
  }
});

test("footage no project here uses goes once untouched a week, room or not; newer stays", () => {
  const { app, store, cleanup } = fixtureHome("footage-nobodys");
  try {
    const cache = store.cacheDir();
    const week = `${cache}/cloud/proxies/drive/oldFarmFile01.mp4`;
    const days = `${cache}/cloud/proxies/drive/newFarmFile01.mp4`;
    const original = `${cache}/cloud/originals/drive/oldFarmFile01/x.mp4`;
    put(week, 1000, 8);
    put(days, 1000, 5);
    put(original, 1000, 8);
    // Plenty of room: the week-old proxy goes; the original only once R2 says it holds it.
    cleanCache(app, false, Date.now(), { freeBytes: 0, free: 1e12 });
    expect([week, days, original].map((path) => fs.existsSync(path))).toEqual([false, true, true]);
    cleanCache(app, false, Date.now(), { freeBytes: 0, free: 1e12, confirmed: new Set([original]) });
    expect(fs.existsSync(original)).toBe(false);
  } finally {
    cleanup();
  }
});

test("a project's footage let go by hand: its newest copies too, its originals once R2 holds them; never while it's open", async () => {
  const { app, store, cleanup } = fixtureHome("footage-evict");
  try {
    const cache = store.cacheDir();
    ledger.useRoots([]);
    const project = await twoSources(store, "evict");
    const other = await twoSources(store, "kept");
    const [a, b] = project.media;
    // Written minutes ago: an ordinary pass keeps them (they may be playing).
    put(cloudMedia.localPath(cache, a!.cloud!.original), 1000);
    put(cloudMedia.localPath(cache, a!.cloud!.proxy!), 300);
    put(cloudMedia.localPath(cache, b!.cloud!.original), 1000);
    put(cloudMedia.localPath(cache, other.media[0]!.cloud!.proxy!), 300);
    // Open now: refused.
    markOpened(store.home, project.id, Date.now());
    let done = await evictProject(app, project.id, Date.now(), async () => null);
    expect(done.files).toBe(0);
    expect(done.kept).toContain("open here");
    // Closed a day ago (an open in the last 3 days keeps a project in work: only by hand does it go).
    fs.rmSync(`${store.home}/opened.json`);
    forget(store.home);
    markOpened(store.home, project.id, Date.now() - DAY);
    // R2 holds a's original at its size, not b's.
    done = await evictProject(app, project.id, Date.now(), async (key) => (key === a!.cloud!.original ? { size: 1000 } : null));
    expect(fs.existsSync(cloudMedia.localPath(cache, a!.cloud!.original))).toBe(false);
    expect(fs.existsSync(cloudMedia.localPath(cache, a!.cloud!.proxy!))).toBe(false);
    expect(fs.existsSync(cloudMedia.localPath(cache, b!.cloud!.original))).toBe(true);
    expect(done).toMatchObject({ freed: 1300, files: 2 });
    expect(done.kept).toContain("1 of its files stay");
    // Another project's copies of the last hours stay.
    expect(fs.existsSync(cloudMedia.localPath(cache, other.media[0]!.cloud!.proxy!))).toBe(true);
  } finally {
    forget(store.home);
    cleanup();
  }
});

test("footage pull warns and refuses below the 15 GB floor unless forced", async () => {
  const { app, store, cleanup } = fixtureHome("footage-pull-floor");
  const realFree = storage.diskHooks.free;
  const realFetch = pullHooks.fetchKey;
  const realPreviews = pullHooks.fetchPreviews;
  const token = process.env.EDIT_RELAY_TOKEN;
  try {
    reset();
    process.env.EDIT_RELAY_TOKEN = "test-token";
    const project = await twoSources(store, "pull-floor");
    await store.update(project.id, "test", (one) => {
      for (const media of one.media) if (media.cloud) media.cloud.size = 5e9;
    });
    // 18 GB free, 10 GB to pull: enough for a write's floor, but only 8 GB left of the 15 GB Edit keeps free.
    storage.diskHooks.free = () => 18e9;
    expect(pullFloorWarning(store.cacheDir(), 10e9)).toContain("would leave about 8.0 GB free, under the 15 GB");
    expect(() => pull(app, project.id)).toThrow("use --force to pull it anyway");
    expect(pullHooks.fetchKey).toBe(realFetch);
    let fetches = 0;
    pullHooks.fetchKey = async () => {
      fetches += 1;
    };
    pullHooks.fetchPreviews = () => {};
    const state = pull(app, project.id, { force: true });
    expect(state.warning).toContain("under the 15 GB Edit keeps free");
    expect(state.files).toBe(2);
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(fetches).toBeGreaterThan(0);
  } finally {
    reset();
    storage.diskHooks.free = realFree;
    pullHooks.fetchKey = realFetch;
    pullHooks.fetchPreviews = realPreviews;
    if (token === undefined) delete process.env.EDIT_RELAY_TOKEN;
    else process.env.EDIT_RELAY_TOKEN = token;
    storage.resetRoom();
    cleanup();
  }
});
