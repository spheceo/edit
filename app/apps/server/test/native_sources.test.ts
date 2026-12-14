// What Edit.app's native preview decodes each picture from (routes.ts `nativeSources`).

import { expect, test } from "bun:test";
import * as fs from "node:fs";

import { localPath, rememberLocalOriginal, soundKey } from "../src/cloud_media.ts";
import { PLAYBACK_ROUTE } from "../src/cloud_playback.ts";
import * as localPreviews from "../src/local_previews.ts";
import { nativeSources, reset } from "../src/native_preview.ts";
import * as player from "../src/player.ts";
import { spyOn } from "bun:test";
import { fixtureHome } from "./helpers/home.ts";
import { clip, media } from "./helpers/model.ts";

test("the native preview reads a media's made preview, else its footage; a cloud one's copy here, else its footage here, else the loopback stream", async () => {
  const { dir, app, store, cleanup } = fixtureHome("native-sources");
  try {
    const id = store.create("p", { width: 1920, height: 1080, fps: 30 }).project.id;
    for (const name of ["made.mp4", "making.mp4", "still.png"]) fs.writeFileSync(`${dir}/${name}`, "x");
    await store.update(id, "test", (p) => {
      p.media.push(media({ id: "made", name: "made.mp4", path: `${dir}/made.mp4`, kind: "video", duration: 1, has_audio: true }));
      p.media.push(media({ id: "making", name: "making.mp4", path: `${dir}/making.mp4`, kind: "video", duration: 1, has_audio: true }));
      p.media.push(media({ id: "still", name: "still.png", path: `${dir}/still.png`, kind: "image", duration: 1 }));
      p.media.push(media({ id: "song", name: "song.mp3", path: `${dir}/song.mp3`, kind: "audio", duration: 1 }));
      p.media.push({ ...media({ id: "here", name: "here.mp4", path: "https://r2.example/a", kind: "video", duration: 1, has_audio: true }), cloud: { proxy: "edit/proxies/aa/here.mp4" } } as never);
      p.media.push({ ...media({ id: "there", name: "there.mp4", path: "https://r2.example/b", kind: "video", duration: 1, has_audio: true }), cloud: { proxy: "edit/proxies/bb/there.mp4" } } as never);
      p.media.push({ ...media({ id: "footage", name: "made.mp4", path: `${dir}/made.mp4`, kind: "video", duration: 1, has_audio: true }), cloud: { proxy: "edit/proxies/cc/footage.mp4" } } as never);
      p.media.push({ ...media({ id: "unshown", name: "unshown.mp4", path: "https://r2.example/c", kind: "video", duration: 1, has_audio: true }), cloud: { proxy: "edit/proxies/dd/unshown.mp4" } } as never);
      // Listed before "there" in the media, but played after it: fetched after it.
      p.media.unshift({ ...media({ id: "later", name: "later.mp4", path: "https://r2.example/d", kind: "video", duration: 1, has_audio: true }), cloud: { proxy: "edit/proxies/ee/later.mp4" } } as never);
      p.clips.push(clip({ id: "c0", type: "video", track: "v1", media: "later", start: 300, duration: 30, source_in: 0 }));
      p.clips.push(clip({ id: "c1", type: "video", track: "v1", media: "there", start: 0, duration: 30, source_in: 0 }));
    });
    // One preview made, the other on its way.
    const made = app.media.paths(`${dir}/made.mp4`);
    fs.mkdirSync(made.proxy.slice(0, made.proxy.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(made.proxy, "preview");
    fs.writeFileSync(made.proxyDone, "");
    // One cloud preview whole on this Mac.
    const here = localPath(store.cacheDir(), "edit/proxies/aa/here.mp4");
    fs.mkdirSync(here.slice(0, here.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(here, "copy");
    // A streamed one's whole preview comes down behind it.
    const fetched: string[] = [];
    const fetch = spyOn(localPreviews.hooks, "fetch").mockImplementation(async (key) => { fetched.push(key); });
    fs.writeFileSync(made.audio, "sound");
    const answer = (await (await nativeSources(app, store.get(id)!.project)).json()) as { cache: string; sources: Record<string, string>; sounds: Record<string, string>; of: Record<string, string>; coming: boolean };
    fetch.mockRestore();
    // Copies the timeline plays still come down: the page asks again in a while.
    expect(answer.coming).toBe(true);
    // Whole copies in playhead order: the footage the timeline plays first comes first; and the project is the window's now.
    expect(fetched).toEqual(["edit/proxies/bb/there.mp4", "edit/proxies/ee/later.mp4"]);
    expect(player.isNative(id)).toBe(true);
    // The sound the window mixes while it plays: a made preview's sound file, a cloud copy's own (the sound is in it), else the footage or the stream.
    expect(answer.sounds).toEqual({
      made: made.audio,
      making: `${dir}/making.mp4`,
      song: `${dir}/song.mp3`,
      here,
      there: `http://127.0.0.1:${app.port}${PLAYBACK_ROUTE}?key=${encodeURIComponent("edit/proxies/bb/there.mp4")}`,
      later: `http://127.0.0.1:${app.port}${PLAYBACK_ROUTE}?key=${encodeURIComponent("edit/proxies/ee/later.mp4")}`,
      footage: `${dir}/made.mp4`,
      unshown: `http://127.0.0.1:${app.port}${PLAYBACK_ROUTE}?key=${encodeURIComponent("edit/proxies/dd/unshown.mp4")}`,
    });
    expect(answer.cache).toBe(store.cacheDir());
    expect(answer.sources).toEqual({
      made: made.proxy,
      making: `${dir}/making.mp4`,
      still: `${dir}/still.png`,
      here,
      there: `http://127.0.0.1:${app.port}${PLAYBACK_ROUTE}?key=${encodeURIComponent("edit/proxies/bb/there.mp4")}`,
      later: `http://127.0.0.1:${app.port}${PLAYBACK_ROUTE}?key=${encodeURIComponent("edit/proxies/ee/later.mp4")}`,
      footage: `${dir}/made.mp4`,
      // In the project but on no clip: streamed if ever asked, never fetched.
      unshown: `http://127.0.0.1:${app.port}${PLAYBACK_ROUTE}?key=${encodeURIComponent("edit/proxies/dd/unshown.mp4")}`,
    });
    // What each is in the edit they were made from: the page leaves out one its own edit has otherwise (playback.ts).
    const project = store.get(id)!.project;
    expect(answer.of).toEqual(Object.fromEntries(project.media.map((media) => [media.id, `${media.kind}:${media.path}`])));
  } finally {
    cleanup();
  }
});

test("footage that's its own proxy (an original of 256 MB or less) comes down whole too, so it isn't streamed for good", async () => {
  const { app, store, cleanup } = fixtureHome("native-sources-own");
  try {
    const id = store.create("p", { width: 1920, height: 1080, fps: 30 }).project.id;
    const own = "edit/originals/sha256/ab/map.mp4";
    await store.update(id, "test", (p) => {
      p.media.push({ ...media({ id: "map", name: "map.mp4", path: "https://r2.example/map", kind: "video", duration: 8 }), cloud: { proxy: own } } as never);
      p.clips.push(clip({ id: "c1", type: "video", track: "v1", media: "map", start: 0, duration: 30, source_in: 0 }));
    });
    const fetched: string[] = [];
    const fetch = spyOn(localPreviews.hooks, "fetch").mockImplementation(async (key, local) => {
      fetched.push(key);
      fs.mkdirSync(local.slice(0, local.lastIndexOf("/")), { recursive: true });
      fs.writeFileSync(local, "copy");
    });
    const answer = async () => (await (await nativeSources(app, store.get(id)!.project)).json()) as { sources: Record<string, string>; coming: boolean };
    try {
      const first = await answer();
      expect(first.sources.map).toBe(`http://127.0.0.1:${app.port}${PLAYBACK_ROUTE}?key=${encodeURIComponent(own)}`);
      expect(first.coming).toBe(true);
      await Bun.sleep(10);
      expect(fetched).toEqual([own]);
      const second = await answer();
      expect(second.sources.map).toBe(localPath(store.cacheDir(), own));
      // Nothing left to come down: the page stops asking.
      expect(second.coming).toBe(false);
    } finally {
      fetch.mockRestore();
    }
  } finally {
    cleanup();
  }
});

test("as a streamed preview's whole copy lands, the window's pages hear it and ask again, at once", async () => {
  const { app, store, cleanup } = fixtureHome("native-sources");
  const realFetch = localPreviews.hooks.fetch;
  try {
    const id = store.create("p", { width: 1920, height: 1080, fps: 30 }).project.id;
    await store.update(id, "test", (p) => {
      p.media.push({ ...media({ id: "a", name: "a.mp4", path: "https://r2.example/a", kind: "video", duration: 1 }), cloud: { proxy: "edit/proxies/aa/a.mp4" } } as never);
      p.media.push({ ...media({ id: "b", name: "b.mp4", path: "https://r2.example/b", kind: "video", duration: 1 }), cloud: { proxy: "edit/proxies/bb/b.mp4" } } as never);
      p.clips.push(clip({ id: "c1", type: "video", track: "v1", media: "a", start: 0, duration: 30, source_in: 0 }));
      p.clips.push(clip({ id: "c2", type: "video", track: "v1", media: "b", start: 30, duration: 30, source_in: 0 }));
    });
    const finish: (() => void)[] = [];
    localPreviews.hooks.fetch = (_key, local) => new Promise<void>((resolve) => finish.push(() => {
      fs.mkdirSync(local.slice(0, local.lastIndexOf("/")), { recursive: true });
      fs.writeFileSync(local, "copy");
      resolve();
    }));
    const heard: unknown[] = [];
    const stop = store.subscribe((event) => heard.push(event));
    await nativeSources(app, store.get(id)!.project);
    expect(finish.length).toBe(2);
    // Both land within a moment: told once, a moment after the first (not every 15 s, nor once each).
    finish[0]!();
    finish[1]!();
    await Bun.sleep(450);
    expect(heard.filter((event) => (event as { type: string }).type === "native-sources")).toEqual([{ type: "native-sources", id }]);
    stop();
  } finally {
    localPreviews.hooks.fetch = realFetch;
    localPreviews.reset();
    reset();
    cleanup();
  }
});

test("a streamed media's sound is read from its original or the original's sound copy on this Mac, not the loopback stream", async () => {
  const { dir, app, store, cleanup } = fixtureHome("native-sources-sound-here");
  reset();
  try {
    const id = store.create("p", { width: 1920, height: 1080, fps: 30 }).project.id;
    const cache = store.cacheDir();
    const write = (path: string, text: string) => {
      fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
      fs.writeFileSync(path, text);
    };
    const longOriginal = "edit/originals/drive/longSound0001/long.mp4";
    write(`${dir}/long.mp4`, "original");
    rememberLocalOriginal(cache, longOriginal, `${dir}/long.mp4`);
    const shortOriginal = "edit/originals/sha256/cd/short.mp4";
    const copy = localPath(cache, soundKey(shortOriginal));
    write(copy, "sound");
    await store.update(id, "test", (p) => {
      p.media.push({ ...media({ id: "long", name: "long.mp4", path: "https://r2.example/long", kind: "video", duration: 1500, has_audio: true }), cloud: { proxy: "edit/proxies/v720/drive/longSound0001.mp4", original: longOriginal } } as never);
      p.media.push({ ...media({ id: "short", name: "short.mp4", path: "https://r2.example/short", kind: "video", duration: 10, has_audio: true }), cloud: { proxy: "edit/proxies/cd/short.mp4", original: shortOriginal } } as never);
      p.media.push({ ...media({ id: "far", name: "far.mp4", path: "https://r2.example/far", kind: "video", duration: 10, has_audio: true }), cloud: { proxy: "edit/proxies/ef/far.mp4", original: "edit/originals/sha256/ef/far.mp4" } } as never);
    });
    const stream = (key: string) => `http://127.0.0.1:${app.port}${PLAYBACK_ROUTE}?key=${encodeURIComponent(key)}`;
    const answer = (await (await nativeSources(app, store.get(id)!.project)).json()) as { sources: Record<string, string>; sounds: Record<string, string> };
    expect(answer.sounds).toEqual({ long: `${dir}/long.mp4`, short: copy, far: stream("edit/proxies/ef/far.mp4") });
    expect(answer.sources).toEqual({
      long: stream("edit/proxies/v720/drive/longSound0001.mp4"),
      short: stream("edit/proxies/cd/short.mp4"),
      far: stream("edit/proxies/ef/far.mp4"),
    });
  } finally {
    reset();
    cleanup();
  }
});
