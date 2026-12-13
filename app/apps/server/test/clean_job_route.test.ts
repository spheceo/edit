import { expect, test } from "bun:test";
import * as fs from "node:fs";
import { detectFile, prepareOriginals, cleanProjectMedia, cleanThrough, detectProjectMedia, follow, playedUncleaned } from "../src/clean.ts";
import { chunkProgress, get, keyOf } from "../src/jobs.ts";
import * as tools from "../src/tools.ts";
import { buildRouter } from "../src/routes.ts";
import { respond } from "../src/http/server.ts";
import { fixtureHome, write } from "./helpers/home.ts";
import { clip, media } from "./helpers/model.ts";

test("a project clean returns its key before detection ends and keeps the outcome for --wait", async () => {
  const f = fixtureHome("clean-job");
  let finish!: () => void;
  const gate = new Promise<void>((done) => { finish = done; });
  f.native.cleanDetect = async () => {
    await gate;
    return { detections: [{ kind: "logo", id: "logo1", hash: "h", text: "", bbox: [1, 1, 8, 8], frame: [64, 36], pixels: [], spans: [] }], width: 64, height: 36, fps: 30, duration: 1 };
  };
  try {
    const id = f.store.create("Cleaning", { width: 64, height: 36, fps: 30 }).project.id;
    const path = f.dir + "/source.mp4";
    write(path, "");
    await f.store.update(id, "test", (project) => project.media.push(media({ id: "m", name: "source", path, kind: "video", duration: 1 })));
    const router = buildRouter();
    const call = async (route: string, start = false) => {
      const req = new Request(`http://localhost:7700/api/projects/${id}/clean/${route}`, start ? {
        method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ media: "m", keep: ["logo1"] }),
      } : {});
      req.headers.set("host", "localhost:7700");
      return (await respond(f.app, router, req, null))!;
    };
    const started = await (await call("start", true)).json() as { ticket: string };
    expect(started).toMatchObject({ key: "clean:" + id, options: [{ media: "m", options: { keep: ["logo1"] } }] });
    expect(await (await call("status")).json()).toMatchObject({ state: "running", args: { ticket: started.ticket } });
    finish();
    for (let n = 0; n < 100; n++) {
      const job = await (await call("status")).json() as { state: string; args: { items: unknown[] } };
      if (job.state === "done") { expect(job.args.items).toEqual([]); return; }
      await Bun.sleep(5);
    }
    throw new Error("clean did not finish");
  } finally {
    finish();
    f.cleanup();
  }
});

