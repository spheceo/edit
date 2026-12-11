import { afterAll, beforeAll, expect, setSystemTime, spyOn, test } from "bun:test";

import * as fs from "node:fs";
import * as os from "node:os";
import { join } from "node:path";

import * as cloud from "../src/cloud.ts";
import * as cloudBlocks from "../src/cloud_blocks.ts";
import * as localPreviews from "../src/local_previews.ts";
import * as cloudMedia from "../src/cloud_media.ts";
import * as effectCloud from "../src/effect_cloud.ts";
import { pinned } from "../src/export_excerpts.ts";
import * as hearingLog from "../src/hearing_log.ts";
import * as failure from "../src/failure.ts";
import * as steps from "../src/import_steps.ts";
import * as wake from "../src/wake.ts";
import { playbackKey, playbackPath } from "../src/cloud_playback.ts";
import { buildRouter } from "../src/routes.ts";
import { respond } from "../src/http/server.ts";
import { testCloud } from "../src/cloud_projects.ts";
import { mediaKey, sharedSourceOf } from "../src/media.ts";
import type { Media, Probe, Project } from "../src/model.ts";
import { useNative, wrap } from "../src/native/index.ts";
import { createStub } from "../src/native/stub.ts";
import * as player from "../src/player.ts";
import { newProject } from "../src/project.ts";
import * as pieces from "../src/proxy_pieces.ts";
import { cacheKey, watchWindow } from "../src/watch.ts";
import { fixtureHome, type Fixture } from "./helpers/home.ts";
import { MockServer } from "./mocks/server.ts";

// Tests that make and cut real footage with FFmpeg take what CI gives every test (--timeout=30000): run without it,
// beside other files, bun's 5 s stopped them on a busy machine (#194).
const REAL_FOOTAGE = 30_000;

let mock: MockServer;
let restore: () => void;

beforeAll(() => {
  mock = MockServer.start();
  restore = mock.useEnv({ EDIT_RELAY_TOKEN: "cloud-token", EDIT_CLOUD_HOLDER: undefined });
  cloud.timing.sleep = async () => {};
});

afterAll(() => {
  restore();
  mock.stop();
});

const SETTINGS = { width: 1920, height: 1080, fps: 30 };
const VIDEO: Probe = { kind: "video", duration: 12, width: 1920, height: 1080, fps: 30, has_audio: true };
const SOUND: Probe = { kind: "audio", duration: 3, width: 0, height: 0, fps: 0, has_audio: true };

test("an empty copy here is never footage: it's fetched again, an empty object is refused, and an export won't read one", async () => {
  const fixture = fixtureHome("empty-copy");
  try {
    const cache = fixture.app.store.cacheDir();
    fs.mkdirSync(cache, { recursive: true });
    const stale = join(cache, "stale.mp4");
    fs.writeFileSync(stale, "");
    mock.cloud.put("edit/originals/sha256/emptyhere/one.mp4", "the real video");
    await cloudMedia.fetchKey("edit/originals/sha256/emptyhere/one.mp4", stale);
    expect(fs.readFileSync(stale, "utf8")).toBe("the real video");

    const nothing = join(cache, "nothing.mp4");
    mock.cloud.put("edit/originals/sha256/emptythere/one.mp4", new Uint8Array());
    await expect(cloudMedia.fetchKey("edit/originals/sha256/emptythere/one.mp4", nothing)).rejects.toThrow("empty in the cloud");
    expect(fs.existsSync(nothing)).toBe(false);

    const blank = join(cache, "blank.mp4");
    fs.writeFileSync(blank, "");
    cloudMedia.rememberLocalOriginal(cache, "edit/originals/sha256/blank/one.mp4", blank);
    expect(cloudMedia.localOriginal(cache, "edit/originals/sha256/blank/one.mp4")).toBeNull();
  } finally {
    fixture.cleanup();
  }
});

