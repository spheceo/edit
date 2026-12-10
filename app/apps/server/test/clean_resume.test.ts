// #72: a clean cut off by a restart (an update, a crash) carries on from its finished chunks. The restart is
// simulated as the disk has it after one: the job table's row left "running" by a run that never ended. The engine's
// side (finished chunks kept through a cancel and reused, by source rather than by file, other options or another
// removal version never reused) is edit-engine's `a_clean_cut_off_reuses_its_finished_chunks_and_only_valid_ones`.

import { afterEach, expect, spyOn, test } from "bun:test";
import * as fs from "node:fs";

import { resume as resumeClean } from "../src/clean_farm.ts";
import { chunkDirOf, cleanNeed, cleanProjectMedia, cleanRefusal, sourceFolder, type CleanProjectItemResult } from "../src/clean.ts";
import { Answered } from "../src/cli_client.ts";
import { followClean, RESTART_WAIT_MS, type CleanStatus } from "../src/cli_clean.ts";
import { cleanCache } from "../src/cache_cleanup.ts";
import * as diag from "../src/diag.ts";
import * as jobs from "../src/jobs.ts";
import { classifyCache } from "../src/ledger.ts";
import * as storage from "../src/storage.ts";
import * as tools from "../src/tools.ts";
import { fixtureHome, write } from "./helpers/home.ts";
import { media } from "./helpers/model.ts";
import type { CleanRequest } from "../src/native/index.ts";

const restore: (() => void)[] = [];
afterEach(() => {
  for (const one of restore.splice(0).reverse()) one();
});

const stats = { math: 0, texture: 0, smooth: 1, inpaint: 0, kept: 0 };
const box = { bbox: [0.1, 0.7, 0.5, 0.9] as [number, number, number, number], start: 1, end: 9 };

