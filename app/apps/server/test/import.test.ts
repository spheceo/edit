import { afterAll, beforeAll, expect, spyOn, test } from "bun:test";

import * as fs from "node:fs";

import { cloudWait, footageRate, hooks, houseMedia, importMade, importPaths, placeAtEnd } from "../src/import.ts";
import * as cloudMedia from "../src/cloud_media.ts";
import * as outages from "../src/outages.ts";
import type { Probe, Project } from "../src/model.ts";
import { newProject } from "../src/project.ts";
import * as storage from "../src/storage.ts";
import * as tools from "../src/tools.ts";
import { timing } from "../src/transcribe.ts";
import { expandHome, homePath } from "../src/paths.ts";
import { fixtureHome } from "./helpers/home.ts";
import { MockServer } from "./mocks/server.ts";

const ffmpeg = Bun.which("ffmpeg");
const ffprobe = Bun.which("ffprobe");

let mock: MockServer;
let restore: () => void;

beforeAll(() => {
  mock = MockServer.start();
  // Cloud off (no relay token) unless a test turns it on.
  restore = mock.useEnv({ EDIT_RELAY_TOKEN: undefined });
  timing.instant = true;
  tools.forget();
});

afterAll(() => {
  restore();
  mock.stop();
});

function makeClip(path: string, audio: boolean): void {
  const args = [ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "testsrc=size=320x180:rate=30:duration=2"];
  if (audio) args.push("-f", "lavfi", "-i", "sine=duration=2", "-shortest", "-c:a", "aac");
  args.push("-c:v", "libx264", path);
  expect(Bun.spawnSync(args).exitCode).toBe(0);
}

test("placing at the end links picture and sound and cycles colours", () => {
  const project: Project = newProject("p", "t", { width: 1920, height: 1080, fps: 30 });
  project.media.push(
    { id: "m1", name: "a", path: "/a.mp4", kind: "video", duration: 2.5, width: 1, height: 1, fps: 30, has_audio: true },
    { id: "m2", name: "b", path: "/b.wav", kind: "audio", duration: 1, width: 0, height: 0, fps: 0, has_audio: true },
  );
  placeAtEnd(project, "m1");
  placeAtEnd(project, "m2");
  placeAtEnd(project, "nope");
  expect(project.clips.map((clip) => [clip.type, clip.track, clip.start, clip.duration, clip.color, clip.link ?? null])).toEqual([
    ["video", "v1", 0, 75, "blue", "l6"],
    ["audio", "a4", 0, 75, "blue", "l6"],
    ["audio", "a4", 75, 30, "green", null],
  ]);
});

test.skipIf(ffmpeg === null || ffprobe === null)("importing probes, adds once, places, and starts the media work", async () => {
  const { dir, app, store, cleanup } = fixtureHome("import");
  try {
    const footage = `${dir}/clip.mp4`;
    makeClip(footage, true);
    fs.writeFileSync(`${dir}/notes.txt`, "hi");
    const id = store.create("p", { width: 1920, height: 1080, fps: 30 }).project.id;
    const [rev, added, errors] = await importPaths(app, id, [footage, `${dir}/notes.txt`, `${dir}/gone.mp4`], true, "ui");
    expect(rev).toBe(2);
    expect(added).toEqual(["m6"]);
    // A file that isn't media is kept as the project's file (Oct 31: any file goes in); one that isn't there is refused.
    expect(errors).toEqual([`${dir}/gone.mp4 is not a supported local media file`]);
    expect(fs.readFileSync(`${store.uploadsDir(id)}/files/notes.txt`, "utf8")).toBe("hi");
    const project = store.get(id)!.project;
    expect(project.media[0]).toMatchObject({ id: "m6", name: "clip.mp4", path: footage, kind: "video", has_audio: true, width: 320 });
    expect(project.clips.map((clip) => clip.type)).toEqual(["video", "audio"]);
    // The first footage into an empty project sets its rate.
    expect(project.settings.fps).toBe(footageRate(project.media[0]!.fps).fps);
    // Footage in a project with no script and no case names yet is given only
    // free words now (first_hearing.ts); a short clip has none, so it waits for
    // the names: heard now, it would be heard again when the research comes.
    for (let tries = 0; tries < 100 && app.media.status(footage).transcript === "working"; tries++) await Bun.sleep(20);
    expect(app.media.status(footage).transcript).toBe("pending");
    // The same file again is the same media.
    const [, again] = await importPaths(app, id, [footage], false, "ui");
    expect(again).toEqual(["m6"]);
    expect(store.get(id)!.project.media.length).toBe(1);
  } finally {
    cleanup();
  }
});