test("overlapping commentary import batches share one excerpt download and cloud publication", async () => {
  const fixture = fixtureHome("youtube-shared-range");
  const previous = process.env.EDIT_YTDLP;
  try {
    const raw = createStub();
    raw.probe = async () => VIDEO;
    let encoded = 0;
    raw.makeCloudProxy = async (source: string, _probe: Probe, out: string) => { encoded++; fs.copyFileSync(source, out); };
    useNative(wrap(raw));
    cloudMedia.configurePlayback(fixture.app);
    // A real clip: a range that comes down becomes its master (masters.ts), made from what was downloaded.
    const clip = `${fixture.dir}/scene.mp4`;
    expect(Bun.spawnSync(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x90:rate=30:duration=1", "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", clip]).exitCode).toBe(0);
    const binary = `${fixture.dir}/yt-dlp`;
    fs.writeFileSync(binary, `#!/bin/sh
echo call >> '${fixture.dir}/calls'
for arg in "$@"; do if [ "$prev" = '-P' ]; then out="$arg"; fi; prev="$arg"; done
sleep 0.1
cp '${clip}' "$out/scene.mp4"
echo "EDIT-FILE $out/scene.mp4"
`, { mode: 0o755 });
    process.env.EDIT_YTDLP = binary;
    const request = () => cloudMedia.youtubeExcerpts(fixture.home, fixture.store.cacheDir(), "youtube:rangeTEST01", [[10, 20]]);
    const [a, b] = await Promise.all([request(), request()]);
    expect(a).toEqual(b);
    expect(a[0]?.cloud?.cloud?.source).toBe("youtube:rangeTEST01#0-30000");
    expect(a[0]?.cloud?.cloud?.original).toEndWith(".master.mp4");
    expect(fs.readFileSync(`${fixture.dir}/calls`, "utf8").trim().split("\n")).toHaveLength(1);
    expect(encoded).toBe(1);
    expect(fs.readdirSync(cloudMedia.scratchDir(fixture.store.cacheDir()))).toEqual([]);
  } finally {
    if (previous === undefined) delete process.env.EDIT_YTDLP; else process.env.EDIT_YTDLP = previous;
    fixture.cleanup();
  }
}, REAL_FOOTAGE);

/** A fixture whose addon "makes" a cloud proxy by copying the file (the stub has no encoder). */
function home(name: string): Fixture & { proxies: string[] } {
  const fixture = fixtureHome(name);
  const raw = createStub();
  raw.init({ home: fixture.home, cacheDir: `${fixture.home}/cache`, ffmpeg: "ffmpeg", ffprobe: "ffprobe", log: () => {} });
  const proxies: string[] = [];
  raw.makeCloudProxy = async (source: string, _probe: Probe, out: string) => {
    proxies.push(source);
    fs.copyFileSync(source, out);
  };
  useNative(wrap(raw));
  cloudMedia.configurePlayback(fixture.app);
  return { ...fixture, proxies };
}

function media(id: string, path: string, extra: Partial<Media> = {}): Media {
  return { id, name: `${id}.mp4`, path, kind: "video", duration: 5, width: 1920, height: 1080, fps: 30, has_audio: true, ...extra };
}

function projectWith(items: Media[]): Project {
  const project = newProject("p", "p", SETTINGS);
  project.media.push(...items);
  return project;
}

test("a browser upload's copy is removed only once its upload went up, after a restart too", async () => {
  const fixture = home("cloud-upload-fails");
  const { dir, store, cleanup } = fixture;
  try {
    const video = `${dir}/upload.mov`;
    fs.writeFileSync(video, "only copy of the original");
    mock.cloud.failPuts = 1000;
    await cloudMedia.importLocal(store.cacheDir(), video, VIDEO, "upload.mov");
    cloudMedia.removeWhenUploaded(video);
    expect(await cloudMedia.uploaded(video)).toBe(false);
    // Kept: it's the only copy, and the retry needs it.
    expect(fs.readFileSync(video, "utf8")).toBe("only copy of the original");
    const noted = (JSON.parse(fs.readFileSync(`${fixture.home}/jobs.json`, "utf8")) as { kind: string; args: Record<string, unknown> }[]).filter(
      (job) => job.kind === "upload",
    );
    expect(noted.length).toBe(1);
    expect(noted[0]!.args.removeAfter).toBe(true);
    // Edit starts again with the network back: the retry goes up and then removes it.
    mock.cloud.failPuts = 0;
    cloudMedia.resumeUpload(fixture.home, noted[0]!.args);
    expect(await cloudMedia.uploaded(video)).toBe(true);
    expect(fs.existsSync(video)).toBe(false);
  } finally {
    mock.cloud.failPuts = 0;
    cleanup();
  }
});

test("an original already in the cloud whole isn't sent again (the same footage imported twice)", async () => {
  const fixture = home("cloud-upload-twice");
  const { dir, store, cleanup } = fixture;
  try {
    const video = `${dir}/twice.mov`;
    fs.writeFileSync(video, "the same footage, twice");
    mock.cloud.failPuts = 1000;
    const made = await cloudMedia.importLocal(store.cacheDir(), video, VIDEO, "twice.mov");
    expect(await cloudMedia.uploaded(video)).toBe(false);
    // The first import's upload got there meanwhile: this one sends its proxy, not the original again.
    mock.cloud.objects.set(made.cloud!.original, fs.readFileSync(video));
    mock.cloud.failPuts = 0;
    const before = mock.calls(`/r2/${made.cloud!.original}`, "PUT").length;
    const noted = (JSON.parse(fs.readFileSync(`${fixture.home}/jobs.json`, "utf8")) as { kind: string; args: Record<string, unknown> }[]).filter((job) => job.kind === "upload");
    cloudMedia.resumeUpload(fixture.home, noted[0]!.args);
    expect(await cloudMedia.uploaded(video)).toBe(true);
    expect(mock.calls(`/r2/${made.cloud!.original}`, "PUT").length).toBe(before);
  } finally {
    mock.cloud.failPuts = 0;
    cleanup();
  }
});

test("footage imported again while its upload goes on joins that upload", async () => {
  const fixture = home("cloud-upload-joins");
  const { dir, store, cleanup } = fixture;
  try {
    const video = `${dir}/again.mov`;
    fs.writeFileSync(video, "footage imported twice at once");
    // R2 slow to take it: the first upload is still going when the second import comes.
    let release = () => {};
    const held = new Promise<void>((resolve) => (release = resolve));
    mock.on("PUT", /^\/r2\/edit\/originals\//, async (request) => {
      await held;
      mock.cloud.objects.set(decodeURIComponent(request.path.slice("/r2/".length)), request.body);
      return new Response(null, { status: 200, headers: { etag: '"x"' } });
    }, 1);
    const first = await cloudMedia.importLocal(store.cacheDir(), video, VIDEO, "again.mov");
    expect(cloudMedia.uploadingNow(video)).toBe(true);
    await cloudMedia.importLocal(store.cacheDir(), video, VIDEO, "again.mov");
    release();
    expect(await cloudMedia.uploaded(video)).toBe(true);
    expect(mock.calls(`/r2/${first.cloud!.original}`, "PUT").length).toBe(1);
  } finally {
    cleanup();
  }
});

test("analysis_sits_beside_the_source", () => {
  expect(cloudMedia.analysisPrefix("sha256:abc")).toBe("edit/analysis/sha256/abc/");
  expect(cloudMedia.analysisPrefix("drive:F1#100-2000")).toBe("edit/analysis/drive/F1/100-2000/");
  expect(cloudMedia.isAnalysis("transcript.json") && cloudMedia.isAnalysis("watch/7bc98.json")).toBe(true);
  expect(!cloudMedia.isAnalysis("preview.mp4") && !cloudMedia.isAnalysis("watch/../x.json")).toBe(true);
  expect(cloudMedia.isAnalysis("watch/.hidden.json")).toBe(false);
});

test("stranded_media_are_named", async () => {
  const project = projectWith([media("m1", "/nowhere/map-x.mp4", { name: "map-x.mp4" })]);
  expect(cloudMedia.stranded(project)).toEqual(["map-x.mp4"]);
  // No cloud media in it: an ordinary project, left to the export.
  await expect(cloudMedia.forExport(project, 0, 150, "/tmp")).resolves.toBeDefined();
});

test("sources_name_their_proxies", () => {
  expect(cloudMedia.proxyKey("drive:abc_D-1")).toBe("edit/proxies/drive/abc_D-1.mp4");
  expect(cloudMedia.proxyKey(cloudMedia.excerptSource("abc", 61.4994, 182.0))).toBe("edit/proxies/drive/abc/61499-182000.mp4");
  expect(cloudMedia.proxyKey("sha256:00ff")).toBe("edit/proxies/sha256/00ff.mp4");
  // A post (posts.ts): its link in base64url, whole or an excerpt.
  const post = "post:aHR0cHM6Ly93d3cuaW5zdGFncmFtLmNvbS9wL0RVNnE5V2VFalJYLw";
  expect(cloudMedia.proxyKey(cloudMedia.excerptSource(post, 0, 12))).toBe("edit/proxies/post/aHR0cHM6Ly93d3cuaW5zdGFncmFtLmNvbS9wL0RVNnE5V2VFalJYLw/0-12000.mp4");
  expect(cloudMedia.proxyKey("post:bm90LWEtbGluaw")).toBeNull();
  expect(cloudMedia.proxyKey("youtube:x")).toBeNull();
  expect(cloudMedia.proxyKey("youtube:MeT7tyZqfiw")).toBe("edit/proxies/youtube/MeT7tyZqfiw.mp4");
  expect(cloudMedia.proxyKey(cloudMedia.excerptSource("youtube:MeT7tyZqfiw", 42, 172.5))).toBe("edit/proxies/youtube/MeT7tyZqfiw/42000-172500.mp4");
  expect(cloudMedia.analysisPrefix("youtube:MeT7tyZqfiw#42000-172500")).toBe("edit/analysis/youtube/MeT7tyZqfiw/42000-172500/");
  expect(cloudMedia.proxyKey("drive:../x")).toBeNull();
});

test("proxies_get_bits_for_their_size", () => {
  const { native, cleanup } = fixtureHome("cloud-bits");
  try {
    expect(native.cloudProxyBitrate(1920, 1080)).toBe(4_000_000);
    expect(native.cloudProxyBitrate(1080, 1920)).toBe(4_000_000);
    expect(native.cloudProxyBitrate(3840, 2160)).toBe(4_000_000);
    expect(native.cloudProxyBitrate(1280, 720)).toBe(1_777_777);
    expect(native.cloudProxyBitrate(640, 360)).toBe(800_000);
  } finally {
    cleanup();
  }
});

test("local_copies_live_in_the_cache", () => {
  const cache = "/home/a/.edit/cache";
  const local = cloudMedia.localPath(cache, "edit/proxies/drive/abc/1-2.mp4");
  expect(local).toBe("/home/a/.edit/cache/cloud/proxies/drive/abc/1-2.mp4");
  expect(cloudMedia.isLocalCopy(cache, local)).toBe(true);
  expect(cloudMedia.isLocalCopy(cache, "/home/a/.edit/media/x.mp4")).toBe(false);
});

test("names_fit_keys", () => {
  expect(cloudMedia.segment("a/b\\c.mov")).toBe("a_b_c.mov");
  expect(cloudMedia.segment(".hidden.mp4")).toBe("hidden.mp4");
  const cut = cloudMedia.segment(`${"x".repeat(300)}.mov`);
  expect(cut.endsWith(".mov") && [...cut].length <= 120).toBe(true);
  expect(cloud.validKey(`edit/originals/sha256/ab/${cloudMedia.segment("../../x")}`)).toBe(true);
  expect(cloudMedia.extensionOf("Clip.MOV")).toBe("mov");
  expect(cloudMedia.extensionOf("weird.m?v")).toBe("mp4");
  expect(cloudMedia.extensionOf("none")).toBe("mp4");
  expect(cloudMedia.driveIdOk("1AbC-d_e") && !cloudMedia.driveIdOk("a/b") && !cloudMedia.driveIdOk("")).toBe(true);
});

test("urls_never_show", () => {
  const text = "Server returned 403 for https://acct.r2.cloudflarestorage.com/b/edit/x.mp4?X-Amz-Signature=abc: Forbidden";
  expect(cloudMedia.scrub(text)).toBe("Server returned 403 for <url> Forbidden");
  expect(cloudMedia.scrub(text).includes("Signature")).toBe(false);
  expect(cloudMedia.scrub("'http://a/b' and https://c")).toBe("'<url>' and <url>");
  expect(cloudMedia.scrub("nothing here")).toBe("nothing here");
});

test("records_read_convex_values", () => {
  const record = cloudMedia.readRecord({
    _id: "x",
    source: "sha256:ab",
    name: "a.mov",
    originalKey: "edit/originals/sha256/ab/a.mov",
    originalReady: true,
    proxyKey: null,
    proxyReady: false,
    size: 1234.0,
    duration: null,
    createdAt: 1,
    updatedAt: 2,
  });
  expect(cloudMedia.readyOriginal(record)).toBe("edit/originals/sha256/ab/a.mov");
  expect(cloudMedia.readyProxy(record)).toBeNull();
  expect(Math.trunc(record.size)).toBe(1234);
});

test("Writer folder masters resolve by content identity and require the matching ready original", async () => {
  const source = `sha256:${"b".repeat(64)}`;
  const key = `edit/originals/sha256/${"b".repeat(64)}/00.mp4`;
  mock.cloud.convex.media.set(source, { source, name: "Folder master", originalKey: key, originalReady: true, proxyReady: false, size: 100, createdAt: 1, updatedAt: 1 });
  expect(await cloudMedia.registeredOriginal(source, key)).toEqual({ source, file: source, key, name: "Folder master", size: 100 });
  await expect(cloudMedia.registeredOriginal(source, "edit/originals/wrong.mp4")).rejects.toThrow("does not match");
  await expect(cloudMedia.registeredOriginal(`sha256:${"c".repeat(64)}`)).rejects.toThrow("still going up");
});

test("a folder master still going up from another Mac is trouble that passes, never a question for a person (Nov 21)", async () => {
  // On another Mac, while the master is still going up from the Mac that started the edit: the page asked someone to
  // finish syncing, and nothing woke the file once the upload landed.
  const source = `sha256:${"e".repeat(64)}`;
  const key = `edit/originals/sha256/${"e".repeat(64)}/00.mp4`;
  mock.cloud.convex.media.set(source, { source, name: "Folder master", originalKey: key, originalReady: false, proxyReady: false, size: 100, createdAt: 1, updatedAt: 1 });
  const error = await cloudMedia.registeredOriginal(source, key).then(() => null, (thrown: unknown) => thrown);
  expect(error).not.toBeNull();
  expect(error).not.toBeInstanceOf(steps.NeedsPerson);
  // By its class, and by its words alone (what a job keeps across a restart): passing, surely so, never counted as the
  // same unknown failure in a row (which fails an import for good on the fourth).
  expect(failure.kindOf(error)).toBe("passing");
  expect(failure.surely(error)).toBe("passing");
  expect(failure.surely((error as Error).message)).toBe("passing");
  // Once it's up, the same ask answers.
  mock.cloud.convex.media.set(source, { source, name: "Folder master", originalKey: key, originalReady: true, proxyReady: false, size: 100, createdAt: 1, updatedAt: 2 });
  expect(await cloudMedia.registeredOriginal(source, key)).toMatchObject({ key, size: 100 });
});

test("exports_fetch_only_what_the_span_uses", async () => {
  const project: Project = {
    ...newProject("p", "p", SETTINGS),
    media: [],
    clips: [
      { id: "c1", track: "v1", start: 0, duration: 30, type: "video", media: "m1" },
      { id: "c2", track: "a1", start: 30, duration: 30, type: "audio", media: "m2" },
      { id: "c3", track: "v1", start: 60, duration: 30, type: "video", media: "m1" },
    ] as Project["clips"],
  };
  expect(cloudMedia.usedMedia(project, 0, 90)).toEqual(["m1", "m2"]);
  expect(cloudMedia.usedMedia(project, 30, 60)).toEqual(["m2"]);
  project.clips = [];
  expect(cloudMedia.usedMedia(project, 0, 90)).toEqual([]);
  // Nothing in the cloud: the project as it is, no cloud needed.
  const [same] = await cloudMedia.forExport(project, 0, 90, "/nonexistent");
  expect(same).toEqual(project);
});

// ---------------------------------------------------------------------------
// Against the mock relay (R2 and the registry in memory).

test("files from a disk: a sound goes up as itself, footage with a proxy made once, and the footage's analysis comes along", async () => {
  const fixture = home("cloud-import");
  const { dir, store, app, proxies, cleanup } = fixture;
  try {
    const cache = store.cacheDir();
    const sound = `${dir}/take.wav`;
    fs.writeFileSync(sound, "RIFF-a-sound");
    const madeSound = await cloudMedia.importLocal(cache, sound, SOUND, "take.wav");
    expect(madeSound.path).toBe(playbackPath(madeSound.cloud!.original, app.port));
    expect(fs.existsSync(sound)).toBe(true);
    expect(madeSound.cloud!.proxy).toBe(madeSound.cloud!.original);
    expect(mock.cloud.text(madeSound.cloud!.original)).toBe("RIFF-a-sound");
    expect(mock.cloud.contentTypes.get(madeSound.cloud!.original)).toBe("audio/wav");
    const soundRecord = await cloudMedia.getRecord(madeSound.cloud!.source);
    expect(soundRecord).toMatchObject({ originalReady: true, proxyReady: true, name: "take.wav", size: 12 });
    // Its hearing's line says the file, not its hash (Nov 11: a linked Drive .wav read "sha256/8a9f…/….wav").
    expect(hearingLog.nameOf(madeSound.cloud!.source)).toBe("take.wav");
    expect(hearingLog.labelOf(madeSound.path)).toBe("take.wav");

    // Footage someone already paid to analyse here (before cloud was on).
    const video = `${dir}/interview.mov`;
    fs.writeFileSync(video, "pretend footage");
    const before = `${cache}/${mediaKey(video)}`;
    fs.mkdirSync(`${before}/watch`, { recursive: true });
    fs.writeFileSync(`${before}/transcript.json`, '{"words":[]}');
    fs.writeFileSync(`${before}/faces-v1.json`, "{}");
    const window = { lines: [0, 1] as [number, number], start: 0, end: 12 };
    const lines = [{ start: 0, end: 1, text: "Hello there.", label: null, words: [0, 1] }];
    const answerName = `${cacheKey(mediaKey(video), window, lines)}.json`;
    fs.writeFileSync(`${before}/watch/${answerName}`, JSON.stringify({ model: "m", start: 0, end: 12, cost: 0.01, answer: { people: [], lines: [], segments: [] } }));

    const made = await cloudMedia.importLocal(cache, video, VIDEO, "interview.mov");
    const hex = made.cloud!.source.slice("sha256:".length);
    expect(made.path).toBe(playbackPath(`edit/proxies/sha256/${hex}.mp4`, app.port));
    expect(made.cloud).toEqual({ source: `sha256:${hex}`, original: `edit/originals/sha256/${hex}/interview.mov`, proxy: `edit/proxies/sha256/${hex}.mp4`, size: 15 });
    // The import answered with the proxy made; the uploads go on behind it, noted so a restart carries on.
    const noted = () => (JSON.parse(fs.readFileSync(`${fixture.home}/jobs.json`, "utf8")) as { kind: string }[]).filter((job) => job.kind === "upload");
    expect(noted().length).toBe(1);
    await cloudMedia.uploaded(video);
    // The proxy stays here once it's up: the footage this Mac plays from, until the cache's budget lets it go.
    expect(fs.existsSync(cloudMedia.localPath(cache, made.cloud!.proxy!))).toBe(true);
    expect(noted()).toEqual([]);
    expect(mock.cloud.objects.has(made.cloud!.original) && mock.cloud.objects.has(made.cloud!.proxy!)).toBe(true);
    expect(await cloudMedia.getRecord(made.cloud!.source)).toMatchObject({ originalReady: true, proxyReady: true });
    expect(fs.readFileSync(video, "utf8")).toBe("pretend footage");
    // Carried to the proxy's cache folder, where everything now looks.
    const after = `${cache}/${mediaKey(made.path)}`;
    expect(fs.readFileSync(`${after}/transcript.json`, "utf8")).toBe('{"words":[]}');
    expect(fs.existsSync(`${after}/faces-v1.json`)).toBe(true);
    expect(JSON.parse(fs.readFileSync(`${after}/watch/keys.json`, "utf8"))).toEqual({ keys: [mediaKey(video)] });
    expect(app.media.status(made.path).transcript).toBe("ready");
    // The watcher finds its answer under the old key: nothing is asked again.
    const asked = mock.calls("/v1/chat/completions").length;
    const [, cost, cached] = await watchWindow(made.path, `${after}/watch`, "t", window, lines, {}, false);
    expect([cost, cached]).toEqual([0, true]);
    expect(mock.calls("/v1/chat/completions").length).toBe(asked);

    // Again (another project): nothing made or uploaded again.
    const puts = mock.calls(/^\/r2\//, "PUT").length;
    const again = await cloudMedia.importLocal(cache, video, VIDEO, "interview.mov");
    expect(again.path).toBe(made.path);
    expect(proxies).toEqual([video]);
    expect(mock.calls(/^\/r2\//, "PUT").length).toBe(puts);

    // In a cloud project, its analysis goes up beside the source, the watcher's keys with it.
    const id = store.create("disk", SETTINGS).project.id;
    testCloud(fixture.home, [[id, null]]).attach(store);
    await store.update(id, "test", (project) => {
      project.media.push({ ...media("m1", made.path), cloud: made.cloud! });
    });
    expect(await cloudMedia.shareAnalysis(app, id)).toBe(4);
    const prefix = `edit/analysis/sha256/${hex}/`;
    expect(mock.cloud.text(`${prefix}transcript.json`)).toBe('{"words":[]}');
    expect(mock.cloud.objects.has(`${prefix}watch/${answerName}`)).toBe(true);
    expect(JSON.parse(mock.cloud.text(`${prefix}watch/keys.json`)!)).toEqual({ keys: [mediaKey(video), mediaKey(made.path)] });
    // Each version goes once.
    expect(await cloudMedia.shareAnalysis(app, id)).toBe(0);
  } finally {
    cleanup();
  }
});

test("opening cloud media streams proxies without downloads, including read-only projects, and fetches shared analysis", async () => {
  const fixture = home("cloud-ensure");
  const { store, app, cleanup } = fixture;
  try {
    const cache = store.cacheDir();
    mock.cloud.put("edit/proxies/sha256/beef.mp4", "a proxy");
    mock.cloud.put("edit/analysis/sha256/beef/transcript.json", '{"model":"scribe_v3","language":"eng","words":[{"text":"kenobi","start":0,"end":0.5}]}');
    const cloudMediaOf = (hex: string) => ({ source: `sha256:${hex}`, original: `edit/originals/sha256/${hex}/clip.mov`, proxy: `edit/proxies/sha256/${hex}.mp4`, size: 7 });
    const ids: string[] = [];
    for (const name of ["mine", "theirs"]) {
      const id = store.create(name, SETTINGS).project.id;
      await store.update(id, "test", (project) => {
        project.media.push({ ...media("m1", "/Users/someone-else/.edit/cache/cloud/x.mp4"), cloud: cloudMediaOf("beef") });
      });
      ids.push(id);
    }
    const projects = testCloud(fixture.home, [
      [ids[0]!, null],
      [ids[1]!, "kenobi"],
    ]);
    projects.attach(store);
    // Someone else's is refused as an edit…
    await expect(store.update(ids[1]!, "test", () => {})).rejects.toThrow("kenobi is editing");
    for (const id of ids) {
      await cloudMedia.ensureLocal(app, id);
      const path = store.get(id)!.project.media[0]!.path;
      expect(playbackKey(path)).toBe("edit/proxies/sha256/beef.mp4");
      expect(fs.existsSync(cloudMedia.localPath(cache, "edit/proxies/sha256/beef.mp4"))).toBe(false);
    }
    // …and the analysis kenobi shared came too.
    const local = store.get(ids[0]!)!.project.media[0]!.path;
    expect(JSON.parse(fs.readFileSync(`${cache}/${mediaKey(local)}/transcript.json`, "utf8")).words[0].text).toBe("kenobi");
    // Nothing to do the second time.
    const rev = store.get(ids[0]!)!.rev;
    await cloudMedia.ensureLocal(app, ids[0]!);
    expect(store.get(ids[0]!)!.rev).toBe(rev);

    // A file only another machine has, and one still uploading.
    await store.update(ids[0]!, "test", (project) => {
      project.media.push(media("m2", "/nowhere/map-x.mp4", { name: "map-x.mp4" }));
      project.media.push({ ...media("m3", "/nowhere/up.mov", { name: "up.mov" }), cloud: { source: "sha256:dead", original: "edit/originals/sha256/dead/up.mov", size: 1 } });
    });
    await expect(cloudMedia.ensureLocal(app, ids[0]!)).rejects.toThrow(
      "some of the project's files couldn't be fetched: still uploading from another machine: up.mov; 1 file isn't on this machine and not in the cloud (map-x.mp4): open the project on the machine that made it so it uploads",
    );
    expect(projects.status(ids[0]!).missing).toBe(
      "1 file isn't on this machine and not in the cloud (map-x.mp4): open the project on the machine that made it so it uploads",
    );
  } finally {
    cleanup();
  }
});

test("cloud playback ignores obsolete local previews: ranges are read from the cloud while its whole copy comes down, the cloud's bytes", async () => {
  const fixture = home("cloud-playback");
  const { store, app, cleanup } = fixture;
  try {
    const key = "edit/proxies/sha256/range-test.mp4";
    mock.cloud.put(key, "the cloud video");
    const id = store.create("stream", SETTINGS).project.id;
    await store.update(id, "test", (project) => {
      project.media.push({ ...media("m1", "/elsewhere/a.mp4"), cloud: { source: "sha256:range-test", original: "edit/originals/sha256/range-test/a.mov", proxy: key, size: 15 } });
    });
    const source = store.get(id)!.project.media[0]!.path;
    const paths = app.media.paths(source);
    fs.mkdirSync(paths.proxy.slice(0, paths.proxy.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(paths.proxy, "obsolete local video");
    fs.writeFileSync(paths.proxyDone, "");
    const router = buildRouter();
    // The page reading it brings the whole copy down behind it (bb982bcc, Nov 15): waited for, not raced (it failed
    // CI when it landed before a check that it never would, Nov 16).
    const landed = new Promise<void>((resolve) => {
      const stop = localPreviews.onLanded((one) => {
        if (one !== key) return;
        stop();
        resolve();
      });
      setTimeout(resolve, 10_000);
    });
    for (const kind of ["proxy", "audio", "light"]) {
      const response = (await respond(app, router, new Request(`http://localhost:7700/api/projects/${id}/media/m1/${kind}`, { headers: { host: "localhost:7700", range: "bytes=4-8" } }), null))!;
      expect(response.status).toBe(206);
      expect(await response.text()).toBe("cloud");
      expect(response.headers.get("content-range")).toBe("bytes 4-8/15");
    }
    const native = (await respond(app, router, new Request(playbackPath(key, app.port), { headers: { host: "127.0.0.1:7700", range: "bytes=10-14" } }), null))!;
    expect(native.status).toBe(206);
    expect(await native.text()).toBe("video");
    await landed;
    expect(fs.readFileSync(cloudMedia.localPath(store.cacheDir(), key), "utf8")).toBe("the cloud video");
    expect(app.media.status(source)).toMatchObject({ proxy: "ready", light: "skipped" });
    expect(mediaKey(playbackPath(key, 7700))).toBe(mediaKey(playbackPath(key, 8800)));
    const pulled = structuredClone(store.get(id)!.project);
    pulled.media[0]!.path = playbackPath(key, 9999);
    expect(store.putFromCloud(pulled, "cloud").project.media[0]!.path).toBe(source);
  } finally { cleanup(); }
});

test("an export's cloud stills come to this machine first: ImageIO reads files, not URLs", async () => {
  // Nov 2: Kroger's export failed 17 minutes in ("ImageIO couldn't decode the image"): its stills' saved paths were another machine's cache, so they went to the engine as presigned URLs.
  const fixture = home("cloud-export-stills");
  const { store, cleanup } = fixture;
  try {
    const cache = store.cacheDir();
    const key = "edit/originals/sha256/cc/badge.png";
    mock.cloud.objects.set(key, new TextEncoder().encode("png bytes"));
    const project = projectWith([
      { ...media("m1", "/Users/someone-else/.edit/cache/cloud/originals/sha256/cc/badge.png", { kind: "image", name: "badge.png" }), cloud: { source: "sha256:cc", original: key, proxy: key, size: 9 } },
    ]);
    project.clips.push({ id: "c1", track: "v1", start: 0, duration: 30, type: "video", media: "m1", source_in: 0, speed: 1 } as Project["clips"][number]);
    const [out] = await cloudMedia.forExport(project, 0, 30, cache);
    expect(out.media[0]!.path).toBe(cloudMedia.localPath(cache, key));
    expect(fs.readFileSync(out.media[0]!.path, "utf8")).toBe("png bytes");
    // Not in the cloud either: the export says which picture, before it renders.
    project.media[0]!.cloud = { source: "sha256:dd", original: "edit/originals/sha256/dd/gone.png", proxy: "edit/originals/sha256/dd/gone.png", size: 1 };
    project.media[0]!.name = "gone.png";
    await expect(cloudMedia.forExport(project, 0, 30, cache)).rejects.toThrow("the edit's pictures couldn't be fetched from the cloud (gone.png)");
  } finally {
    cleanup();
  }
});

test("exports read the originals through presigned URLs, share the proxy's waveform, and refuse a file only another machine has", async () => {
  const fixture = home("cloud-export");
  const { dir, store, cleanup } = fixture;
  try {
    const cache = store.cacheDir();
    const proxy = `${dir}/proxy.mp4`;
    fs.writeFileSync(proxy, "proxy");
    fs.mkdirSync(`${cache}/${mediaKey(proxy)}`, { recursive: true });
    fs.writeFileSync(`${cache}/${mediaKey(proxy)}/peaks.bin`, "levels");
    const sound = `${dir}/own.wav`;
    fs.writeFileSync(sound, "own");
    const project = projectWith([
      { ...media("m1", proxy), cloud: { source: "sha256:aa", original: "edit/originals/sha256/aa/clip.mov", proxy: "edit/proxies/sha256/aa.mp4", size: 5 } },
      { ...media("m2", sound, { kind: "audio" }), cloud: { source: "sha256:bb", original: "edit/originals/sha256/bb/own.wav", proxy: "edit/originals/sha256/bb/own.wav", size: 3 } },
    ]);
    project.clips.push(
      { id: "c1", track: "v1", start: 0, duration: 30, type: "video", media: "m1", source_in: 0, speed: 1 } as Project["clips"][number],
      { id: "c2", track: "a1", start: 0, duration: 30, type: "audio", media: "m2", source_in: 0, speed: 1 } as Project["clips"][number],
    );
    const [out, originals] = await cloudMedia.forExport(project, 0, 30, cache);
    const url = out.media[0]!.path;
    expect(url.startsWith(`${mock.url}/r2/edit/originals/sha256/aa/clip.mov?`)).toBe(true);
    expect(mock.calls("/v1/cloud/r2/url").at(-1)!.json()).toEqual({ key: "edit/originals/sha256/aa/clip.mov", method: "GET", expires: 21600 });
    // Its own file is here: used as it is.
    expect(out.media[1]!.path).toBe(sound);
    expect(project.media[0]!.path).toBe(proxy);
    const levels = `${cache}/${mediaKey(url)}/peaks.bin`;
    expect(fs.readFileSync(levels, "utf8")).toBe("levels");
    originals.release();
    expect(fs.existsSync(levels)).toBe(false);

    project.media.push(media("m3", "/nowhere/map-x.mp4", { name: "map-x.mp4" }));
    project.clips.push({ id: "c3", track: "v1", start: 30, duration: 30, type: "video", media: "m3", source_in: 0, speed: 1 } as Project["clips"][number]);
    await expect(cloudMedia.forExport(project, 0, 60, cache)).rejects.toThrow(
      "the edit uses files that aren't on this machine or in the cloud (map-x.mp4): open the project on the machine that made them so they upload, then export again",
    );
    const back = mock.useEnv({ EDIT_RELAY_TOKEN: undefined });
    try {
      await expect(cloudMedia.forExport(project, 0, 30, cache)).rejects.toThrow(
        "this edit's footage is in the cloud: exporting it needs the cloud: sign in to Edit",
      );
    } finally {
      back();
    }
  } finally {
    cleanup();
  }
});

test("the backfill puts what Edit made in the cloud, says what it did, and waits for a map still rendering", async () => {
  const fixture = home("cloud-backfill");
  const { dir, store, app, cleanup } = fixture;
  try {
    const shot = `${dir}/smooth.mp4`;
    fs.writeFileSync(shot, "a smoothed shot");
    const still = `${dir}/map-abc-first.jpg`;
    fs.writeFileSync(still, "first frame");
    const id = store.create("Case", SETTINGS).project.id;
    await store.update(id, "test", (project) => {
      project.media.push(media("m1", shot, { name: "smooth.mp4" }), media("m2", still, { name: "map.mp4", kind: "image" }));
    });
    await expect(cloudMedia.backfill(app, id)).rejects.toThrow("this project is only on this machine, not in the cloud: POST /api/projects/{id}/cloud/upload puts it there first");
    testCloud(fixture.home, [[id, null]]).attach(store);
    const done = await cloudMedia.backfill(app, id);
    expect(done).toEqual({ analysis_shared: 0, failed: [], missing: [], originals: { differs: [], going_up: [], held: [], unknown: [] }, skipped: ["map.mp4 (a map still rendering)"], uploaded: [{ media: "m1", name: "smooth.mp4" }] });
    const saved = store.get(id)!.project.media[0]!;
    // A short render is its own proxy.
    expect(playbackKey(saved.path)).toBe(saved.cloud!.original);
    expect(saved.cloud!.proxy).toBe(saved.cloud!.original);
    expect(mock.cloud.text(saved.cloud!.original)).toBe("a smoothed shot");
    // Nothing left to do.
    expect((await cloudMedia.backfill(app, id)).uploaded).toEqual([]);
    await expect(cloudMedia.backfill(app, "p0-0")).rejects.toThrow("no such project");
  } finally {
    cleanup();
  }
});

test("a person's backfill asks R2 about each original here: held ones are told to the cleaner, missing ones go up again, another size at the key stays as it is (#71)", async () => {
  // An M1 Air, Dec 4: `edit cloud backfill` answered nothing missing (it looked only at media with no cloud key) while
  // the cleaner kept a finished project's originals for good.
  const fixture = home("cloud-backfill-originals");
  const { store, app, cleanup } = fixture;
  try {
    const cache = store.cacheDir();
    const id = store.create("Done", SETTINGS).project.id;
    const keys = { held: "edit/originals/drive/heldFile0001/held.mp4", lost: "edit/originals/drive/lostFile0001/lost.mp4", other: "edit/originals/youtube/otherVid001/other.mp4" };
    const here: Record<string, string> = {};
    for (const [name, key] of Object.entries(keys)) {
      here[name] = cloudMedia.localPath(cache, key);
      fs.mkdirSync(here[name]!.slice(0, here[name]!.lastIndexOf("/")), { recursive: true });
      fs.writeFileSync(here[name]!, `${name} original bytes`);
    }
    mock.cloud.put(keys.held, "held original bytes");
    mock.cloud.put(keys.other, "another download of the same video");
    mock.cloud.objects.delete(keys.lost);
    await store.update(id, "test", (project) => {
      project.media.push(
        media("m1", "/nowhere/held.mp4", { name: "held.mp4", cloud: { source: "drive:heldFile0001", original: keys.held, proxy: "edit/proxies/drive/heldFile0001.mp4", size: 19 } }),
        media("m2", "/nowhere/lost.mp4", { name: "lost.mp4", cloud: { source: "drive:lostFile0001", original: keys.lost, proxy: "edit/proxies/drive/lostFile0001.mp4", size: 19 } }),
        media("m3", "/nowhere/other.mp4", { name: "other.mp4", cloud: { source: "youtube:otherVid001", original: keys.other, proxy: "edit/proxies/youtube/otherVid001.mp4", size: 20 } }),
      );
    });
    testCloud(fixture.home, [[id, null]]).attach(store);
    const done = await cloudMedia.backfill(app, id);
    expect(done.originals).toEqual({ held: ["held.mp4"], going_up: ["lost.mp4"], differs: ["other.mp4"], unknown: [] });
    // The lost one goes up from its copy here; the other size at its key is never sent over.
    await cloudMedia.uploaded(here.lost!);
    expect(mock.cloud.text(keys.lost)).toBe("lost original bytes");
    expect(mock.cloud.text(keys.other)).toBe("another download of the same video");
    // The cleaner was told what R2 said of each.
    const { r2Answers } = await import("../src/cache_cleanup.ts");
    expect(r2Answers.get(here.held!)).toMatchObject({ said: "held", key: keys.held, backfill: true });
    expect(r2Answers.get(here.other!)).toMatchObject({ said: "differs", r2: 34 });
    // The backfill after every push doesn't ask (a HEAD each); a project whose footage isn't to be in the cloud isn't asked.
    cloudMedia.setNoFootage(fixture.home, id, true);
    expect((await cloudMedia.backfill(app, id)).originals).toBeUndefined();
  } finally {
    cleanup();
  }
});

test("an effect's render goes up as the project's own file, its cache copy is the render itself, and an effect keeps two in the cloud", async () => {
  // Nov 13: each render went up as footage for good, then came back down beside the file it was made from.
  const fixture = home("cloud-renders");
  const { store, app, cleanup } = fixture;
  try {
    const id = store.create("Case", SETTINGS).project.id;
    testCloud(fixture.home, [[id, null]]).attach(store);
    const renders = join(store.uploadsDir(id), "effect-renders");
    fs.mkdirSync(renders, { recursive: true });
    const keys: string[] = [];
    for (const n of [1, 2, 3]) {
      const file = join(renders, `board-00000000000${n}.mp4`);
      fs.writeFileSync(file, `render ${n}`);
      await store.update(id, "test", (project) => {
        const before = project.media.find((one) => one.id === "m1");
        if (before !== undefined && before.cloud != null) effectCloud.replaced(store.home, id, "board", before.cloud.original);
        project.media = [media("m1", file, { name: "board", effect: "board", effect_key: `k${n}` })];
      });
      expect((await cloudMedia.backfill(app, id)).uploaded).toEqual([{ media: "m1", name: "board" }]);
      const saved = store.get(id)!.project.media[0]!;
      keys.push(saved.cloud!.original);
      expect(saved.cloud!.original).toBe(`edit/exports/${id}/effect-board-00000000000${n}.mp4`);
      expect(saved.cloud!.proxy).toBe(saved.cloud!.original);
      expect(mock.cloud.text(saved.cloud!.original)).toBe(`render ${n}`);
      // Here once: the cache's copy, the render's own file gone.
      expect(fs.readFileSync(cloudMedia.localPath(store.cacheDir(), saved.cloud!.original), "utf8")).toBe(`render ${n}`);
      expect(fs.existsSync(file)).toBe(false);
    }
    // The first went from the cloud and the cache once the third was in use.
    expect(mock.cloud.objects.has(keys[0]!)).toBe(false);
    expect(fs.existsSync(cloudMedia.localPath(store.cacheDir(), keys[0]!))).toBe(false);
    expect(mock.cloud.objects.has(keys[1]!)).toBe(true);
    expect(mock.cloud.objects.has(keys[2]!)).toBe(true);
    // An export reads the copy here rather than fetching it.
    const project = structuredClone(store.get(id)!.project);
    project.clips.push({ id: "c1", track: "v1", start: 0, duration: 30, type: "video", media: "m1", source_in: 0, speed: 1 } as Project["clips"][number]);
    const [out] = await cloudMedia.forExport(project, 0, 30, store.cacheDir());
    expect(out.media[0]!.path).toBe(cloudMedia.localPath(store.cacheDir(), keys[2]!));
  } finally {
    cleanup();
  }
});

// Sphe's M4, Nov 17 (nightly-78): the export planned cutfx-10's render at effect-renders/, the backfill put it up 5 s
// later and deleted that file (its copy now the cache's), and 9 minutes in the export failed on it: "Edit can't read
// that video … download it again".
test("an effect's render an export is reading stays where the export planned it when it goes up, and the sweep takes it after", async () => {
  const fixture = home("cloud-render-held");
  const { store, app, cleanup } = fixture;
  try {
    const id = store.create("Case", SETTINGS).project.id;
    testCloud(fixture.home, [[id, null]]).attach(store);
    const renders = join(store.uploadsDir(id), "effect-renders");
    fs.mkdirSync(renders, { recursive: true });
    const file = join(renders, "cutfx-10-a1caed560fbc.mp4");
    fs.writeFileSync(file, "render");
    await store.update(id, "test", (project) => {
      project.media = [media("m1", file, { name: "cutfx-10", effect: "cutfx-10", effect_key: "a1caed560fbc" })];
      project.clips.push({ id: "c1", track: "v1", start: 0, duration: 30, type: "video", media: "m1", source_in: 0, speed: 1 } as Project["clips"][number]);
    });
    // The export takes the edit as it is: the render's own file, not up yet.
    const [out, originals] = await cloudMedia.forExport(structuredClone(store.get(id)!.project), 0, 30, store.cacheDir());
    expect(out.media[0]!.path).toBe(file);
    expect(pinned(file)).toBe(true);
    // It goes up meanwhile: the edit reads the cache's copy from now on, and the export's file is still there.
    expect((await cloudMedia.backfill(app, id)).uploaded).toEqual([{ media: "m1", name: "cutfx-10" }]);
    const saved = store.get(id)!.project.media[0]!;
    expect(saved.path).not.toBe(file);
    expect(fs.readFileSync(file, "utf8")).toBe("render");
    // Once the export is done with it, the renders' sweep takes it (an hour on, as any render the edit no longer plays).
    originals.release();
    expect(pinned(file)).toBe(false);
    expect(effectCloud.sweepRenders(store.home, Date.now() + 2 * 3600_000)).toMatchObject({ files: 1 });
    expect(fs.existsSync(file)).toBe(false);
    expect(fs.readFileSync(cloudMedia.localPath(store.cacheDir(), saved.cloud!.original), "utf8")).toBe("render");
  } finally {
    cleanup();
  }
});

test("a Drive file streams to R2 with nothing on this disk, the registry remembers it, and a short download stores nothing", async () => {
  const fixture = home("cloud-drive");
  const { store, cleanup } = fixture;
  try {
    const bytes = new Uint8Array(200_000).map((_, n) => n % 251);
    mock.driveFile("DriveFile1", bytes, "Bodycam 1.mp4");
    const scratch = cloudMedia.scratchDir(store.cacheDir());
    const seen: [number, number | null, string][] = [];
    const original = await cloudMedia.driveOriginal("DriveFile1", scratch, (sent, total, name) => seen.push([sent, total, name]));
    expect(original).toEqual({ file: "DriveFile1", source: "drive:DriveFile1", key: "edit/originals/drive/DriveFile1/Bodycam 1.mp4", name: "Bodycam 1.mp4", size: 200_000 });
    expect(Buffer.from(mock.cloud.objects.get(original.key)!).equals(Buffer.from(bytes))).toBe(true);
    expect(seen[0]).toEqual([0, 200_000, "Bodycam 1.mp4"]);
    expect(seen.at(-1)).toEqual([200_000, 200_000, "Bodycam 1.mp4"]);
    expect(fs.readdirSync(scratch)).toEqual([]);
    expect(await cloudMedia.getRecord("drive:DriveFile1")).toMatchObject({ originalReady: true, size: 200_000 });
    // Again: the registry says it's there, nothing is downloaded.
    const downloads = mock.calls("/drive.usercontent.google.com/download").length;
    expect((await cloudMedia.driveOriginal("DriveFile1", scratch, () => {})).key).toBe(original.key);
    expect(mock.calls("/drive.usercontent.google.com/download").length).toBe(downloads);

    // Drive says 200,000 bytes and sends fewer: nothing is kept.
    mock.on("GET", "/drive.usercontent.google.com/download", (request) => {
      if (request.query.get("id") !== "Short2") return new Response("", { status: 404 });
      if (request.headers.get("range") !== null) {
        return new Response(bytes.slice(0, 1), { status: 206, headers: { "content-type": "video/mp4", "content-range": `bytes 0-0/${bytes.length}`, "content-disposition": 'attachment; filename="short.mp4"' } });
      }
      return new Response(bytes.slice(0, 50_000), { headers: { "content-type": "video/mp4" } });
    });
    await expect(cloudMedia.driveOriginal("Short2", scratch, () => {})).rejects.toThrow("The download ended early. Retry to start it again.");
    expect(mock.cloud.objects.has("edit/originals/drive/Short2/short.mp4")).toBe(false);
    await expect(cloudMedia.driveOriginal("a/b", scratch, () => {})).rejects.toThrow('"a/b" isn\'t a Drive file id');
  } finally {
    cleanup();
  }
});

// Nov 16 audit: only the excerpts were held from the cleaner while an export read them; its renders, stills and
// sound copies, all copies in the cache, could go from under it.
test("the cache's copies an export reads (an effect's render, a still, a sound copy) are held from the cleaner until it lets go", async () => {
  const fixture = home("cloud-export-pins");
  const { store, cleanup } = fixture;
  try {
    const cache = store.cacheDir();
    const render = "edit/exports/p1/effect-board-000000000001.mp4";
    fs.mkdirSync(join(cache, "cloud", "exports", "p1"), { recursive: true });
    fs.writeFileSync(cloudMedia.localPath(cache, render), "the render");
    const still = "edit/originals/sha256/ee/badge.png";
    mock.cloud.objects.set(still, new TextEncoder().encode("png bytes"));
    const project = projectWith([
      { ...media("m1", "/elsewhere/board.mp4"), effect: "board", cloud: { source: "sha256:ff", original: render, proxy: render, size: 10 } },
      { ...media("m2", "/elsewhere/badge.png", { kind: "image", name: "badge.png" }), cloud: { source: "sha256:ee", original: still, proxy: still, size: 9 } },
    ]);
    project.clips.push(
      { id: "c1", track: "v1", start: 0, duration: 30, type: "video", media: "m1", source_in: 0, speed: 1 } as Project["clips"][number],
      { id: "c2", track: "v1", start: 30, duration: 30, type: "video", media: "m2", source_in: 0, speed: 1 } as Project["clips"][number],
    );
    const [out, originals] = await cloudMedia.forExport(project, 0, 60, cache);
    expect(out.media[0]!.path).toBe(cloudMedia.localPath(cache, render));
    expect(out.media[1]!.path).toBe(cloudMedia.localPath(cache, still));
    for (const path of [out.media[0]!.path, out.media[1]!.path]) expect(pinned(path)).toBe(true);
    originals.release();
    for (const path of [out.media[0]!.path, out.media[1]!.path]) expect(pinned(path)).toBe(false);
  } finally {
    cleanup();
  }
});

test("an export reads a cloud original from the file it was imported from while that's unchanged", async () => {
  const fixture = home("cloud-local-original");
  const { dir, store, cleanup } = fixture;
  try {
    const cache = store.cacheDir();
    const proxy = `${dir}/proxy.mp4`;
    fs.writeFileSync(proxy, "proxy");
    const original = `${dir}/interview.mov`;
    fs.writeFileSync(original, "the original");
    const key = "edit/originals/sha256/cc/interview.mov";
    cloudMedia.rememberLocalOriginal(cache, key, original);
    const project = projectWith([{ ...media("m1", proxy), cloud: { source: "sha256:cc", original: key, proxy: "edit/proxies/sha256/cc.mp4", size: 12 } }]);
    project.clips.push({ id: "c1", track: "v1", start: 0, duration: 30, type: "video", media: "m1", source_in: 0, speed: 1 } as Project["clips"][number]);
    let [out] = await cloudMedia.forExport(project, 0, 30, cache);
    expect(out.media[0]!.path).toBe(original);
    // Changed since (or gone): read from the cloud again.
    fs.writeFileSync(original, "another file");
    [out] = await cloudMedia.forExport(project, 0, 30, cache);
    expect(out.media[0]!.path.startsWith(`${mock.url}/r2/${key}?`)).toBe(true);
    fs.rmSync(original);
    [out] = await cloudMedia.forExport(project, 0, 30, cache);
    expect(out.media[0]!.path.startsWith(`${mock.url}/r2/${key}?`)).toBe(true);
  } finally {
    cleanup();
  }
});

test("export prep signs each original once, concurrently and in bounded groups", async () => {
  const { store, cleanup } = home("export-sign");
  const items = [1, 2, 3, 4, 5, 1].map((n, index) => media(`m${index}`, "/missing", {
    has_audio: false, cloud: { source: `sha256:${n}`, original: `edit/originals/sha256/${n}/file.mp4`, proxy: "edit/proxies/file.mp4", size: 5 },
  }));
  const project = projectWith(items);
  for (const item of items) project.clips.push({ id: `c${item.id}`, track: "v1", type: "video", media: item.id, start: 0, duration: 30, speed: 1, source_in: 0 } as Project["clips"][number]);
  let active = 0;
  let peak = 0;
  const sign = spyOn(cloud, "presign").mockImplementation(async (key) => {
    peak = Math.max(++active, peak);
    await Bun.sleep(5);
    active--;
    return `https://example.invalid/${key}`;
  });
  try {
    const [out, held] = await cloudMedia.forExport(project, 0, 30, store.cacheDir(), undefined, undefined, undefined, { picture: false });
    held.release();
    expect(sign).toHaveBeenCalledTimes(5);
    expect(peak).toBe(4);
    expect(out.media[0]!.path).toEqual(out.media[5]!.path);
  } finally {
    sign.mockRestore();
    cleanup();
  }
});

test("an export of cloud-only footage mixes from a copy of its sound: made once, shared, then fetched", async () => {
  const fixture = home("cloud-sound");
  const { dir, store, cleanup } = fixture;
  try {
    const cache = store.cacheDir();
    const footage = `${dir}/footage.mp4`;
    const made = Bun.spawnSync([
      "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=c=red:size=64x36:rate=30:duration=2",
      "-f", "lavfi", "-i", "sine=frequency=440:duration=2", "-c:v", "libx264", "-c:a", "aac", "-movflags", "+faststart", footage,
    ]);
    expect(made.exitCode).toBe(0);
    const original = "edit/originals/sha256/cc/footage.mp4";
    mock.cloud.put(original, fs.readFileSync(footage));
    const proxy = `${dir}/proxy.mp4`;
    fs.writeFileSync(proxy, "proxy");
    const project = projectWith([{ ...media("m1", proxy), cloud: { source: "sha256:cc", original, proxy: "edit/proxies/sha256/cc.mp4", size: 5 } }]);
    project.clips.push({ id: "c1", track: "v1", start: 0, duration: 30, type: "video", media: "m1", source_in: 0, speed: 1 } as Project["clips"][number]);
    const copyKey = cloudMedia.soundKey(original);
    expect(copyKey).toBe("edit/sound/originals/sha256/cc/footage.mp4.mov");
    const [, silent] = await cloudMedia.forExport(project, 0, 30, cache, undefined, undefined, undefined, { audio: false });
    expect(silent.sounds).toEqual({});
    expect(fs.existsSync(cloudMedia.localPath(cache, copyKey))).toBe(false);
    silent.release();
    const [, first] = await cloudMedia.forExport(project, 0, 30, cache);
    const local = first.sounds!.m1!;
    expect(local).toBe(cloudMedia.localPath(cache, copyKey));
    const streams = Bun.spawnSync(["ffprobe", "-v", "error", "-show_entries", "stream=codec_type", "-of", "csv=p=0", local]);
    expect(streams.stdout.toString().trim()).toBe("audio");
    // Shared for other machines, in the background.
    for (let wait = 0; wait < 100 && !mock.cloud.objects.has(copyKey); wait++) await Bun.sleep(20);
    expect(mock.cloud.objects.has(copyKey)).toBe(true);
    // Another machine (no local copy) fetches it rather than reading the original again.
    fs.rmSync(local);
    const reads = mock.calls(`/r2/${original}`).length;
    const [, again] = await cloudMedia.forExport(project, 0, 30, cache);
    expect(again.sounds!.m1).toBe(local);
    expect(fs.existsSync(local)).toBe(true);
    expect(mock.calls(`/r2/${original}`).length).toBe(reads);
  } finally {
    cleanup();
  }
});

test("smooth playback mixes from sound copies: the original's where the cloud has one, else one made from the proxy, never the original read", async () => {
  const fixture = home("playback-sound");
  const { dir, store, cleanup } = fixture;
  try {
    const cache = store.cacheDir();
    const footage = `${dir}/footage.mp4`;
    const made = Bun.spawnSync([
      "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=c=red:size=64x36:rate=30:duration=2",
      "-f", "lavfi", "-i", "sine=frequency=440:duration=2", "-c:v", "libx264", "-c:a", "aac", "-movflags", "+faststart", footage,
    ]);
    expect(made.exitCode).toBe(0);
    // m1: an export made its original's sound copy before. m2: none yet, only its proxy.
    const sound = `${dir}/sound.mov`;
    await cloudMedia.copySound(footage, sound);
    mock.cloud.put(cloudMedia.soundKey("edit/originals/sha256/aa/one.mp4"), fs.readFileSync(sound));
    mock.cloud.put("edit/proxies/sha256/bb.mp4", fs.readFileSync(footage));
    const project = projectWith([
      { ...media("m1", `${dir}/p1.mp4`), has_audio: true, cloud: { source: "sha256:aa", original: "edit/originals/sha256/aa/one.mp4", proxy: "edit/proxies/sha256/aa.mp4", size: 5 } },
      { ...media("m2", `${dir}/p2.mp4`), has_audio: true, cloud: { source: "sha256:bb", original: "edit/originals/sha256/bb/two.mp4", proxy: "edit/proxies/sha256/bb.mp4", size: 5 } },
    ]);
    project.clips.push({ id: "c1", track: "v1", start: 0, duration: 30, type: "video", media: "m1", source_in: 0, speed: 1 } as Project["clips"][number]);
    project.clips.push({ id: "c2", track: "v1", start: 30, duration: 30, type: "video", media: "m2", source_in: 0, speed: 1 } as Project["clips"][number]);
    const sounds = await cloudMedia.playbackSounds(project, 0, 60, cache);
    expect(sounds.m1).toBe(cloudMedia.localPath(cache, cloudMedia.soundKey("edit/originals/sha256/aa/one.mp4")));
    expect(sounds.m2).toBe(cloudMedia.localPath(cache, cloudMedia.soundKey("edit/proxies/sha256/bb.mp4")));
    const streams = Bun.spawnSync(["ffprobe", "-v", "error", "-show_entries", "stream=codec_type", "-of", "csv=p=0", sounds.m2!]);
    expect(streams.stdout.toString().trim()).toBe("audio");
    expect(mock.calls("/r2/edit/originals/").length).toBe(0);
  } finally {
    cleanup();
  }
});

// Nov 12, the bodycam HQ test: a 911 call's GSM 6.10 WAV copied into a MOV nothing could decode, and
// every export of the edit failed on it. G.726 copies the same way, and FFmpeg can write it here.
test("a sound MOV can't carry as it is is copied as PCM, so the export can mix it", async () => {
  const dir = fs.mkdtempSync(`${os.tmpdir()}/sound-copy-`);
  try {
    const call = `${dir}/call.wav`;
    const made = Bun.spawnSync(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "sine=frequency=440:duration=2:sample_rate=8000", "-c:a", "g726", call]);
    expect(made.exitCode).toBe(0);
    const copy = `${dir}/call.wav.mov`;
    await cloudMedia.copySound(call, copy);
    const codec = Bun.spawnSync(["ffprobe", "-v", "error", "-select_streams", "a:0", "-show_entries", "stream=codec_name", "-of", "csv=p=0", copy]);
    expect(codec.stdout.toString().trim()).toBe("pcm_s16le");
    expect(Bun.spawnSync(["ffmpeg", "-v", "error", "-i", copy, "-f", "null", "-"]).exitCode).toBe(0);
    // A broken copy kept from before is made again.
    const cache = `${dir}/cache`;
    const key = "edit/originals/sha256/cc/call.wav";
    const kept = cloudMedia.localPath(cache, cloudMedia.soundKey(key));
    fs.mkdirSync(kept.slice(0, kept.lastIndexOf("/")), { recursive: true });
    expect(Bun.spawnSync(["ffmpeg", "-v", "error", "-y", "-i", call, "-c:a", "copy", "-f", "mov", kept]).exitCode).toBe(0);
    expect(await cloudMedia.soundCopy(cache, key, call)).toBe(kept);
    const remade = Bun.spawnSync(["ffprobe", "-v", "error", "-select_streams", "a:0", "-show_entries", "stream=codec_name", "-of", "csv=p=0", kept]);
    expect(remade.stdout.toString().trim()).toBe("pcm_s16le");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("smooth playback never mixes a broken sound copy kept from before: the proxy's is made instead", async () => {
  const fixture = home("playback-broken-sound");
  const { dir, store, cleanup } = fixture;
  try {
    const cache = store.cacheDir();
    const footage = `${dir}/footage.mp4`;
    expect(Bun.spawnSync(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=c=red:size=64x36:rate=30:duration=2", "-f", "lavfi", "-i", "sine=frequency=440:duration=2", "-c:v", "libx264", "-c:a", "aac", footage]).exitCode).toBe(0);
    mock.cloud.put("edit/proxies/sha256/dd.mp4", fs.readFileSync(footage));
    // The original's copy made before copySound made PCM: G.726 copied into a MOV, its codec unknown.
    const call = `${dir}/call.wav`;
    expect(Bun.spawnSync(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "sine=frequency=440:duration=2:sample_rate=8000", "-c:a", "g726", call]).exitCode).toBe(0);
    const kept = cloudMedia.localPath(cache, cloudMedia.soundKey("edit/originals/sha256/dd/one.wav"));
    fs.mkdirSync(kept.slice(0, kept.lastIndexOf("/")), { recursive: true });
    expect(Bun.spawnSync(["ffmpeg", "-v", "error", "-y", "-i", call, "-c:a", "copy", "-f", "mov", kept]).exitCode).toBe(0);
    const project = projectWith([{ ...media("m1", `${dir}/p1.mp4`), has_audio: true, cloud: { source: "sha256:dd", original: "edit/originals/sha256/dd/one.wav", proxy: "edit/proxies/sha256/dd.mp4", size: 5 } }]);
    project.clips.push({ id: "c1", track: "v1", start: 0, duration: 30, type: "video", media: "m1", source_in: 0, speed: 1 } as Project["clips"][number]);
    const sounds = await cloudMedia.playbackSounds(project, 0, 30, cache);
    expect(sounds.m1).toBe(cloudMedia.localPath(cache, cloudMedia.soundKey("edit/proxies/sha256/dd.mp4")));
  } finally {
    cleanup();
  }
});

test("smooth playback's sound copy reads a proxy whole on this computer where it is, never from R2, and says how far it's got", async () => {
  const fixture = home("playback-local-proxy-sound");
  const { dir, store, cleanup } = fixture;
  try {
    const cache = store.cacheDir();
    // The proxy is here (the players' own copy) and nowhere in R2: read from R2, there'd be no sound.
    const proxy = cloudMedia.localPath(cache, "edit/proxies/sha256/ee.mp4");
    fs.mkdirSync(proxy.slice(0, proxy.lastIndexOf("/")), { recursive: true });
    expect(Bun.spawnSync(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=c=blue:size=64x36:rate=30:duration=2", "-f", "lavfi", "-i", "sine=frequency=440:duration=2", "-c:v", "libx264", "-c:a", "aac", proxy]).exitCode).toBe(0);
    const project = projectWith([{ ...media("m1", `${dir}/p1.mp4`), has_audio: true, cloud: { source: "sha256:ee", original: "edit/originals/sha256/ee/one.mov", proxy: "edit/proxies/sha256/ee.mp4", size: 5 } }]);
    project.clips.push({ id: "c1", track: "v1", start: 0, duration: 30, type: "video", media: "m1", source_in: 0, speed: 1 } as Project["clips"][number]);
    const said: [number, number][] = [];
    const sounds = await cloudMedia.playbackSounds(project, 0, 30, cache, () => false, undefined, (done, total) => said.push([done, total]));
    expect(sounds.m1).toBe(cloudMedia.localPath(cache, cloudMedia.soundKey("edit/proxies/sha256/ee.mp4")));
    expect(said).toEqual([[0, 1], [1, 1]]);
  } finally {
    cleanup();
  }
});

test("a Drive file is copied in the cloud when the relay can, with its progress; a failed job falls back to this Mac", async () => {
  const fixture = home("cloud-drive-job");
  const { store, cleanup } = fixture;
  const sleep = cloudMedia.jobTiming.sleep;
  cloudMedia.jobTiming.sleep = async () => {};
  try {
    const bytes = new Uint8Array(150_000).map((_, n) => n % 239);
    mock.driveFile("DriveJob01", bytes, "Interview.mp4");
    let polls = 0;
    mock.on("POST", "/v1/cloud/jobs/drive", (request) => {
      const body = request.json() as { file: string; key: string };
      expect(body).toEqual({ file: "DriveJob01", key: "edit/originals/drive/DriveJob01/Interview.mp4" });
      return Response.json({ id: "drive-DriveJob01-abc", status: "queued", total: bytes.length });
    });
    mock.on("POST", "/v1/cloud/jobs/status", () => {
      polls += 1;
      if (polls === 1) return Response.json({ id: "drive-DriveJob01-abc", status: "running", bytes: 64_000 });
      // Done there: the object is in R2 and registered.
      mock.cloud.put("edit/originals/drive/DriveJob01/Interview.mp4", bytes);
      return Response.json({ id: "drive-DriveJob01-abc", status: "complete", bytes: bytes.length, output: { size: bytes.length } });
    });
    const scratch = cloudMedia.scratchDir(store.cacheDir());
    const seen: number[] = [];
    const downloads = mock.calls("/drive.usercontent.google.com/download").length;
    const original = await cloudMedia.driveOriginal("DriveJob01", scratch, (sent) => seen.push(sent));
    expect(original.size).toBe(150_000);
    expect(seen).toEqual([0, 64_000, 150_000]);
    // Only the probe's first byte came through this Mac.
    const through = mock.calls("/drive.usercontent.google.com/download").slice(downloads);
    expect(through.every((call) => call.headers.get("range") === "bytes=0-0")).toBe(true);
    expect(await cloudMedia.getRecord("drive:DriveJob01")).toMatchObject({ originalReady: true, size: 150_000 });

    // A job that fails: this Mac streams it.
    mock.driveFile("DriveJob02", bytes, "Second.mp4");
    mock.on("POST", "/v1/cloud/jobs/drive", () => Response.json({ id: "drive-DriveJob02-abc", status: "queued" }));
    mock.on("POST", "/v1/cloud/jobs/status", () => Response.json({ id: "drive-DriveJob02-abc", status: "errored", error: "Google said no" }));
    const second = await cloudMedia.driveOriginal("DriveJob02", scratch, () => {});
    expect(Buffer.from(mock.cloud.objects.get(second.key)!).equals(Buffer.from(bytes))).toBe(true);
  } finally {
    cloudMedia.jobTiming.sleep = sleep;
    cleanup();
  }
});

test("an original going up from this Mac is waited on only while its bytes move, its bytes said meanwhile, its download slot let go first (Nov 21)", async () => {
  const fixture = home("cloud-going-up-still");
  const still = steps.STILL_MS.value;
  steps.STILL_MS.value = 300;
  try {
    const scratch = cloudMedia.scratchDir(fixture.store.cacheDir());
    // An upload that never sends another byte (a line gone, an upload put off): it never lands.
    cloudMedia.goingUpBehind("drive:GoingUpStill01", new Promise(() => {}), { sent: () => 1_234, moved: () => 0, total: 5_000, name: "Still.mp4" });
    const said: [number, number | null, string][] = [];
    let letGo = 0;
    const began = Date.now();
    const waited = await Promise.race([
      cloudMedia.driveOriginal("GoingUpStill01", scratch, (bytes, total, name) => said.push([bytes, total, name]), () => letGo++).then(() => "answered", (error: unknown) => error),
      Bun.sleep(10_000).then(() => "still waiting"),
    ]);
    expect(waited).toBeInstanceOf(steps.StoodStill);
    // Trouble that passes: the file waits in the job table and is tried again by itself.
    expect(failure.kindOf(waited)).toBe("passing");
    expect(Date.now() - began).toBeLessThan(5_000);
    expect(said).toContainEqual([1_234, 5_000, "Still.mp4"]);
    expect(letGo).toBe(1);

    // One whose bytes keep moving is waited on for as long as it takes, and lands.
    let moved = 0;
    const ticker = setInterval(() => (moved += 1_000), 50);
    let land: (one: cloudMedia.Original) => void = () => {};
    const original = { file: "GoingUpMoving01", source: "drive:GoingUpMoving01", key: "edit/originals/drive/GoingUpMoving01/Moving.mp4", name: "Moving.mp4", size: 9_000 };
    cloudMedia.goingUpBehind("drive:GoingUpMoving01", new Promise((resolve) => (land = resolve)), { sent: () => moved, moved: () => moved, total: 9_000, name: "Moving.mp4" });
    const moving = cloudMedia.driveOriginal("GoingUpMoving01", scratch, () => {});
    await Bun.sleep(900);
    land(original);
    clearInterval(ticker);
    expect(await moving).toEqual(original);
  } finally {
    steps.STILL_MS.value = still;
    fixture.cleanup();
  }
});

/** A relay copy of `file` followed through `answers` (one per status ask: a status, or "down" for a relay that doesn't answer), `between(ask)` run in each wait. */
async function relayCopy(name: string, file: string, answers: (Record<string, unknown> | "down")[], between: (ask: number) => void, poll = 2_000) {
  const fixture = home(name);
  const timing = { ...cloudMedia.jobTiming };
  const gap = wake.GAP_MS.value;
  // Only the test says when the machine slept: the beat never takes the clock's jumps below as one.
  wake.GAP_MS.value = Number.POSITIVE_INFINITY;
  let asks = 0;
  cloudMedia.jobTiming.poll = poll;
  cloudMedia.jobTiming.sleep = async () => between(asks);
  try {
    const bytes = new Uint8Array(150_000).map((_, n) => n % 233);
    mock.driveFile(file, bytes, "Bodycam.mp4");
    const key = `edit/originals/drive/${file}/Bodycam.mp4`;
    mock.on("POST", "/v1/cloud/jobs/drive", () => Response.json({ id: `drive-${file}`, status: "queued", total: bytes.length }));
    mock.on("POST", "/v1/cloud/jobs/status", () => {
      const answer = answers[Math.min(asks++, answers.length - 1)]!;
      if (answer === "down") return new Response("the relay is down", { status: 400 });
      if (answer.status === "complete") mock.cloud.put(key, bytes);
      return Response.json({ id: `drive-${file}`, ...answer });
    });
    const cancels = mock.calls("/v1/cloud/jobs/cancel").length;
    const downloads = mock.calls("/drive.usercontent.google.com/download").length;
    const original = await cloudMedia.driveOriginal(file, cloudMedia.scratchDir(fixture.store.cacheDir()), () => {});
    const through = mock.calls("/drive.usercontent.google.com/download").slice(downloads);
    return { original, cancelled: mock.calls("/v1/cloud/jobs/cancel").length - cancels, streamedHere: !through.every((call) => call.headers.get("range") === "bytes=0-0"), asks };
  } finally {
    Object.assign(cloudMedia.jobTiming, timing);
    wake.GAP_MS.value = gap;
    setSystemTime();
    fixture.cleanup();
  }
}

test("a lid shut during the relay's Drive copy isn't the copy standing still: this Mac never takes over a copy that was fine (Nov 21)", async () => {
  // 11 minutes away, then the Wi-Fi not up yet on waking (the first ask fails), then the copy carries on and lands.
  const slept = await relayCopy("cloud-drive-job-lid", "DriveLid01", [{ status: "running", bytes: 64_000 }, "down", { status: "running", bytes: 100_000 }, { status: "complete", bytes: 150_000 }], (ask) => {
    if (ask !== 1) return;
    setSystemTime(new Date(Date.now() + 11 * 60_000));
    wake.woke(11 * 60_000);
  });
  expect(slept.cancelled).toBe(0);
  expect(slept.streamedHere).toBe(false);
  expect(slept.original.size).toBe(150_000);
  // A gap between two asks of more than five polls with no wake heard (the process frozen, its timers napped) is time away too.
  const frozen = await relayCopy("cloud-drive-job-frozen", "DriveLid02", [{ status: "running", bytes: 64_000 }, "down", { status: "running", bytes: 64_000 }, { status: "running", bytes: 100_000 }, { status: "complete", bytes: 150_000 }], (ask) => {
    if (ask === 1) setSystemTime(new Date(Date.now() + 11 * 60_000));
  });
  expect(frozen.cancelled).toBe(0);
  expect(frozen.streamedHere).toBe(false);
});

test("a relay that doesn't answer for ten minutes while this Mac is awake is still taken over, and one that says its copy failed at once", async () => {
  // A minute between asks (the poll's own period, so none of it is time away): the relay never answers again.
  let now = Date.now();
  const gone = await relayCopy("cloud-drive-job-gone", "DriveGone01", [{ status: "running", bytes: 64_000 }, "down"], () => {
    now += 60_000;
    setSystemTime(new Date(now));
  }, 60_000);
  expect(gone.cancelled).toBe(1);
  expect(gone.streamedHere).toBe(true);
  expect(gone.asks).toBeGreaterThanOrEqual(11);
  expect(gone.asks).toBeLessThanOrEqual(13);
  const failed = await relayCopy("cloud-drive-job-errored", "DriveGone02", [{ status: "running", bytes: 64_000 }, { status: "errored", error: "Google said no" }], () => {});
  expect(failed.streamedHere).toBe(true);
  expect(failed.asks).toBe(2);
});

test("an excerpt takes its words from its recording's shared transcript instead of being heard again", async () => {
  // Writer heard the whole recording (youtube:OVITtAlFG6M) Edit's way and shared it beside the source.
  const whole = {
    model: "scribe_v2",
    language: "eng",
    words: [
      { text: "Before.", start: 9.0, end: 9.5, speaker: "speaker_0" },
      { text: "Your", start: 10.2, end: 10.4, speaker: "speaker_1" },
      { text: "honor.", start: 10.45, end: 10.9, speaker: "speaker_1" },
      { text: "After.", start: 20.5, end: 21.0, speaker: "speaker_0" },
    ],
    speakers: { speaker_0: "Judge", speaker_1: "Scott Williams (Sergeant)" },
    keyterms: ["Scott Williams"],
  };
  mock.cloud.put("edit/analysis/youtube/OVITtAlFG6M/transcript.json", JSON.stringify(whole));
  const dir = fs.mkdtempSync(`${process.env.TMPDIR ?? "/tmp"}/whole-`);
  const target = `${dir}/cache/transcript.json`;
  expect(await cloudMedia.wholeTranscript("youtube:OVITtAlFG6M#10000-20000", target, dir)).toBe(true);
  const made = JSON.parse(fs.readFileSync(target, "utf8"));
  expect(made.words.map((word: { text: string; start: number }) => [word.text, Math.round(word.start * 100) / 100])).toEqual([["Your", 0.2], ["honor.", 0.45]]);
  expect([made.speakers.speaker_1, made.keyterms]).toEqual(["Scott Williams (Sergeant)", ["Scott Williams"]]);
  // Already heard here, or nothing shared: left alone.
  expect(await cloudMedia.wholeTranscript("youtube:OVITtAlFG6M#10000-20000", target, dir)).toBe(false);
  // The whole recording takes them all.
  expect(await cloudMedia.wholeTranscript("youtube:OVITtAlFG6M", `${dir}/b.json`, dir)).toBe(true);
  expect(JSON.parse(fs.readFileSync(`${dir}/b.json`, "utf8")).words.length).toBe(4);
  expect(await cloudMedia.wholeTranscript("drive:1AbCdEfGhIjKlMnOpQrStUvWxYz0123#0-5000", `${dir}/c.json`, dir)).toBe(false);
  // Every transcription finds it: a cloud excerpt's proxy here names its source.
  expect(sharedSourceOf("/c", "/c/cloud/proxies/youtube/OVITtAlFG6M/10000-20000.mp4")).toBe("youtube:OVITtAlFG6M#10000-20000");
  expect(sharedSourceOf("/c", "/c/cloud/proxies/youtube/OVITtAlFG6M.mp4")).toBe("youtube:OVITtAlFG6M");
  expect(sharedSourceOf("/c", "/c/cloud/proxies/sha256/ab.mp4")).toBeNull();
  expect(sharedSourceOf("/c", "/elsewhere/a.mp4")).toBeNull();
  fs.rmSync(dir, { recursive: true, force: true });
});

test("an excerpt of a rough recording takes its words and the stretches Script mode heard inside it, and says which", async () => {
  // Script mode's rough words, with 30–40 s and 100–110 s heard exactly (writer/exact.ts).
  const partial = {
    model: "scribe_v3",
    language: null,
    words: [
      { text: "Where", start: 31.0, end: 31.3, speaker: "speaker_0" },
      { text: "were", start: 31.3, end: 31.5, speaker: "speaker_0" },
      { text: "you?", start: 31.5, end: 31.9, speaker: "speaker_0" },
      { text: "rough", start: 70.0, end: 70.4 },
      { text: "Home.", start: 101.0, end: 101.5, speaker: "speaker_1" },
    ],
    speakers: { speaker_0: "Detective", speaker_1: "Suspect" },
    keyterms: ["Kimberly"],
    heard: [
      [30, 40],
      [100, 110],
    ],
  };
  mock.cloud.put("edit/analysis/youtube/JTr4372yI1g/transcript.json", JSON.stringify(partial));
  const dir = fs.mkdtempSync(`${process.env.TMPDIR ?? "/tmp"}/partial-`);
  // An excerpt from 20 s to 60 s: the first stretch, on its own clock.
  expect(await cloudMedia.wholeTranscript("youtube:JTr4372yI1g#20000-60000", `${dir}/a.json`, dir)).toBe(true);
  const made = JSON.parse(fs.readFileSync(`${dir}/a.json`, "utf8"));
  expect(made.words.map((word: { text: string }) => word.text)).toEqual(["Where", "were", "you?"]);
  expect(made.heard).toEqual([[10, 20]]);
  expect(made.keyterms).toEqual(["Kimberly"]);
  // One between the stretches takes the rough words, none of it heard: Scribe hears what its edit keeps (media.ts refine).
  expect(await cloudMedia.wholeTranscript("youtube:JTr4372yI1g#50000-90000", `${dir}/b.json`, dir)).toBe(true);
  const between = JSON.parse(fs.readFileSync(`${dir}/b.json`, "utf8"));
  expect([between.words.map((word: { text: string; start: number }) => [word.text, word.start]), between.heard]).toEqual([[["rough", 20]], []]);
  // A file from disk shares its words the same way, whole.
  const hex = "a".repeat(64);
  mock.cloud.put(`edit/analysis/sha256/${hex}/transcript.json`, JSON.stringify(partial));
  expect(await cloudMedia.wholeTranscript(`sha256:${hex}`, `${dir}/c.json`, dir)).toBe(true);
  expect(JSON.parse(fs.readFileSync(`${dir}/c.json`, "utf8")).heard).toEqual(partial.heard);
  expect(sharedSourceOf("/c", `/c/cloud/proxies/sha256/${hex}.mp4`)).toBe(`sha256:${hex}`);
  fs.rmSync(dir, { recursive: true, force: true });
});

test("shared words: a whole hearing is transcript.json, kept stretches transcript-kept.json, and the reader takes the best", async () => {
  const sharedWords = await import("../src/shared_words.ts");
  const dir = fs.mkdtempSync(`${process.env.TMPDIR ?? "/tmp"}/shared-words-`);
  const at = "edit/analysis/youtube/ZZZZZZZZZZZ/";
  const kept = { model: "scribe_v3", rough: "apple-speech", words: [{ text: "Where", start: 12, end: 12.3, speaker: "speaker_0" }], heard: [[7, 33]] };
  // Kept stretches go under their own name: an older build reading transcript.json never takes Apple's words for Scribe's.
  expect(sharedWords.nameOf(kept as never)).toBe("transcript-kept.json");
  await sharedWords.write(at, kept as never, JSON.stringify(kept));
  expect(mock.cloud.objects.has(`${at}transcript-kept.json`)).toBe(true);
  expect(mock.cloud.objects.has(`${at}transcript.json`)).toBe(false);
  expect((await sharedWords.read(at, dir))?.heard).toEqual([[7, 33]]);
  // An older Edit's captions there: rough, so the kept stretches win.
  mock.cloud.put(`${at}transcript.json`, JSON.stringify({ model: "youtube-captions", words: [{ text: "caption", start: 0, end: 1 }] }));
  expect((await sharedWords.read(at, dir))?.heard).toEqual([[7, 33]]);
  // A whole hearing wins over any stretches.
  mock.cloud.put(`${at}transcript.json`, JSON.stringify({ model: "scribe_v3", words: [{ text: "Heard", start: 0, end: 1 }] }));
  expect((await sharedWords.read(at, dir))?.words[0]?.text).toBe("Heard");
  expect(await sharedWords.read("edit/analysis/youtube/nothing/", dir)).toBeNull();
  fs.rmSync(dir, { recursive: true, force: true });
});

test("streamKey names the proxy for playback kinds and nothing else", async () => {
  const { streamKey } = await import("../src/cloud_media.ts");
  const media = { proxy: "edit/proxies/sha256/abc.mp4" };
  expect(streamKey(media, "proxy")).toBe("edit/proxies/sha256/abc.mp4");
  expect(streamKey(media, "audio")).toBe("edit/proxies/sha256/abc.mp4");
  expect(streamKey(media, "light")).toBe("edit/proxies/sha256/abc.mp4");
  expect(streamKey(media, "thumbs")).toBeNull();
  expect(streamKey(null, "proxy")).toBeNull();
  expect(streamKey({}, "proxy")).toBeNull();
  expect(streamKey({ proxy: "not-a-key" }, "proxy")).toBeNull();
});

test("the preview reads a medium not on this Mac through the server: ranges from R2, never a redirect, one signature for many reads", async () => {
  // The bucket has no CORS policy, so the page's read of a redirect failed (Oct 24, "Loading frame…").
  const key = "edit/proxies/sha256/stream-test.mp4";
  const bytes = new Uint8Array(200_000).map((_, index) => index % 251);
  mock.cloud.objects.set(key, bytes);
  const signedBefore = mock.calls("/v1/cloud/r2/url", "POST").length;
  const read = (range: string) => cloudMedia.streamFromCloud(new Request("http://127.0.0.1/x", { headers: { range } }), { proxy: key }, "audio");
  const first = (await read("bytes=1000-1999"))!;
  expect(first.status).toBe(206);
  expect(first.headers.get("location")).toBeNull();
  expect(first.headers.get("content-range")).toBe("bytes 1000-1999/200000");
  expect([...new Uint8Array(await first.arrayBuffer())]).toEqual([...bytes.subarray(1000, 2000)]);
  const second = (await read("bytes=150000-150099"))!;
  expect([...new Uint8Array(await second.arrayBuffer())]).toEqual([...bytes.subarray(150000, 150100)]);
  // Signed once each, the edge's URL (the blocks) and R2's own (a cold read's first bytes): a block read is one
  // round trip to R2, not the relay's as well.
  expect(mock.calls("/v1/cloud/r2/url", "POST").length - signedBefore).toBe(2);
  // Not a playback file, or no proxy in the cloud: nothing to stream.
  expect(await cloudMedia.streamFromCloud(new Request("http://127.0.0.1/x"), { proxy: key }, "thumbs")).toBeNull();
  expect(await cloudMedia.streamFromCloud(new Request("http://127.0.0.1/x"), null, "proxy")).toBeNull();
});

/**
 * An addon whose proxy encode writes as the engine's does (media.rs `make_cloud_proxy`): into a `<stem>.<pid>-<n>.partial.mp4`
 * beside its output, renamed to it at the end, and never stopped. `step()` writes a little more; `finish()` ends it.
 */
function slowProxies(fixture: Fixture) {
  const raw = createStub();
  raw.init({ home: fixture.home, cacheDir: `${fixture.home}/cache`, ffmpeg: "ffmpeg", ffprobe: "ffprobe", log: () => {} });
  const encodes: { out: string; partial: string; step: () => void; finish: () => void }[] = [];
  raw.makeCloudProxy = (_source: string, _probe: Probe, out: string) =>
    new Promise<void>((resolve) => {
      const partial = out.replace(/\.mp4$/u, `.${process.pid}-${encodes.length}.partial.mp4`);
      fs.writeFileSync(partial, "x");
      encodes.push({ out, partial, step: () => fs.appendFileSync(partial, "x"), finish: () => (fs.renameSync(partial, out), resolve()) });
    });
  useNative(wrap(raw));
  return encodes;
}

test("a whole-file proxy read over the network runs for as long as it moves, and a retry never starts a second encode beside one still running (Nov 21)", async () => {
  const fixture = home("cloud-proxy-while-moving");
  const [limit, still] = [steps.LIMITS.proxy, steps.STILL_MS.value];
  // The fixed clock far shorter than the encode: a 1.2 GB file read at ~1 Mbit/s needs hours, past any limit set ahead.
  steps.LIMITS.proxy = () => 50;
  steps.STILL_MS.value = 400;
  const timers: ReturnType<typeof setInterval>[] = [];
  try {
    const encodes = slowProxies(fixture);
    const dir = `${fixture.store.cacheDir()}/cloud/proxies/drive`;
    fs.mkdirSync(dir, { recursive: true });
    const url = "https://r2.example/edit/originals/drive/Slow01/Bodycam.mp4?X-Amz-Signature=abc";
    // Growing slowly for a second, twenty times the fixed limit: never stopped, and made.
    const growing = cloudMedia.makeProxy(url, VIDEO, `${dir}/Slow01.mp4`);
    await Bun.sleep(20);
    timers.push(setInterval(() => encodes[0]!.step(), 50));
    await Bun.sleep(1_000);
    clearInterval(timers.pop());
    encodes[0]!.finish();
    await growing;
    expect(fs.readFileSync(`${dir}/Slow01.mp4`, "utf8").length).toBeGreaterThan(5);
    expect(fs.readdirSync(dir)).toEqual(["Slow01.mp4"]);

    // One that stops growing is stopped after the time with nothing new, as trouble that passes.
    const stuck = cloudMedia.makeProxy(url.replace(/Slow01/gu, "Slow02"), VIDEO, `${dir}/Slow02.mp4`).then(() => null, (error: unknown) => error);
    const error = await stuck;
    expect(error).toBeInstanceOf(steps.StoodStill);
    expect(encodes).toHaveLength(2);
    // Tried again while the first encode (which can't be stopped) still runs: waited on, never a second beside it.
    const retry = cloudMedia.makeProxy(url.replace(/Slow01/gu, "Slow02"), VIDEO, `${dir}/Slow02.mp4`);
    await Bun.sleep(100);
    expect(encodes).toHaveLength(2);
    encodes[1]!.step();
    encodes[1]!.finish();
    await retry;
    expect(fs.existsSync(`${dir}/Slow02.mp4`)).toBe(true);
    expect(fs.readdirSync(dir).sort()).toEqual(["Slow01.mp4", "Slow02.mp4"]);

    // A file on this disk keeps its fixed limit; what its late encode leaves goes.
    const local = `${fixture.dir}/here.mp4`;
    fs.writeFileSync(local, "footage");
    await expect(cloudMedia.makeProxy(local, VIDEO, `${dir}/Here01.mp4`)).rejects.toBeInstanceOf(steps.StepTimedOut);
    encodes[2]!.finish();
    await Bun.sleep(20);
    expect(fs.readdirSync(dir).sort()).toEqual(["Slow01.mp4", "Slow02.mp4"]);
  } finally {
    for (const timer of timers) clearInterval(timer);
    steps.LIMITS.proxy = limit;
    steps.STILL_MS.value = still;
    fixture.cleanup();
  }
});

// Nov 21 audit: two steps waiting on one encode, the first to see it end moved it into place and the second, finding
// its file gone, failed as "the proxy wasn't made", and its caller removed the proxy the first had just put there.
test("two steps waiting on one proxy encode both take it as made, and the proxy stays", async () => {
  const fixture = home("cloud-proxy-two-waiters");
  try {
    const encodes = slowProxies(fixture);
    const dir = `${fixture.store.cacheDir()}/cloud/proxies/drive`;
    fs.mkdirSync(dir, { recursive: true });
    const url = "https://r2.example/edit/originals/drive/Twice01/Bodycam.mp4?X-Amz-Signature=abc";
    const out = `${dir}/Twice01.mp4`;
    const first = cloudMedia.makeProxy(url, VIDEO, out).then(() => null, (error: unknown) => error);
    await Bun.sleep(20);
    const second = cloudMedia.makeProxy(url, VIDEO, out).then(() => null, (error: unknown) => error);
    await Bun.sleep(20);
    expect(encodes).toHaveLength(1);
    encodes[0]!.step();
    encodes[0]!.finish();
    expect(await first).toBeNull();
    expect(await second).toBeNull();
    expect(fs.readdirSync(dir)).toEqual(["Twice01.mp4"]);
  } finally {
    fixture.cleanup();
  }
});

test("a proxy made here and not uploaded yet is read from here: the import's analysis never waits on R2's 404", async () => {
  // Nov 3: the import answered once the proxy was made, the upload behind it,
  // and thumbnails, waveform and censor read it through R2 at once: 404 each.
  const fixture = home("local-proxy-before-upload");
  try {
    const cache = fixture.store.cacheDir();
    const key = "edit/proxies/sha256/not-uploaded-yet.mp4";
    const bytes = new Uint8Array(50_000).map((_, index) => (index * 7) % 253);
    const local = cloudMedia.localPath(cache, key);
    fs.mkdirSync(local.slice(0, local.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(local, bytes);
    expect(mock.cloud.objects.has(key)).toBe(false);
    const read = await cloudMedia.streamFromCloud(new Request("http://127.0.0.1/x", { headers: { range: "bytes=100-199" } }), { proxy: key }, "proxy");
    expect(read!.status).toBe(206);
    expect(read!.headers.get("content-range")).toBe("bytes 100-199/50000");
    expect([...new Uint8Array(await read!.arrayBuffer())]).toEqual([...bytes.subarray(100, 200)]);
    // Once uploaded and the copy here gone, R2's.
    mock.cloud.objects.set(key, bytes);
    fs.rmSync(local);
    const later = await cloudMedia.streamFromCloud(new Request("http://127.0.0.1/x", { headers: { range: "bytes=0-9" } }), { proxy: key }, "proxy");
    expect([...new Uint8Array(await later!.arrayBuffer())]).toEqual([...bytes.subarray(0, 10)]);
    // Footage that's its own proxy is served from its whole copy too (the same bytes as R2's); nothing that isn't here.
    expect(cloudMedia.fromLocalCopy(new Request("http://127.0.0.1/x"), cache, "edit/originals/sha256/x/y.mp4")).toBeNull();
    const original = cloudMedia.localPath(cache, "edit/originals/sha256/x/y.mp4");
    fs.mkdirSync(original.slice(0, original.lastIndexOf("/")), { recursive: true });
    fs.writeFileSync(original, bytes);
    expect(cloudMedia.fromLocalCopy(new Request("http://127.0.0.1/x", { headers: { range: "bytes=0-9" } }), cache, "edit/originals/sha256/x/y.mp4")!.status).toBe(206);
  } finally {
    fixture.cleanup();
  }
});

test("a proxy's blocks are read through the relay's edge cache, FFmpeg's reads to the end too (from the blocks)", async () => {
  // Nov 3: the edge (the relay's media.ts) answers bounded ranges of up to 8 MiB only, so FFmpeg's open-ended
  // reads went to R2's own URL. Since Nov 16 they're answered from 2 MiB blocks too, each a bounded read.
  const fixture = home("edge-blocks");
  try {
    const signs = () => mock.calls("/v1/cloud/r2/url", "POST").map((call) => call.json() as { key: string; edge?: boolean });
    const key = "edit/proxies/sha256/edge-blocks.mp4";
    const object = new Uint8Array(30_000).map((_, index) => index % 249);
    mock.cloud.objects.set(key, object);
    const at = signs().length;
    const block = await cloudMedia.streamFromCloud(new Request("http://127.0.0.1/x", { headers: { range: "bytes=10-19" } }), { proxy: key }, "proxy");
    expect(block!.status).toBe(206);
    const open = await cloudMedia.streamFromCloud(new Request("http://127.0.0.1/x", { headers: { range: "bytes=29990-" } }), { proxy: key }, "proxy");
    expect(open!.status).toBe(206);
    expect(open!.headers.get("content-range")).toBe("bytes 29990-29999/30000");
    expect(new Uint8Array(await open!.arrayBuffer())).toEqual(object.subarray(29990));
    // The blocks through the edge; a cold read's first bytes from R2's own URL meanwhile.
    expect(signs().slice(at).map((body) => [body.key, body.edge === true]).sort()).toEqual([[key, false], [key, true]]);
  } finally {
    fixture.cleanup();
  }
});

test("a file is hashed once: imported again unchanged, it isn't read; changed, it is", async () => {
  const { dir, cleanup } = fixtureHome("cloud-hash-kept");
  try {
    cloudMedia.keepHashesIn(`${dir}/hashes.json`);
    const file = `${dir}/footage.mp4`;
    fs.writeFileSync(file, "the footage");
    const first = await cloudMedia.sha256File(file);
    expect(first).toBe(new Bun.CryptoHasher("sha256").update("the footage").digest("hex"));
    // Asked again: answered without opening the file.
    const opens = spyOn(fs.promises, "open");
    try {
      expect(await cloudMedia.sha256File(file)).toBe(first);
      expect(opens).not.toHaveBeenCalled();
    } finally {
      opens.mockRestore();
    }
    fs.writeFileSync(file, "other footage");
    expect(await cloudMedia.sha256File(file)).toBe(new Bun.CryptoHasher("sha256").update("other footage").digest("hex"));
    // The kept hashes are read from their file once, not again for every file asked (#78: "parse ← readHashes" in a
    // 17.1 s hold of a review): asked of a hundred files, the file isn't read; and a restart reads what was kept.
    const reads = spyOn(fs, "readFileSync");
    try {
      for (let i = 0; i < 100; i++) expect(await cloudMedia.sha256File(file)).toBe(new Bun.CryptoHasher("sha256").update("other footage").digest("hex"));
      expect(reads.mock.calls.filter(([path]) => String(path).endsWith("hashes.json")).length).toBe(0);
    } finally {
      reads.mockRestore();
    }
    cloudMedia.keepHashesIn(`${dir}/hashes.json`);
    const reopened = spyOn(fs.promises, "open");
    try {
      expect(await cloudMedia.sha256File(file)).toBe(new Bun.CryptoHasher("sha256").update("other footage").digest("hex"));
      expect(reopened).not.toHaveBeenCalled();
    } finally {
      reopened.mockRestore();
    }
  } finally {
    cloudMedia.keepHashesIn(null);
    cleanup();
  }
});

test("a proxy encode that never answers is stopped at its limit and leaves nothing a retry takes as made", async () => {
  const fixture = home("proxy-timeout");
  const proxy = steps.LIMITS.proxy;
  try {
    const raw = createStub();
    raw.init({ home: fixture.home, cacheDir: `${fixture.home}/cache`, ffmpeg: "ffmpeg", ffprobe: "ffprobe", log: () => {} });
    raw.makeCloudProxy = () => new Promise(() => {});
    useNative(wrap(raw));
    steps.LIMITS.proxy = () => 30;
    const video = `${fixture.dir}/clip.mov`;
    fs.writeFileSync(video, "footage");
    const failed = await cloudMedia.importLocal(fixture.store.cacheDir(), video, VIDEO, "clip.mov").catch((error: unknown) => error);
    expect(failed).toBeInstanceOf(steps.StepTimedOut);
    expect(failure.kindOf(failed)).toBe("passing");
    const proxies = `${fixture.store.cacheDir()}/cloud/proxies`;
    const left = fs.existsSync(proxies) ? fs.readdirSync(proxies, { recursive: true }).filter((name) => String(name).endsWith(".mp4")) : [];
    expect(left).toEqual([]);
  } finally {
    steps.LIMITS.proxy = proxy;
    fixture.cleanup();
  }
});

test("a streamed proxy whose key the cloud doesn't have is failed, not ready, and the editor's missing footage names it", async () => {
  const fixture = home("streamed-missing");
  const { app, store, cleanup } = fixture;
  try {
    const here = playbackPath("edit/proxies/drive/HEREabcdef01.mp4", app.port);
    const gone = playbackPath("edit/proxies/drive/GONEabcdef01.mp4", app.port);
    mock.cloud.objects.set("edit/proxies/drive/HEREabcdef01.mp4", new Uint8Array([1, 2, 3]));
    const id = store.create("p", SETTINGS).project.id;
    await store.update(id, "test", (p) => {
      p.media.push(media("m1", here, { cloud: { source: "drive:HEREabcdef01", original: "edit/originals/drive/HEREabcdef01/a.mp4", proxy: "edit/proxies/drive/HEREabcdef01.mp4", size: 3 } }));
      p.media.push(media("m2", gone, { cloud: { source: "drive:GONEabcdef01", original: "edit/originals/drive/GONEabcdef01/a.mp4", proxy: "edit/proxies/drive/GONEabcdef01.mp4", size: 3 } }));
      p.clips.push({ type: "video", id: "c1", track: "v1", media: "m1", start: 0, duration: 30, source_in: 0, speed: 1 } as never, { type: "video", id: "c2", track: "v1", media: "m2", start: 30, duration: 30, source_in: 0, speed: 1 } as never);
    });
    const router = buildRouter();
    const answer = (await respond(app, router, new Request(`http://localhost:7700/api/projects/${id}/missing`, { headers: { host: "localhost:7700" } }), null))!;
    const said = (await answer.json()) as { used: number; missing: { id: string }[] };
    expect(said.used).toBe(2);
    expect(said.missing.map((one) => one.id)).toEqual(["m2"]);
    // The status says so, where the preview would otherwise wait on "Loading frame…".
    expect(app.media.status(here).proxy).toBe("ready");
    const status = app.media.status(gone);
    expect(status.proxy).toBe("failed");
    expect(status.error).toContain("isn't in the cloud");
  } finally {
    cleanup();
  }
});

test("a long video's pieces come down behind the viewer for a project Edit.app's window draws too, one fill a project", async () => {
  const fixture = home("fill-pieces");
  const { app, store, cleanup } = fixture;
  player.reset();
  // The viewer at rest (a test before this one read through the blocks): a fill waits for that.
  cloudBlocks.noteViewerMiss(1);
  const asked: { wants: { base: string; seconds: number }[]; stop: () => boolean; done: () => void }[] = [];
  const filling = spyOn(cloudMedia.fillHooks, "fill").mockImplementation((_context, wants, stop) => new Promise<number>((resolve) => asked.push({ wants, stop, done: () => resolve(0) })));
  try {
    const key = pieces.proxyKeyOf("youtube:longVIDEO01");
    const base = pieces.baseOf(key)!;
    const id = store.create("p", SETTINGS).project.id;
    await store.update(id, "test", (p) => {
      p.media.push(media("long", playbackPath(key, app.port), { duration: 7200, cloud: { source: "youtube:longVIDEO01", original: "edit/originals/youtube/longVIDEO01/a.mp4", proxy: key, size: 3 } }));
      p.media.push(media("short", playbackPath("edit/proxies/drive/SHORTabcdef1.mp4", app.port), { cloud: { source: "drive:SHORTabcdef1", original: "edit/originals/drive/SHORTabcdef1/a.mp4", proxy: "edit/proxies/drive/SHORTabcdef1.mp4", size: 3 } }));
      // Two minutes of the long one from 1:05 of it, then a short one (no pieces), then the long one again further in.
      p.clips.push(
        { type: "video", id: "c1", track: "v1", media: "long", start: 0, duration: 3600, source_in: 65, speed: 1 } as never,
        { type: "video", id: "c2", track: "v1", media: "short", start: 3600, duration: 60, source_in: 0, speed: 1 } as never,
        { type: "video", id: "c3", track: "v1", media: "long", start: 3660, duration: 300, source_in: 3000, speed: 1 } as never,
      );
    });
    // The window's (where it reads from was asked: native-sources): its whole copies come in the same order as the
    // page's (since Nov 16), the short one here; the long one's pieces through the fill.
    player.markNative(id);
    expect(await cloudMedia.prefetchProject(app, id, 0)).toBe(1);
    await Bun.sleep(5);
    expect(asked.length).toBe(1);
    expect(asked[0]!.wants.every((want) => want.base === base)).toBe(true);
    // Every half minute of what's played, in the timeline's order.
    expect(asked[0]!.wants.map((want) => Math.round(want.seconds))).toEqual([65, 95, 125, 155, 3000]);
    // Asked again while it runs (the page asks every 15 s while anything streams): nothing new.
    cloudMedia.fillPieces(app, id);
    await Bun.sleep(5);
    expect(asked.length).toBe(1);
    expect(asked[0]!.stop()).toBe(false);
    // From further on: the older one stops.
    cloudMedia.fillPieces(app, id, 3660);
    await Bun.sleep(5);
    expect(asked.length).toBe(2);
    expect(asked[0]!.stop()).toBe(true);
    expect(asked[1]!.wants.map((want) => Math.round(want.seconds))).toEqual([3000]);
    // Done: the next ask starts one again (a clip added since is then filled).
    asked[1]!.done();
    await Bun.sleep(5);
    cloudMedia.fillPieces(app, id, 3660);
    await Bun.sleep(5);
    expect(asked.length).toBe(3);
  } finally {
    for (const one of asked) one.done();
    filling.mockRestore();
    player.reset();
    cleanup();
  }
});

test("beside a play shown on a slow line a long video's next minute of pieces still comes, the rest waits for the line or the play's end; on a fast line it all comes (Nov 20: every piece waited for a pause)", async () => {
  const playing = await import("../src/playing.ts");
  const fixture = home("fill-pieces-playing");
  const { app, store, cleanup } = fixture;
  cloudBlocks.noteViewerMiss(1);
  const realSpeed = cloudBlocks.laneHooks.downloadBytesPerSecond;
  const asked: { wants: number[]; stop: () => boolean; done: () => void }[] = [];
  const filling = spyOn(cloudMedia.fillHooks, "fill").mockImplementation((_context, wants, stop) => new Promise<number>((resolve) => asked.push({ wants: wants.map((want) => Math.round(want.seconds)), stop, done: () => resolve(0) })));
  try {
    const key = pieces.proxyKeyOf("youtube:longVIDEO02");
    const id = store.create("p", SETTINGS).project.id;
    await store.update(id, "test", (p) => {
      p.media.push(media("long", playbackPath(key, app.port), { duration: 7200, cloud: { source: "youtube:longVIDEO02", original: "edit/originals/youtube/longVIDEO02/a.mp4", proxy: key, size: 3 } }));
      p.clips.push({ type: "video", id: "c1", track: "v1", media: "long", start: 0, duration: 3600, source_in: 0, speed: 1 } as never);
    });
    // A play shown, the line not measured: the next minute's pieces on their own, nothing holding them.
    cloudBlocks.laneHooks.downloadBytesPerSecond = () => null;
    playing.note(id, true);
    cloudMedia.fillPieces(app, id, 0);
    for (let tries = 0; tries < 100 && asked.length < 1; tries++) await Bun.sleep(5);
    expect(asked[0]!.wants).toEqual([0, 30]);
    expect(asked[0]!.stop()).toBe(false);
    // Then the rest, which gives way between pieces while the line has no room beside the play.
    asked[0]!.done();
    for (let tries = 0; tries < 100 && asked.length < 2; tries++) await Bun.sleep(5);
    expect(asked[1]!.wants).toEqual([60, 90]);
    expect(asked[1]!.stop()).toBe(true);
    // A fast line: they go on beside the play.
    cloudBlocks.laneHooks.downloadBytesPerSecond = () => 50_000_000 / 8;
    expect(asked[1]!.stop()).toBe(false);
  } finally {
    cloudBlocks.laneHooks.downloadBytesPerSecond = realSpeed;
    playing.reset();
    for (const one of asked) one.done();
    filling.mockRestore();
    cleanup();
  }
});

// Nov 18–19, JJ's Axon bodycam (its index after 6.3 GB of footage): its excerpt's keyframe took over two minutes to
// find over the cloud's address, and a cut came out "wrong", so the file was handed to him as one that couldn't be
// downloaded. A cut the cloud's address can't give is made from the original downloaded here whole, once.
test("an excerpt the cloud's address can't cut is cut from the original downloaded here, its keyframe from the index", async () => {
  const fixture = home("cloud-cut-here");
  const { store, cleanup } = fixture;
  const keyframes = await import("../src/keyframe_index.ts");
  const tools = await import("../src/tools.ts");
  keyframes.forget();
  try {
    // 5 minutes, a keyframe every 10 s, B-frames, the index at the end (FFmpeg's own way, as the bodycam's).
    const file = `${fixture.dir}/MartyBlank.mp4`;
    await tools.run([
      tools.ffmpeg(), "-v", "error", "-y",
      "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=5:duration=300",
      "-f", "lavfi", "-i", "sine=frequency=300:sample_rate=48000:duration=300",
      "-c:v", "libx264", "-preset", "ultrafast", "-g", "50", "-keyint_min", "50", "-sc_threshold", "0", "-bf", "3", "-c:a", "aac", "-shortest", file,
    ]);
    const bytes = new Uint8Array(fs.readFileSync(file));
    const key = "edit/originals/drive/MartyFile1/MartyBlank.mp4";
    mock.cloud.put(key, bytes);
    const raw = createStub();
    raw.init({ home: fixture.home, cacheDir: `${fixture.home}/cache`, ffmpeg: "ffmpeg", ffprobe: "ffprobe", log: () => {} });
    raw.probe = async () => ({ ...VIDEO, duration: 300 });
    raw.makeCloudProxy = async (source: string, _probe: Probe, out: string) => void fs.copyFileSync(source, out);
    useNative(wrap(raw));
    // The cloud's address cuts it wrong, as it did for JJ; a file here cuts as FFmpeg does.
    const real = cloudMedia.scriptParts.cut;
    const fromWhere: string[] = [];
    const cut = spyOn(cloudMedia.scriptParts, "cut").mockImplementation(async (source, start, to, out) => {
      fromWhere.push(source.startsWith("http") ? "cloud" : "here");
      if (source.startsWith("http")) throw new Error("The excerpt cut from the footage came out wrong (it runs 29.8 s, not 29.2 s).");
      return real(source, start, to, out);
    });
    const storage = await import("../src/storage.ts");
    const disk = { free: storage.diskHooks.free, total: storage.diskHooks.total };
    try {
      const original = { file: "MartyFile1", source: "drive:MartyFile1", key, name: "MartyBlank.mp4", size: bytes.length };
      // A 1 TB Mac with 50 GB free (JJ's, Nov 19): a copy kept only while it's cut needs 15 GB left after it, not 100.
      storage.diskHooks.free = () => 50e9;
      storage.diskHooks.total = () => 1e12;
      // Two stretches (22–27 s and 250–252 s, each with its 10 s handles): a sixth of the file, cut as excerpts.
      const made = await cloudMedia.driveExcerpts(store.cacheDir(), original, [[22, 27], [250, 252]]);
      // Each starts on its keyframe (from the index), the first tried in the cloud, every cut after it made here.
      expect(made.map((one) => [one.from, one.to])).toEqual([[10, 37], [240, 262]]);
      expect(fromWhere[0]).toBe("cloud");
      expect(fromWhere.filter((where) => where === "here")).toHaveLength(2);
      for (const one of made) expect(mock.cloud.objects.has(one.cloud!.cloud!.original)).toBe(true);
      expect(made[0]!.cloud!.cloud!.source).toBe("drive:MartyFile1#10000-37000");
      // The copy here is gone once they're cut.
      expect(fs.readdirSync(cloudMedia.scratchDir(store.cacheDir()))).toEqual([]);
      // A dropped connection isn't a reason to download a file whole; a file that's gone is the person's.
      expect(cloudMedia.cutsBetterHere(new Error("could not reach Edit's relay: The socket connection was closed unexpectedly"))).toBe(false);
      expect(cloudMedia.cutsBetterHere(new steps.StepTimedOut("Finding the excerpt's keyframe", 120_000, false))).toBe(true);
      expect(cloudMedia.cutsBetterHere(new steps.StepTimedOut("Cutting an excerpt", 600_000, true))).toBe(false);
    } finally {
      storage.diskHooks.free = disk.free;
      storage.diskHooks.total = disk.total;
      cut.mockRestore();
    }
  } finally {
    keyframes.forget();
    cleanup();
  }
}, REAL_FOOTAGE);

test("forExport aborts in-flight ffmpeg sound-copy and excerpt-cut subprocesses immediately on signal abort, and soundCopy bounds hung HTTP reads", async () => {
  const fixture = home("cloud-for-export-cancel");
  const { store, cleanup } = fixture;
  const cache = store.cacheDir();
  const prevSoundStill = cloudMedia.soundCopyTiming.stillMs;
  const prevSoundTimeout = cloudMedia.soundCopyTiming.timeoutMs;
  // Requests by path: each part asks for its own, so a late request from part 1's killed FFmpegs can't count for
  // part 2 (Nov 24, #4's Check: part 2 read 2 requests on GitHub's Mac).
  const requests = new Map<string, number>();
  let sawRequest!: () => void;
  const requested = new Promise<void>((resolve) => { sawRequest = resolve; });
  const server = Bun.serve({
    port: 0,
    fetch: (request) => {
      const path = new URL(request.url).pathname;
      requests.set(path, (requests.get(path) ?? 0) + 1);
      if (path === "/hung.mp4") sawRequest();
      // Hold the socket open forever without answering: reproduces a wedged R2/HTTP read.
      return new Promise<Response>(() => {});
    },
  });
  const hungUrl = `http://127.0.0.1:${server.port}/hung.mp4`;
  const key = "edit/originals/drive/HungFile1/hung.mp4";
  const presign = spyOn(cloud, "presign").mockResolvedValue(hungUrl);
  const head = spyOn(cloud, "head").mockResolvedValue(null);
  try {
    const project = {
      id: "p-hung",
      name: "Hung",
      settings: { width: 1920, height: 1080, fps: 30 },
      media: [
        {
          id: "m1",
          name: "hung.mp4",
          path: "http://127.0.0.1:7700/api/cloud/preview?key=edit%2Fproxies%2Fdrive%2FHungFile1.mp4",
          kind: "video",
          duration: 60,
          width: 1920,
          height: 1080,
          fps: 30,
          has_audio: true,
          cloud: { source: "drive:HungFile1", original: key, proxy: "edit/proxies/drive/HungFile1.mp4", size: 1000 },
        },
      ],
      clips: [{ id: "c1", track: "v1", type: "video", media: "m1", source_in: 0, start: 0, duration: 30 }],
    } as unknown as Project;

    // 1. Aborting forExport kills both in-flight ffmpeg subprocesses (excerpt cut + sound copy) immediately.
    const stop = new AbortController();
    const started = Date.now();
    const prep = cloudMedia.forExport(project, 0, 30, cache, () => stop.signal.aborted, undefined, stop.signal);
    await requested;
    stop.abort();
    await expect(prep).rejects.toThrow("cancelled");
    expect(Date.now() - started).toBeLessThan(10_000);
    // No leftover partial sound or scratch excerpt files.
    const soundDir = `${cache}/cloud/sound/originals/drive/HungFile1`;
    if (fs.existsSync(soundDir)) expect(fs.readdirSync(soundDir)).toEqual([]);
    expect(fs.readdirSync(cloudMedia.scratchDir(cache))).toEqual([]);

    // 2. A hung HTTP sound copy without cancel hits soundCopyTiming.stillMs and does NOT fall back to a second PCM pass.
    cloudMedia.soundCopyTiming.stillMs = 300;
    const stallStart = Date.now();
    expect(await cloudMedia.soundCopy(cache, key, `http://127.0.0.1:${server.port}/stall.mp4`)).toBeNull();
    expect(Date.now() - stallStart).toBeLessThan(10_000);
    // Only the initial stream-copy pass ran (no pcm_s16le retry after a stall).
    expect(requests.get("/stall.mp4")).toBe(1);
    if (fs.existsSync(soundDir)) expect(fs.readdirSync(soundDir)).toEqual([]);

    // 3. Hard duration bound (soundCopyTiming.timeoutMs) stops a slow trickle without retrying PCM.
    cloudMedia.soundCopyTiming.stillMs = 60_000;
    cloudMedia.soundCopyTiming.timeoutMs = 400;
    const timeoutStart = Date.now();
    expect(await cloudMedia.soundCopy(cache, key, `http://127.0.0.1:${server.port}/trickle.mp4`)).toBeNull();
    expect(Date.now() - timeoutStart).toBeLessThan(10_000);
    expect(requests.get("/trickle.mp4")).toBe(1);
    if (fs.existsSync(soundDir)) expect(fs.readdirSync(soundDir)).toEqual([]);
  } finally {
    cloudMedia.soundCopyTiming.stillMs = prevSoundStill;
    cloudMedia.soundCopyTiming.timeoutMs = prevSoundTimeout;
    presign.mockRestore();
    head.mockRestore();
    void server.stop(true);
    cleanup();
  }
});

// Nov 20, JJ's "34-Year-Old Woman": two 100 MB DVR AVIs read in place over his ~1 Mbit/s line (an AVI's index is at its
// end, its reads many) had their length, keyframe and proxy past their time on every try for 19 hours. A container
// other than an MP4 or MOV comes down whole first; one whose length can't be read in place in time comes down then.
test("an AVI is read from a copy downloaded here, and a file whose length the cloud's address can't give in time too", async () => {
  const fixture = home("cloud-avi-here");
  const { store, cleanup } = fixture;
  const tools = await import("../src/tools.ts");
  try {
    const avi = `${fixture.dir}/CH03.avi`;
    await tools.run([
      tools.ffmpeg(), "-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=5:duration=300",
      "-c:v", "mpeg4", "-g", "50", avi,
    ]);
    const mp4 = `${fixture.dir}/Slow.mp4`;
    await tools.run([
      tools.ffmpeg(), "-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=5:duration=300",
      "-c:v", "libx264", "-preset", "ultrafast", "-g", "50", mp4,
    ]);
    const raw = createStub();
    raw.init({ home: fixture.home, cacheDir: `${fixture.home}/cache`, ffmpeg: "ffmpeg", ffprobe: "ffprobe", log: () => {} });
    raw.probe = async () => ({ ...VIDEO, duration: 300 });
    raw.makeCloudProxy = async (source: string, _probe: Probe, out: string) => void fs.copyFileSync(source, out);
    useNative(wrap(raw));
    const read: string[] = [];
    const where = (source: string) => (source.startsWith("http") ? "cloud" : "here");
    const realLength = cloudMedia.scriptParts.durationOf;
    const length = spyOn(cloudMedia.scriptParts, "durationOf").mockImplementation(async (source) => {
      read.push(`length ${where(source)}`);
      // The slow line: the MP4's length doesn't come from the cloud's address in time.
      if (source.startsWith("http") && source.includes("Slow.mp4")) throw new steps.StepTimedOut("Reading the footage's length", 120_000, false);
      return realLength(source);
    });
    const realCut = cloudMedia.scriptParts.cut;
    const cut = spyOn(cloudMedia.scriptParts, "cut").mockImplementation(async (source, start, to, out) => {
      read.push(`cut ${where(source)}`);
      return realCut(source, start, to, out);
    });
    try {
      for (const [file, name, path] of [["DvrFile1", "CH03.avi", avi], ["SlowFile1", "Slow.mp4", mp4]] as const) {
        read.length = 0;
        const bytes = new Uint8Array(fs.readFileSync(path));
        const key = `edit/originals/drive/${file}/${name}`;
        mock.cloud.put(key, bytes);
        const original = { file, source: `drive:${file}`, key, name, size: bytes.length };
        const made = await cloudMedia.driveExcerpts(store.cacheDir(), original, [[22, 27], [250, 252]]);
        expect(made).toHaveLength(2);
        for (const one of made) expect(mock.cloud.objects.has(one.cloud!.cloud!.original)).toBe(true);
        // The AVI is never read in place; the MP4 only for the length that didn't come, then here.
        expect(read).toEqual(name === "CH03.avi" ? ["length here", "cut here", "cut here"] : ["length cloud", "length here", "cut here", "cut here"]);
        // The copy here is gone once they're cut.
        expect(fs.readdirSync(cloudMedia.scratchDir(store.cacheDir())).filter((one) => !one.endsWith(".etag"))).toEqual([]);
      }
      expect(cloudMedia.readsInPlace("MartyBlank.mp4")).toBe(true);
      expect(cloudMedia.readsInPlace("911_CALL_wav.m4a")).toBe(true);
      expect(cloudMedia.readsInPlace("CH03-2022-03-12-09-35-17_09-50-59.avi")).toBe(false);
      expect(cloudMedia.readsInPlace("dashcam.MKV")).toBe(false);
    } finally {
      length.mockRestore();
      cut.mockRestore();
    }
  } finally {
    cleanup();
  }
}, REAL_FOOTAGE);
