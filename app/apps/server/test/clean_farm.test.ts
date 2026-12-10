// `edit clean --on <machine> | --anywhere` (#61, clean_farm.ts): the clean sent to the farm as a `clean` task with
// each footage's options and the stretches it plays, followed as the project's clean job (its progress, its chunks,
// where it runs) and imported here as it ends, only the clips it's clean through moved onto it; on the farm, the
// original cleaned where it plays with sw-x264 chunks and put up; and the CLI's words for both. Convex's side (the
// task kind, its placing and claiming) is tested in the accounts repo (test/farm.test.ts).

import { afterEach, expect, spyOn, test } from "bun:test";
import * as fs from "node:fs";

import { chunksOf, cleanOnFarm, farmCleanHooks, timing, type FarmCleaned } from "../src/clean_farm.ts";
import { run as cleanCli, startedLine, statusLine } from "../src/cli_clean.ts";
import type { Backend } from "../src/farm/backend.ts";
import { backendFor } from "../src/farm/routes.ts";
import type { Claimed, TaskIo } from "../src/farm/worker.ts";
import { respond } from "../src/http/server.ts";
import * as jobs from "../src/jobs.ts";
import { buildRouter } from "../src/routes.ts";
import * as seams from "../src/seams.ts";
import * as tools from "../src/tools.ts";
import { fixtureHome } from "./helpers/home.ts";
import { clip, media } from "./helpers/model.ts";

const restore: (() => void)[] = [];
afterEach(() => {
  for (const one of restore.splice(0).reverse()) one();
});

/** A stand-in for Convex's farm: `create` answers placed on studio, `task` is watched and told by the test. */
function fakeFarm() {
  const calls: { name: string; args: Record<string, unknown> }[] = [];
  let tell: ((value: unknown) => void) | null = null;
  const backend = {
    query: async () => null,
    mutation: async (name: string, args: Record<string, unknown>) => {
      calls.push({ name, args });
      return name === "create" ? { taskId: String(args.taskId), shortId: String(args.shortId), state: "placed", machine: "studio", why: null } : { ok: true };
    },
    watch: (name: string, args: Record<string, unknown>, onValue: (value: unknown) => void) => {
      calls.push({ name: `watch:${name}`, args });
      tell = onValue;
      return () => (tell = null);
    },
  } as unknown as Backend;
  return { backend, calls, task: (row: Record<string, unknown>) => tell?.({ progress: 0, step: null, machine: null, why: null, error: null, result: null, ...row }), watching: () => tell !== null };
}

const stats = { math: 0, texture: 1, smooth: 0, inpaint: 2, kept: 0 };

async function grayClip(path: string, seconds: number): Promise<void> {
  await tools.run([tools.ffmpeg(), "-y", "-loglevel", "error", "-f", "lavfi", "-i", `color=c=gray:s=64x36:r=30:d=${seconds}`, "-c:v", "libx264", "-pix_fmt", "yuv420p", path]);
}

const until = async (what: () => boolean, ms = 10_000) => {
  const began = Date.now();
  // Ends when `what` holds, or fails the test after `ms`.
  while (!what()) {
    if (Date.now() - began > ms) throw new Error("waited too long");
    await Bun.sleep(5);
  }
};