// #61 review: a clean takes hours and cleans only what played as it began. A clip cut in meanwhile, past that, kept
// what it played (no burned-in text brought back), and the footage went again for it, every clip then on the new copy.
test("a clip cut in while its footage is cleaned stays where it was until a second pass cleans it too", async () => {
  const f = fixtureHome("clean-pass");
  try {
    const id = f.store.create("Cleaning", { width: 64, height: 36, fps: 30 }).project.id;
    const path = f.dir + "/source.mp4";
    await tools.run([tools.ffmpeg(), "-y", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=gray:s=64x36:r=30:d=20", "-c:v", "libx264", "-pix_fmt", "yuv420p", path]);
    const track = f.store.get(id)!.project.tracks.find((one) => one.kind === "video")!.id;
    await f.store.update(id, "test", (project) => {
      project.media.push(media({ id: "m", name: "source", path, kind: "video", duration: 20, width: 64, height: 36, fps: 30 }));
      project.clips.push(clip({ id: "a", track, start: 0, duration: 60, type: "video", media: "m", source_in: 1 }));
    });
    const box: [number, number, number, number] = [0, 30, 64, 36];
    f.native.cleanDetect = async () => ({ detections: [{ kind: "subs", id: "subs1", hash: "h", text: "x", bbox: box, frame: [64, 36], pixels: [], spans: [{ start: 0, end: 20, bbox: box }] }], width: 64, height: 36, fps: 30, duration: 20 });
    const asked: unknown[] = [];
    f.native.cleanVideo = async (request: { input: string; output: string; used?: unknown }) => {
      asked.push(request.used);
      // Cut in at 15–17 s while the first pass runs.
      if (asked.length === 1) await f.store.update(id, "test", (project) => project.clips.push(clip({ id: "x", track, start: 100, duration: 60, type: "video", media: "m", source_in: 15 })));
      fs.copyFileSync(request.input, request.output);
      return { output: request.output, width: 64, height: 36, fps: 30, duration: 20, detections: [], stats: { math: 0, texture: 0, smooth: 0, inpaint: 0, kept: 0 }, chunks_total: 4, chunks_reused: 0, chunks_cleaned: 1, chunks_copied: 3 };
    };
    const items = await cleanProjectMedia(f.app, id, { media: "m" });
    expect(asked).toEqual([[[1, 3]], [[1, 3], [15, 17]]]);
    expect(items.map((one) => one.clipsUpdated)).toEqual([1, 2]);
    const project = f.store.get(id)!.project;
    const copy = project.media.find((one) => one.id === items[1]!.cleanedMediaId)!;
    expect(project.clips.filter((one) => one.type === "video").map((one) => (one as { media: string }).media)).toEqual([copy.id, copy.id]);
    expect(copy.cleaned_ranges).toEqual([[0, 5], [13, 19]]);
    expect(project.media.some((one) => one.id === items[0]!.cleanedMediaId)).toBe(false);
    // Where the copy isn't clean, the original's subtitles are still there.
    expect(cleanThrough(copy, 2, 3)).toBe(true);
    expect(cleanThrough(copy, 8, 9)).toBe(false);
  } finally {
    f.cleanup();
  }
}, 60_000);



test("a second project clean queues behind the first, then runs in order with the first outcome kept (#168)", async () => {
  const f = fixtureHome("clean-queue");
  try {
    const id = f.store.create("Cleaning", { width: 64, height: 36, fps: 30 }).project.id;
    const path = f.dir + "/source.mp4";
    await tools.run([tools.ffmpeg(), "-y", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=gray:s=64x36:r=30:d=4", "-c:v", "libx264", "-pix_fmt", "yuv420p", path]);
    const track = f.store.get(id)!.project.tracks.find((one) => one.kind === "video")!.id;
    await f.store.update(id, "test", (project) => {
      project.media.push(media({ id: "m", name: "source", path, kind: "video", duration: 4, width: 64, height: 36, fps: 30 }));
      project.clips.push(clip({ id: "a", track, start: 0, duration: 30, type: "video", media: "m", source_in: 1 }));
    });
    const box: [number, number, number, number] = [0, 30, 64, 36];
    f.native.cleanDetect = async () => ({ detections: [{ kind: "subs", id: "subs1", hash: "h", text: "x", bbox: box, frame: [64, 36], pixels: [], spans: [{ start: 0, end: 4, bbox: box }] }], width: 64, height: 36, fps: 30, duration: 4 });
    let releaseFirst!: () => void;
    const gate = new Promise<void>((done) => { releaseFirst = done; });
    const calls: string[] = [];
    f.native.cleanVideo = async (request: { input: string; output: string }) => {
      calls.push(request.output);
      if (calls.length === 1) await gate;
      fs.copyFileSync(request.input, request.output);
      return { output: request.output, width: 64, height: 36, fps: 30, duration: 4, detections: [], stats: { math: 0, texture: 0, smooth: 1, inpaint: 0, kept: 0 }, chunks_total: 1, chunks_reused: 0, chunks_cleaned: 1, chunks_copied: 0 };
    };
    const router = buildRouter();
    const start = async (body: Record<string, unknown>) => {
      const req = new Request(`http://localhost:7700/api/projects/${id}/clean/start`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
      req.headers.set("host", "localhost:7700");
      return (await respond(f.app, router, req, null))!;
    };
    const first = await (await start({ media: "m" })).json() as { ticket: string };
    const second = await (await start({ media: "m", method: "smooth" })).json() as { ticket: string; queued?: boolean };
    expect(second.queued).toBe(true);
    expect(second.ticket).not.toBe(first.ticket);
    const key = keyOf("clean", id);
    expect(get(f.home, key)?.args.queue).toMatchObject([{ ticket: second.ticket }]);
    expect(get(f.home, key)?.step).toContain("1 queued clean");
    releaseFirst();
    for (let n = 0; n < 200; n++) {
      const row = get(f.home, key);
      if (row?.state === "done" && row.args.ticket === second.ticket) break;
      await Bun.sleep(5);
    }
    const done = get(f.home, key);
    expect(done?.args.ticket).toBe(second.ticket);
    expect(done?.args.queue).toEqual([]);
    expect((done?.args.ended as { ticket?: string }[] | undefined)?.map((one) => one.ticket)).toEqual([first.ticket]);
    expect(calls).toHaveLength(2);
  } finally {
    f.cleanup();
  }
}, 60_000);

test("clean detect has its own clean:<project>:detect job row with file progress (#98)", async () => {
  const f = fixtureHome("clean-detect-job");
  let release!: () => void;
  const gate = new Promise<void>((done) => {
    release = done;
  });
  f.native.cleanDetect = async (_path: string, _jobKey?: string | null, onProgress?: ((progress: number) => void) | null) => {
    onProgress?.(0.4);
    await gate;
    return { detections: [], width: 64, height: 36, fps: 30, duration: 1 };
  };
  try {
    const id = f.store.create("Detecting", { width: 64, height: 36, fps: 30 }).project.id;
    const path = `${f.dir}/source.mp4`;
    write(path, "");
    await f.store.update(id, "test", (project) => {
      project.media.push(media({ id: "m", name: "source", path, kind: "video", duration: 1 }));
      project.clips.push(clip({ id: "a", track: "v1", start: 0, duration: 30, type: "video", media: "m" }));
    });
    const running = detectProjectMedia(f.app, id, { media: "m", force: true });
    const key = keyOf("clean", id, "detect");
    for (let n = 0; n < 100 && (get(f.home, key)?.step !== "detecting file 1 of 1: source" || get(f.home, key)?.args.fraction !== 0.4); n++) await Bun.sleep(2);
    const row = get(f.home, key);
    expect(row?.state).toBe("running");
    expect(row?.step).toBe("detecting file 1 of 1: source");
    expect(row?.args.fraction).toBe(0.4);
    release();
    await running;
    const done = get(f.home, key);
    expect(done?.state).toBe("done");
    expect(done?.step).toBe("detected in 1 file");
    expect(done?.args.percent).toBe(100);
  } finally {
    release();
    f.cleanup();
  }
});

test("a clean's time left counts the copies after its cleaning and starts from its first chunk, not before", () => {
  const job = (args: Record<string, unknown>) => chunkProgress({ state: "running", args }, 100_000);
  // Every chunk to clean is done, its copies not: not 0 time left.
  const all = job({ fraction: 0.9, chunks_done: 179, chunks_total: 179, chunks_since_ms: 10_000, chunks_from: 0 })!;
  expect(all.chunks).toEqual({ done: 179, total: 179 });
  expect(all.eta_s).toBe(10);
  // Too little done to measure a rate yet.
  expect(job({ fraction: 0.01, chunks_since_ms: 90_000, chunks_from: 0 })!.eta_s).toBeUndefined();
  // An addon before #61: a bare fraction, still a time left.
  expect(job({ fraction: 0.5, chunks_since_ms: 50_000, chunks_from: 0 })!).toEqual({ fraction: 0.5, eta_s: 50 });
  // Source seconds a wall second, beside the ETA: 90 s of footage half cleaned in 50 s is 0.9× realtime.
  expect(job({ fraction: 0.5, media_seconds: 90, chunks_since_ms: 50_000, chunks_from: 0 })!).toEqual({ fraction: 0.5, eta_s: 50, speed_x: 0.9 });
  // A multi-file clean's time left counts the files after this one (#123: not the current file's minute read as the whole job's).
  const many = job({ fraction: 0.5, file_index: 2, file_count: 10, chunks_since_ms: 50_000, chunks_from: 0 })!;
  expect(many.files).toEqual({ index: 2, count: 10 });
  expect(many.eta_s).toBe(850);
  // A finished or failed clean says nothing of chunks.
  expect(chunkProgress({ state: "failed", args: { fraction: 0.3, chunks_since_ms: 0 } })!.eta_s).toBeUndefined();
});


test("footage played past its clean waits out the agent turn still editing, then cleans by itself (#148)", async () => {
  const f = fixtureHome("clean-follow-turn");
  f.native.cleanDetect = async () => ({ detections: [], width: 64, height: 36, fps: 30, duration: 1 });
  try {
    const id = f.store.create("Cleaning", { width: 64, height: 36, fps: 30 }).project.id;
    const path = f.dir + "/source.mp4";
    write(path, "");
    const track = f.store.get(id)!.project.tracks.find((one) => one.kind === "video")!.id;
    await f.store.update(id, "test", (project) => {
      project.media.push(
        media({ id: "m", name: "source", path, kind: "video", duration: 20, width: 64, height: 36, fps: 30 }),
        media({ id: "c", name: "source clean", path, kind: "video", duration: 20, width: 64, height: 36, fps: 30, cleaned_from: "m", cleaned_ranges: [[0, 12]] }),
      );
      project.clips.push(clip({ id: "a", track, start: 0, duration: 60, type: "video", media: "c", source_in: 11 }));
    });
    follow(f.app, 20);
    let running = true;
    const agents = f.app.agents as unknown as { runningProjects: () => string[] };
    const before = agents.runningProjects;
    agents.runningProjects = () => (running ? [id] : []);
    try {
      await f.store.update(id, "agent", (project) => {
        project.clips[0]!.start = 1;
      });
      await Bun.sleep(75);
      expect(get(f.store.home, keyOf("clean", id))).toBeUndefined();
      running = false;
      for (let n = 0; n < 100 && get(f.store.home, keyOf("clean", id)) === undefined; n++) await Bun.sleep(5);
      expect(get(f.store.home, keyOf("clean", id))).toBeDefined();
    } finally {
      running = false;
      agents.runningProjects = before;
    }
  } finally {
    f.cleanup();
  }
});

test("footage played past where its clean covered, or cut in from its original since, is found to clean again", () => {
  const project = {
    settings: { fps: 30 },
    media: [{ id: "m" }, { id: "c", cleaned_from: "m", cleaned_ranges: [[0, 12]] }, { id: "n" }, { id: "d", cleaned_from: "n" }],
    clips: [
      clip({ id: "a", track: "v", start: 0, duration: 60, type: "video", media: "c", source_in: 1 }),
      clip({ id: "w", track: "v", start: 60, duration: 60, type: "video", media: "d", source_in: 500 }),
    ],
  } as unknown as Parameters<typeof playedUncleaned>[0];
  expect(playedUncleaned(project)).toEqual([]);
  project.clips.push(clip({ id: "b", track: "v", start: 120, duration: 60, type: "video", media: "c", source_in: 11 }));
  expect(playedUncleaned(project)).toEqual(["m"]);
  project.clips.splice(2, 1, clip({ id: "o", track: "v", start: 120, duration: 60, type: "video", media: "m", source_in: 1 }));
  expect(playedUncleaned(project)).toEqual(["m"]);
});

test("scheduled edits scan only local originals and share in-flight work with the agent", async () => {
  const f = fixtureHome("prepare-originals");
  const path = f.dir + "/source.mp4";
  write(path, "");
  const entered = Promise.withResolvers<void>();
  const release = Promise.withResolvers<void>();
  const seen: string[] = [];
  f.native.cleanDetect = async (file: string) => {
    seen.push(file);
    entered.resolve();
    await release.promise;
    return { detections: [], width: 64, height: 36, fps: 30, duration: 1 };
  };
  try {
    await prepareOriginals([path], () => true);
    expect(seen).toEqual([]);
    const warm = prepareOriginals([path + ".missing", path, path], () => false);
    await entered.promise;
    const requested = detectFile(path);
    release.resolve();
    await warm;
    expect((await requested).width).toBe(64);
    expect(seen).toEqual([path]);
  } finally {
    release.resolve();
    f.cleanup();
  }
});
