import { expect, spyOn, test } from "bun:test";
import * as fs from "node:fs";
import * as path from "node:path";

import { createHash } from "node:crypto";

import { areaOf, cacheView, cleanCache, cleanCloudPreviews, cleanExports, cleanNow, cleanPass, confirmOriginals, ownerToken } from "../src/cache_cleanup.ts";
import { rootsOf } from "../src/ledger.ts";
import * as jobs from "../src/jobs.ts";
import * as storage from "../src/storage.ts";
import { ledger } from "../src/storage.ts";
import { pin } from "../src/export_excerpts.ts";
import { forget, markOpened } from "../src/opened.ts";
import { PLAYBACK_ROUTE, playbackPath } from "../src/cloud_playback.ts";
import * as localPreviews from "../src/local_previews.ts";
import { nativeSources } from "../src/native_preview.ts";
import * as cloud from "../src/cloud.ts";
import * as cloudMedia from "../src/cloud_media.ts";
import { fixtureHome } from "./helpers/home.ts";
import { clip } from "./helpers/model.ts";

test("the cache loses rebuildable files of media nobody uses and old half-written ones, never paid analysis or what's in use", async () => {
  const { dir, app, store, cleanup } = fixtureHome("cache-clean");
  try {
    const cache = store.cacheDir();
    const footage = `${dir}/used.mp4`;
    fs.writeFileSync(footage, "x");
    const live = store.create("p", { width: 1920, height: 1080, fps: 30 });
    const project = structuredClone(live.project);
    project.media = [{ id: "m1", name: "used.mp4", path: footage, kind: "video", duration: 1, width: 2, height: 2, fps: 30, has_audio: false }];
    await store.replace(project.id, null, project, "test");
    const usedKey = app.native.mediaKey(footage);
    const old = Date.now() - 3 * 24 * 3600 * 1000;
    const put = (path: string, bytes: number, at = old) => {
      fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
      fs.writeFileSync(path, Buffer.alloc(bytes));
      fs.utimesSync(path, at / 1000, at / 1000);
    };
    // Used: everything stays but an old half-written file.
    put(`${cache}/${usedKey}/preview.mp4`, 10);
    put(`${cache}/${usedKey}/preview.partial.mp4.sb-a0dac0bf-H5wfgu`, 20);
    // Nobody's: the previews go, the transcript and watch answers stay.
    const gone = "0123456789abcdef";
    put(`${cache}/${gone}/preview.mp4`, 30);
    put(`${cache}/${gone}/preview-light.mp4`, 40);
    put(`${cache}/${gone}/thumbs.jpg`, 5);
    put(`${cache}/${gone}/transcript.json`, 7);
    put(`${cache}/${gone}/watch/abc.json`, 3);
    // Nobody's but touched just now: stays.
    put(`${cache}/fedcba9876543210/preview.mp4`, 50, Date.now());
    // An export's leftover chunks go after a few days (a share's review pieces too); its manifest and fresh ones stay.
    const p = project.id;
    put(`${cache}/export-chunks/${p}/0123.mp4`, 11);
    put(`${cache}/export-chunks/${p}/4567.mp4`, 13, Date.now());
    put(`${cache}/export-chunks/${p}/manifest-v1.json`, 2);
    put(`${cache}/export-chunks/${p}/sound/89ab.aac`, 17);
    put(`${cache}/export-chunks/${p}/sound/cdef.aac`, 19, Date.now());
    put(`${cache}/export-chunks/${p}/review/0a1b.mp4`, 23);
    put(`${cache}/export-chunks/${p}/review/2c3d.mp4`, 29, Date.now());
    // A failed share's review copy goes after a few days; its poster and a fresh one stay.
    put(`${cache}/reviews/${p}/old.mp4`, 7);
    put(`${cache}/reviews/${p}/old.jpg`, 3);
    put(`${cache}/reviews/${p}/new.mp4`, 9, Date.now());
    // A half-written sound excerpt a stopped cut left in the cloud copies goes after a day (Nov 4's sat for weeks); one
    // written just now, and a whole one, stay.
    put(`${cache}/cloud/sound/excerpts/youtube/abc/1-2.mp4.mov.partial.mov`, 31);
    put(`${cache}/cloud/sound/excerpts/youtube/abc/3-4.mp4.mov.partial.mov`, 37, Date.now());
    const dry = cleanCache(app, true);
    expect(dry.bytes).toBe(20 + 30 + 40 + 5 + 11 + 17 + 23 + 7 + 31);
    expect(fs.existsSync(`${cache}/${gone}/preview.mp4`)).toBe(true);
    const done = cleanCache(app, false);
    expect(fs.existsSync(`${cache}/export-chunks/${p}/0123.mp4`)).toBe(false);
    expect(fs.existsSync(`${cache}/export-chunks/${p}/4567.mp4`)).toBe(true);
    expect(fs.existsSync(`${cache}/export-chunks/${p}/sound/89ab.aac`)).toBe(false);
    expect(fs.existsSync(`${cache}/export-chunks/${p}/sound/cdef.aac`)).toBe(true);
    expect(fs.existsSync(`${cache}/export-chunks/${p}/manifest-v1.json`)).toBe(true);
    expect(fs.existsSync(`${cache}/reviews/${p}/old.mp4`)).toBe(false);
    expect(fs.existsSync(`${cache}/reviews/${p}/old.jpg`)).toBe(true);
    expect(fs.existsSync(`${cache}/reviews/${p}/new.mp4`)).toBe(true);
    expect(fs.existsSync(`${cache}/export-chunks/${p}/review/0a1b.mp4`)).toBe(false);
    expect(fs.existsSync(`${cache}/export-chunks/${p}/review/2c3d.mp4`)).toBe(true);
    expect(done.bytes).toBe(153 + 31);
    expect(fs.existsSync(`${cache}/cloud/sound/excerpts/youtube/abc/1-2.mp4.mov.partial.mov`)).toBe(false);
    expect(fs.existsSync(`${cache}/cloud/sound/excerpts/youtube/abc/3-4.mp4.mov.partial.mov`)).toBe(true);
    expect(fs.existsSync(`${cache}/${usedKey}/preview.mp4`)).toBe(true);
    expect(fs.existsSync(`${cache}/${usedKey}/preview.partial.mp4.sb-a0dac0bf-H5wfgu`)).toBe(false);
    expect(fs.existsSync(`${cache}/${gone}/preview.mp4`)).toBe(false);
    expect(fs.existsSync(`${cache}/${gone}/transcript.json`)).toBe(true);
    expect(fs.existsSync(`${cache}/${gone}/watch/abc.json`)).toBe(true);
    expect(fs.existsSync(`${cache}/fedcba9876543210/preview.mp4`)).toBe(true);
  } finally {
    cleanup();
  }
});

test("a Drive download goes days after its last export, never one a project uses or a file of the user's", async () => {
  const { dir, app, store, cleanup } = fixtureHome("cache-drive");
  try {
    const cache = store.cacheDir();
    const live = store.create("p", { width: 1920, height: 1080, fps: 30 });
    const uploads = store.uploadsDir(live.project.id);
    const make = (path: string) => {
      fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
      fs.writeFileSync(path, "video");
      return path;
    };
    const old = make(`${uploads}/drive/1yg-M2MtATPMklbr1buzd0mgR9sNzsgOZ/Old.mp4`);
    const fresh = make(`${uploads}/drive/1v-D25jVesJWbr72fktxOvccIIeX11aHz/Fresh.mp4`);
    const theirs = make(`${dir}/Movies/drive/1abcdefghijk/Mine.mp4`);
    const inUse = make(`${uploads}/drive/1zzzzzzzzzzzz/Used.mp4`);
    const project = structuredClone(live.project);
    project.media = [{ id: "m1", name: "Used.mp4", path: inUse, kind: "video", duration: 1, width: 2, height: 2, fps: 30, has_audio: false }];
    await store.replace(project.id, null, project, "test");
    for (const [key, path] of [["a", old], ["b", fresh], ["c", theirs], ["d", inUse]] as const) {
      cloudMedia.rememberLocalOriginal(cache, `edit/originals/sha256/${key}/x.mp4`, path);
    }
    // Four days pass for all but the fresh one, which an export just read.
    const later = Date.now() + 4 * 24 * 3600 * 1000;
    const known = cloudMedia.readLocalOriginals(cache);
    known["edit/originals/sha256/b/x.mp4"]!.used_ms = later;
    cloudMedia.writeLocalOriginals(cache, known);
    cleanCache(app, false, later);
    expect(fs.existsSync(old)).toBe(false);
    expect(fs.existsSync(fresh)).toBe(true);
    expect(fs.existsSync(theirs)).toBe(true);
    expect(fs.existsSync(inUse)).toBe(true);
    expect(Object.keys(cloudMedia.readLocalOriginals(cache)).sort()).toEqual(["edit/originals/sha256/b/x.mp4", "edit/originals/sha256/c/x.mp4", "edit/originals/sha256/d/x.mp4"]);
  } finally {
    cleanup();
  }
});

test("legacy previews by project state: a project left 9 days lets its go at any pass, one left 5 days only for room, one saved today never; paid analysis stays", async () => {
  const { dir, app, store, cleanup } = fixtureHome("cache-limit");
  try {
    const cache = store.cacheDir();
    const day = 24 * 3600 * 1000;
    const projects = store.home + "/projects";
    // Three projects, saved 9, 5 and 0 days ago, each with its own footage.
    const keys: string[] = [];
    for (const [name, daysAgo] of [["oldest", 9], ["older", 5], ["recent", 0]] as const) {
      const footage = `${dir}/${name}.mp4`;
      fs.writeFileSync(footage, name);
      const live = store.create(name, { width: 1920, height: 1080, fps: 30 });
      const project = structuredClone(live.project);
      project.media = [{ id: "m1", name: `${name}.mp4`, path: footage, kind: "video", duration: 1, width: 2, height: 2, fps: 30, has_audio: false }];
      await store.replace(project.id, null, project, "test");
      const at = (Date.now() - daysAgo * day) / 1000;
      fs.utimesSync(`${projects}/${project.id}.json`, at, at);
      const key = app.native.mediaKey(footage);
      keys.push(key);
      fs.mkdirSync(`${cache}/${key}`, { recursive: true });
      fs.writeFileSync(`${cache}/${key}/preview.mp4`, Buffer.alloc(1000));
      fs.writeFileSync(`${cache}/${key}/preview.done`, "");
      // Made when the project was (a preview made just now is never trimmed).
      for (const made of ["preview.mp4", "preview.done"]) fs.utimesSync(`${cache}/${key}/${made}`, at, at);
      fs.writeFileSync(`${cache}/${key}/transcript.json`, Buffer.alloc(10));
    }
    const [oldest, older, recent] = keys as [string, string, string];
    // Plenty of room: the one left 9 days (let go, as a done one is) gives its previews up; the others keep theirs.
    const dry = cleanCache(app, true, Date.now(), { freeBytes: 0, free: 1e12 });
    expect(dry.bytes).toBe(1000);
    expect(fs.existsSync(`${cache}/${oldest}/preview.mp4`)).toBe(true);
    cleanCache(app, false, Date.now(), { freeBytes: 0, free: 1e12 });
    expect(fs.existsSync(`${cache}/${oldest}/preview.mp4`)).toBe(false);
    expect(fs.existsSync(`${cache}/${oldest}/preview.done`)).toBe(false);
    expect(fs.existsSync(`${cache}/${oldest}/transcript.json`)).toBe(true);
    expect(fs.existsSync(`${cache}/${older}/preview.mp4`)).toBe(true);
    // Room wanted: the one left 5 days (idle) gives its up too, never the one in work.
    cleanCache(app, false, Date.now(), { freeBytes: 2e12, free: 1e12 });
    expect(fs.existsSync(`${cache}/${older}/preview.mp4`)).toBe(false);
    expect(fs.existsSync(`${cache}/${older}/transcript.json`)).toBe(true);
    expect(fs.existsSync(`${cache}/${recent}/preview.mp4`)).toBe(true);
  } finally {
    cleanup();
  }
});