test("--anywhere: a clean task with each footage's options and played stretches, followed as the clean job, imported here as it ends", async () => {
  const f = fixtureHome("clean-farm");
  const before = process.env.EDIT_RELAY_URL;
  delete process.env.EDIT_RELAY_URL;
  restore.push(() => (before === undefined ? delete process.env.EDIT_RELAY_URL : (process.env.EDIT_RELAY_URL = before)));
  const farm = fakeFarm();
  const made = backendFor.make;
  backendFor.make = () => farm.backend;
  restore.push(() => (backendFor.make = made));
  const synced = spyOn(seams.cloudProjects, "synced").mockReturnValue({ rev: 1, dirty: false });
  restore.push(() => synced.mockRestore());
  restore.push(f.cleanup);
  const id = f.store.create("Cleaning", { width: 64, height: 36, fps: 30 }).project.id;
  const path = f.dir + "/source.mp4";
  await grayClip(path, 20);
  const track = f.store.get(id)!.project.tracks.find((one) => one.kind === "video")!.id;
  await f.store.update(id, "test", (project) => {
    project.media.push(media({ id: "m", name: "source", path, kind: "video", duration: 20, width: 64, height: 36, fps: 30, cloud: { source: "sha256:aa", original: "edit/originals/sha256/aa/source.mp4", proxy: "edit/proxies/aa.mp4", size: 5_000_000 } }));
    project.clips.push(clip({ id: "a", track, start: 0, duration: 60, type: "video", media: "m", source_in: 1 }));
    project.clips.push(clip({ id: "b", track, start: 100, duration: 60, type: "video", media: "m", source_in: 10 }));
  });
  // What a clean here does for the clip cut in while the farm cleaned (it goes again for it, here).
  const box: [number, number, number, number] = [0, 30, 64, 36];
  f.native.cleanDetect = async () => ({ detections: [{ kind: "subs", id: "subs1", hash: "h", text: "x", bbox: box, frame: [64, 36], pixels: [], spans: [{ start: 0, end: 20, bbox: box }] }], width: 64, height: 36, fps: 30, duration: 20 });
  const again: unknown[] = [];
  f.native.cleanVideo = async (request: { input: string; output: string; used?: unknown }) => {
    again.push(request.used);
    fs.copyFileSync(request.input, request.output);
    return { output: request.output, width: 64, height: 36, fps: 30, duration: 20, detections: [], stats, chunks_total: 4, chunks_reused: 0, chunks_cleaned: 1, chunks_copied: 3 };
  };

  const router = buildRouter();
  const call = async (route: string, body?: unknown) => {
    const req = new Request(`http://localhost:7700/api/projects/${id}/clean/${route}`, body === undefined ? {} : { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
    req.headers.set("host", "localhost:7700");
    return (await respond(f.app, router, req, null))!;
  };
  const started = (await (await call("start", { media: "m", method: "inpaint", anywhere: true })).json()) as { key: string; ticket: string; task: { shortId: string; state: string; machine: string | null; why: string | null } };
  expect(started).toMatchObject({ key: "clean:" + id, task: { machine: "studio" }, options: [{ media: "m", options: { method: "inpaint" } }] });
  expect(startedLine(started)).toContain(`on the farm as ${started.task.shortId}: on studio`);

  // Sent as a clean: sw-x264, its options, the stretches its clips play now, and what placing it counts.
  const create = farm.calls.find((one) => one.name === "create")!.args;
  expect(create).toMatchObject({ kind: "clean", projectId: id, what: "Clean", encoder: "sw-x264", estimates: { seconds: 4, footageBytes: 5_000_000 } });
  expect(create.pinned).toBeUndefined();
  expect(JSON.parse(String(create.args))).toMatchObject({ items: [{ media: "m", options: { method: "inpaint" }, used: [[1, 3], [10, 12]] }] });
  expect(farm.watching()).toBe(true);

  // Its progress, as a clean here shows it: share done, chunks, where it runs.
  farm.task({ state: "running", progress: 0.4, step: "3 of 8 chunks", machine: "studio" });
  const going = (await (await call("status")).json()) as Parameters<typeof statusLine>[0];
  expect(going).toMatchObject({ state: "running", chunks: { done: 3, total: 8 }, args: { ticket: started.ticket, percent: 40, machine: "studio" } });
  expect(statusLine(going)).toBe("40% · 3 of 8 chunks · on studio");
  // A second clean of the project waits behind this one, in order, instead of being refused (#168).
  const queued = await call("start", { media: "m", anywhere: true });
  expect(queued.status).toBe(200);
  expect(await queued.json()).toMatchObject({ key: started.key, queued: true });
  expect(jobs.get(f.home, started.key)?.args.queue).toHaveLength(1);
  // This test's farm run ends below: take its queued ask back off so the first run's outcome is what's read here.
  jobs.patch(f.home, started.key, { queue: [] });

  // A clip cut in past what it cleans, while it runs: it stays on the original, and is cleaned again here.
  await f.store.update(id, "test", (project) => project.clips.push(clip({ id: "c", track, start: 200, duration: 60, type: "video", media: "m", source_in: 15 })));
  const cleaned: FarmCleaned = {
    media: "m",
    name: "source",
    made: { name: "source (cleaned x).mp4", probe: { kind: "video", duration: 20, width: 64, height: 36, fps: 30, has_audio: false } as never, cloud: { source: "sha256:bb", original: "edit/originals/sha256/bb/source (cleaned x).mp4", proxy: "edit/proxies/bb.mp4", size: 4_000_000 } },
    used: [[1, 3], [10, 12]],
    stats,
    chunksTotal: 8,
    chunksReused: 1,
    chunksCleaned: 4,
    chunksCopied: 3,
    chunksUnused: 0,
    encoder: "sw-x264",
  };
  timing.againMs = 50;
  restore.push(() => (timing.againMs = 60_000));
  farm.task({ state: "done", progress: 1, machine: "studio", result: JSON.stringify({ items: [cleaned] }) });
  await until(() => jobs.get(f.home, started.key)?.state === "done");
  expect(farm.watching()).toBe(false);
  const done = jobs.get(f.home, started.key)!;
  expect(done.args).toMatchObject({ ticket: started.ticket, items: [{ originalMediaId: "m", name: "source", clipsUpdated: 2, chunksCleaned: 4, encoder: "sw-x264" }] });
  const project = f.store.get(id)!.project;
  const copy = project.media.find((one) => one.cloud?.source === "sha256:bb")!;
  expect(copy).toMatchObject({ cleaned_from: "m", cleaned_ranges: [[0, 5], [8, 14]], cloud: { proxy: "edit/proxies/bb.mp4" } });
  expect(copy.path).toContain(encodeURIComponent("edit/proxies/bb.mp4"));
  const on = (clipId: string) => (project.clips.find((one) => one.id === clipId) as { media: string }).media;
  expect([on("a"), on("b"), on("c")]).toEqual([copy.id, copy.id, "m"]);
  expect(again).toHaveLength(0);
  // The clip cut in meanwhile: its footage goes again here, for the stretch the farm's copy didn't cover.
  await until(() => again.length > 0);
  expect(again[0]).toEqual([[1, 3], [10, 12], [15, 17]]);
  await until(() => !jobs.owned(f.home, started.key));
});

test("a farm clean failed or cancelled there fails the clean job with its reason; the job's cancel cancels the task", async () => {
  const f = fixtureHome("clean-farm-fail");
  restore.push(f.cleanup);
  const before = process.env.EDIT_RELAY_URL;
  delete process.env.EDIT_RELAY_URL;
  restore.push(() => (before === undefined ? delete process.env.EDIT_RELAY_URL : (process.env.EDIT_RELAY_URL = before)));
  const farm = fakeFarm();
  const made = backendFor.make;
  backendFor.make = () => farm.backend;
  restore.push(() => (backendFor.make = made));
  const synced = spyOn(seams.cloudProjects, "synced").mockReturnValue({ rev: 1, dirty: false });
  restore.push(() => synced.mockRestore());
  const id = f.store.create("Cleaning", { width: 64, height: 36, fps: 30 }).project.id;
  const track = f.store.get(id)!.project.tracks.find((one) => one.kind === "video")!.id;
  await f.store.update(id, "test", (project) => {
    project.media.push(media({ id: "m", name: "source", path: f.dir + "/source.mp4", kind: "video", duration: 20 }));
    project.clips.push(clip({ id: "a", track, start: 0, duration: 60, type: "video", media: "m", source_in: 1 }));
  });
  const { sendClean } = await import("../src/clean_farm.ts");
  await sendClean(f.app, id, "t1", [{ media: "m", options: { method: "auto" } }], undefined, { on: "studio" });
  expect(farm.calls.find((one) => one.name === "create")!.args).toMatchObject({ kind: "clean", pinned: "studio" });
  const key = jobs.keyOf("clean", id);
  farm.task({ state: "failed", error: "The clean failed on studio: out of memory." });
  expect(jobs.get(f.home, key)).toMatchObject({ state: "failed", error: "The clean failed on studio: out of memory." });

  await sendClean(f.app, id, "t2", [{ media: "m", options: { method: "auto" } }], undefined, { anywhere: true });
  expect(jobs.cancelShown(f.app, key)).not.toBe(null);
  await until(() => farm.calls.some((one) => one.name === "cancel"));
  farm.task({ state: "cancelled", error: "Cancelled by Sphe." });
  expect(jobs.get(f.home, key)).toMatchObject({ state: "failed", error: "Cancelled by Sphe." });

  // On this machine, by name: a clean here, never a task.
  const { createTask } = await import("../src/farm/routes.ts");
  await expect(createTask(f.app, farm.backend, { kind: "clean", project: id, on: f.app.machine, clean: { items: [{ media: "m", options: {} }] } })).rejects.toThrow(/only with --on/);
  await expect(createTask(f.app, farm.backend, { kind: "clean", project: id, anywhere: true })).rejects.toThrow(/Say which footage/);
});

test("on the farm: the original cleaned only where it plays, in sw-x264 chunks, put up, and handed back; its copy here removed", async () => {
  const f = fixtureHome("clean-farm-worker");
  restore.push(f.cleanup);
  const id = f.store.create("Cleaning", { width: 64, height: 36, fps: 30 }).project.id;
  const path = f.dir + "/source.mp4";
  await grayClip(path, 20);
  await f.store.update(id, "test", (project) => project.media.push(media({ id: "m", name: "source", path, kind: "video", duration: 20, width: 64, height: 36, fps: 30 })));
  const box: [number, number, number, number] = [0, 30, 64, 36];
  f.native.cleanDetect = async () => ({ detections: [{ kind: "logo", id: "logo1", hash: "h", text: "", bbox: box, frame: [64, 36], pixels: [], spans: [] }], width: 64, height: 36, fps: 30, duration: 20 });
  const asked: { encoder?: string | null; used?: unknown; options: unknown; output: string }[] = [];
  f.native.cleanVideo = async (request: { input: string; output: string; encoder?: string | null; used?: unknown; options: unknown }, _key?: string | null, progress?: ((p: [number, number, number] | number) => void) | null) => {
    asked.push(request);
    progress?.([0.5, 2, 4]);
    fs.copyFileSync(request.input, request.output);
    return { output: request.output, width: 64, height: 36, fps: 30, duration: 20, detections: [], stats, chunks_total: 6, chunks_reused: 1, chunks_cleaned: 3, chunks_copied: 2, chunks_unused: 1, encoder: "sw-x264" };
  };
  const uploads: string[] = [];
  const upload = farmCleanHooks.upload;
  farmCleanHooks.upload = async (_cache, file, probe, name) => {
    uploads.push(file);
    expect(fs.existsSync(file)).toBe(true);
    return { path: "http://127.0.0.1:7700/api/cloud/preview?key=x", name, probe, cloud: { source: "sha256:cc", original: `edit/originals/sha256/cc/${name}`, proxy: "edit/proxies/cc.mp4", size: 10 } };
  };
  restore.push(() => (farmCleanHooks.upload = upload));
  const steps: string[] = [];
  const io: TaskIo = { signal: new AbortController().signal, progress: (fraction, step) => steps.push(`${Math.round(fraction * 100)}% ${step ?? ""}`), log: () => {}, waiting: () => {} };
  const task = { taskId: "T", shortId: "abcde", owner: "sphe", kind: "clean", projectId: id, what: "Clean", args: JSON.stringify({ items: [{ media: "m", options: { method: "inpaint", only: [], keep: [] }, used: [[1, 3]] }], chunkSeconds: 10 }), needs: "heavy", estimates: { seconds: 2, memoryBytes: 0, footageBytes: 0 } } as Claimed;
  const out = await cleanOnFarm(f.app, task, io);
  expect(asked).toHaveLength(1);
  expect(asked[0]).toMatchObject({ encoder: "sw-x264", used: [[1, 3]], options: { method: "inpaint" }, chunk_seconds: 10 });
  expect(steps).toContain("45% 2 of 4 chunks");
  expect(steps.some((one) => one.endsWith("putting it up"))).toBe(true);
  expect(out.items).toHaveLength(1);
  expect(out.items[0]).toMatchObject({ media: "m", name: "source", used: [[1, 3]], chunksCleaned: 3, chunksUnused: 1, encoder: "sw-x264", made: { cloud: { source: "sha256:cc" } } });
  expect(out.items[0]!.made.name).toMatch(/^source \(cleaned [a-z0-9]+\)\.mp4$/);
  // Its own copy goes once it's up; what it hands back fits a task's result.
  expect(fs.existsSync(uploads[0]!)).toBe(false);
  expect(JSON.stringify(out).length).toBeLessThan(16_000);
  // Gone from the project meanwhile: not tried again anywhere.
  const gone = { ...task, args: JSON.stringify({ items: [{ media: "zz", options: {} }] }) };
  await expect(cleanOnFarm(f.app, gone, io)).rejects.toThrow(/isn't in the project/);
  expect(chunksOf("12 of 40 chunks")).toEqual({ done: 12, total: 40 });
  expect(chunksOf("putting it up")).toBe(null);
});

test("edit clean --on/--anywhere: only for a project's remove, and one of them", async () => {
  await expect(cleanCli(["remove", "proj", "--on", "studio", "--anywhere"])).rejects.toThrow(/give one of them/);
  await expect(cleanCli(["detect", "proj", "--anywhere"])).rejects.toThrow(/for removing overlays from a project/);
  await expect(cleanCli(["remove", "proj", "--on"])).rejects.toThrow(/--on requires a value/);
  // A clean here says nothing of a machine.
  expect(statusLine({ state: "running", args: { percent: 12 }, chunks: { done: 1, total: 9 }, eta_s: 300 })).toBe("12% · 1 of 9 chunks · about 5 min left");
  expect(statusLine({ state: "running", args: { percent: 0, task: "T", machine: null, why: "Waiting: studio is on battery." } })).toBe("0% · Waiting: studio is on battery.");
});