test.skipIf(ffmpeg === null || ffprobe === null)("in cloud mode the file goes up first, and a failure says which", async () => {
  const { dir, app, store, cleanup } = fixtureHome("import-cloud");
  const before = { importLocal: hooks.importLocal, importHere: hooks.importHere };
  const token = process.env.EDIT_RELAY_TOKEN;
  try {
    process.env.EDIT_RELAY_TOKEN = "cloud-token";
    const ok = `${dir}/ok.mp4`;
    const bad = `${dir}/bad.mp4`;
    makeClip(ok, false);
    makeClip(bad, false);
    hooks.importHere = async (_home, _cache, path, probe, name) => {
      if (path === bad) throw new Error("the relay said no");
      return { path: `${dir}/proxy-of-${name}`, name, probe, cloud: { source: "sha256:ab", original: "edit/originals/sha256/ab/ok.mp4", size: 10 } };
    };
    const id = store.create("p", { width: 1920, height: 1080, fps: 30 }).project.id;
    const [, added, errors] = await importPaths(app, id, [ok, bad], false, "script");
    expect(added.length).toBe(1);
    expect(errors).toEqual(["bad.mp4 couldn't be imported: the relay said no"]);
    expect(store.get(id)!.project.media[0]!.cloud?.source).toBe("sha256:ab");
    // A script's import doesn't transcribe on its own.
    expect(app.media.status(`${dir}/proxy-of-ok.mp4`).transcript).toBe("pending");
  } finally {
    hooks.importLocal = before.importLocal;
    hooks.importHere = before.importHere;
    if (token === undefined) delete process.env.EDIT_RELAY_TOKEN;
    else process.env.EDIT_RELAY_TOKEN = token;
    cleanup();
  }
});

