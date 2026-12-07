// The agent's clean is a job (#90): clean_footage answers at once with the job when the clean runs long, `wait`
// follows it to its results, another ask replaces it (its row says why, never overwritten by the run it replaced), and
// what's asked is saved as it starts. A clip put back on the original stays there through later cleans and the
// background follow-up, and the script audit counts a cleaned copy as its original (#91). A hand box can be marked as
// subtitles (#70). The engine's side of #75/#90 (a chunk whose encoder fails goes again with fewer at once) is
// edit-engine's `chunks_whose_encoder_is_refused_go_again_with_fewer_at_once`.

import { afterEach, expect, test } from "bun:test";
import * as fs from "node:fs";

import { adoptCleaned, cleanProjectMedia, parseCustomRegionSpec, playedUncleaned, readState, statePathOf } from "../src/clean.ts";
import { cleanTiming } from "../src/clean_tools.ts";
import { regionsFromFile } from "../src/cli_clean.ts";
import { offScript } from "../src/edit_review.ts";
import * as events from "../src/events.ts";
import * as jobs from "../src/jobs.ts";
import { handlerFor } from "../src/mcp/registry.ts";
import { registerEditingTools } from "../src/edit_tools.ts";
import type { CleanRequest } from "../src/native/index.ts";
import { join } from "../src/paths.ts";
import * as progress from "../src/progress.ts";
import * as tools from "../src/tools.ts";
import { fixtureHome } from "./helpers/home.ts";
import { clip, media } from "./helpers/model.ts";
import "../src/clean_tools.ts";

registerEditingTools();

afterEach(() => {
  cleanTiming.quickMs = 60_000;
  progress.reset();
});

const stats = { math: 0, texture: 0, smooth: 1, inpaint: 0, kept: 0 };
const done = (request: CleanRequest) => {
  fs.copyFileSync(request.input, request.output);
  return { output: request.output, width: 64, height: 36, fps: 30, duration: 10, detections: [], stats, chunks_total: 2, chunks_reused: 0, chunks_cleaned: 2, chunks_copied: 0 };
};