test("with a project's footage missing, no media folder is taken for unused; a hard-linked preview counts once", async () => {
  const { dir, app, store, cleanup } = fixtureHome("cache-unplugged");
  try {
    const cache = store.cacheDir();
    const live = store.create("Case", { width: 1920, height: 1080, fps: 30 });
    const project = structuredClone(live.project);
    project.media = [{ id: "m1", name: "a.mp4", path: "/Volumes/LaCie/gone/a.mp4", kind: "video", duration: 1, width: 2, height: 2, fps: 30, has_audio: false }];
    await store.replace(project.id, null, project, "test");
    // Some folder no project's key names: with a file missing, it may be that one's.
    const stray = `${cache}/0123456789abcdef`;
    fs.mkdirSync(stray, { recursive: true });
    fs.writeFileSync(`${stray}/preview.mp4`, Buffer.alloc(500));
    fs.linkSync(`${stray}/preview.mp4`, `${stray}/proxy.mp4`);
    const old = (Date.now() - 30 * 24 * 3600 * 1000) / 1000;
    fs.utimesSync(`${stray}/preview.mp4`, old, old);
    expect(cleanCache(app, true).files).toBe(0);
    expect(fs.existsSync(`${stray}/preview.mp4`)).toBe(true);
    // The footage back: now it's plainly unused, and its 500 bytes are counted once.
    project.media = [];
    await store.replace(project.id, null, project, "test");
    const report = cleanCache(app, true);
    expect(report.bytes).toBe(500);
    void dir;
  } finally {
    cleanup();
  }
});

test("copies no project uses go for room, oldest first; recent ones stay", () => {
  const { app, store, cleanup } = fixtureHome("cache-cloud");
  try {
    const cache = store.cacheDir();
    const old = (Date.now() - 5 * 24 * 3600 * 1000) / 1000;
    const put = (path: string, bytes: number, at?: number) => {
      fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
      fs.writeFileSync(path, Buffer.alloc(bytes));
      if (at !== undefined) fs.utimesSync(path, at, at);
    };
    put(`${cache}/cloud/proxies/drive/old.mp4`, 1000, old);
    put(`${cache}/cloud/proxies/drive/new.mp4`, 1000);
    // Room enough: nothing.
    expect(cleanCache(app, true, Date.now(), { freeBytes: 0, free: 1e12 }).bytes).toBe(0);
    const dry = cleanCache(app, true, Date.now(), { freeBytes: 1e12 + 1500, free: 1e12 });
    expect(dry.bytes).toBe(1000);
    expect(fs.existsSync(`${cache}/cloud/proxies/drive/old.mp4`)).toBe(true);
    cleanCache(app, false, Date.now(), { freeBytes: 1e12 + 1500, free: 1e12 });
    expect(fs.existsSync(`${cache}/cloud/proxies/drive/old.mp4`)).toBe(false);
    expect(fs.existsSync(`${cache}/cloud/proxies/drive/new.mp4`)).toBe(true);
  } finally { cleanup(); }
});