/** A project with footage `m` from the cloud (`sha256:abc`), read from `path`. */
async function project(f: ReturnType<typeof fixtureHome>, path: string): Promise<string> {
  const id = f.store.create("Resuming", { width: 64, height: 36, fps: 30 }).project.id;
  fs.mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true });
  await tools.run([tools.ffmpeg(), "-y", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=gray:s=64x36:r=30:d=10", "-c:v", "libx264", "-pix_fmt", "yuv420p", path]);
  await f.store.update(id, "test", (p) =>
    p.media.push(media({ id: "m", name: "source.mp4", path, kind: "video", duration: 10, width: 64, height: 36, fps: 30, cloud: { source: "sha256:abc", original: "edit/originals/sha256/abc/source.mp4", proxy: "edit/proxies/abc.mp4" } as never })),
  );
  return id;
}

const until = async (what: () => boolean, ms = 5_000) => {
  const began = Date.now();
  // Ends when `what` holds, or fails the test after `ms`.
  while (!what()) {
    if (Date.now() - began > ms) throw new Error("waited too long");
    await Bun.sleep(5);
  }
};

test("a clean here cut off by a restart carries on under its ticket, with the options and chunk folder it began with", async () => {
  const f = fixtureHome("clean-resume");
  try {
    const first = f.dir + "/first/source.mp4";
    const id = await project(f, first);
    f.native.cleanDetect = async () => ({ detections: [], width: 64, height: 36, fps: 30, duration: 10 });
    const asked: CleanRequest[] = [];
    let cut!: (error: Error) => void;
    f.native.cleanVideo = async (request: CleanRequest) => {
      asked.push(request);
      if (asked.length === 1) return await new Promise((_, reject) => (cut = reject));
      fs.copyFileSync(request.input, request.output);
      return { output: request.output, width: 64, height: 36, fps: 30, duration: 10, detections: [], stats, chunks_total: 4, chunks_reused: 1, chunks_cleaned: 3, chunks_copied: 0 };
    };
    const key = jobs.keyOf("clean", id);
    const ticket = "ticket-1";
    void cleanProjectMedia(f.app, id, { media: "m", reset: true, add: [box] }, undefined, ticket).catch(() => {});
    await until(() => asked.length === 1);
    // What the disk holds as the server dies: the row running, with what carries it on.
    const left = fs.readFileSync(f.home + "/jobs.json", "utf8");
    cut(new Error("the server went away"));
    await until(() => jobs.get(f.home, key)?.state === "failed");
    fs.writeFileSync(f.home + "/jobs.json", left);
    // Its copy of the original fetched again since (a new file: another media key), the same footage.
    const again = f.dir + "/again/source.mp4";
    fs.mkdirSync(f.dir + "/again", { recursive: true });
    fs.copyFileSync(first, again);
    await f.store.update(id, "test", (p) => void (p.media.find((one) => one.id === "m")!.path = again));

    const said: string[] = [];
    const info = spyOn(diag, "info").mockImplementation((_area: string, line: string) => void said.push(line));
    restore.push(() => info.mockRestore());
    await jobs.resume(f.home, { clean: (job) => resumeClean(f.app, job) }, ["clean"]);
    await until(() => jobs.get(f.home, key)?.state === "done");

    // One decision, said once.
    expect(said.filter((line) => line.includes(key) && /starting .* again/.test(line))).toEqual([`starting ${key} again from cleaning file 1 of 1: source.mp4 (cut short by a restart)`]);
    const job = jobs.get(f.home, key)!;
    expect(job.args.ticket).toBe(ticket);
    expect(job.attempts).toBe(1);
    expect((job.args.items as unknown[]).length).toBe(1);
    // The same options and the same chunk folder, named by the source, not the file.
    expect(asked[1]!.options).toEqual(asked[0]!.options);
    expect(asked[1]!.input).toBe(again);
    expect(asked[1]!.work_dir).toBe(asked[0]!.work_dir);
    expect(asked[1]!.work_dir).toBe(`${f.app.store.cacheDir()}/clean-chunks/${sourceFolder("sha256:abc")}`);
    expect(asked[1]!.source_id).toBe("sha256:abc");
  } finally {
    f.cleanup();
  }
}, 30_000);


test("a restart with no saved settings stops instead of cleaning everything by default (#170)", async () => {
  const f = fixtureHome("clean-settings-gone");
  try {
    const id = await project(f, f.dir + "/source.mp4");
    await expect(cleanProjectMedia(f.app, id, { media: "m" }, undefined, "t", { plan: {}, items: [], done: [], passes: {}, again: [] })).rejects.toThrow("no saved settings from before the restart");
  } finally {
    f.cleanup();
  }
});

test("a clean here with nothing to carry it on (a /clean/remove request's, an older Edit's) is crossed off with one line, never 'starting again' too", async () => {
  const f = fixtureHome("clean-resume-gone");
  try {
    const id = await project(f, f.dir + "/source.mp4");
    const key = jobs.begin(f.home, "clean", id, { files: 1 }, "", "cleaning 1 file");
    const said: string[] = [];
    const info = spyOn(diag, "info").mockImplementation((_area: string, line: string) => void said.push(line));
    restore.push(() => info.mockRestore());
    await jobs.resume(f.home, { clean: (job) => resumeClean(f.app, job) }, ["clean"]);
    await until(() => jobs.get(f.home, key) === undefined);
    const lines = said.filter((line) => line.includes(key));
    expect(lines.length).toBe(1);
    expect(lines[0]).toStartWith(`not starting ${key} again:`);
  } finally {
    f.cleanup();
  }
});

test("a clean's chunks stay through cache passes, for room too, while a clean may carry on from them; a week untouched they go", () => {
  const f = fixtureHome("clean-chunks-cache");
  try {
    const cache = f.app.store.cacheDir();
    const { workDir } = chunkDirOf(f.app, { cloud: { source: "sha256:abc" } as never }, "/nowhere");
    // A clean's chunks, its footage's project's (cache_cleanup.ts: kept while it's in work, never while a clean is on the table).
    expect(classifyCache(`clean-chunks/${sourceFolder("sha256:abc")}/chunk-v7-0001-0123456789abcdef.mp4`)).toEqual({ kind: "clean", project: null, evictable: true });
    write(`${workDir}/chunk-v7-0000-0123456789abcdef.mp4`, "x".repeat(1000));
    const old = `${cache}/clean-chunks/${sourceFolder("sha256:old")}`;
    write(`${old}/chunk-v7-0000-0123456789abcdef.mp4`, "x".repeat(1000));
    const day = 24 * 3600;
    const now = Date.now() / 1000;
    // An interrupted clean's, written 3 days ago; one nobody wrote to in 8.
    fs.utimesSync(workDir, now - 3 * day, now - 3 * day);
    fs.utimesSync(old, now - 8 * day, now - 8 * day);
    // The disk short, with a clean cut off by a restart still to carry on: a pass for room keeps its chunks.
    const free = spyOn(storage.diskHooks, "free").mockImplementation(() => 1);
    restore.push(() => free.mockRestore());
    const key = leftRunning(f, "p1", { media: "m" });
    cleanCache(f.app, false, Date.now(), { freeBytes: 100e9, free: 1 });
    expect(fs.existsSync(`${workDir}/chunk-v7-0000-0123456789abcdef.mp4`)).toBe(true);
    expect(fs.existsSync(old)).toBe(false);
    // Room still short and no clean on the table (Dec 5, #71: a day of re-cleans left 3.7 GB of chunks while a review
    // waited for room): they go, the one written longest ago first; with room enough they'd have stayed.
    jobs.end(f.home, key);
    write(`${workDir}/chunk-v7-0001-0123456789abcdef.mp4`, "x".repeat(1000));
    fs.utimesSync(workDir, now - 3 * day, now - 3 * day);
    cleanCache(f.app, false, Date.now(), { freeBytes: 0, free: 1e12 });
    expect(fs.existsSync(workDir)).toBe(true);
    cleanCache(f.app, false, Date.now(), { freeBytes: 100e9, free: 1 });
    expect(fs.existsSync(workDir)).toBe(false);
  } finally {
    f.cleanup();
  }
});

test("a clean that won't fit is refused as it starts, not after its chunks", async () => {
  const f = fixtureHome("clean-room");
  try {
    const id = await project(f, f.dir + "/source.mp4");
    fs.appendFileSync(f.dir + "/source.mp4", Buffer.alloc(2_000_000));
    f.native.cleanDetect = async () => ({ detections: [], width: 64, height: 36, fps: 30, duration: 10 });
    let cleaned = false;
    f.native.cleanVideo = async () => {
      cleaned = true;
      throw new Error("not reached");
    };
    const free = spyOn(storage.diskHooks, "free").mockImplementation(() => storage.WORK_FLOOR_BYTES + 1_000_000);
    const room = spyOn(storage.diskHooks, "makeRoomAsync").mockImplementation(async () => 0);
    restore.push(() => free.mockRestore(), () => room.mockRestore());
    await expect(cleanProjectMedia(f.app, id, { media: "m", add: [box] }, undefined, "t")).rejects.toThrow(/This clean needs about/);
    expect(cleaned).toBe(false);
  } finally {
    f.cleanup();
  }
});

/** A row a clean with a ticket left running as Edit stopped, asking `request`, with what it carried (`extra`). */
function leftRunning(f: ReturnType<typeof fixtureHome>, id: string, request: Record<string, unknown>, extra: Record<string, unknown> = {}): string {
  return jobs.begin(f.home, "clean", id, { files: 1, ticket: "t", request, plan: {}, items: [], ...extra }, "", "cleaning 1 file");
}

test("a clean carried on after a restart whose footage is gone, or that nothing plays any more, is crossed off, not left running", async () => {
  const f = fixtureHome("clean-resume-nothing");
  try {
    const id = await project(f, f.dir + "/source.mp4");
    for (const request of [{ media: "removed" }, {}]) {
      // `{}`: every played footage, and no clip plays any.
      const key = leftRunning(f, id, request);
      const said: string[] = [];
      const info = spyOn(diag, "info").mockImplementation((_area: string, line: string) => void said.push(line));
      await jobs.resume(f.home, { clean: (job) => resumeClean(f.app, job) }, ["clean"]);
      await until(() => jobs.get(f.home, key) === undefined);
      info.mockRestore();
      expect(said.filter((line) => line.includes(key)).map((line) => line.split(":")[0])).toEqual([`not starting ${key.split(":")[0]}`]);
    }
  } finally {
    f.cleanup();
  }
});

test("a clean carried on after a restart goes on with the pass still to go of footage cut in meanwhile, its share counting what was done", async () => {
  const f = fixtureHome("clean-resume-pass");
  try {
    const id = await project(f, f.dir + "/source.mp4");
    f.native.cleanDetect = async () => ({ detections: [], width: 64, height: 36, fps: 30, duration: 10 });
    const asked: CleanRequest[] = [];
    f.native.cleanVideo = async (request: CleanRequest) => {
      asked.push(request);
      fs.copyFileSync(request.input, request.output);
      return { output: request.output, width: 64, height: 36, fps: 30, duration: 10, detections: [], stats, chunks_total: 4, chunks_reused: 4, chunks_cleaned: 0, chunks_copied: 0 };
    };
    const first = { originalMediaId: "m", cleanedMediaId: "c1", name: "source.mp4" } as CleanProjectItemResult;
    const options = { only: [], keep: [], method: "auto" as const, overrides: [], range_overrides: [], custom_regions: [box] };
    // Its first pass done before the restart, a second one queued for a clip cut in meanwhile.
    const key = leftRunning(f, id, { media: "m", reset: true, add: [box] }, { plan: { m: options }, items: [first], passes: { m: 1 }, again: ["m"], ended: [{ ticket: "a", items: [] }] });
    await jobs.resume(f.home, { clean: (job) => resumeClean(f.app, job) }, ["clean"]);
    await until(() => jobs.get(f.home, key)?.state === "done");
    expect(asked.length).toBe(1);
    expect(asked[0]!.options).toEqual(options);
    const job = jobs.get(f.home, key)!;
    expect((job.args.items as CleanProjectItemResult[]).map((one) => one.originalMediaId)).toEqual(["m", "m"]);
    expect(job.args.done).toEqual(["m"]);
    // How the clean before it went is still there for that one's --wait.
    expect(job.args.ended).toEqual([{ ticket: "a", items: [] }]);
  } finally {
    f.cleanup();
  }
}, 30_000);

test("a cache pass while a clean reuses chunks made 8 days ago keeps them: the folder is held and marked used as it starts", async () => {
  const f = fixtureHome("clean-chunks-held");
  try {
    const id = await project(f, f.dir + "/source.mp4");
    f.native.cleanDetect = async () => ({ detections: [], width: 64, height: 36, fps: 30, duration: 10 });
    const { workDir } = chunkDirOf(f.app, { cloud: { source: "sha256:abc" } as never }, "/nowhere");
    const chunk = `${workDir}/chunk-v7-0000-0123456789abcdef.mp4`;
    write(chunk, "x".repeat(1000));
    const old = Date.now() / 1000 - 8 * 24 * 3600;
    fs.utimesSync(chunk, old, old);
    fs.utimesSync(workDir, old, old);
    // Short of room as it starts: the room it asks for is a cache pass, which keeps them too.
    let room = 1;
    let asking = false;
    const free = spyOn(storage.diskHooks, "free").mockImplementation(() => room);
    const pass = spyOn(storage.diskHooks, "makeRoomAsync").mockImplementation(async () => {
      cleanCache(f.app, false, Date.now(), { freeBytes: 100e9, free: 1 });
      asking = fs.existsSync(chunk);
      room = 1e13;
      return 0;
    });
    restore.push(() => free.mockRestore(), () => pass.mockRestore());
    let during = false;
    f.native.cleanVideo = async (request: CleanRequest) => {
      // Reusing every chunk, it writes nothing there: a pass now.
      cleanCache(f.app, false, Date.now(), { freeBytes: 100e9, free: 1 });
      during = fs.existsSync(chunk);
      fs.copyFileSync(request.input, request.output);
      return { output: request.output, width: 64, height: 36, fps: 30, duration: 10, detections: [], stats, chunks_total: 1, chunks_reused: 1, chunks_cleaned: 0, chunks_copied: 0 };
    };
    await cleanProjectMedia(f.app, id, { media: "m", add: [box] }, undefined, "t");
    expect(asking).toBe(true);
    expect(during).toBe(true);
    // And after: used just now, it stays a week from here.
    cleanCache(f.app, false, Date.now(), { freeBytes: 100e9, free: 1 });
    expect(fs.existsSync(chunk)).toBe(true);
  } finally {
    f.cleanup();
  }
}, 30_000);

test("a clean's room counts the played stretches it cleans, not the whole source twice, less this build's chunks already made", () => {
  const GB = 1e9;
  // 40 GB, an hour, a minute of it played: its copy, and that minute (with the engine's 2 s either side).
  const need = cleanNeed(40 * GB, 3600, [[100, 160]], 0, 0);
  expect(need / GB).toBeCloseTo(40 + (40 * 64) / 3600, 3);
  // 60 GB free: it goes (counting the source twice, 80 GB, it was refused).
  const free = spyOn(storage.diskHooks, "free").mockImplementation(() => 60 * GB);
  restore.push(() => free.mockRestore());
  expect(cleanRefusal("/d", need)).toBeNull();
  expect(cleanRefusal("/d", 80 * GB)).toContain("This clean needs about");
  // Overlapping stretches count once; chunks already made come off; the whole cleaned when nothing says what plays.
  expect(cleanNeed(10 * GB, 100, [[10, 20], [15, 30]], 0, 0) / GB).toBeCloseTo(10 + (10 * 24) / 100, 6);
  expect(cleanNeed(10 * GB, 100, [], 4 * GB, GB) / GB).toBeCloseTo(10 + 1 + 6, 6);
});

test("edit clean --wait waits through a restart: a dropped connection or a 5xx, until Edit answers; a 4xx answer ends it", async () => {
  const running: CleanStatus = { key: "clean:p", state: "running", args: { ticket: "t" } } as CleanStatus;
  const done: CleanStatus = { key: "clean:p", state: "done", args: { ticket: "t", items: [{ name: "x" } as CleanProjectItemResult] } } as CleanStatus;
  const answers: (CleanStatus | Error)[] = [running, new TypeError("Unable to connect"), new Error("ECONNRESET"), new Answered("starting", 503), running, done];
  const status = async () => {
    const next = answers.shift()!;
    if (next instanceof Error) throw next;
    return next;
  };
  const quiet = spyOn(console, "error").mockImplementation(() => {});
  restore.push(() => quiet.mockRestore());
  expect((await followClean(status, { key: "clean:p", ticket: "t" }, () => {}, async () => {})).map((one) => one.name)).toEqual(["x"]);
  // Its run failed and the next queued clean took the row: --wait says why, never "done" with nothing cleaned.
  const failed: CleanStatus = { state: "running", args: { ticket: "u", ended: [{ ticket: "t", items: [], state: "failed", error: "disk full" }] } };
  await expect(followClean(async () => failed, { key: "clean:p", ticket: "t" }, () => {}, async () => {})).rejects.toThrow("disk full");
  // A run that ended well, then a queued one crossed off, then the next running: each --wait finds its own.
  const later: CleanStatus = { state: "running", args: { ticket: "c", ended: [{ ticket: "a", items: [{ name: "x" } as never] }, { ticket: "b", items: [] }] } };
  expect((await followClean(async () => later, { key: "clean:p", ticket: "a" }, () => {}, async () => {})).map((one) => one.name)).toEqual(["x"]);
  expect(await followClean(async () => later, { key: "clean:p", ticket: "b" }, () => {}, async () => {})).toEqual([]);
  // The job gone, said by a running Edit: ended at once.
  await expect(followClean(async () => { throw new Answered("clean job no longer available", 404); }, { key: "clean:p", ticket: "t" }, () => {}, async () => {})).rejects.toThrow("no longer available");
  // Edit away past the restart's wait: said so.
  let clock = 0;
  await expect(followClean(async () => { throw new TypeError("Unable to connect"); }, { key: "clean:p", ticket: "t" }, () => {}, async (ms) => void (clock += ms), () => clock)).rejects.toThrow(`${RESTART_WAIT_MS / 60_000} minutes`);
});