async function project(f: ReturnType<typeof fixtureHome>): Promise<string> {
  const id = f.store.create("Cleaning", { width: 64, height: 36, fps: 30 }).project.id;
  const path = join(f.dir, "source.mp4");
  await tools.run([tools.ffmpeg(), "-y", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=gray:s=64x36:r=30:d=10", "-c:v", "libx264", "-pix_fmt", "yuv420p", path]);
  await f.store.update(id, "test", (p) => {
    p.media.push(media({ id: "m", name: "source.mp4", path, kind: "video", duration: 10, width: 64, height: 36, fps: 30 }));
    p.clips.push(clip({ id: "a", track: "v1", start: 0, duration: 90, type: "video", media: "m", source_in: 0 }));
    p.clips.push(clip({ id: "b", track: "v1", start: 90, duration: 90, type: "video", media: "m", source_in: 5 }));
  });
  return id;
}

const until = async (what: () => boolean, ms = 10_000) => {
  const began = Date.now();
  // Ends when `what` holds, or fails the test after `ms`.
  while (!what()) {
    if (Date.now() - began > ms) throw new Error("waited too long");
    await Bun.sleep(5);
  }
};

const call = async (name: string, projectId: string, args: Record<string, unknown>, app: unknown) => {
  const content = await handlerFor(name)!.handler({ app, projectId, args } as never);
  return (content as { text: string }[]).map((one) => one.text).join("\n");
};

test("a long clean_footage answers with its job; a new ask replaces it, says why, and saves what it asked as it starts", async () => {
  const f = fixtureHome("clean-footage-jobs");
  try {
    const id = await project(f);
    // Clean state is kept as with the addon (only the stub keeps none).
    (f.native as { stub?: boolean }).stub = false;
    f.native.cleanDetect = async () => ({ detections: [], width: 64, height: 36, fps: 30, duration: 10 });
    const asked: CleanRequest[] = [];
    const pending: { reject: (error: Error) => void; resolve: () => void }[] = [];
    f.native.cleanVideo = async (request: CleanRequest) => {
      asked.push(request);
      await new Promise<void>((resolve, reject) => pending.push({ resolve, reject }));
      return done(request);
    };
    // The engine stops a run as it's cancelled.
    f.native.cleanCancel = () => {
      for (const one of pending.splice(0)) one.reject(new Error("cancelled"));
      return true;
    };
    cleanTiming.quickMs = 50;
    const key = jobs.keyOf("clean", id);

    const first = JSON.parse(await call("clean_footage", id, { media: "m", reset: true, add: ["0.1,0.7,0.5,0.9@1-3=inpaint"] }, f.app));
    expect(first.running).toBe(key);
    expect(first.now).toContain("cleaning file 1 of 1");
    // `wait` follows it.
    expect(progress.summary(id, ["clean"])).toContain("footage cleaning");
    // The same ask joins it.
    const same = JSON.parse(await call("clean_footage", id, { media: "m", reset: true, add: ["0.1,0.7,0.5,0.9@1-3=inpaint"] }, f.app));
    expect(same.note).toContain("joined");
    expect(asked.length).toBe(1);
    const firstRun = jobs.get(f.home, key)!.args.run;

    // A reset with another box: the first run is cancelled and says why; this one owns the row.
    const second = JSON.parse(await call("clean_footage", id, { media: "m", reset: true, add: ["0.2,0.7,0.6,0.9@1-3=smooth"] }, f.app));
    expect(second.note).toContain("replaced");
    await until(() => asked.length === 2);
    const row = jobs.get(f.home, key)!;
    expect(row.args.run).not.toBe(firstRun);
    expect(row.state).toBe("running");
    // What it asked is saved now, before it ends: a call after a cut-off reset merges with this, not the pass before.
    const saved = readState(statePathOf(f.app, f.store.get(id)!.project.media.find((one) => one.id === "m")!))!.options!;
    expect(saved.custom_regions).toEqual([{ bbox: [0.2, 0.7, 0.6, 0.9], start: 1, end: 3, method: "smooth" }]);
    expect(asked[1]!.options.custom_regions).toEqual(saved.custom_regions);

    // It ends: `wait` says so with its results.
    pending.shift()!.resolve();
    const waited = await call("wait", id, { for: ["clean"], at_most: 10 }, f.app);
    expect(waited).toStartWith("done");
    expect(waited).toContain('"originalMediaId":"m"');
    expect(jobs.get(f.home, key)!.state).toBe("done");
  } finally {
    f.cleanup();
  }
}, 30_000);

test("a run replaced under the same key never settles the newer run's row, and a cancel says its cause", async () => {
  const f = fixtureHome("clean-footage-cause");
  try {
    const id = await project(f);
    f.native.cleanDetect = async () => ({ detections: [], width: 64, height: 36, fps: 30, duration: 10 });
    const pending: { reject: (error: Error) => void }[] = [];
    f.native.cleanVideo = async () => await new Promise((_, reject) => pending.push({ reject }));
    f.native.cleanCancel = () => {
      for (const one of pending.splice(0)) one.reject(new Error("cancelled"));
      return true;
    };
    cleanTiming.quickMs = 20;
    const key = jobs.keyOf("clean", id);
    await call("clean_footage", id, { media: "m", add: ["0.1,0.7,0.5,0.9@1-3"] }, f.app);
    await until(() => pending.length === 1);
    // A person's Stop: its row says it was stopped, not a bare "cancelled".
    jobs.cancelShown(f.app, key);
    await until(() => jobs.get(f.home, key)?.state === "failed");
    expect(jobs.get(f.home, key)!.error).toBe("cancelled: stopped");

    // Two runs of the same footage (the CLI's beside the background follow-up): the second takes the row and stops
    // the first, whose end no longer writes "failed" over the second's row.
    const box = { bbox: [0.1, 0.7, 0.5, 0.9] as [number, number, number, number], start: 1, end: 3 };
    const one = cleanProjectMedia(f.app, id, { media: "m", add: [box] }).catch((error: unknown) => String(error));
    await until(() => pending.length === 1);
    const two = cleanProjectMedia(f.app, id, { media: "m", add: [box] });
    expect(await one).toContain("cancelled");
    await until(() => pending.length === 1);
    expect(jobs.get(f.home, key)!.state).toBe("running");
    f.native.cleanCancel(key);
    await two.catch(() => {});
  } finally {
    f.cleanup();
  }
}, 30_000);

test("a clip put back on the original after a clean stays there through the next clean and the follow-up (#91)", async () => {
  const f = fixtureHome("clean-put-back");
  try {
    const id = await project(f);
    const original = f.store.get(id)!.project.media.find((one) => one.id === "m")!;
    const copy = join(f.dir, "copy.mp4");
    fs.copyFileSync(original.path, copy);
    const first = await adoptCleaned(f.app, id, original, { path: copy }, [], original.path);
    expect([...first.moved].sort()).toEqual(["a", "b"]);
    let now = f.store.get(id)!.project;
    expect([...now.media.find((one) => one.id === first.importedId)!.moved_clips!].sort()).toEqual(["a", "b"]);
    // The agent puts b back on the original (the copy had a stale patch there).
    await f.store.update(id, "agent", (p) => {
      (p.clips.find((one) => one.id === "b")! as { media: string }).media = "m";
    });
    now = f.store.get(id)!.project;
    // Not footage cut in from the original to clean again.
    expect(playedUncleaned(now)).toEqual([]);
    // The next clean that lands leaves it there and says so.
    const copy2 = join(f.dir, "copy2.mp4");
    fs.copyFileSync(original.path, copy2);
    const second = await adoptCleaned(f.app, id, original, { path: copy2 }, [], original.path);
    expect(second.moved).toEqual(["a"]);
    expect(second.stayed).toEqual(["b"]);
    now = f.store.get(id)!.project;
    expect((now.clips.find((one) => one.id === "b") as { media: string }).media).toBe("m");
    expect([...now.media.find((one) => one.id === second.importedId)!.moved_clips!].sort()).toEqual(["a", "b"]);
    // The first copy, played by nothing now, is dropped: the second answers to its id, and the swap is said (#110).
    expect(now.media.some((one) => one.id === first.importedId)).toBe(false);
    expect(now.media.find((one) => one.id === second.importedId)!.replaced).toEqual([first.importedId]);
    expect(events.recent(0, id).map((one) => one.text)).toContain(`m cleaned again: ${first.importedId} → ${second.importedId}, 1 clip moved onto it`);
    // A clip cut in from the original afresh is still followed up and moved.
    await f.store.update(id, "agent", (p) => void p.clips.push(clip({ id: "c", track: "v1", start: 180, duration: 30, type: "video", media: "m", source_in: 8 })));
    expect(playedUncleaned(f.store.get(id)!.project)).toEqual(["m"]);
  } finally {
    f.cleanup();
  }
}, 30_000);

test("the script audit counts a clip playing a cleaned copy as its original's range (#91)", () => {
  const block = { kind: "footage", url: "", file: "", start: 0, end: 3, label: "case 1", media: "m", clip: "a" };
  const project = {
    tracks: [{ id: "v1", kind: "video" }],
    settings: { width: 64, height: 36, fps: 30 },
    media: [media({ id: "m", name: "source", path: "/x", kind: "video", duration: 10 }), media({ id: "c", name: "source (cleaned)", path: "/y", kind: "video", duration: 10, cleaned_from: "m" })],
    clips: [clip({ id: "a", track: "v1", start: 0, duration: 90, type: "video", media: "c", source_in: 0 })],
    script: { blocks: [block] },
  };
  expect(offScript(project as never, new Map())).toEqual([]);
  // Played from neither: still missing.
  const gone = { ...project, clips: [] };
  expect((offScript(gone as never, new Map())[0] as { clip_gone?: boolean }).clip_gone).toBe(true);
});

test("a box can be marked as subtitles: =subs, kind subs in a file or the tool (#70)", async () => {
  expect(parseCustomRegionSpec("0.1,0.8,0.9,0.95@1:02-1:05=subs")).toEqual({ bbox: [0.1, 0.8, 0.9, 0.95], start: 62, end: 65, subs: true });
  expect(parseCustomRegionSpec("0.1,0.8,0.9,0.95=smooth")).toEqual({ bbox: [0.1, 0.8, 0.9, 0.95], method: "smooth" });
  const f = fixtureHome("clean-subs-box");
  try {
    const file = join(f.dir, "boxes.json");
    fs.writeFileSync(file, JSON.stringify([{ box: [0.1, 0.8, 0.9, 0.95], start: 1, end: 2, kind: "subs" }, "0.1,0.1,0.2,0.2@1-2"]));
    expect(regionsFromFile(file)).toEqual([{ bbox: [0.1, 0.8, 0.9, 0.95], start: 1, end: 2, subs: true }, { bbox: [0.1, 0.1, 0.2, 0.2], start: 1, end: 2 }]);
    fs.writeFileSync(file, JSON.stringify([{ box: [0.1, 0.8, 0.9, 0.95], kind: "subs", method: "smooth" }]));
    expect(() => regionsFromFile(file)).toThrow("no method with it");

    const id = await project(f);
    f.native.cleanDetect = async () => ({ detections: [], width: 64, height: 36, fps: 30, duration: 10 });
    const asked: CleanRequest[] = [];
    f.native.cleanVideo = async (request: CleanRequest) => {
      asked.push(request);
      return done(request);
    };
    const answer = JSON.parse(await call("clean_footage", id, { media: "m", add: [{ box: [0.1, 0.8, 0.9, 0.95], from: 1, to: 2, kind: "subs" }] }, f.app));
    expect(answer.items[0].originalMediaId).toBe("m");
    expect(asked[0]!.options.custom_regions).toEqual([{ bbox: [0.1, 0.8, 0.9, 0.95], start: 1, end: 2, subs: true }]);
  } finally {
    f.cleanup();
  }
}, 30_000);

test("a cleaned copy whose import fails is removed, not left in cleaned/", async () => {
  const f = fixtureHome("clean-import-fails");
  try {
    const id = await project(f);
    f.native.cleanDetect = async () => ({ detections: [], width: 64, height: 36, fps: 30, duration: 10 });
    let output = "";
    f.native.cleanVideo = async (request: CleanRequest) => {
      output = request.output;
      // Not a video: its import fails.
      fs.writeFileSync(request.output, "not a video");
      return { ...done({ ...request, input: request.output }), output: request.output };
    };
    const box = { bbox: [0.1, 0.7, 0.5, 0.9] as [number, number, number, number], start: 1, end: 3 };
    const failed = await cleanProjectMedia(f.app, id, { media: "m", add: [box] }).then(() => null, (error: unknown) => String(error));
    expect(failed).not.toBeNull();
    expect(output).not.toBe("");
    expect(fs.existsSync(output)).toBe(false);
  } finally {
    f.cleanup();
  }
}, 30_000);