test("cloud-only cleanup verifies R2 and removes legacy previews and their aliases; the whole proxy copy, paid analysis and pending uploads stay", async () => {
  const { app, store, cleanup } = fixtureHome("cache-streamed");
  try {
    const cache = store.cacheDir();
    const key = "edit/proxies/sha256/abc.mp4";
    const local = cloudMedia.localPath(cache, key);
    fs.mkdirSync(local.slice(0, local.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(local, "video");
    const alias = app.native.mediaKey(local);
    const legacy = "0123456789abcdef";
    const put = (name: string, bytes: string) => {
      fs.mkdirSync(name.slice(0, name.lastIndexOf("/")), { recursive: true });
      fs.writeFileSync(name, bytes);
    };
    put(`${cache}/${alias}/preview.mp4`, "preview");
    put(`${cache}/${alias}/transcript.json`, '{"words":[]}');
    put(`${cache}/${alias}/watch/keys.json`, JSON.stringify({ keys: [legacy] }));
    put(`${cache}/${legacy}/preview-light.mp4`, "light");
    put(`${cache}/${legacy}/watch/answer.json`, "paid answer");
    const id = store.create("cloud", { width: 1920, height: 1080, fps: 30 }).project.id;
    await store.update(id, "test", (project) => {
      project.media.push({ id: "m1", name: "clip", path: local, kind: "video", duration: 1, fps: 30, width: 2, height: 2, has_audio: false,
        cloud: { source: "sha256:abc", original: "edit/originals/sha256/abc/a.mov", proxy: key, size: 10 } });
    });
    const head = async () => ({ size: 5 });
    // The two legacy previews; never the whole copy, though R2 has it at its size.
    expect((await cleanCloudPreviews(app, true, head)).files).toBe(2);
    // A missing cloud copy, or an unreachable cloud, is not permission to delete.
    expect((await cleanCloudPreviews(app, false, async () => null)).files).toBe(0);
    expect((await cleanCloudPreviews(app, false, async () => { throw new Error("offline"); })).files).toBe(0);
    // An unreadable jobs file: any copy might be an upload's, so nothing goes.
    fs.writeFileSync(`${store.home}/jobs.json`, "{");
    expect((await cleanCloudPreviews(app, false, head)).files).toBe(0);
    fs.writeFileSync(`${store.home}/jobs.json`, JSON.stringify([{ kind: "upload", args: { local } }]));
    expect((await cleanCloudPreviews(app, false, head)).files).toBe(2);
    expect(fs.existsSync(`${cache}/${alias}/preview.mp4`) || fs.existsSync(`${cache}/${legacy}/preview-light.mp4`)).toBe(false);
    expect(fs.existsSync(`${cache}/${legacy}/watch/answer.json`)).toBe(true);
    expect(fs.existsSync(`${cache}/${alias}/transcript.json`)).toBe(true);
    const target = app.media.paths(playbackPath(key, app.port)).transcript;
    expect(fs.readFileSync(target, "utf8")).toBe('{"words":[]}');
    fs.writeFileSync(`${store.home}/jobs.json`, "[]");
    expect((await cleanCloudPreviews(app, false, head)).files).toBe(0);
    expect(fs.existsSync(local)).toBe(true);
  } finally { cleanup(); }
});

test("a whole preview the native player reads stays through every clean with room; short of it, the idle project gives its up, never the one in work, and the player streams it and fetches it again", async () => {
  const { app, store, cleanup } = fixtureHome("cache-native-copies");
  const fetched: string[] = [];
  const fetch = spyOn(localPreviews.hooks, "fetch").mockImplementation(async (key) => { fetched.push(key); });
  try {
    const cache = store.cacheDir();
    const hour = 3600 * 1000;
    const old = (Date.now() - 5 * 24 * hour) / 1000;
    const ids: Record<string, string> = {};
    const copies: Record<string, string> = {};
    const proxies: Record<string, string> = {};
    for (const name of ["open", "stale"]) {
      const id = store.create(name, { width: 1920, height: 1080, fps: 30 }).project.id;
      const proxy = `edit/proxies/drive/${name}File01.mp4`;
      await store.update(id, "test", (project) => {
        project.media.push({ id: "m1", name: `${name}.mp4`, path: playbackPath(proxy, app.port), kind: "video", duration: 1, fps: 30, width: 2, height: 2, has_audio: false,
          cloud: { source: `drive:${name}File01`, original: `edit/originals/drive/${name}File01/${name}.mp4`, proxy, size: 1000 } });
        project.clips.push(clip({ id: "c1", type: "video", track: "v1", media: "m1", start: 0, duration: 30, source_in: 0 }));
      });
      const local = cloudMedia.localPath(cache, proxy);
      fs.mkdirSync(local.slice(0, local.lastIndexOf("/")), { recursive: true });
      fs.writeFileSync(local, Buffer.alloc(1000));
      fs.utimesSync(local, old, old);
      ids[name] = id;
      copies[name] = local;
      proxies[name] = proxy;
    }
    const sources = async (name: string) =>
      ((await (await nativeSources(app, store.get(ids[name]!)!.project)).json()) as { sources: Record<string, string> }).sources.m1;
    // The native player reads both from here.
    expect(await sources("open")).toBe(copies.open!);
    expect(await sources("stale")).toBe(copies.stale!);
    markOpened(store.home, ids.open!, Date.now() - hour);
    markOpened(store.home, ids.stale!, Date.now() - 72 * hour);
    // Not saved since it was last opened, three days ago.
    const days = (Date.now() - 72 * hour) / 1000;
    fs.utimesSync(`${store.home}/projects/${ids.stale!}.json`, days, days);
    // R2 has both at their size, and the disk has room: both stay.
    expect((await cleanCloudPreviews(app, false, async () => ({ size: 1000 }))).files).toBe(0);
    expect(cleanCache(app, false, Date.now(), { freeBytes: 0, free: 1e12 }).files).toBe(0);
    expect(fs.existsSync(copies.open!) && fs.existsSync(copies.stale!)).toBe(true);
    // Short of room: the one opened three days ago (idle) goes; the one open an hour ago (in work) stays, however short.
    const heard: unknown[] = [];
    const stop = store.subscribe((event) => heard.push(event));
    const report = cleanCache(app, false, Date.now(), { freeBytes: 2e12, free: 1e12 });
    stop();
    // The window reading it hears so (its page asks for its sources again), not at its next jump.
    expect(heard).toContainEqual({ type: "native-sources", id: ids.stale });
    expect(heard).not.toContainEqual({ type: "native-sources", id: ids.open });
    expect(report.removed).toContain(copies.stale!);
    expect(fs.existsSync(copies.stale!)).toBe(false);
    expect(fs.existsSync(copies.open!)).toBe(true);
    // Gone from under it: the player is handed the stream, not the dead path, and the whole file comes down again.
    expect(fetched).toEqual([]);
    expect(await sources("stale")).toBe(`http://127.0.0.1:${app.port}${PLAYBACK_ROUTE}?key=${encodeURIComponent(proxies.stale!)}`);
    expect(fetched).toEqual([proxies.stale!]);
    expect(await sources("open")).toBe(copies.open!);
  } finally { fetch.mockRestore(); localPreviews.reset(); forget(store.home); cleanup(); }
});

test("short of room, a proxy made here whose upload hasn't landed stays", () => {
  const { app, store, cleanup } = fixtureHome("cache-pending-proxy");
  try {
    const cache = store.cacheDir();
    const old = (Date.now() - 5 * 24 * 3600 * 1000) / 1000;
    const local = cloudMedia.localPath(cache, "edit/proxies/sha256/up.mp4");
    fs.mkdirSync(local.slice(0, local.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(local, Buffer.alloc(1000));
    fs.utimesSync(local, old, old);
    const limits = { freeBytes: 2e12, free: 1e12 };
    fs.writeFileSync(`${store.home}/jobs.json`, JSON.stringify([{ kind: "upload", args: { local } }]));
    cleanCache(app, false, Date.now(), limits);
    expect(fs.existsSync(local)).toBe(true);
    fs.writeFileSync(`${store.home}/jobs.json`, "[]");
    cleanCache(app, false, Date.now(), limits);
    expect(fs.existsSync(local)).toBe(false);
  } finally { cleanup(); }
});

test("a missing cloud proxy does not block orphan cleanup, but a missing local-only file still protects its previews", async () => {
  const { app, store, cleanup } = fixtureHome("cache-cloud-missing");
  try {
    const id = store.create("cloud", { width: 2, height: 2, fps: 30 }).project.id;
    await store.update(id, "test", (project) => {
      project.media.push({ id: "m1", name: "cloud", path: "/not/here.mp4", kind: "video", duration: 1, fps: 30, width: 2, height: 2, has_audio: false,
        cloud: { source: "sha256:abc", original: "edit/originals/sha256/abc/a.mov", proxy: "edit/proxies/sha256/abc.mp4", size: 1 } });
    });
    const path = `${store.cacheDir()}/0123456789abcdef/preview.mp4`;
    fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(path, "video");
    const old = (Date.now() - 5 * 86400_000) / 1000;
    fs.utimesSync(path, old, old);
    expect(cleanCache(app, true).files).toBe(1);
    await store.update(id, "test", (project) => { delete project.media[0]!.cloud; });
    expect(cleanCache(app, true).files).toBe(0);
  } finally { cleanup(); }
});

test("smoothed shots, YouTube downloads and library sounds nobody uses go after two days; used ones, a script's original and new ones stay", async () => {
  const { app, store, cleanup } = fixtureHome("cache-generated");
  try {
    const live = store.create("p", { width: 1920, height: 1080, fps: 30 });
    const media = `${app.store.home}/media`;
    const make = (path: string) => {
      fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
      fs.writeFileSync(path, "video");
      return path;
    };
    const oldSmooth = make(`${media}/${live.project.id}/smooth/Shot 0h0m1s-0h0m3s-0.5x-ab12.mp4`);
    const usedSmooth = make(`${media}/${live.project.id}/smooth/Shot 0h0m4s-0h0m6s-0.5x-cd34.mp4`);
    const youtube = make(`${media}/drive/youtube/jNQXAC9IVRw/Me at the zoo [jNQXAC9IVRw].mp4`);
    const scriptOriginal = make(`${media}/drive/youtube/dQw4w9WgXcQ/Song [dQw4w9WgXcQ].mp4`);
    const sound = make(`${app.store.home}/library/music/0123456789ab/Bed.mp3`);
    const theirs = make(`${media}/${live.project.id}/My cut.mp4`);
    const project = structuredClone(live.project);
    project.media = [{ id: "m1", name: "Shot", path: usedSmooth, kind: "video", duration: 1, width: 2, height: 2, fps: 30, has_audio: false }];
    await store.replace(project.id, null, project, "test");
    // A script whose original is the shared YouTube download itself.
    const scriptDir = `${app.store.home}/writer/scripts/4f6c2a1e-0b7d-4c3e-9a5f-2d8e1b6c7a90`;
    make(`${scriptDir}/x`);
    fs.writeFileSync(`${scriptDir}/script.json`, JSON.stringify({ id: "4f6c2a1e-0b7d-4c3e-9a5f-2d8e1b6c7a90", title: "S", originalPath: scriptOriginal, words: [], clips: [] }));
    cleanCache(app, false, Date.now() + 3600 * 1000);
    expect([oldSmooth, youtube, sound].map((path) => fs.existsSync(path))).toEqual([true, true, true]);
    cleanCache(app, false, Date.now() + 3 * 24 * 3600 * 1000);
    expect([oldSmooth, usedSmooth, youtube, scriptOriginal, sound, theirs].map((path) => fs.existsSync(path))).toEqual([false, true, false, true, false, true]);
  } finally {
    cleanup();
  }
});

test("cloud copies go by project state: a done project's at any pass; for room, footage nobody uses, then an idle project's; an edit in progress keeps its own until the disk is all but full", async () => {
  const { app, store, cleanup } = fixtureHome("cache-by-project");
  try {
    const cache = store.cacheDir();
    const hour = 3600 * 1000;
    const old = (Date.now() - 5 * 24 * hour) / 1000;
    const put = (path: string, bytes: number) => {
      fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
      fs.writeFileSync(path, Buffer.alloc(bytes));
      fs.utimesSync(path, old, old);
    };
    const ids: Record<string, string> = {};
    for (const name of ["open", "stale", "done", "agent"]) {
      const live = store.create(name, { width: 1920, height: 1080, fps: 30 });
      const project = structuredClone(live.project);
      const proxy = `edit/proxies/drive/${name}File01.mp4`;
      project.media = [{ id: "m1", name: `${name}.mp4`, path: `/nowhere/${name}.mp4`, kind: "video", duration: 1, width: 2, height: 2, fps: 30, has_audio: true,
        cloud: { source: `drive:${name}File01`, original: `edit/originals/drive/${name}File01/${name}.mp4`, proxy, size: 1 } }];
      await store.replace(project.id, null, project, "test");
      ids[name] = project.id;
      // Its sound copy and two blocks of its proxy (one folder named by the key, one from before keys were kept).
      put(`${cache}/cloud/sound/originals/drive/${name}File01/${name}.mp4.mov`, 1000);
      put(`${cache}/cloud/blocks/${createHash("sha1").update(proxy).digest("hex")}/0`, 1000);
    }
    put(`${cache}/cloud/sound/originals/drive/nobodysFile1/x.mp4.mov`, 1000);
    // Opened here 1 hour and 3 days ago; "done" was opened 2 hours ago but is marked done. "agent" was opened two days
    // ago, and the agent has saved it since, an hour ago, with the editor closed (JJ's day, Nov 10). One the agent or
    // the farm alone saved, not opened here in 3 days, keeps nothing for its saves when room is short (#37: the next test).
    markOpened(store.home, ids.open!, Date.now() - hour);
    markOpened(store.home, ids.stale!, Date.now() - 72 * hour);
    markOpened(store.home, ids.done!, Date.now() - 2 * hour);
    markOpened(store.home, ids.agent!, Date.now() - 48 * hour);
    const at = (hours: number) => (Date.now() - hours * hour) / 1000;
    for (const [name, hours] of [["open", 1], ["stale", 72], ["done", 2], ["agent", 1]] as const) {
      fs.utimesSync(`${store.home}/projects/${ids[name]!}.json`, at(hours), at(hours));
    }
    const done = new Set([ids.done!]);
    const gone = (name: string) => !fs.existsSync(`${cache}/cloud/sound/originals/drive/${name}File01/${name}.mp4.mov`);
    // Plenty of room: only the done project's go (closed two hours ago, marked done: it isn't in work for its open).
    let report = cleanCache(app, false, Date.now(), { freeBytes: 0, free: 1e12 }, done);
    expect(report.bytes).toBe(2000);
    expect(gone("done")).toBe(true);
    expect(gone("stale") || gone("open") || gone("agent")).toBe(false);
    expect(fs.existsSync(`${cache}/cloud/sound/originals/drive/nobodysFile1/x.mp4.mov`)).toBe(true);
    // Short by a little: only the footage nobody uses.
    report = cleanCache(app, false, Date.now(), { freeBytes: 1e12 + 500, free: 1e12 }, done);
    expect(report.bytes).toBe(1000);
    expect(fs.existsSync(`${cache}/cloud/sound/originals/drive/nobodysFile1/x.mp4.mov`)).toBe(false);
    expect(gone("stale")).toBe(false);
    // Short by more: the stale one's, whole (its sound copy and its proxy's blocks); never the one open an hour ago,
    // nor the one opened two days ago that the agent worked on an hour ago.
    report = cleanCache(app, false, Date.now(), { freeBytes: 2e12, free: 1e12 }, done);
    expect(report.bytes).toBe(2000);
    expect(gone("stale")).toBe(true);
    expect(fs.existsSync(`${cache}/cloud/blocks/${createHash("sha1").update("edit/proxies/drive/staleFile01.mp4").digest("hex")}/0`)).toBe(false);
    expect(gone("open")).toBe(false);
    expect(gone("agent")).toBe(false);
    expect(fs.existsSync(`${cache}/cloud/blocks/${createHash("sha1").update("edit/proxies/drive/openFile01.mp4").digest("hex")}/0`)).toBe(true);
    // Under the cache's hard floor: an edit opened an hour ago gives its copies back too (not one open now).
    report = cleanCache(app, false, Date.now(), { freeBytes: 1e9, free: 0 }, done);
    expect(gone("open")).toBe(true);
    // A block whose meta says its key is known by it.
    expect(ownerToken("edit/sound/originals/drive/abcFile01/x.mp4.mov")).toBe("drive/abcFile01");
    expect(ownerToken("edit/excerpts/drive/abcFile01/0-1000.mov")).toBe("drive/abcFile01");
    expect(ownerToken("edit/pieces/drive/abcFile01/video/3.m4s")).toBe("drive/abcFile01");
    expect(ownerToken("edit/pieces/v3/sha256/abcFile01/audio/3.m4s")).toBe("sha256/abcFile01");
    expect(ownerToken("edit/exports/playback/p123/abc.mp4")).toBe("playback:p123");
    // An effect's render is its project's too; the project's other exports aren't a copy kept here.
    expect(ownerToken("edit/exports/p123/effect-board-0123456789ab.mp4")).toBe("playback:p123");
    expect(ownerToken("edit/exports/p123/final.mp4")).toBe(null);
    expect(ownerToken("edit/reviews/p/x.mp4")).toBe(null);
  } finally { forget(store.home); cleanup(); }
});

test("short of room, an excerpt an export is reading stays; it goes once let go", () => {
  const { app, store, cleanup } = fixtureHome("cache-pinned");
  try {
    const cache = store.cacheDir();
    const old = (Date.now() - 5 * 24 * 3600 * 1000) / 1000;
    const path = `${cache}/cloud/excerpts/originals/drive/nobodysFile1/x.mp4/cells-30-30.000/0.mp4`;
    fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(path, Buffer.alloc(1000));
    fs.utimesSync(path, old, old);
    const release = pin([path]);
    cleanCache(app, false, Date.now(), { freeBytes: 2e12, free: 1e12 });
    expect(fs.existsSync(path)).toBe(true);
    release();
    cleanCache(app, false, Date.now(), { freeBytes: 2e12, free: 1e12 });
    expect(fs.existsSync(path)).toBe(false);
  } finally { cleanup(); }
});

// Sphe's M4, Nov 17: Retry's room-making ("freed 7.31 GB for work that needs 15.6 GB free") took the file it would have
// copied all 88 chunks from, and rendered every one again.
test("a file an export is about to copy from stays through room-making, and goes once it's let go", () => {
  const { app, store, cleanup } = fixtureHome("cache-ahead-held");
  try {
    const cache = store.cacheDir();
    fs.mkdirSync(`${cache}/playback`, { recursive: true });
    const file = `${cache}/playback/p1.mp4`;
    const old = (Date.now() - 3600_000 * 60) / 1000;
    for (const path of [file, `${file}.json`]) {
      fs.writeFileSync(path, "x".repeat(1000));
      fs.utimesSync(path, old, old);
    }
    const release = pin([file, `${file}.json`]);
    // Short of room, as an export short of it asks.
    cleanCache(app, false, Date.now(), { freeBytes: 2e12, free: 1e12 });
    expect(fs.existsSync(file)).toBe(true);
    expect(fs.existsSync(`${file}.json`)).toBe(true);
    release();
    cleanCache(app, false, Date.now(), { freeBytes: 2e12, free: 1e12 });
    expect(fs.existsSync(file)).toBe(false);
  } finally {
    cleanup();
  }
});

// Nov 16 audit: past a fixed 100 MB the cleaner took whole projects' history folders, all 30 saves of each (a
// reset's "edit before" among them).
test("project history past its gigabyte loses the oldest saves across projects, each project keeping its newest three", () => {
  const { app, store, cleanup } = fixtureHome("cache-history");
  try {
    const history = `${store.home}/projects/history`;
    const MB = 1_000_000;
    const save = (id: string, at: number) => {
      const path = `${history}/${id}/${at}.json`;
      fs.mkdirSync(`${history}/${id}`, { recursive: true });
      fs.writeFileSync(path, "");
      // Sparse: its size counts, the disk holds nothing.
      fs.truncateSync(path, 50 * MB);
      fs.utimesSync(path, at / 1000, at / 1000);
      return path;
    };
    const day = 24 * 3600_000;
    const t0 = Date.now() - 60 * day;
    // An old project's four saves (its last a reset's "edit before"), then a busy one's thirty.
    const quiet = [0, 1, 2, 3].map((n) => save("p-quiet", t0 + n * 60_000));
    const busy = Array.from({ length: 30 }, (_, n) => save("p-busy", t0 + day + n * 600_000));
    // 1.7 GB against 1 GB: 0.7 GB, the 14 oldest saves that may go.
    cleanCache(app, false, Date.now(), { freeBytes: 0, free: 1e12 });
    expect(quiet.filter((path) => fs.existsSync(path))).toEqual(quiet.slice(1));
    expect(busy.filter((path) => fs.existsSync(path))).toEqual(busy.slice(13));
  } finally {
    cleanup();
  }
});

/** A cloud project here with one footage file: its proxy's sound copy (derived) and a block of its proxy (proxy). */
async function cloudProject(store: ReturnType<typeof fixtureHome>["store"], name: string, opened: number | null, extra: Partial<{ original: string }> = {}) {
  const cache = store.cacheDir();
  const old = (Date.now() - 20 * 24 * 3600 * 1000) / 1000;
  const put = (path: string, bytes: number) => {
    fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(path, Buffer.alloc(bytes));
    fs.utimesSync(path, old, old);
    return path;
  };
  const live = store.create(name, { width: 1920, height: 1080, fps: 30 });
  const project = structuredClone(live.project);
  const proxy = `edit/proxies/drive/${name}File01.mp4`;
  const original = extra.original ?? `edit/originals/drive/${name}File01/${name}.mp4`;
  project.media = [{ id: "m1", name: `${name}.mp4`, path: `/nowhere/${name}.mp4`, kind: "video", duration: 1, width: 2, height: 2, fps: 30, has_audio: true,
    cloud: { source: `drive:${name}File01`, original, proxy, size: 1000 } }];
  await store.replace(project.id, null, project, "test");
  const files = {
    sound: put(`${cache}/cloud/sound/originals/drive/${name}File01/${name}.mp4.mov`, 1000),
    block: put(`${cache}/cloud/blocks/${createHash("sha1").update(proxy).digest("hex")}/0`, 1000),
    original: put(`${cache}/cloud/${original.slice("edit/".length)}`, 3000),
  };
  if (opened !== null) markOpened(store.home, project.id, opened);
  const at = (opened ?? Date.now() - 30 * 24 * 3600 * 1000) / 1000;
  fs.utimesSync(`${store.home}/projects/${project.id}.json`, at, at);
  return { id: project.id, files, here: () => Object.fromEntries(Object.entries(files).map(([kind, path]) => [kind, fs.existsSync(path)])) };
}

test("short of room, idle projects go whole, the one worked on longest ago first, each its derived copies before its proxies; none in work, and never their originals", async () => {
  const { store, app, cleanup } = fixtureHome("cache-whole-projects");
  try {
    const day = 24 * 3600 * 1000;
    const older = await cloudProject(store, "older", Date.now() - 5 * day);
    const newer = await cloudProject(store, "newer", Date.now() - 4 * day);
    const working = await cloudProject(store, "working", Date.now() - 1 * day);
    // Room enough: nothing goes from any of them (idle isn't let go).
    expect(cleanCache(app, false, Date.now(), { freeBytes: 0, free: 1e12 }).files).toBe(0);
    // 1.5 KB short: the older project's sound copy, then (still short) its proxy's blocks. The newer one keeps all.
    let report = cleanCache(app, false, Date.now(), { freeBytes: 1e12 + 1500, free: 1e12 });
    expect(report.bytes).toBe(2000);
    expect(older.here()).toEqual({ sound: false, block: false, original: true });
    expect(newer.here()).toEqual({ sound: true, block: true, original: true });
    // 0.5 KB short: the newer one's sound copy alone is enough; its blocks stay.
    report = cleanCache(app, false, Date.now(), { freeBytes: 1e12 + 500, free: 1e12 });
    expect(newer.here()).toEqual({ sound: false, block: true, original: true });
    // However short (but over the hard floor): the one in work keeps everything, and idle originals stay.
    cleanCache(app, false, Date.now(), { freeBytes: 9e12, free: 1e12 });
    expect(working.here()).toEqual({ sound: true, block: true, original: true });
    expect(older.here().original && newer.here().original).toBe(true);
    // The ledger is what's left.
    expect(ledger.get(older.files.sound)).toBeUndefined();
    expect(ledger.get(working.files.sound)?.owners).toEqual([working.id]);
  } finally {
    forget(store.home);
    cleanup();
  }
});

test("a done project's footage goes at any pass, its originals only once R2 has them at their size; never a file from someone's disk, nor one still going up", async () => {
  const { dir, store, app, cleanup } = fixtureHome("cache-done-originals");
  try {
    const cache = store.cacheDir();
    const day = 24 * 3600 * 1000;
    // Left 8 days: let go as done.
    const left = await cloudProject(store, "left", Date.now() - 8 * day);
    // Its Drive download (Edit's own copy of the original) and a file of the person's that is another's original.
    const download = `${store.home}/media/drive/leftFile01/left.mp4`;
    fs.mkdirSync(download.slice(0, download.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(download, Buffer.alloc(3000));
    const theirs = `${dir}/Their footage.mp4`;
    fs.writeFileSync(theirs, Buffer.alloc(3000));
    const old = (Date.now() - 20 * day) / 1000;
    for (const path of [download, theirs]) fs.utimesSync(path, old, old);
    cloudMedia.writeLocalOriginals(cache, {
      "edit/originals/drive/leftFile01/left2.mp4": { path: download, size: 3000, mtime_ms: old * 1000, used_ms: Date.now() },
      "edit/originals/sha256/abc/theirs.mp4": { path: theirs, size: 3000, mtime_ms: old * 1000 },
    });
    // A pass with no word from R2: its copies go, its originals stay.
    cleanCache(app, false, Date.now(), { freeBytes: 0, free: 1e12 });
    expect(left.here()).toEqual({ sound: false, block: false, original: true });
    expect(fs.existsSync(download)).toBe(true);
    // R2 holds a different size: still kept.
    const asked: string[] = [];
    await cleanPass(app, Date.now(), async (key) => (asked.push(key), { size: 2999 }));
    expect(left.here().original).toBe(true);
    expect(fs.existsSync(download)).toBe(true);
    expect(asked).toContain("edit/originals/drive/leftFile01/left.mp4");
    expect(asked).toContain("edit/originals/drive/leftFile01/left2.mp4");
    // R2's "another size" stands a day: the next pass doesn't ask again (ANSWER_STANDS_MS)…
    asked.length = 0;
    await cleanPass(app, Date.now(), async (key) => (asked.push(key), { size: 3000 }));
    expect(asked).toEqual([]);
    expect(left.here().original).toBe(true);
    // …until an upload of its key lands here: R2 holds them at their size, they go; the person's file is never asked
    // about nor touched.
    cloud.noteLanded("edit/originals/drive/leftFile01/left.mp4");
    cloud.noteLanded("edit/originals/drive/leftFile01/left2.mp4");
    await cleanPass(app, Date.now(), async (key) => (asked.push(key), { size: 3000 }));
    expect(asked.sort()).toEqual(["edit/originals/drive/leftFile01/left.mp4", "edit/originals/drive/leftFile01/left2.mp4"]);
    expect(left.here().original).toBe(false);
    expect(fs.existsSync(download)).toBe(false);
    expect(fs.existsSync(theirs)).toBe(true);
    // Another done project whose original is still going up (a pending upload): in work, all of it stays.
    const going = await cloudProject(store, "going", Date.now() - 9 * day);
    fs.writeFileSync(`${store.home}/jobs.json`, JSON.stringify([{ key: "upload:-:x", kind: "upload", project: "-", state: "running", args: { file: "/Users/x/going.mp4", originalKey: "edit/originals/drive/goingFile01/going.mp4" } }]));
    await cleanPass(app, Date.now(), async () => ({ size: 3000 }));
    expect(going.here()).toEqual({ sound: true, block: true, original: true });
    // Up: let go with the rest.
    fs.writeFileSync(`${store.home}/jobs.json`, "[]");
    await cleanPass(app, Date.now(), async () => ({ size: 3000 }));
    expect(going.here()).toEqual({ sound: false, block: false, original: false });
  } finally {
    forget(store.home);
    cleanup();
  }
});

test("marked done on Home, a project closed lately lets its footage go; open now or with work running for it, it keeps it", async () => {
  const { store, app, cleanup } = fixtureHome("cache-done-open");
  try {
    const hour = 3600 * 1000;
    const closed = await cloudProject(store, "closed", Date.now() - 2 * hour);
    const open = await cloudProject(store, "open", Date.now() - 60_000);
    const busy = await cloudProject(store, "busy", Date.now() - 2 * hour);
    // An export of it waits in the job table.
    fs.writeFileSync(`${store.home}/jobs.json`, JSON.stringify([{ key: `export:${busy.id}:`, kind: "export", project: busy.id, state: "running", args: {} }]));
    const done = new Set([closed.id, open.id, busy.id]);
    cleanCache(app, false, Date.now(), { freeBytes: 0, free: 1e12 }, done);
    expect(closed.here()).toEqual({ sound: false, block: false, original: true });
    expect(open.here()).toEqual({ sound: true, block: true, original: true });
    expect(busy.here()).toEqual({ sound: true, block: true, original: true });
  } finally {
    forget(store.home);
    cleanup();
  }
});

test("a file two projects use goes only once neither is in work, and with the later one; it's freed once", async () => {
  const { store, app, cleanup } = fixtureHome("cache-shared");
  try {
    const day = 24 * 3600 * 1000;
    const cache = store.cacheDir();
    // Two projects cut from the same Drive file: one idle, one in work.
    const idle = await cloudProject(store, "same", Date.now() - 5 * day);
    const live = store.create("again", { width: 1920, height: 1080, fps: 30 });
    const project = structuredClone(live.project);
    project.media = structuredClone(store.get(idle.id)!.project.media);
    await store.replace(project.id, null, project, "test");
    markOpened(store.home, project.id, Date.now() - day);
    cleanCache(app, false, Date.now(), { freeBytes: 9e12, free: 1e12 });
    expect(idle.here()).toEqual({ sound: true, block: true, original: true });
    // The second one idle too, and older than the first: the file goes with the first (the later), once.
    const opened = JSON.parse(fs.readFileSync(`${store.home}/opened.json`, "utf8")) as Record<string, number>;
    fs.writeFileSync(`${store.home}/opened.json`, JSON.stringify({ ...opened, [project.id]: Date.now() - 6 * day }));
    const at = (Date.now() - 6 * day) / 1000;
    fs.utimesSync(`${store.home}/projects/${project.id}.json`, at, at);
    forget(store.home);
    const report = cleanCache(app, false, Date.now(), { freeBytes: 1e12 + 1500, free: 1e12 });
    expect(report.bytes).toBe(2000);
    expect(idle.here()).toEqual({ sound: false, block: false, original: true });
    void cache;
  } finally {
    forget(store.home);
    cleanup();
  }
});

test("cleanExports removes superseded plain R2 export archives once a newer export is a week old, never latest/review/effect keys", async () => {
  const { store, app, cleanup } = fixtureHome("cache-exports-r2");
  try {
    const day = 24 * 3600 * 1000;
    const now = Date.now();
    const exportsDir = `${store.home}/exports`;
    fs.mkdirSync(exportsDir, { recursive: true });
    const v1 = `${exportsDir}/v1.mp4`;
    const v2 = `${exportsDir}/v2.mp4`;
    const v3 = `${exportsDir}/v3.mp4`;
    const v4 = `${exportsDir}/v4.mp4`;
    fs.writeFileSync(v1, "1");
    fs.writeFileSync(v2, "2");
    fs.writeFileSync(v3, "3");
    fs.writeFileSync(v4, "4");
    for (const [p, age] of [[v1, 20 * day], [v2, 15 * day], [v3, 12 * day], [v4, 8 * day]] as const) {
      const t = (now - age) / 1000;
      fs.utimesSync(p, t, t);
    }
    fs.writeFileSync(`${store.home}/exports.json`, JSON.stringify({
      p1: [
        { path: v1, name: "v1.mp4", finished_ms: now - 20 * day, bytes: 1, cloudKey: "edit/exports/p1/v1.mp4" },
        { path: v2, name: "v2.mp4", finished_ms: now - 15 * day, bytes: 1, cloudKey: "edit/reviews/p1/v2.mp4" },
        { path: v3, name: "v3.mp4", finished_ms: now - 12 * day, bytes: 1, cloudKey: "edit/exports/p1/effect-abc.mov" },
        { path: v4, name: "v4.mp4", finished_ms: now - 8 * day, bytes: 1, cloudKey: "edit/exports/p1/v4.mp4" },
      ],
      pRecent: [
        { path: `${exportsDir}/r1.mp4`, name: "r1.mp4", finished_ms: now - 10 * day, bytes: 1, cloudKey: "edit/exports/pRecent/r1.mp4" },
        { path: `${exportsDir}/r2.mp4`, name: "r2.mp4", finished_ms: now - 2 * day, bytes: 1, cloudKey: "edit/exports/pRecent/r2.mp4" },
      ],
    }));
    const deleted: string[] = [];
    await cleanExports(app, false, now, async (keys) => {
      deleted.push(...keys);
    });
    expect(deleted).toEqual(["edit/exports/p1/v1.mp4"]);
    const after = JSON.parse(fs.readFileSync(`${store.home}/exports.json`, "utf8")) as Record<string, { name: string; cloudKey?: string }[]>;
    expect(after.p1?.find((r) => r.name === "v1.mp4")?.cloudKey).toBeUndefined();
    expect(after.p1?.find((r) => r.name === "v2.mp4")?.cloudKey).toBe("edit/reviews/p1/v2.mp4");
    expect(after.p1?.find((r) => r.name === "v3.mp4")?.cloudKey).toBe("edit/exports/p1/effect-abc.mov");
    expect(after.p1?.find((r) => r.name === "v4.mp4")?.cloudKey).toBe("edit/exports/p1/v4.mp4");
    expect(after.pRecent?.find((r) => r.name === "r1.mp4")?.cloudKey).toBe("edit/exports/pRecent/r1.mp4");
  } finally {
    cleanup();
  }
});


// #37, kenobi Dec 1: 5.6 GB free of 245 GB, 58 GB of Edit's here, and `edit cache clean` freed 0 B: the farm's agent
// turns had saved a dozen projects that day, so every copy of theirs was "in work" for three days, and an export that
// needed 7.4 GB found nothing the cleaner would give.
test("short of what Edit keeps free: after the idle projects, what resting projects' exports left, then the copies of projects saved by agents or the farm but not opened here; never one opened lately, nor one with work running (#37)", async () => {
  const { store, app, cleanup } = fixtureHome("cache-resting");
  try {
    const cache = store.cacheDir();
    const day = 24 * 3600 * 1000;
    const idle = await cloudProject(store, "idle", Date.now() - 5 * day);
    // Never opened here; an agent's turn (the farm's) saved it an hour ago.
    const farm = await cloudProject(store, "farm", null);
    const hourAgo = (Date.now() - 3600 * 1000) / 1000;
    fs.utimesSync(`${store.home}/projects/${farm.id}.json`, hourAgo, hourAgo);
    // Opened here yesterday, exported and shared: its export left its sound minutes.
    const lately = await cloudProject(store, "lately", Date.now() - day);
    const leftover = `${cache}/export-chunks/${lately.id}/sound/aaaa.aac`;
    fs.mkdirSync(leftover.slice(0, leftover.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(leftover, Buffer.alloc(500));
    // A day old: past the hours a fresh copy keeps, short of the 3 days after which any pass takes an export's leftovers.
    const yesterday = (Date.now() - day) / 1000;
    fs.utimesSync(leftover, yesterday, yesterday);
    // Saved by the farm too, but an export of it waits in the job table: work, kept whatever.
    const busy = await cloudProject(store, "busy", null);
    fs.utimesSync(`${store.home}/projects/${busy.id}.json`, hourAgo, hourAgo);
    jobs.begin(store.home, "export", busy.id, {});
    // Room enough: nothing goes from any of them.
    expect(cleanCache(app, false, Date.now(), { freeBytes: 0, free: 1e12 }).files).toBe(0);
    // 2.6 KB short (over the hard floor, as kenobi was): the idle one whole (2 KB), then the leftover of the one opened
    // yesterday (0.5 KB), then the farm's derived copy (1 KB), and no more.
    let report = cleanCache(app, false, Date.now(), { freeBytes: 1e12 + 2600, free: 1e12 });
    expect(report.bytes).toBe(3500);
    expect(idle.here()).toEqual({ sound: false, block: false, original: true });
    expect(fs.existsSync(leftover)).toBe(false);
    expect(lately.here()).toEqual({ sound: true, block: true, original: true });
    expect(farm.here()).toEqual({ sound: false, block: true, original: true });
    // However short over the hard floor: the farm's proxy blocks go too; the one opened yesterday keeps its footage,
    // the one with work waiting all of it, and originals stay (only a done project's go, once R2 holds them).
    cleanCache(app, false, Date.now(), { freeBytes: 9e12, free: 1e12 });
    expect(farm.here()).toEqual({ sound: false, block: false, original: true });
    expect(lately.here()).toEqual({ sound: true, block: true, original: true });
    expect(busy.here()).toEqual({ sound: true, block: true, original: true });
    // The hourly pass with the disk as kenobi's (5.6 GB free, 15 kept): R2 is asked about the farm's original and holds
    // it at its size, so it goes too; the one opened yesterday and the idle one keep theirs.
    const free = storage.diskHooks.free;
    storage.diskHooks.free = () => 5.6e9;
    try {
      await cleanPass(app, Date.now(), async () => ({ size: 3000 }));
    } finally {
      storage.diskHooks.free = free;
    }
    expect(farm.here().original).toBe(false);
    expect(lately.here().original && idle.here().original && busy.here().original).toBe(true);
  } finally {
    forget(store.home);
    cleanup();
  }
});

test("while an export runs, only copies no project here uses keep their last two days; a resting project's from yesterday go for room (#37)", async () => {
  const { store, app, cleanup } = fixtureHome("cache-exporting");
  const running = spyOn(app.exports, "running").mockReturnValue(true);
  try {
    const cache = store.cacheDir();
    const yesterday = (Date.now() - 24 * 3600 * 1000) / 1000;
    const idle = await cloudProject(store, "idle", Date.now() - 5 * 24 * 3600 * 1000);
    fs.utimesSync(idle.files.sound, yesterday, yesterday);
    const nobodys = `${cache}/cloud/sound/originals/drive/nobodysFile1/x.mp4.mov`;
    fs.mkdirSync(nobodys.slice(0, nobodys.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(nobodys, Buffer.alloc(1000));
    fs.utimesSync(nobodys, yesterday, yesterday);
    cleanCache(app, false, Date.now(), { freeBytes: 9e12, free: 1e12 });
    // Until #37 both stayed: every copy written in two days was kept while any export ran, so room asked for by an
    // export freed nothing on a Mac that had worked all day.
    expect(idle.here().sound).toBe(false);
    expect(fs.existsSync(nobodys)).toBe(true);
  } finally {
    running.mockRestore();
    forget(store.home);
    cleanup();
  }
});

test("edit cache says what the cache holds by area and by project, each project's state and why its copies are here; a clean that frees nothing says the same (#37)", async () => {
  const { store, app, cleanup } = fixtureHome("cache-view");
  try {
    const day = 24 * 3600 * 1000;
    const cache = store.cacheDir();
    const idle = await cloudProject(store, "idle", Date.now() - 5 * day);
    const farm = await cloudProject(store, "farm", null);
    const hourAgo = (Date.now() - 3600 * 1000) / 1000;
    fs.utimesSync(`${store.home}/projects/${farm.id}.json`, hourAgo, hourAgo);
    const lately = await cloudProject(store, "lately", Date.now() - day);
    await ledger.rebuild();
    const view = await cacheView(app);
    const of = (id: string) => view.projects.find((one) => one.id === id)!;
    expect(of(idle.id)).toMatchObject({ name: "idle", bytes: 5000, copies: 5000, state: "idle" });
    expect(of(idle.id).why).toMatch(/not worked on in 3 days/u);
    expect(of(farm.id)).toMatchObject({ state: "work", opened: 0 });
    expect(of(farm.id).why).toMatch(/not opened: goes when room is short/u);
    expect(of(lately.id).why).toMatch(/opened here in the last 3 days/u);
    expect(view.areas.map((one) => one.area).sort()).toEqual(["cloud/blocks", "cloud/originals", "cloud/sound"]);
    expect(view.bytes).toBe(15000);
    expect(view.keepFree).toBe(15e9);
    expect(areaOf(cache, store.home, `${cache}/0123456789abcdef/preview.mp4`)).toBe("previews");
    expect(areaOf(cache, store.home, `${cache}/export-chunks/p/sound/a.aac`)).toBe("export-chunks");
    // A clean with the disk over what Edit keeps free takes none of them, and hands back the same view to say why.
    const done = await cleanNow(app, {}, Date.now(), async () => null);
    expect(done.bytes).toBe(0);
    expect(done.view.projects.find((one) => one.id === farm.id)?.why).toMatch(/not opened/u);
    // Let go by hand: projects not opened here in 2 days (the farm's, never opened, by its save an hour ago, stays).
    const older = await cleanNow(app, { olderThanMs: 2 * day }, Date.now(), async () => null);
    expect(idle.here()).toEqual({ sound: false, block: false, original: true });
    expect(farm.here()).toEqual({ sound: true, block: true, original: true });
    expect(lately.here()).toEqual({ sound: true, block: true, original: true });
    expect(older.bytes).toBe(2000);
    // What the person reads after a clean on a disk still short (kenobi's): each reason, with what it keeps.
    const { cleanText, duration } = await import("../src/cli_cache.ts");
    const short = { ...done.view, free: 5.6e9, projects: done.view.projects.map((one) => ({ ...one, bytes: one.bytes * 1e6, copies: one.copies * 1e6 })) };
    const said = cleanText({ files: 0, bytes: 0, kept: null, view: short }, null);
    expect(said).toContain("Cleaned nothing · 5.6 GB free on the cache's disk, Edit keeps 15 GB free");
    // Bytes freed with no whole file gone read as what was freed, never "0 files: 65 MB freed" (#177).
    expect(cleanText({ files: 0, bytes: 65e6, kept: null, view: short }, null)).toContain("Cleaned: 65 MB freed ·");
    expect(said).toContain("What's still here, and why:");
    expect(said).toMatch(/5\.0 GB +saved here in the last 3 days \(an agent's turn or the farm's\), not opened: goes when room is short, after idle projects \(its originals once R2 has them\) \(1 project\)/u);
    expect(cleanText({ files: 0, bytes: 0, kept: null, view: { ...short, free: 20e9 } }, null)).toContain("nothing needed to go");
    expect([duration("7d"), duration("36h"), duration("90m"), duration("2"), duration("soon")]).toEqual([7 * day, 36 * 3600_000, 90 * 60_000, 2 * day, null]);
    // One project let go by hand.
    const one = await cleanNow(app, { project: lately.id }, Date.now(), async () => null);
    // Its proxy's blocks and its sound copy, both counted as let go (#71: only its footage was counted, and a done
    // project whose copies were mostly what its exports left read "0 B freed").
    expect(one.bytes).toBe(2000);
    expect(lately.here()).toEqual({ sound: false, block: false, original: true });
  } finally {
    forget(store.home);
    cleanup();
  }
});

test("a pass clears what the old removal kept for itself (gone Dec 2); its cleaned strips and the channels' logos stay", async () => {
  const { store, app, cleanup } = fixtureHome("cache-old-removal");
  try {
    const cache = store.cacheDir();
    const put = (path: string, bytes = 100) => {
      fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
      fs.writeFileSync(path, Buffer.alloc(bytes));
    };
    const leftovers = [
      `${cache}/cleaned/found/tape.v3.json`,
      `${cache}/cleaned/finder/f/scan/m1.npz`,
      `${cache}/cleaned/tracks/tape/0-30000.v2.json`,
      `${cache}/cleaned/examples/frame.jpg`,
      `${cache}/watermarks/0123456789abcdef0123456789abcdef.json`,
      `${store.home}/removal-asks.json`,
      `${store.home}/removal-stopped.json`,
      `${store.home}/text-removal.json`,
    ];
    const kept = [
      `${cache}/cleaned/0123456789abcdef0123456789abcdef/0-30000.watermark-ab12-100-200-300-400.mp4`,
      `${cache}/watermarks/${"a".repeat(64)}.png`,
      `${cache}/watermarks/1nQBAJHnA-mv8uYsQV2RZYkr_vbYWHxYQ-17887f4f3f6b3ad72f13abb02c16c560.png`,
    ];
    for (const path of [...leftovers, ...kept]) put(path);
    const report = await cleanPass(app, Date.now(), async () => null);
    expect(leftovers.filter((path) => fs.existsSync(path))).toEqual([]);
    expect(kept.filter((path) => !fs.existsSync(path))).toEqual([]);
    expect(report.kinds?.["old removal"]).toBe(leftovers.length * 100);
    // Nothing left to clear: the next pass frees none of it.
    expect((await cleanPass(app, Date.now(), async () => null)).kinds?.["old removal"]).toBeUndefined();
  } finally {
    forget(store.home);
    cleanup();
  }
});

/** A done project (not opened in a month) with `count` cloud originals here, 1 KB each, written 20 days ago: their keys and paths. */
async function doneWithOriginals(store: ReturnType<typeof fixtureHome>["store"], name: string, count: number): Promise<{ id: string; keys: string[]; paths: string[] }> {
  const cache = store.cacheDir();
  const old = (Date.now() - 20 * 24 * 3600 * 1000) / 1000;
  const live = store.create(name, { width: 1920, height: 1080, fps: 30 });
  const project = structuredClone(live.project);
  const keys: string[] = [];
  const paths: string[] = [];
  project.media = Array.from({ length: count }, (_, n) => {
    const source = `${name}File${String(n).padStart(4, "0")}`;
    const key = `edit/originals/drive/${source}/${name}-${n}.mp4`;
    const path = `${cache}/cloud/${key.slice("edit/".length)}`;
    fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(path, Buffer.alloc(1000));
    fs.utimesSync(path, old, old);
    keys.push(key);
    paths.push(path);
    return { id: `m${n}`, name: `${name}-${n}.mp4`, path: `/nowhere/${name}-${n}.mp4`, kind: "video" as const, duration: 1, width: 2, height: 2, fps: 30, has_audio: true,
      cloud: { source: `drive:${source}`, original: key, proxy: `edit/proxies/drive/${source}.mp4`, size: 1000 } };
  });
  await store.replace(project.id, null, project, "test");
  const at = (Date.now() - 30 * 24 * 3600 * 1000) / 1000;
  fs.utimesSync(`${store.home}/projects/${project.id}.json`, at, at);
  return { id: project.id, keys, paths };
}

test("originals R2 never confirms can't keep the rest from being asked: each pass asks those asked longest ago first, a project let go by hand first of all (#71)", async () => {
  // An M1 Air, Dec 4: 18 GB of done projects kept and `edit cache clean` freed 0 B. Each pass asked R2 about the same
  // first 200 originals; once those R2 would hold had gone, what was left at the front (another size at their key, or
  // not in R2) was asked again every pass, and every original past them stayed for good.
  const { store, app, cleanup } = fixtureHome("cache-confirm-rotation");
  try {
    const stuck = await doneWithOriginals(store, "stuck", 230);
    const finished = await doneWithOriginals(store, "fin", 3);
    const never = new Set<string>();
    // R2 holds the finished project's at their size; the stuck project's are another size (another Mac's download).
    const head = (asked: string[]) => async (key: string) => {
      asked.push(key);
      return key.includes("/stuckFile") ? (never.add(key), { size: 999 }) : { size: 1000 };
    };
    const first: string[] = [];
    await cleanPass(app, Date.now(), head(first));
    expect(first).toHaveLength(200);
    const second: string[] = [];
    await cleanPass(app, Date.now(), head(second));
    // The 33 the first pass didn't reach are asked now; R2's "another size" of the last day stands, so none of those is
    // asked again (ANSWER_STANDS_MS: JJ's pass spent 24 s of 31 on 200 such asks every hour).
    const unasked = [...stuck.keys, ...finished.keys].filter((key) => !first.includes(key));
    expect(unasked).toHaveLength(33);
    expect(new Set(second)).toEqual(new Set(unasked));
    // By the second pass at the latest the finished project's originals are gone; the stuck ones all stay.
    expect(finished.paths.map((path) => fs.existsSync(path))).toEqual([false, false, false]);
    expect(stuck.paths.every((path) => fs.existsSync(path))).toBe(true);
    // Let go by hand: its originals asked first, whatever else waits.
    const late = await doneWithOriginals(store, "late", 2);
    const third: string[] = [];
    const done = await cleanNow(app, { project: late.id }, Date.now(), head(third));
    expect(third.slice(0, 2).sort()).toEqual([...late.keys].sort());
    expect(late.paths.map((path) => fs.existsSync(path))).toEqual([false, false]);
    expect(done.bytes).toBe(2000);
    expect(done.kept).toBeNull();
  } finally {
    forget(store.home);
    cleanup();
  }
});

test("a Drive download of a done project never noted as its original is still asked of R2 by its source, and found whose it is (#71)", async () => {
  const { store, app, cleanup } = fixtureHome("cache-unnoted-download");
  try {
    const old = (Date.now() - 20 * 24 * 3600 * 1000) / 1000;
    const { id, keys } = await doneWithOriginals(store, "dl", 1);
    // Its original came down to the media folder (an older build's download), and no note says which key it is.
    const download = `${store.home}/media/${id}/drive/dlFile0000/dl-0.mp4`;
    fs.mkdirSync(download.slice(0, download.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(download, Buffer.alloc(1500));
    fs.utimesSync(download, old, old);
    const asked: string[] = [];
    // R2 hasn't it: it stays, and says so.
    let done = await cleanNow(app, { project: id }, Date.now(), async (key) => (asked.push(key), null));
    expect(asked).toContain(keys[0]!);
    expect(fs.existsSync(download)).toBe(true);
    expect(done.held.map((one) => one.why)).toContain("R2 doesn't have it: edit cloud backfill <project> puts it up");
    // R2 holds it at its size: it goes.
    done = await cleanNow(app, { project: id }, Date.now(), async () => ({ size: 1500 }));
    expect(fs.existsSync(download)).toBe(false);
  } finally {
    forget(store.home);
    cleanup();
  }
});

test("edit cache clean says which files of a let-go project stay and why, each reason with a file or two to look at (#71)", async () => {
  // "55 of its files stay: originals R2 hasn't said it holds yet, uploads not landed, or files an export is reading"
  // named no file and no one reason: an agent working headless had nothing to act on.
  const { store, app, cleanup } = fixtureHome("cache-held-why");
  const { pin } = await import("../src/file_pins.ts");
  let release = () => {};
  try {
    const { id, keys, paths } = await doneWithOriginals(store, "why", 5);
    // 0 and 1: not in R2; 2: another size there; 3: an export reads it; 4: R2 holds it.
    release = pin([paths[3]!]);
    const head = async (key: string) => (key === keys[0] || key === keys[1] ? null : key === keys[2] ? { size: 10 } : { size: 1000 });
    const done = await cleanNow(app, { project: id }, Date.now(), head);
    expect(paths.map((path) => fs.existsSync(path))).toEqual([true, true, true, true, false]);
    // The most first (ties in no set order).
    expect(done.held[0]).toMatchObject({ why: "R2 doesn't have it: edit cloud backfill <project> puts it up", files: 2, bytes: 2000 });
    expect([...done.held[0]!.examples].sort()).toEqual([paths[0]!, paths[1]!]);
    expect(done.held.slice(1).map((one) => [one.why, one.files, one.bytes, one.examples]).sort()).toEqual([
      ["R2 holds another file at its key (another size): kept, as it may be the only copy of this one", 1, 1000, [paths[2]!]],
      ["an export or an upload is reading it: goes once it's done", 1, 1000, [paths[3]!]],
    ]);
    expect(done.kept).toMatch(/^4 of its files stay: 2 R2 doesn't have it: edit cloud backfill <project> puts it up; 1 /u);
    const { cleanText } = await import("../src/cli_cache.ts");
    const said = cleanText(done, "why");
    expect(said).toContain("What of the projects let go stays, and why:");
    expect(said).toMatch(/ {3}2 files 2\.0 KB +R2 doesn't have it/u);
    expect(said).toContain(`         ${paths[2]}`);
    // The pass (no project named) says the same of every project let go.
    release();
    const pass = await cleanNow(app, {}, Date.now(), head);
    expect(paths[3] !== undefined && fs.existsSync(paths[3])).toBe(false);
    expect(pass.held.map((one) => [one.why, one.files])).toEqual([
      ["R2 doesn't have it: edit cloud backfill <project> puts it up", 2],
      ["R2 holds another file at its key (another size): kept, as it may be the only copy of this one", 1],
    ]);
  } finally {
    release();
    forget(store.home);
    cleanup();
  }
});

test("cleaned copies no project uses go at any pass once two hours old; one a project still names goes only once R2 holds it, or never when it has no cloud copy (#71 follow-up)", async () => {
  // kenobi, Dec 4: 16 GB under "(none) no project here uses these: goes when room is short", every re-clean's copy and
  // an 847 MB one whose import failed, and `edit cache clean` freed 0 B with the disk short (they were never Edit's to take).
  const { store, app, cleanup } = fixtureHome("cache-stray-cleaned");
  try {
    const cache = store.cacheDir();
    const day = 24 * 3600 * 1000;
    const write = (path: string, bytes: number, ago: number) => {
      fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
      fs.writeFileSync(path, Buffer.alloc(bytes));
      const at = (Date.now() - ago) / 1000;
      fs.utimesSync(path, at, at);
      return path;
    };
    // A done cloud project: its cleaned copy is its media's original, noted here for its cloud key.
    const cloudy = await cloudProject(store, "cloudy", Date.now() - 20 * day);
    const named = write(`${store.home}/media/${cloudy.id}/cleaned/clip (cleaned abc1).mp4`, 4000, 3 * day);
    const key = "edit/originals/sha256/cleanedaaaa/clip (cleaned abc1).mp4";
    await store.update(cloudy.id, "test", (project) => {
      project.media.push({ id: "m2", name: "clip (cleaned abc1).mp4", path: `${cache}/cloud/originals/sha256/cleanedaaaa/x.mp4`, kind: "video", duration: 1, width: 2, height: 2, fps: 30, has_audio: true,
        cloud: { source: "sha256:cleanedaaaa", original: key, proxy: key, size: 4000 } });
    });
    fs.utimesSync(`${store.home}/projects/${cloudy.id}.json`, (Date.now() - 20 * day) / 1000, (Date.now() - 20 * day) / 1000);
    cloudMedia.writeLocalOriginals(cache, { [key]: { path: named, size: 4000, mtime_ms: Date.now() - 3 * day } });
    // Copies the re-cleans replaced, and one whose import failed: no project names them.
    const replaced = write(`${store.home}/media/${cloudy.id}/cleaned/clip (cleaned abc0).mp4`, 5000, 3 * day);
    const failed = write(`${store.home}/media/p1796019210380-29410/cleaned/clip (cleaned mx8i9psy).mp4`, 6000, 2 * day);
    // One made an hour ago (its import may be reading it) stays.
    const fresh = write(`${store.home}/media/${cloudy.id}/cleaned/clip (cleaned abc2).mp4`, 7000, 3600 * 1000);
    // A project only here plays its cleaned copy by its path: never Edit's to drop (no cloud copy).
    const live = store.create("local", { width: 1920, height: 1080, fps: 30 });
    const own = write(`${store.home}/media/${live.project.id}/cleaned/own (cleaned q1).mp4`, 3000, 30 * day);
    await store.update(live.project.id, "test", (project) => {
      project.media.push({ id: "m1", name: "own.mp4", path: own, kind: "video", duration: 1, width: 2, height: 2, fps: 30, has_audio: true });
    });
    fs.utimesSync(`${store.home}/projects/${live.project.id}.json`, (Date.now() - 30 * day) / 1000, (Date.now() - 30 * day) / 1000);
    await ledger.rebuild();
    const view = await cacheView(app);
    expect(view.projects.find((one) => one.id === "")).toMatchObject({ copies: 11_000 + 7000 });
    // Plenty of room, R2 not holding the named one: the strays go, the rest stay.
    const asked: string[] = [];
    let done = await cleanNow(app, {}, Date.now(), async (one) => (asked.push(one), null));
    expect([replaced, failed].map((path) => fs.existsSync(path))).toEqual([false, false]);
    expect([named, fresh, own].map((path) => fs.existsSync(path))).toEqual([true, true, true]);
    expect(asked).toContain(key);
    expect(done.held.map((one) => one.why)).toContain("R2 doesn't have it: edit cloud backfill <project> puts it up");
    // R2 holds the named one at its size: it goes, and its note with it.
    done = await cleanNow(app, {}, Date.now(), async (one) => (one === key ? { size: 4000 } : null));
    expect(fs.existsSync(named)).toBe(false);
    expect(cloudMedia.readLocalOriginals(cache)[key]).toBeUndefined();
    expect([fresh, own].map((path) => fs.existsSync(path))).toEqual([true, true]);
    // However short the room, the project's own copy with no cloud copy stays.
    cleanCache(app, false, Date.now(), { freeBytes: 9e12, free: 1e12 });
    expect(fs.existsSync(own)).toBe(true);
  } finally {
    forget(store.home);
    cleanup();
  }
});

test("a project let go by hand counts every copy of it that went, its exports' chunks too, and says why any stayed (#71)", async () => {
  // kenobi, Dec 5: `edit cache clean --project` freed "0 B–3 MB" on done projects listed at 1.3–2 GB each.
  const { store, app, cleanup } = fixtureHome("cache-evict-counts");
  try {
    const { id, paths } = await doneWithOriginals(store, "counted", 1);
    const cache = store.cacheDir();
    const old = (Date.now() - 20 * 24 * 3600 * 1000) / 1000;
    const chunk = `${cache}/export-chunks/${id}/chunk-0001.mp4`;
    fs.mkdirSync(chunk.slice(0, chunk.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(chunk, Buffer.alloc(4000));
    fs.utimesSync(chunk, old, old);
    const done = await cleanNow(app, { project: id }, Date.now(), async () => ({ size: 1000 }));
    expect(fs.existsSync(chunk)).toBe(false);
    expect(paths.map((path) => fs.existsSync(path))).toEqual([false]);
    expect(done.bytes).toBe(5000);
    expect(done.files).toBe(2);
    expect(done.kept).toBeNull();
  } finally {
    forget(store.home);
    cleanup();
  }
});

test("edit cache says when a done project's copies stay with another project still in work, rather than that they go at the next pass (#71)", async () => {
  const { store, app, cleanup } = fixtureHome("cache-view-shared");
  try {
    const day = 24 * 3600 * 1000;
    // Two projects cut from the same Drive file: one done (a month untouched), one opened yesterday.
    const done = await cloudProject(store, "same", null);
    const live = store.create("again", { width: 1920, height: 1080, fps: 30 });
    const project = structuredClone(live.project);
    project.media = structuredClone(store.get(done.id)!.project.media);
    await store.replace(project.id, null, project, "test");
    markOpened(store.home, project.id, Date.now() - day);
    await ledger.rebuild();
    const view = await cacheView(app);
    const of = (id: string) => view.projects.find((one) => one.id === id)!;
    expect(of(done.id).state).toBe("done");
    expect(of(done.id).why).toMatch(/goes at the next pass.*; 0\.0 GB of it another project here still uses \(again, in work\): it stays with that one$/u);
    // And a pass keeps them, as it said.
    await cleanNow(app, {}, Date.now(), async () => null);
    expect(done.here()).toEqual({ sound: true, block: true, original: true });
  } finally {
    forget(store.home);
    cleanup();
  }
});

test("edit status says what Edit holds here, and warns with what to run once Edit holds more than the disk has free (#95)", async () => {
  const { cacheStatusLine } = await import("../src/cli_cache.ts");
  const areas = [{ area: "cloud", bytes: 115e9 }, { area: "excerpts", bytes: 39e9 }, { area: "proxies", bytes: 2e8 }];
  const calm = cacheStatusLine({ bytes: 30e9, free: 400e9, keep_free: 15e9, areas });
  expect(calm).toStartWith("Edit holds");
  expect(calm).toContain("cloud");
  expect(calm).not.toContain("proxies");
  expect(calm).not.toContain("edit cache clean");
  const grown = cacheStatusLine({ bytes: 200e9, free: 186e9, keep_free: 15e9, areas });
  expect(grown).toStartWith("CACHE:");
  expect(grown).toContain("Edit holds more than that");
  expect(grown).toContain("edit cache clean");
  const short = cacheStatusLine({ bytes: 20e9, free: 9e9, keep_free: 15e9, areas });
  expect(short).toContain("short of the");
  expect(short).toContain("edit cache clean");
});

test("a clean's chunks, what's beneath an effect: each its own kind and a project's, named where the cache says what it holds", async () => {
  const { classifyCache, classifyMedia, areaOf: areaIn, tierOf, cleanChunksFolder } = await import("../src/ledger.ts");
  expect(classifyCache(`clean-chunks/${cleanChunksFolder("youtube:abc")}/chunk-0000-1042d152ae3e4f94.mp4`)).toEqual({ kind: "clean", project: null, evictable: true });
  expect(classifyCache("04dab4553b975810/clean-chunks/chunk-0000-1042d152ae3e4f94.mp4")).toEqual({ kind: "clean", project: null, evictable: true });
  // The rest of a media folder is as it was: paid analysis and Edit's state stay "other".
  expect(classifyCache("04dab4553b975810/clean-v2.json")).toEqual({ kind: "other", project: null, evictable: false });
  expect(classifyCache("04dab4553b975810/watch/abc.json")).toEqual({ kind: "other", project: null, evictable: false });
  expect(tierOf("clean")).toBe(0);
  expect(classifyMedia("p1795703190379-139/effects/key-33/beneath.mp4")).toEqual({ kind: "derived", project: "p1795703190379-139", evictable: true });
  // The effect's own files (its page, the footage it was given) are the project's: never taken.
  expect(classifyMedia("p1795703190379-139/effects/key-33/scene.html").evictable).toBe(false);
  expect(classifyMedia("p1795703190379-139/effects/desktop-case4/footage1.mp4").evictable).toBe(false);
  expect(areaIn("/h/cache", "/h", "/h/cache/04dab4553b975810/clean-chunks/chunk-0000-a.mp4")).toBe("clean-chunks");
  expect(areaIn("/h/cache", "/h", "/h/cache/clean-chunks/04dab4553b975810/chunk-0000-a.mp4")).toBe("clean-chunks");
  expect(areaIn("/h/cache", "/h", "/h/cache/04dab4553b975810/preview.mp4")).toBe("previews");
});

test("a clean's chunks go with their project: kept while it's in work, for room once it's idle, at any pass once it's done or no project here has the footage; never while a clean is on the table or holds them", async () => {
  // mandalorian, Dec 6: 23 GB of chunks (a whole cleaned copy of each source, 8.7 GB for one) filed as "other", kept a
  // week after a clean last wrote there whatever the project; kenobi 14 GB of its 24.9 GB "other".
  const { cleanChunksFolder } = await import("../src/ledger.ts");
  const { pin: hold } = await import("../src/file_pins.ts");
  const { store, app, cleanup } = fixtureHome("cache-clean-chunks");
  try {
    const cache = store.cacheDir();
    const day = 24 * 3600 * 1000;
    const put = (path: string) => {
      fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
      fs.writeFileSync(path, Buffer.alloc(1000));
      const at = (Date.now() - 5 * day) / 1000;
      fs.utimesSync(path, at, at);
      // Its folder too: a clean marks it used as it reuses them (clean.ts `holdChunks`), and a chunk is as new as it.
      fs.utimesSync(path.slice(0, path.lastIndexOf("/")), at, at);
      return path;
    };
    const work = await cloudProject(store, "work", Date.now() - 3600 * 1000);
    const idle = await cloudProject(store, "idle", Date.now() - 4 * day);
    const done = await cloudProject(store, "done", null);
    const chunk = (name: string) => put(`${cache}/clean-chunks/${cleanChunksFolder(`drive:${name}File01`)}/chunk-0000-1042d152ae3e4f94.mp4`);
    const chunks = { work: chunk("work"), idle: chunk("idle"), done: chunk("done") };
    // No project here has their footage: a clean's of footage since dropped, and one named the old way (by the file's media key).
    const nobodys = put(`${cache}/clean-chunks/ffffffffffffffff/chunk-0000-aa.mp4`);
    const legacy = put(`${cache}/0123456789abcdef/clean-chunks/chunk-0003-bb.mp4`);
    const held = put(`${cache}/clean-chunks/eeeeeeeeeeeeeeee/chunk-0000-cc.mp4`);
    const here = () => Object.fromEntries(Object.entries({ ...chunks, nobodys, legacy, held }).map(([name, path]) => [name, fs.existsSync(path)]));
    const plenty = { freeBytes: 0, free: 1e12 };
    // A clean running here: none of them goes, nor would one carried on after a restart (#72).
    fs.writeFileSync(`${store.home}/jobs.json`, JSON.stringify([{ id: "clean:x", kind: "clean", state: "running" }]));
    cleanCache(app, false, Date.now(), plenty);
    expect(here()).toMatchObject({ work: true, idle: true, done: true, nobodys: true, held: true });
    // None on the table: the done project's and nobody's go; the one a clean holds stays, so do the projects' in work and idle.
    fs.writeFileSync(`${store.home}/jobs.json`, "[]");
    const release = hold([`${cache}/clean-chunks/eeeeeeeeeeeeeeee`]);
    // A clean that reused the nobody's chunks a minute ago marked their folder used: they stay until it's quiet a while.
    const reused = put(`${cache}/clean-chunks/dddddddddddddddd/chunk-0000-dd.mp4`);
    fs.utimesSync(`${cache}/clean-chunks/dddddddddddddddd`, new Date(), new Date());
    const report = cleanCache(app, false, Date.now(), plenty);
    expect(here()).toEqual({ work: true, idle: true, done: false, nobodys: false, legacy: false, held: true });
    expect(fs.existsSync(reused)).toBe(true);
    expect(report.kinds?.clean).toBeGreaterThanOrEqual(2000);
    release();
    // Short of room: every chunk folder no clean used in the last hours goes before any project's copies (#71), the one in
    // work's too; the idle project's other copies follow, the one in work keeps its own.
    cleanCache(app, false, Date.now(), { freeBytes: 2e12, free: 1e12 });
    expect(here()).toMatchObject({ work: false, idle: false, held: false });
    expect(idle.here().sound).toBe(false);
    expect(work.here().sound).toBe(true);
    expect(done.id).not.toBe(work.id);
  } finally {
    forget(store.home);
    cleanup();
  }
});

test("what's beneath an effect goes with its project's other derived copies; the effect's own page and footage stay", async () => {
  const { store, app, cleanup } = fixtureHome("cache-beneath");
  try {
    const day = 24 * 3600 * 1000;
    const put = (path: string) => {
      fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
      fs.writeFileSync(path, Buffer.alloc(1000));
      const at = (Date.now() - 20 * day) / 1000;
      fs.utimesSync(path, at, at);
      return path;
    };
    const done = await cloudProject(store, "fxdone", null);
    const work = await cloudProject(store, "fxwork", Date.now() - 3600 * 1000);
    const effect = (id: string) => ({
      beneath: put(`${store.home}/media/${id}/effects/key-1/beneath.mp4`),
      note: put(`${store.home}/media/${id}/effects/key-1/.beneath.json`),
      page: put(`${store.home}/media/${id}/effects/key-1/scene.html`),
      footage: put(`${store.home}/media/${id}/effects/key-1/footage1.mp4`),
    });
    const of = { done: effect(done.id), work: effect(work.id) };
    cleanCache(app, false, Date.now(), { freeBytes: 0, free: 1e12 });
    expect(fs.existsSync(of.done.beneath)).toBe(false);
    expect([of.done.note, of.done.page, of.done.footage].map((path) => fs.existsSync(path))).toEqual([true, true, true]);
    expect(Object.values(of.work).map((path) => fs.existsSync(path))).toEqual([true, true, true, true]);
  } finally {
    forget(store.home);
    cleanup();
  }
});

test("an original is the project's by the very name it gives it: the same bytes under another clean's name, and a clean a later one replaced, go at any pass; edit cache clean lets the rest of nobody's copies go now, never one held, going up, just written or not Edit's", async () => {
  // mandalorian, Dec 6: czs45 (in work) held 121 GB, 54 GB of it one 9.19 GB clean six times over under each re-clean's
  // name in one content folder, and 38 GB of cleans its project had moved off (nobody's: kept a week).
  const { pin: hold } = await import("../src/file_pins.ts");
  const { store, app, cleanup } = fixtureHome("cache-exact-originals");
  try {
    const cache = store.cacheDir();
    const hour = 3600 * 1000;
    const put = (path: string, bytes: number, ago: number) => {
      fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
      fs.writeFileSync(path, Buffer.alloc(bytes));
      const at = (Date.now() - ago) / 1000;
      fs.utimesSync(path, at, at);
      return path;
    };
    const folder = `${cache}/cloud/originals/sha256/${"a".repeat(64)}`;
    const key = `edit/originals/sha256/${"a".repeat(64)}/clip (cleaned mxa8).mp4`;
    const work = await cloudProject(store, "dup", Date.now() - hour, { original: key });
    const named = work.files.original;
    const twin = put(`${folder}/clip (cleaned mxa4).mp4`, 3000, 72 * hour);
    const odd = put(`${folder}/clip.mp4`, 10, 72 * hour);
    const replaced = put(`${cache}/cloud/originals/sha256/${"b".repeat(64)}/clip (cleaned mx9e).mp4`, 5000, 50 * hour);
    const cleanedNow = put(`${cache}/cloud/originals/sha256/${"b".repeat(64)}/clip (cleaned mx9f).mp4`, 5000, hour / 2);
    const other = put(`${cache}/cloud/originals/sha256/${"c".repeat(64)}/other.mp4`, 2000, 48 * hour);
    const sound = put(`${cache}/cloud/sound/originals/drive/nobodysFile1/x.mp4.mov`, 1000, 48 * hour);
    const pinnedSound = put(`${cache}/cloud/sound/originals/drive/pinnedFile1/x.mp4.mov`, 1000, 48 * hour);
    const freshSound = put(`${cache}/cloud/sound/originals/drive/freshFile1/x.mp4.mov`, 1000, hour);
    const goingUp = put(`${cache}/cloud/originals/sha256/${"d".repeat(64)}/up.mp4`, 1000, 48 * hour);
    const theirs = put(`${store.home}/media/${work.id}/uploads/mine.mp4`, 1000, 48 * hour);
    fs.writeFileSync(`${store.home}/jobs.json`, JSON.stringify([{ id: "upload:x", kind: "upload", state: "running", args: { file: goingUp } }]));
    const exists = (paths: string[]) => paths.map((path) => fs.existsSync(path));
    // (A test's Edit counts as exporting: nobody's files of the last two days stay, as they do while an export runs.)
    // The pass with room to spare: the twin and the replaced clean go; the odd one (not the same bytes) and nobody's younger than a week stay.
    cleanCache(app, false, Date.now(), { freeBytes: 0, free: 1e12 });
    expect(exists([twin, replaced])).toEqual([false, false]);
    expect(exists([named, odd, cleanedNow, other, sound])).toEqual([true, true, true, true, true]);
    // `edit cache clean`: nobody's go now (an original once R2 holds it at its size), never one held, going up, just written or not Edit's.
    const release = hold([pinnedSound]);
    await cleanNow(app, {}, Date.now(), async (one) => (one.includes("c".repeat(64)) || one.includes("d".repeat(64)) ? { size: one.includes("c".repeat(64)) ? 2000 : 1000 } : null));
    release();
    expect(exists([other, sound, odd])).toEqual([false, false, true]);
    expect(exists([named, pinnedSound, freshSound, goingUp, theirs, cleanedNow])).toEqual([true, true, false, true, true, true]);
    // R2 holds the odd one too: it goes then.
    await cleanNow(app, {}, Date.now(), async (one) => (one.endsWith("/clip.mp4") ? { size: 10 } : null));
    expect(exists([odd, named])).toEqual([false, true]);
  } finally {
    forget(store.home);
    cleanup();
  }
});

test("R2's word that it holds an original at its size stands a day: the next pass lets it go without asking again, unless the file changed (Dec 6)", async () => {
  const { store, app, cleanup } = fixtureHome("cache-held-stands");
  try {
    const same = await doneWithOriginals(store, "same", 1);
    const changed = await doneWithOriginals(store, "changed", 1);
    const asked: string[] = [];
    const head = async (key: string) => (asked.push(key), { size: 1000 });
    // R2 is asked (and holds both at their size) by a pass that took nothing yet.
    ledger.useRoots(rootsOf(store.home, store.cacheDir()));
    await confirmOriginals(app, await ledger.rebuild(), new Set(), Date.now(), head);
    expect(asked.sort()).toEqual([...changed.keys, ...same.keys]);
    expect([...same.paths, ...changed.paths].map((path) => fs.existsSync(path))).toEqual([true, true]);
    // One is written again since (another file at its path): only it is asked again; both go.
    const later = (Date.now() - 10 * 24 * 3600 * 1000) / 1000;
    fs.utimesSync(changed.paths[0]!, later, later);
    asked.length = 0;
    await cleanPass(app, Date.now(), head);
    expect(asked).toEqual(changed.keys);
    expect([...same.paths, ...changed.paths].map((path) => fs.existsSync(path))).toEqual([false, false]);
  } finally {
    forget(store.home);
    cleanup();
  }
});

test("short of room, a resting project's copies of footage no clip plays any more go as an idle project's would (czs45, Dec 6); what its clips play stays, and so does an open project's, or one that plays nothing yet", async () => {
  const { store, app, cleanup } = fixtureHome("cache-unplayed");
  try {
    const cache = store.cacheDir();
    const day = 24 * 3600 * 1000;
    const old = (Date.now() - 5 * day) / 1000;
    const put = (path: string) => {
      fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
      fs.writeFileSync(path, Buffer.alloc(1000));
      fs.utimesSync(path, old, old);
      return path;
    };
    // Two sources each; the clips play the first (a clean moved them off the second, which stays in the media list).
    const make = async (name: string, opened: number, plays: boolean) => {
      const live = store.create(name, { width: 1920, height: 1080, fps: 30 });
      const project = structuredClone(live.project);
      project.media = ["a", "b"].map((m) => ({ id: m, name: `${m}.mp4`, path: `/nowhere/${name}${m}.mp4`, kind: "video" as const, duration: 1, width: 2, height: 2, fps: 30, has_audio: true,
        cloud: { source: `drive:${name}${m}File01`, original: `edit/originals/drive/${name}${m}File01/x.mp4`, proxy: `edit/proxies/drive/${name}${m}File01.mp4`, size: 1000 } }));
      if (plays) project.clips.push(clip({ id: "c1", type: "video", track: "v1", media: "a", start: 0, duration: 30, source_in: 0 }));
      await store.replace(project.id, null, project, "test");
      markOpened(store.home, project.id, opened);
      const at = opened / 1000;
      fs.utimesSync(`${store.home}/projects/${project.id}.json`, at, at);
      const copies = (m: string) => [
        put(`${cache}/cloud/excerpts/originals/drive/${name}${m}File01/x.mp4/cells-30-30.000/0.mp4`),
        put(`${cache}/cloud/sound/originals/drive/${name}${m}File01/x.mp4.mov`),
      ];
      return { played: copies("a"), unplayed: copies("b") };
    };
    const cut = await make("cut", Date.now() - day, true);
    const open = await make("open", Date.now() - 60_000, true);
    const fresh = await make("fresh", Date.now() - day, false);
    const here = (paths: string[]) => paths.map((path) => fs.existsSync(path));
    // Room enough: all stay.
    expect(cleanCache(app, false, Date.now(), { freeBytes: 0, free: 1e12 }).files).toBe(0);
    // Short over the hard floor, by however much: the resting project's copies of the source its clips left go, and no more.
    const report = cleanCache(app, false, Date.now(), { freeBytes: 9e12, free: 1e12 });
    expect(report.bytes).toBe(2000);
    expect(here(cut.unplayed)).toEqual([false, false]);
    expect(here([...cut.played, ...open.played, ...open.unplayed, ...fresh.played, ...fresh.unplayed]).every(Boolean)).toBe(true);
  } finally {
    forget(store.home);
    cleanup();
  }
});

test("with the disk short of what's kept free, a resting project opened in the last 3 days gives up the originals R2 holds whose proxy is here; never one open now, nor one without its proxy here (Dec 6)", async () => {
  const { store, app, cleanup } = fixtureHome("cache-recent-originals");
  try {
    const cache = store.cacheDir();
    const day = 24 * 3600 * 1000;
    const withProxy = async (name: string, opened: number) => {
      const made = await cloudProject(store, name, opened);
      const proxy = `${cache}/cloud/proxies/drive/${name}File01.mp4`;
      fs.mkdirSync(`${cache}/cloud/proxies/drive`, { recursive: true });
      fs.writeFileSync(proxy, Buffer.alloc(1000));
      const old = (Date.now() - 20 * day) / 1000;
      fs.utimesSync(proxy, old, old);
      return { ...made, proxy };
    };
    const recent = await withProxy("recent", Date.now() - day);
    const open = await withProxy("open", Date.now() - 60_000);
    const blocks = await cloudProject(store, "blocks", Date.now() - day);
    const asked: string[] = [];
    const head = async (key: string) => (asked.push(key), { size: 3000 });
    const free = storage.diskHooks.free;
    try {
      // Room enough: R2 isn't even asked, and every original stays.
      storage.diskHooks.free = () => 1e12;
      await cleanPass(app, Date.now(), head);
      expect(asked).toEqual([]);
      expect(recent.here().original && open.here().original && blocks.here().original).toBe(true);
      // Short (5.6 GB free, 15 kept): the one opened yesterday, closed, gives up its original; its proxy stays.
      storage.diskHooks.free = () => 5.6e9;
      await cleanPass(app, Date.now(), head);
    } finally {
      storage.diskHooks.free = free;
    }
    expect(asked).toEqual(["edit/originals/drive/recentFile01/recent.mp4"]);
    expect(recent.here().original).toBe(false);
    expect(fs.existsSync(recent.proxy)).toBe(true);
    expect(open.here().original && blocks.here().original).toBe(true);
  } finally {
    forget(store.home);
    cleanup();
  }
});

test("a media folder no project uses goes whole once nothing in it was written for a month and R2 holds its paid analysis as it is here; never paid analysis R2 hasn't (Dec 6)", async () => {
  const { dir, app, store, cleanup } = fixtureHome("cache-unused-folders");
  try {
    const cache = store.cacheDir();
    const day = 24 * 3600 * 1000;
    const folder = (key: string, days: number, files: Record<string, string>, shared: string[]) => {
      const at = (Date.now() - days * day) / 1000;
      const root = `${cache}/${key}`;
      const record: Record<string, string> = {};
      for (const [name, text] of Object.entries(files)) {
        const path = `${root}/${name}`;
        fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
        fs.writeFileSync(path, text);
        fs.utimesSync(path, at, at);
        if (shared.includes(name)) record[name] = `${fs.statSync(path).size}-${Math.floor(fs.statSync(path).mtimeMs)}`;
      }
      fs.writeFileSync(`${root}/cloud-shared.json`, JSON.stringify(record));
      for (const path of [`${root}/cloud-shared.json`, `${root}/watch`, root]) if (fs.existsSync(path)) fs.utimesSync(path, at, at);
      return root;
    };
    const paid = { "transcript.json": "words", "watch/abc.json": "answer", "thumbs.jpg": "t" };
    const up = folder("1111111111111111", 40, paid, ["transcript.json", "watch/abc.json"]);
    const notUp = folder("2222222222222222", 40, paid, ["transcript.json"]);
    const young = folder("3333333333333333", 10, paid, ["transcript.json", "watch/abc.json"]);
    const remade = folder("4444444444444444", 40, { "thumbs.jpg": "t", "preview.mp4": "p" }, []);
    cleanCache(app, false, Date.now(), { freeBytes: 0, free: 1e12 });
    expect([up, remade].map((path) => fs.existsSync(path))).toEqual([false, false]);
    // Paid analysis R2 hasn't (a watch answer never shared), or a folder written in the month: what's made again goes, the analysis stays.
    expect([`${notUp}/transcript.json`, `${notUp}/watch/abc.json`, `${young}/transcript.json`].map((path) => fs.existsSync(path))).toEqual([true, true, true]);
    expect([`${notUp}/thumbs.jpg`, `${young}/thumbs.jpg`].map((path) => fs.existsSync(path))).toEqual([false, false]);
    // A project's file missing (its drive not plugged in: its folder's key can't be known): only a folder whose analysis
    // R2 holds goes (it's cloud footage's), never one with nothing to say whose it is.
    const live = store.create("p", { width: 1920, height: 1080, fps: 30 });
    const project = structuredClone(live.project);
    project.media = [{ id: "m1", name: "away.mp4", path: `${dir}/unplugged/away.mp4`, kind: "video", duration: 1, width: 2, height: 2, fps: 30, has_audio: false }];
    await store.replace(project.id, null, project, "test");
    const up2 = folder("5555555555555555", 40, paid, ["transcript.json", "watch/abc.json"]);
    const legacy = folder("6666666666666666", 40, { "preview.mp4": "the only copy" }, []);
    cleanCache(app, false, Date.now(), { freeBytes: 0, free: 1e12 });
    expect([fs.existsSync(up2), fs.existsSync(`${legacy}/preview.mp4`)]).toEqual([false, true]);
  } finally {
    cleanup();
  }
});


test("a project whose only job is waiting is not held as work running, and edit cache clean lets nobody's new copies go now (#163)", async () => {
  const { app, home, cleanup } = fixtureHome("cache-waiting-nobody");
  const id = app.store.createAs("Waiting", "bodycam", { width: 160, height: 120, fps: 30 }).project.id;
  const cache = app.store.cacheDir();
  const copy = `${cache}/cloud/sound/abc123.mp3`;
  fs.mkdirSync(path.dirname(copy), { recursive: true });
  fs.writeFileSync(copy, "x".repeat(1000));
  try {
    // A waiting job is durable work to wake later, not work running now.
    jobs.begin(home, "export", id, {});
    jobs.wait(home, jobs.keyOf("export", id), new Error("waiting for room"));
    const report = await cleanNow(app, {}, Date.now(), async () => ({ size: 1000 }));
    expect(report.bytes).toBeGreaterThan(0);
    expect(fs.existsSync(copy)).toBe(false);
  } finally {
    cleanup();
  }
});

test("only old playback and excerpt scratch files whose writer is gone are reclaimable", () => {
  const { app, store, cleanup } = fixtureHome("abandoned-render");
  const cache = store.cacheDir();
  const partial = (id: string, pid = 99999999) => `${cache}/playback/${id}.mp4.${pid}-${id}.playback.partial.mp4`;
  const abandoned = [partial("lost"), partial("lost") + ".sound.m4a", `${cache}/cloud/tmp/cell-99999999-abcdef12.mov`];
  const kept = [partial("current", process.pid), partial("held"), partial("fresh"), partial("read"), partial("other").replace("-other.", "-wrong."), `${cache}/cloud/tmp/cell-${process.pid}-abcdef12.mp4`, `${cache}/playback/complete.mp4`];
  const unpin = pin([partial("held")]);
  try {
    const old = Date.now() / 1000 - 36 * 3600;
    for (const file of [...abandoned, ...kept]) {
      fs.mkdirSync(path.dirname(file), { recursive: true });
      fs.writeFileSync(file, "123");
      if (file !== partial("fresh") && !file.endsWith("/complete.mp4")) fs.utimesSync(file, file === partial("read") ? new Date() : old, old);
    }
    expect(cleanCache(app, true)).toMatchObject({ bytes: 9, kinds: { abandoned: 9 } });
    expect(abandoned.every((file) => fs.existsSync(file))).toBe(true);
    expect(cleanCache(app, false).bytes).toBe(9);
    expect(abandoned.some((file) => fs.existsSync(file))).toBe(false);
    expect(kept.every((file) => fs.existsSync(file))).toBe(true);
  } finally {
    unpin();
    cleanup();
  }
});