test.skipIf(ffmpeg === null || ffprobe === null)("in cloud mode a video goes in as its master: what's stored, proxied and heard is the master, known by the source's hash, the source kept beside it", async () => {
  const { dir, app, store, cleanup } = fixtureHome("import-master");
  const before = { importLocal: hooks.importLocal, importHere: hooks.importHere };
  const token = process.env.EDIT_RELAY_TOKEN;
  try {
    process.env.EDIT_RELAY_TOKEN = "cloud-token";
    // 60 fps: its master is 30, whatever its size comes out at.
    const clip = `${dir}/fast.mp4`;
    expect(Bun.spawnSync([ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=60:duration=2", "-f", "lavfi", "-i", "sine=duration=2", "-c:v", "libx264", "-c:a", "aac", "-shortest", clip]).exitCode).toBe(0);
    const hex = new Bun.CryptoHasher("sha256").update(fs.readFileSync(clip)).digest("hex");
    const handed: { path: string; probe: Probe; as?: { hex: string; key: string } }[] = [];
    hooks.importHere = async (_home, _cache, path, probe, name, as) => {
      handed.push({ path, probe, ...(as === undefined ? {} : { as }) });
      return { path: `${dir}/proxy-of-${name}`, name, probe, cloud: { source: `sha256:${as!.hex}`, original: as!.key, size: 10 } };
    };
    const id = store.create("p", { width: 1920, height: 1080, fps: 30 }).project.id;
    const [, added, errors] = await importPaths(app, id, [clip], false, "ui");
    expect(errors).toEqual([]);
    expect(added.length).toBe(1);
    const [one] = handed;
    const key = `edit/originals/sha256/${hex}/fast.master.mp4`;
    expect(one!.as).toEqual({ hex, key });
    expect(one!.path).toBe(`${store.cacheDir()}/cloud/originals/sha256/${hex}/fast.master.mp4`);
    expect(one!.probe.fps).toBe(30);
    expect(store.get(id)!.project.media[0]!.cloud).toEqual({ source: `sha256:${hex}`, original: key, size: 10 });
    // The person's file is only read; the source is kept beside the master, the same bytes, on its way up.
    const kept = `${store.cacheDir()}/cloud/originals/sha256/${hex}/source/fast.mp4`;
    expect(fs.readFileSync(kept).equals(fs.readFileSync(clip))).toBe(true);
    expect(fs.existsSync(clip)).toBe(true);
    const behind = cloudMedia.uploadsNow().filter((one) => one.originalKey === `edit/originals/sha256/${hex}/source/fast.mp4`);
    expect(behind.length).toBe(1);
    // Up before the next test, whose relay must stay quiet.
    expect(await cloudMedia.uploaded(behind[0]!.file)).toBe(true);
  } finally {
    hooks.importLocal = before.importLocal;
    hooks.importHere = before.importHere;
    if (token === undefined) delete process.env.EDIT_RELAY_TOKEN;
    else process.env.EDIT_RELAY_TOKEN = token;
    cleanup();
  }
}, 60_000);

// Dec 5, 13:00–13:28 UTC: the accounts site's 500s. A voice-over's 36 takes failed in the same second, "couldn't go to
// the cloud: could not reach Edit's relay: the sign-in is being renewed", and the voice-over gave up.
test.skipIf(ffmpeg === null || ffprobe === null)("in cloud mode files that can't reach the cloud while it's out wait for it once, bounded, and go once it's back", async () => {
  const { dir, app, store, cleanup } = fixtureHome("import-cloud-back");
  const before = { importLocal: hooks.importLocal, wait: cloudWait.ms, look: outages.backLook.everyMs };
  const token = process.env.EDIT_RELAY_TOKEN;
  try {
    process.env.EDIT_RELAY_TOKEN = "cloud-token";
    const takes = [1, 2, 3].map((n) => `${dir}/take-${n}.wav`);
    for (const take of takes) expect(Bun.spawnSync([ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "sine=duration=0.5", take]).exitCode).toBe(0);
    for (let i = 0; i < outages.timing.failures; i++) outages.failed("relay", "it didn't answer within 15 s");
    let out = true;
    let tries = 0;
    hooks.importLocal = async (_cache, _path, probe, name) => {
      tries += 1;
      if (out) throw new Error("could not reach Edit's relay: the sign-in is being renewed");
      return { path: `${dir}/proxy-of-${name}`, name, probe, cloud: { source: `sha256:${name}`, original: `edit/originals/sha256/${name}`, size: 10 } };
    };
    // The relay comes back a moment into the wait: woken by it, not by the wait's next look.
    outages.backLook.everyMs = 60_000;
    setTimeout(() => {
      out = false;
      outages.answered("relay");
    }, 50);
    const id = store.create("p", { width: 1920, height: 1080, fps: 30 }).project.id;
    const [, added, errors] = await importPaths(app, id, takes, false, "voice");
    expect(errors).toEqual([]);
    expect(added.length).toBe(3);
    expect(tries).toBe(4);
    // Out for longer than the wait: one wait an import, then each file says why it didn't go, none waiting again.
    for (let i = 0; i < outages.timing.failures; i++) outages.failed("relay", "it didn't answer within 15 s");
    out = true;
    tries = 0;
    cloudWait.ms = 30;
    outages.backLook.everyMs = 10;
    const second = store.create("q", { width: 1920, height: 1080, fps: 30 }).project.id;
    const began = performance.now();
    const [, none, said] = await importPaths(app, second, takes, false, "voice");
    expect(none).toEqual([]);
    expect(said).toEqual(takes.map((take) => `${take.split("/").at(-1)} couldn't go to the cloud: could not reach Edit's relay: the sign-in is being renewed`));
    expect(tries).toBe(3);
    expect(performance.now() - began).toBeLessThan(5_000);
  } finally {
    hooks.importLocal = before.importLocal;
    cloudWait.ms = before.wait;
    outages.backLook.everyMs = before.look;
    outages.forgetForTests();
    if (token === undefined) delete process.env.EDIT_RELAY_TOKEN;
    else process.env.EDIT_RELAY_TOKEN = token;
    cleanup();
  }
});

test.skipIf(ffmpeg === null || ffprobe === null)("in cloud mode an import with no room for its proxies is refused before any is made, with the numbers, once the cleaner had its say", async () => {
  const { dir, app, store, cleanup } = fixtureHome("import-room");
  const before = { importLocal: hooks.importLocal, importHere: hooks.importHere };
  const token = process.env.EDIT_RELAY_TOKEN;
  const realFree = storage.diskHooks.free;
  const realRoom = storage.diskHooks.makeRoom;
  try {
    process.env.EDIT_RELAY_TOKEN = "cloud-token";
    const clip = `${dir}/clip.mp4`;
    makeClip(clip, true);
    const made: string[] = [];
    hooks.importHere = async (_home, _cache, path, probe, name) => {
      made.push(path);
      return { path: `${dir}/proxy-of-${name}`, name, probe, cloud: { source: "sha256:ab", original: "edit/originals/sha256/ab/clip.mp4", size: 10 } };
    };
    // Its proxy (2 s at 800 kbit/s and its sound) doesn't fit over the writes' floor, and the cleaner frees nothing.
    const asked: number[] = [];
    storage.diskHooks.free = () => storage.WORK_FLOOR_BYTES + 100_000;
    storage.diskHooks.makeRoom = (wanted) => (asked.push(wanted), 0);
    const id = store.create("p", { width: 1920, height: 1080, fps: 30 }).project.id;
    await expect(importPaths(app, id, [clip], false, "ui")).rejects.toThrow(/^This import needs about [\d.]+ GB free and this (Mac|computer) has [\d.]+ GB\. Free some space, then import it again\.$/);
    expect(asked.length).toBe(1);
    expect(made).toEqual([]);
    expect(store.get(id)!.project.media).toEqual([]);
    // With room, it goes ahead.
    storage.diskHooks.free = () => 1e12;
    const [, added] = await importPaths(app, id, [clip], false, "ui");
    expect(added.length).toBe(1);
  } finally {
    hooks.importLocal = before.importLocal;
    hooks.importHere = before.importHere;
    storage.diskHooks.free = realFree;
    storage.diskHooks.makeRoom = realRoom;
    storage.resetRoom();
    if (token === undefined) delete process.env.EDIT_RELAY_TOKEN;
    else process.env.EDIT_RELAY_TOKEN = token;
    cleanup();
  }
});

test.skipIf(ffmpeg === null || ffprobe === null)("house media join a plan's own copy, once", async () => {
  const { dir, app, store, cleanup } = fixtureHome("import-house");
  try {
    const sound = `${dir}/shutter.wav`;
    expect(Bun.spawnSync([ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "sine=duration=0.2", sound]).exitCode).toBe(0);
    const id = store.create("p", { width: 1920, height: 1080, fps: 30 }).project.id;
    const copy = store.checkout(id)!.project;
    const [ids, made] = await houseMedia(app, copy, [sound, sound]);
    expect(ids).toEqual(["m6", "m6"]);
    expect(copy.media.length).toBe(1);
    expect(made.length).toBe(1);
    // Nothing is saved until the plan is.
    expect(store.get(id)!.project.media.length).toBe(0);
    const [rev, added] = await importMade(app, id, made, false, "agent");
    expect([rev, added]).toEqual([2, ["m6"]]);
  } finally {
    cleanup();
  }
});

test("a ~/ path is in the user's home", () => {
  expect(expandHome("~/Movies/a.mp4")).toBe(`${process.env.HOME}/Movies/a.mp4`);
  expect(expandHome("/abs/a.mp4")).toBe("/abs/a.mp4");
  expect(expandHome("~user/a.mp4")).toBe("~user/a.mp4");
  expect(homePath(`${process.env.HOME}/Movies/Edit/Out.mp4`)).toBe("~/Movies/Edit/Out.mp4");
  expect(homePath(`${process.env.HOME}`)).toBe("~");
  expect(homePath("/tmp/Out.mp4")).toBe("/tmp/Out.mp4");
});

test("a subtitled video takes its footage's rate (NTSC ones exactly) or one it divides into evenly, at most 30", () => {
  const rate = (fps: number) => {
    const { fps: whole, ntsc } = footageRate(fps);
    return ntsc ? `${whole}n` : `${whole}`;
  };
  expect([23.976023976023978, 24, 25, 29.97002997, 30, 50, 59.94005994, 60, 15, 12.5, 0, Number.NaN].map(rate)).toEqual([
    "24n", "24", "25", "30n", "30", "25", "30n", "30", "30", "30", "30", "30",
  ]);
});

// Nov 21: a file that isn't footage (it can be a video of gigabytes in a format Edit converts, or a big PDF) was copied
// into the project's files with copyFileSync: from another disk, a minute in which Edit answered nothing.
test("a file kept as the project's file is copied off the server's thread; two of the same name at once are both kept", async () => {
  const { dir, app, store, cleanup } = fixtureHome("import-file-copy");
  const sync = spyOn(fs, "copyFileSync").mockImplementation(() => {
    throw new Error("copied on the server's thread");
  });
  try {
    fs.writeFileSync(`${dir}/notes.txt`, "hi");
    const id = store.create("p", { width: 1920, height: 1080, fps: 30 }).project.id;
    const [[, , first], [, , second]] = await Promise.all([importPaths(app, id, [`${dir}/notes.txt`], false, "ui"), importPaths(app, id, [`${dir}/notes.txt`], false, "ui")]);
    expect([...first, ...second]).toEqual([]);
    expect(fs.readdirSync(`${store.uploadsDir(id)}/files`).sort()).toEqual(["notes 2.txt", "notes.txt"]);
    expect(fs.readFileSync(`${store.uploadsDir(id)}/files/notes 2.txt`, "utf8")).toBe("hi");
  } finally {
    sync.mockRestore();
    cleanup();
  }
});
