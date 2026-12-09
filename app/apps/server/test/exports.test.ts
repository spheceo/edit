import { expect, spyOn, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";

import { archiveExportFile, archiveFinished, beingRead, chunkFolder, deleteExport, dropArchived, dropKept, EngineAbandoned, exportCloud, ExportRegistry, holdExport, listExports, restorePrevious, resumeSnapshot, room, roomWanted, stall, withExport } from "../src/exports.ts";
import type { Project } from "../src/model.ts";
import * as jobs from "../src/jobs.ts";
import * as capacity from "../src/export_capacity.ts";
import * as seams from "../src/seams.ts";
import { fixtureHome } from "./helpers/home.ts";
import { clip } from "./helpers/model.ts";
import { THIS_MACHINE } from "../src/machine.ts";
import { keepFreeBytes } from "../src/storage.ts";

test("local exports queue across projects, preserve snapshots and advance after failure or queued cancellation", async () => {
  // One at a time, whatever Mac runs the tests (export_capacity.ts lets a big one run more).
  const most = process.env.EDIT_LOCAL_EXPORTS;
  process.env.EDIT_LOCAL_EXPORTS = "1";
  const { dir, home, store, app, native, cleanup } = fixtureHome("queued-exports");
  const registry = new ExportRegistry(home);
  app.exports = registry;
  const started: { name: string; quality: string }[] = [];
  const releases = new Map<string, () => void>();
  const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 30, width: 64, height: 36, audio: false }, fps: 30 });
  const archive = spyOn(exportCloud, "enabled").mockReturnValue(false);
  const render = spyOn(native.ExportJob, "start").mockImplementation((job) => {
    const name = JSON.parse(job.project.json).name as string;
    started.push({ name, quality: job.options.quality });
    let cancel = false;
    let release!: () => void;
    const wait = new Promise<void>(resolve => { release = resolve; });
    releases.set(name, release);
    return { cancel: () => { cancel = true; release(); }, wait: async () => { await wait; if (cancel) throw new Error("cancelled"); if (name === "first") throw new Error("Fixture encoder failed"); fs.writeFileSync(job.output, "export"); return { seconds: 1, bytes: 6 }; } };
  });
  try {
    const projects: Project[] = [];
    for (const name of ["first", "cancelled", "third"]) {
      const id = store.create(name, { width: 64, height: 36, fps: 30 }).project.id;
      await store.update(id, "test", p => p.clips.push(clip({ id: "solid", track: p.tracks[0]!.id, start: 0, duration: 30, type: "solid" })));
      projects.push(structuredClone(store.get(id)!.project));
    }
    const options = native.exportDefaults();
    for (const project of projects) await registry.start(store, app.library, project, options, `${dir}/${project.name}.mp4`, { drive: false, keepLocal: true });
    expect(started.map(one => one.name)).toEqual(["first"]);
    expect(registry.activity().map(one => [one.name, one.state]).sort()).toEqual([["cancelled", "queued"], ["first", "running"], ["third", "queued"]]);
    const third = projects[2]!;
    await store.update(third.id, "test", p => { p.name = "edited while exporting"; });
    third.name = "mutated caller draft";
    const quality = options.quality;
    options.quality = quality === "small" ? "high" : "small";
    expect(JSON.parse(fs.readFileSync(`${home}/jobs/export-${third.id}.json`, "utf8")).name).toBe("third");
    expect(resumeSnapshot(home, third.id, { snapshot: `${home}/jobs/export-${third.id}.json` })?.name).toBe("third");
    expect(registry.cancel(projects[1]!.id)).toBe(true);
    expect(registry.activity().find(one => one.id === projects[1]!.id)?.state).toBe("cancelled");
    expect(fs.existsSync(`${home}/jobs/export-${projects[1]!.id}.json`)).toBe(false);
    expect(JSON.parse(fs.readFileSync(`${home}/jobs.json`, "utf8")).some((job: { project: string }) => job.project === projects[1]!.id)).toBe(false);
    releases.get("first")!();
    for (let tries = 0; !releases.has("third") && tries < 100; tries++) await Bun.sleep(1);
    expect(started).toEqual([{ name: "first", quality }, { name: "third", quality }]);
    expect(registry.activity().find(one => one.id === projects[0]!.id)).toMatchObject({ state: "failed", error: "Fixture encoder failed" });
    releases.get("third")!();
    for (let tries = 0; registry.running() && tries < 100; tries++) await Bun.sleep(1);
    expect(registry.running()).toBe(false);
    expect(registry.activity().find(one => one.id === third.id)?.state).toBe("done");
    expect(fs.existsSync(`${home}/jobs/export-${third.id}.json`)).toBe(false);
    // A failed or cancelled export can be run again with the settings it was started with. A finished one cannot.
    expect(registry.replay(third.id)).toBeNull();
    expect(registry.replay(projects[0]!.id)?.options.quality).toBe(quality);
    const cancelled = projects[1]!;
    const again = registry.replay(cancelled.id);
    expect(again).toMatchObject({ output: registry.activity().find((one) => one.id === cancelled.id)?.path, extra: { drive: false, keepLocal: true } });
    await registry.start(store, app.library, store.get(cancelled.id)!.project, again!.options, again!.output, again!.extra);
    for (let tries = 0; !releases.has("cancelled") && tries < 100; tries++) await Bun.sleep(1);
    expect(registry.activity().find((one) => one.id === cancelled.id)?.state).toBe("running");
    expect(registry.replay(cancelled.id)).toBeNull();
    releases.get("cancelled")!();
    for (let tries = 0; registry.running() && tries < 100; tries++) await Bun.sleep(1);
  } finally {
    if (most === undefined) delete process.env.EDIT_LOCAL_EXPORTS;
    else process.env.EDIT_LOCAL_EXPORTS = most;
    for (const release of releases.values()) release();
    render.mockRestore(); archive.mockRestore(); plan.mockRestore(); cleanup();
  }
});

test("an export whose archive fails is still over: the project can export again", async () => {
  const { dir, home, store, app, native, cleanup } = fixtureHome("archive-fails");
  const registry = new ExportRegistry(home);
  app.exports = registry;
  const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 30, width: 64, height: 36, audio: false }, fps: 30 });
  const archive = spyOn(exportCloud, "enabled").mockReturnValue(true);
  // The render says done but its file is gone before the archive looks for it (a clean-up, the person deleting it).
  const render = spyOn(native.ExportJob, "start").mockImplementation(() => ({ cancel: () => {}, wait: async () => ({ seconds: 1, bytes: 0 }) }));
  try {
    const id = store.create("gone", { width: 64, height: 36, fps: 30 }).project.id;
    await store.update(id, "test", (p) => p.clips.push(clip({ id: "solid", track: p.tracks[0]!.id, start: 0, duration: 30, type: "solid" })));
    const project = store.get(id)!.project;
    await registry.start(store, app.library, project, native.exportDefaults(), `${dir}/gone.mp4`, { drive: false });
    for (let tries = 0; registry.running() && tries < 200; tries++) await Bun.sleep(1);
    expect(registry.running()).toBe(false);
    expect(registry.activity().find((one) => one.id === id)?.state).toBe("done");
    // Not "this project already has an export running" until a restart.
    await registry.start(store, app.library, project, native.exportDefaults(), `${dir}/gone.mp4`, { drive: false });
    for (let tries = 0; registry.running() && tries < 200; tries++) await Bun.sleep(1);
  } finally {
    render.mockRestore();
    archive.mockRestore();
    plan.mockRestore();
    cleanup();
  }
});

// Nov 9, JJ's Mac: a finished export's upload to the cloud took 17 minutes, the
// project counted as exporting throughout, and Share was refused 15 times.
test("a finished export still going up to the cloud leaves its project free: a share or another export starts at once, and the old upload stops", async () => {
  const { dir, home, store, app, native, cleanup } = fixtureHome("archive-slow");
  const registry = new ExportRegistry(home);
  app.exports = registry;
  const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 30, width: 64, height: 36, audio: false }, fps: 30 });
  const enabled = spyOn(exportCloud, "enabled").mockReturnValue(true);
  const head = spyOn(exportCloud, "head").mockImplementation(async () => ({ size: 6 }));
  // The upload never ends by itself: a slow link.
  const uploads: { stopped: boolean }[] = [];
  const upload = spyOn(exportCloud, "upload").mockImplementation((_path, _key, signal) => {
    const one = { stopped: false };
    uploads.push(one);
    return new Promise<void>((_resolve, reject) => {
      signal?.addEventListener("abort", () => {
        one.stopped = true;
        reject(new Error("stopped"));
      });
    });
  });
  const render = spyOn(native.ExportJob, "start").mockImplementation((job) => ({ cancel: () => {}, wait: async () => { fs.writeFileSync(job.output, "export"); return { seconds: 1, bytes: 6 }; } }));
  try {
    const id = store.create("slow", { width: 64, height: 36, fps: 30 }).project.id;
    await store.update(id, "test", (p) => p.clips.push(clip({ id: "solid", track: p.tracks[0]!.id, start: 0, duration: 30, type: "solid" })));
    const project = store.get(id)!.project;
    await registry.start(store, app.library, project, native.exportDefaults(), `${dir}/slow.mp4`, { drive: false });
    for (let tries = 0; uploads.length < 1 && tries < 200; tries++) await Bun.sleep(1);
    // Done and uploading: no export is running, for this project or the Mac's encoder; the upload still keeps the Mac busy and its file from the cleaners.
    expect(registry.activity().find((one) => one.id === id)?.state).toBe("done");
    expect(registry.running()).toBe(false);
    expect(registry.runningFor(id)).toBeNull();
    expect(registry.archiving()).toBe(true);
    expect(beingRead(`${dir}/slow.mp4`)).toBe(true);
    expect(JSON.parse(fs.readFileSync(`${home}/jobs.json`, "utf8")).map((job: { kind: string }) => job.kind)).toEqual(["archive"]);
    // Exported again: the upload of the file it writes over stops first, and its own goes up after.
    await registry.start(store, app.library, project, native.exportDefaults(), `${dir}/slow.mp4`, { drive: false });
    expect(uploads[0]!.stopped).toBe(true);
    for (let tries = 0; uploads.length < 2 && tries < 200; tries++) await Bun.sleep(1);
    expect(uploads.length).toBe(2);
    expect(uploads[1]!.stopped).toBe(false);
    expect(registry.running()).toBe(false);
    expect(JSON.parse(fs.readFileSync(`${home}/jobs.json`, "utf8")).map((job: { kind: string }) => job.kind)).toEqual(["archive"]);
  } finally {
    render.mockRestore(); upload.mockRestore(); head.mockRestore(); enabled.mockRestore(); plan.mockRestore(); cleanup();
  }
});

test("a project's exports stay listed across restarts and only a listed one is deleted", () => {
  const home = fs.mkdtempSync(`${os.tmpdir()}/edit-exports-`);
  try {
    const one = `${home}/One.mp4`;
    const two = `${home}/Two.mp4`;
    fs.writeFileSync(one, "a");
    fs.writeFileSync(two, "b");
    const record = (path: string, at: number) => ({ path, name: path.split("/").pop()!, finished_ms: at, seconds: 60, bytes: 1, frames: 900, whole: true, format: "h264" });
    fs.writeFileSync(`${home}/exports.json`, JSON.stringify({ p1: [record(one, 1), record(two, 2)] }));
    // Newest first; a fresh registry (a restart) still hands them out.
    expect(listExports(home, "p1").map((one) => [one.name, one.missing])).toEqual([
      ["Two.mp4", false],
      ["One.mp4", false],
    ]);
    expect(new ExportRegistry(home).exported(two)).toBe(true);
    expect(new ExportRegistry(home).exported(`${home}/exports.json`)).toBe(false);
    // Another project's, or a file that isn't an export: refused, nothing deleted.
    expect(() => deleteExport(home, "p2", one)).toThrow("not one of this project's exports");
    expect(() => deleteExport(home, "p1", `${home}/exports.json`)).toThrow("not one of this project's exports");
    expect(fs.existsSync(one)).toBe(true);
    deleteExport(home, "p1", one);
    expect(fs.existsSync(one)).toBe(false);
    expect(listExports(home, "p1").map((one) => one.name)).toEqual(["Two.mp4"]);
    // A file gone by hand shows as missing.
    fs.rmSync(two);
    expect(listExports(home, "p1")[0]!.missing).toBe(true);
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
});

test(`a first export with every frame new records ${THIS_MACHINE}'s speed`, async () => {
  const { dir, home, store, app, native, cleanup } = fixtureHome("mac-first-exports");
  const registry = new ExportRegistry(home);
  app.exports = registry;
  const archive = spyOn(exportCloud, "enabled").mockReturnValue(false);
  const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 1800, width: 64, height: 36, audio: true }, fps: 30 });
  const render = spyOn(native.ExportJob, "start").mockImplementation((job) => ({
    cancel: () => {},
    wait: async () => { await Bun.sleep(20); fs.writeFileSync(job.output, "export"); return { seconds: 1, bytes: 6 }; },
  }));
  try {
    const project = store.create("free", { width: 64, height: 36, fps: 30 }).project;
    await store.update(project.id, "test", p => p.clips.push(clip({ id: "solid", track: p.tracks[0]!.id, start: 0, duration: 1800, type: "solid" })));
    await registry.start(store, app.library, store.get(project.id)!.project, native.exportDefaults(), `${dir}/free.mp4`);
    for (let tries = 0; registry.running() && tries < 200; tries++) await Bun.sleep(5);
    expect(render).toHaveBeenCalledTimes(1);
    // Every frame new on this Mac: a speed sample.
    const [record] = listExports(home, project.id);
    expect(record!.fresh_fps).toBeGreaterThan(0);
    expect(record!.subtitles).toBe(false);
  } finally {
    render.mockRestore(); plan.mockRestore(); archive.mockRestore(); cleanup();
  }
});

test("archiveExportFile deletes locally only after a size-verified upload", async () => {
  const dir = fs.mkdtempSync(`${os.tmpdir()}/edit-archive-`);
  try {
    const file = `${dir}/Out.mp4`;
    fs.writeFileSync(file, Buffer.alloc(50));
    const io = (size: number | null) => ({ enabled: () => true, upload: async () => {}, head: async () => (size === null ? null : { size }) });
    expect(await archiveExportFile(file, "edit/exports/p/Out.mp4", io(51), () => 0)).toBe(false);
    expect(fs.existsSync(file)).toBe(true);
    expect(await archiveExportFile(file, "edit/exports/p/Out.mp4", io(null), () => 0)).toBe(false);
    expect(fs.existsSync(file)).toBe(true);
    // Room to spare: archived and kept, for the next re-export's chunks.
    expect(await archiveExportFile(file, "edit/exports/p/Out.mp4", io(50), () => 100e9)).toBe(true);
    expect(fs.existsSync(file)).toBe(true);
    // Under 60 GB but over 20 GB free (Sphe's M1, 26 GB): the newest stays too.
    expect(await archiveExportFile(file, "edit/exports/p/Out.mp4", io(50), () => 26e9)).toBe(true);
    expect(fs.existsSync(file)).toBe(true);
    // A share reading it: archived, and the copy stays until it's done.
    const release = holdExport(file);
    expect(await archiveExportFile(file, "edit/exports/p/Out.mp4", io(50), () => 0)).toBe(true);
    expect(fs.existsSync(file)).toBe(true);
    // Gone once the share is done with it.
    release();
    expect(fs.existsSync(file)).toBe(false);
    fs.writeFileSync(file, Buffer.alloc(50));
    expect(await archiveExportFile(file, "edit/exports/p/Out.mp4", io(50), () => 0)).toBe(true);
    expect(fs.existsSync(file)).toBe(false);
  } finally { fs.rmSync(dir, { recursive: true, force: true }); }
});

test("an export not on a review yet stays here once it's up however short the disk, and goes when room is asked (Nov 28, the MacBook Air: Gen Alpha's export deleted once up, then fetched back for its share)", async () => {
  const filePins = await import("../src/file_pins.ts");
  const home = fs.mkdtempSync(`${os.tmpdir()}/edit-unshared-`);
  try {
    const file = `${home}/Out.mp4`;
    fs.writeFileSync(file, Buffer.alloc(50));
    const io = { enabled: () => true, upload: async () => {}, head: async () => ({ size: 50 }) };
    expect(await archiveExportFile(file, "edit/exports/p/Out.mp4", io, () => 0, undefined, false, undefined, undefined, true)).toBe(true);
    expect(fs.existsSync(file)).toBe(true);
    fs.writeFileSync(`${home}/exports.json`, JSON.stringify({ p: [{ path: file, name: "Out.mp4", finished_ms: 1, seconds: 1, bytes: 50, frames: 30, whole: true, format: "h264", cloudKey: "edit/exports/p/Out.mp4" }] }));
    // Room enough already: nothing goes.
    expect(dropArchived(home, home, 10, () => 100)).toBe(0);
    // Read by a share, or copied out of by an export: it stays.
    const release = holdExport(file);
    expect(dropArchived(home, home, 10, () => 0)).toBe(0);
    release();
    const unpin = filePins.pin([file]);
    expect(dropArchived(home, home, 10, () => 0)).toBe(0);
    unpin();
    expect(fs.existsSync(file)).toBe(true);
    // Room asked, and nothing holds it: it goes.
    expect(dropArchived(home, home, 10, () => 0)).toBe(50);
    expect(fs.existsSync(file)).toBe(false);
  } finally { fs.rmSync(home, { recursive: true, force: true }); }
});

test("a re-export fetches the archived last export back, so its unchanged chunks are reused", async () => {
  const home = fs.mkdtempSync(`${os.tmpdir()}/edit-restore-`);
  try {
    const cache = `${home}/cache`;
    const output = `${home}/Movies/Out.mp4`;
    fs.mkdirSync(`${cache}/export-chunks/p1-2`, { recursive: true });
    const manifest = `${cache}/export-chunks/p1-2/manifest-v1.json`;
    fs.writeFileSync(manifest, JSON.stringify({ version: 1, output, size: 50, fps: 30, chunks: [], sound: null }).replace('"fps"', '"modified_ns":1793238703930730021,"fps"'));
    fs.writeFileSync(`${home}/exports.json`, JSON.stringify({ "p1-2": [{ path: output, name: "Out.mp4", finished_ms: 1, seconds: 1, bytes: 50, frames: 30, whole: true, start: 0, format: "h264", timeline: "t", cloudKey: "edit/exports/p1-2/Out.mp4" }] }));
    const fetched: string[] = [];
    const fetch = async (key: string, dest: string) => { fetched.push(key); fs.writeFileSync(dest, Buffer.alloc(50)); };
    expect(await restorePrevious(cache, home, "p1-2", fetch)).toBe(output);
    expect(fetched).toEqual(["edit/exports/p1-2/Out.mp4"]);
    // The manifest has the fetched copy's own time, to the nanosecond.
    const ns = fs.statSync(output, { bigint: true }).mtimeNs.toString();
    expect(fs.readFileSync(manifest, "utf8")).toContain(`"modified_ns":${ns}`);
    // Already here: nothing to fetch.
    expect(await restorePrevious(cache, home, "p1-2", fetch)).toBeNull();
    // A copy of another size isn't the export: not kept.
    fs.rmSync(output);
    expect(await restorePrevious(cache, home, "p1-2", async (_key, dest) => fs.writeFileSync(dest, Buffer.alloc(49)))).toBeNull();
    expect(fs.existsSync(output)).toBe(false);
  } finally { fs.rmSync(home, { recursive: true, force: true }); }
});

test("a Vertical export fetches back the last Vertical export, never the full-size one", async () => {
  const home = fs.mkdtempSync(`${os.tmpdir()}/restore-framed-`);
  try {
    const cache = `${home}/cache`;
    const full = `${home}/exports/Full.mp4`;
    const vertical = `${home}/exports/Vertical.mp4`;
    const write = (name: string, output: string) => {
      const folder = `${cache}/export-chunks/${name.replace(/[^A-Za-z0-9_-]/g, "_")}`;
      fs.mkdirSync(folder, { recursive: true });
      fs.writeFileSync(`${folder}/manifest-v1.json`, JSON.stringify({ output, size: 50, modified_ns: 1, fps: 30, chunks: [] }));
    };
    write("p1-2", full);
    write("p1-2.1080x1920-Blur", vertical);
    fs.writeFileSync(`${home}/exports.json`, JSON.stringify({ "p1-2": [
      { path: full, name: "Full.mp4", finished_ms: 1, seconds: 1, bytes: 50, frames: 30, whole: true, start: 0, format: "h264", timeline: "t", cloudKey: "edit/exports/p1-2/Full.mp4" },
      { path: vertical, name: "Vertical.mp4", finished_ms: 2, seconds: 1, bytes: 50, frames: 30, whole: true, start: 0, format: "h264", timeline: "t", cloudKey: "edit/exports/p1-2/Vertical.mp4" },
    ] }));
    const fetched: string[] = [];
    const fetch = async (key: string, dest: string) => { fetched.push(key); fs.writeFileSync(dest, Buffer.alloc(50)); };
    expect(await restorePrevious(cache, home, "p1-2.1080x1920-Blur", fetch)).toBe(vertical);
    expect(fetched).toEqual(["edit/exports/p1-2/Vertical.mp4"]);
  } finally { fs.rmSync(home, { recursive: true, force: true }); }
});

test("an export that stops moving is started again by itself", async () => {
  const { dir, home, store, app, native, cleanup } = fixtureHome("stalled-export");
  const registry = new ExportRegistry(home);
  app.exports = registry;
  const was = { ...stall };
  Object.assign(stall, { ms: 30, everyMs: 10 });
  const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 30, width: 64, height: 36, audio: false }, fps: 30 });
  const archive = spyOn(exportCloud, "enabled").mockReturnValue(false);
  let starts = 0;
  const render = spyOn(native.ExportJob, "start").mockImplementation((job, progress) => {
    starts += 1;
    // The first hangs (a read that never answers) until it's stopped; the second finishes.
    if (starts === 1) {
      progress(0.2);
      let stop!: () => void;
      const stopped = new Promise<void>((resolve) => { stop = resolve; });
      return { cancel: () => stop(), wait: async () => { await stopped; throw new Error("cancelled"); } };
    }
    return { cancel: () => {}, wait: async () => { fs.writeFileSync(job.output, "export"); return { seconds: 1, bytes: 6 }; } };
  });
  try {
    const id = store.create("stalls", { width: 64, height: 36, fps: 30 }).project.id;
    await store.update(id, "test", (p) => p.clips.push(clip({ id: "solid", track: p.tracks[0]!.id, start: 0, duration: 30, type: "solid" })));
    await registry.start(store, app.library, structuredClone(store.get(id)!.project), native.exportDefaults(), `${dir}/stalls.mp4`, { drive: false, keepLocal: true });
    for (let tries = 0; registry.running() && tries < 500; tries++) await Bun.sleep(5);
    expect(starts).toBe(2);
    expect(registry.activity().find((one) => one.id === id)).toMatchObject({ state: "done", onDisk: true, saved: `${dir}/stalls.mp4` });
    // The archive (or anything else) can remove it after done: the next read says so, and stops naming a path.
    fs.rmSync(`${dir}/stalls.mp4`);
    const gone = registry.activity().find((one) => one.id === id);
    expect(gone).toMatchObject({ state: "done", onDisk: false });
    expect(gone?.saved).toBeUndefined();
  } finally {
    Object.assign(stall, was);
    render.mockRestore(); archive.mockRestore(); plan.mockRestore(); cleanup();
  }
});

test("an export whose progress falls back (the engine trying its chunks again) and moves on isn't taken for stalled", async () => {
  const { dir, home, store, app, native, cleanup } = fixtureHome("retried-export");
  const registry = new ExportRegistry(home);
  app.exports = registry;
  const was = { ...stall };
  // A 600 ms window, moves every 100 ms and 700 ms below the best after the fall: the old rule (stalled unless
  // past the best) would restart it; room for a loaded runner's sleeps (CI's Mac, Nov 11: 25 ms in a 60 ms window
  // failed; Nov 21: 50 ms in a 200 ms window failed once).
  Object.assign(stall, { ms: 600, everyMs: 40 });
  const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 30, width: 64, height: 36, audio: false }, fps: 30 });
  const archive = spyOn(exportCloud, "enabled").mockReturnValue(false);
  let starts = 0;
  const render = spyOn(native.ExportJob, "start").mockImplementation((job, progress) => {
    starts += 1;
    return {
      cancel: () => {},
      wait: async () => {
        // Up to 0.8, then the engine's retry: back to 0.1 and on, never past 0.8 within the watch's time.
        for (const at of [0.4, 0.8, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7]) {
          progress(at);
          await Bun.sleep(100);
        }
        fs.writeFileSync(job.output, "export");
        return { seconds: 1, bytes: 6 };
      },
    };
  });
  try {
    const id = store.create("retried", { width: 64, height: 36, fps: 30 }).project.id;
    await store.update(id, "test", (p) => p.clips.push(clip({ id: "solid", track: p.tracks[0]!.id, start: 0, duration: 30, type: "solid" })));
    await registry.start(store, app.library, structuredClone(store.get(id)!.project), native.exportDefaults(), `${dir}/retried.mp4`, { drive: false, keepLocal: true });
    for (let tries = 0; registry.running() && tries < 1000; tries++) await Bun.sleep(5);
    expect(starts).toBe(1);
    expect(registry.activity().find((one) => one.id === id)?.state).toBe("done");
  } finally {
    Object.assign(stall, was);
    render.mockRestore(); archive.mockRestore(); plan.mockRestore(); cleanup();
  }
});

test("a share that fails while it reads an export lets go of it, so an archive that came meanwhile still takes it", async () => {
  const dir = fs.mkdtempSync(`${os.tmpdir()}/edit-held-`);
  try {
    const file = `${dir}/Out.mp4`;
    fs.writeFileSync(file, Buffer.alloc(50));
    const io = { enabled: () => true, upload: async () => {}, head: async () => ({ size: 50 }) };
    const failed = await withExport(file, async () => {
      expect(await archiveExportFile(file, "edit/exports/p/Out.mp4", io, () => 0)).toBe(true);
      // Archived while it's read: still here.
      expect(fs.existsSync(file)).toBe(true);
      throw new Error("the review link refused it");
    }).catch((error: unknown) => (error as Error).message);
    expect(failed).toBe("the review link refused it");
    // Let go on the way out, failure and all: the archive's deletion happened then.
    expect(fs.existsSync(file)).toBe(false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("a local export the disks can't hold is refused up front, saying what it needs and what's free", async () => {
  // TODO.md, Oct 18: a 2h35m export needed ~8 GB of chunks and file with 2.8 GB free, and failed halfway.
  const { exportBytes, roomFor } = await import("../src/exports.ts");
  const options = { format: "h264", quality: "high", target_mb: null } as unknown as Parameters<typeof exportBytes>[0];
  // 26 minutes at 1080p30, high: about 8.96 Mbit/s, so ~1.75 GB.
  const bytes = exportBytes(options, { start: 0, end: 26 * 60 * 30, width: 1920, height: 1080, audio: true }, 30);
  expect(Math.abs(bytes / 1e9 - 1.747)).toBeLessThan(0.01);
  expect(exportBytes({ ...options, format: "mp3" } as never, { start: 0, end: 900, width: 0, height: 0, audio: true }, 30)).toBe(0);
  // One disk holds the chunks and then the file: twice the size and a gigabyte's margin.
  const oneDisk = () => 1;
  expect(roomFor(bytes, "/cache", "/out", () => 5e9, oneDisk)).toBeNull();
  expect(roomFor(bytes, "/cache", "/out", () => 3e9, oneDisk)).toContain("This export needs about 4.5 GB free and this");
  expect(roomFor(bytes, "/cache", "/out", () => 3e9, oneDisk)).toContain("has 3.0 GB");
  // Two disks: each holds one of them.
  expect(roomFor(bytes, "/cache", "/out", () => 3e9, (path) => (path === "/cache" ? 1 : 2))).toBeNull();
});

// JJ's Mac, Nov 10: a share refused twice for want of 3 GB while Edit's own cache held copies it could fetch again.
test("an export short of room asks the cache to make some before it's refused", async () => {
  const { dir, home, store, app, native, cleanup } = fixtureHome("export-room");
  const registry = new ExportRegistry(home);
  app.exports = registry;
  const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 30, width: 64, height: 36, audio: false }, fps: 30 });
  const asked: number[] = [];
  const before = room.make;
  room.make = (wanted) => void asked.push(wanted);
  try {
    const id = store.create("big", { width: 64, height: 36, fps: 30 }).project.id;
    await store.update(id, "test", (p) => p.clips.push(clip({ id: "solid", track: p.tracks[0]!.id, start: 0, duration: 30, type: "solid" })));
    // Ten terabytes: more than any disk here has, whatever the cache gives up.
    const options = { ...native.exportDefaults(), target_mb: 10_000_000 };
    // Refused before anything is written, in one line with the numbers (storage.ts `roomLine`).
    await expect(registry.start(store, app.library, store.get(id)!.project, options, `${dir}/big.mp4`, { drive: false })).rejects.toThrow(/^This export needs about \d+ GB free and this (Mac|computer) has [\d.]+ GB\. Free some space, then export it again/);
    // Room asked for as far as what Edit keeps free on the disk besides it.
    expect(asked).toEqual([roomWanted(10_000_000 * 1e6, store.cacheDir(), dir) + keepFreeBytes(store.cacheDir())]);
    expect(registry.runningFor(id)).toBeNull();
    expect(fs.existsSync(`${dir}/big.mp4`)).toBe(false);
    expect(fs.existsSync(chunkFolder(store.cacheDir(), id))).toBe(false);
  } finally {
    room.make = before;
    plan.mockRestore(); cleanup();
  }
});

// Nov 16 audit: a Retry, a retry after an update and a marked stretch went straight to exports.start, which
// exported a coded effect's clear still or a map's first frame where nothing had waited for them.
test("an export of an edit showing an effect not rendered from its code, or a map shot still its first frame, is refused however it was asked for", async () => {
  const { dir, home, store, app, native, cleanup } = fixtureHome("export-not-ready");
  const registry = new ExportRegistry(home);
  app.exports = registry;
  const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 60, width: 64, height: 36, audio: false }, fps: 30 });
  try {
    const id = store.create("V2", { width: 64, height: 36, fps: 30 }).project.id;
    await store.update(id, "test", (p) => {
      p.media.push({ id: "m1", name: "board", path: `${dir}/board.clear.png`, kind: "image", duration: 2, width: 64, height: 36, fps: 0, has_audio: false, effect: "board" });
      p.clips.push(clip({ id: "c1", track: p.tracks[0]!.id, start: 0, duration: 60, type: "video", media: "m1" }));
    });
    const options = native.exportDefaults();
    // Its media still the clear stand-in (no render yet): nothing goes out.
    await expect(registry.start(store, app.library, store.get(id)!.project, options, `${dir}/v2.mp4`, { drive: false })).rejects.toThrow("The board effect");
    expect(registry.runningFor(id)).toBeNull();
    // A map shot that's still its first frame.
    await store.update(id, "test", (p) => {
      delete p.media[0]!.effect;
      p.media[0]!.path = `${dir}/map-abc123-first.jpg`;
    });
    await expect(registry.start(store, app.library, store.get(id)!.project, options, `${dir}/v2.mp4`, { drive: false })).rejects.toThrow("A map view is still rendering");
  } finally {
    plan.mockRestore();
    cleanup();
  }
});

test("the Export button and Retry wait for an effect still rendering as a share does: in the background, the row saying so, and the edit taken once it's in", async () => {
  const { dir, home, store, app, cleanup } = fixtureHome("export-waits");
  const registry = new ExportRegistry(home);
  app.exports = registry;
  const { respond } = await import("../src/http/server.ts");
  const { buildRouter } = await import("../src/routes.ts");
  const broll = await import("../src/broll.ts");
  let rendered!: () => void;
  const done = new Promise<void>((resolve) => (rendered = resolve));
  const waits: number[] = [];
  const wait = spyOn(broll, "waitForMaps").mockImplementation(async (_app, _id, limit) => {
    waits.push(limit);
    if (limit <= 5000) throw new Error("The board effect is still rendering (12 of 60 frames): export again in a minute or two.");
    await done;
  });
  const taken: Project[] = [];
  const start = spyOn(registry, "start").mockImplementation(async (_store, _library, project, _options, output) => {
    taken.push(structuredClone(project));
    return output;
  });
  const events: Record<string, unknown>[] = [];
  const off = store.subscribe((event) => void (event.type === "export" && events.push(event)));
  try {
    const id = store.create("V2", { width: 64, height: 36, fps: 30 }).project.id;
    const response = (await respond(app, buildRouter(), new Request(`http://localhost:7700/api/projects/${id}/export`, { method: "POST", headers: { host: "localhost:7700", "content-type": "application/json" }, body: JSON.stringify({ path: `${dir}/v2.mp4`, keepLocal: true }) }), null))!;
    expect(response.status).toBe(200);
    expect(await response.json()).toMatchObject({ started: true });
    expect(events.at(-1)).toMatchObject({ id, state: "queued", waiting: "waiting for its effects to render" });
    expect(start).not.toHaveBeenCalled();
    // Changed while it waited: the export is of the edit once the render is in.
    await store.update(id, "test", (p) => void (p.name = "V2, rendered"));
    rendered();
    for (let tries = 0; taken.length === 0 && tries < 100; tries++) await Bun.sleep(5);
    expect(taken.map((one) => one.name)).toEqual(["V2, rendered"]);
    expect(waits).toEqual([5000, 20 * 60_000]);
  } finally {
    off();
    start.mockRestore();
    wait.mockRestore();
    cleanup();
  }
});

test("an export asks the disks again as it starts, a share's review copy counted, and the disk running out under it is said as what to free", async () => {
  const { exportBytes, roomShort, reviewBytes } = await import("../src/exports.ts");
  const { diskFull, outOfSpace } = await import("../src/export_prep.ts");
  const oneDisk = () => 1;
  const bytes = exportBytes({ format: "h264", quality: "high", target_mb: null } as never, { start: 0, end: 26 * 60 * 30, width: 1920, height: 1080, audio: true }, 30);
  // One disk: chunks and file twice, a gigabyte's margin, and the review copy beside them.
  const review = reviewBytes(26 * 60);
  expect(Math.abs(review / 1e6 - 670)).toBeLessThan(20);
  expect(roomShort(bytes, 0, "/cache", "/out", () => 10e9, oneDisk)).toBeLessThanOrEqual(0);
  expect(roomShort(bytes, review, "/cache", "/out", () => 4.6e9, oneDisk)).toBeGreaterThan(0);
  expect(roomShort(bytes, 0, "/cache", "/out", () => 4.6e9, oneDisk)).toBeLessThanOrEqual(0);
  expect(diskFull(2.2e9)).toBe("Your disk is full: free about 3 GB, then press Retry.");
  expect(outOfSpace(Object.assign(new Error("write"), { code: "ENOSPC" }))).toBe(true);
  expect(outOfSpace(new Error("Error writing trailer: No space left on device"))).toBe(true);
  expect(outOfSpace(new Error("Fixture encoder failed"))).toBe(false);

  // Queued with room, and the disk full by the time it renders: refused then, with the plain message.
  const { dir, home, store, app, native, cleanup } = fixtureHome("export-room-at-start");
  const registry = new ExportRegistry(home);
  app.exports = registry;
  const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 30, width: 64, height: 36, audio: false }, fps: 30 });
  const archive = spyOn(exportCloud, "enabled").mockReturnValue(false);
  const render = spyOn(native.ExportJob, "start").mockImplementation((job) => ({ cancel: () => {}, wait: async () => { throw new Error(`writing ${job.output}: No space left on device (os error 28)`); } }));
  const free = room.free;
  try {
    const id = store.create("full", { width: 64, height: 36, fps: 30 }).project.id;
    await store.update(id, "test", (p) => p.clips.push(clip({ id: "solid", track: p.tracks[0]!.id, start: 0, duration: 30, type: "solid" })));
    await registry.start(store, app.library, store.get(id)!.project, native.exportDefaults(), `${dir}/full.mp4`, { drive: false, keepLocal: true });
    for (let tries = 0; registry.runningFor(id) !== null && tries < 200; tries++) await Bun.sleep(5);
    // Said as what to free, and it goes by itself once there's room: no Retry to press (Nov 22).
    expect(registry.activity().find((one) => one.id === id)).toMatchObject({ state: "queued" });
    expect(registry.activity().find((one) => one.id === id)!.waiting).toMatch(/^in line · Your disk is full: free about \d+ GB\. Edit goes on by itself once there's room\.$/);
    expect(jobs.get(home, jobs.keyOf("export", id))).toMatchObject({ state: "waiting" });
    // Room when it was asked for, none by the time it renders (another export, a download filled the disk): refused
    // before anything is written, with nothing rendered.
    render.mockClear();
    let asked = 0;
    room.free = () => (++asked <= 1 ? 1e15 : 0.5e9);
    await registry.start(store, app.library, store.get(id)!.project, native.exportDefaults(), `${dir}/full.mp4`, { drive: false, keepLocal: true });
    for (let tries = 0; registry.runningFor(id) !== null && tries < 200; tries++) await Bun.sleep(5);
    expect(render).not.toHaveBeenCalled();
    // In the words its start would have used, with the same sum (#37: "free about 1 GB" at 7.9 GB free, after its
    // start had asked for 7.4).
    expect(registry.activity().find((one) => one.id === id)!.waiting).toMatch(/^in line · This export needs about 1\.0 GB free and this (Mac|computer) has 0\.5 GB\. Edit goes on by itself once there's room\.$/);
  } finally {
    room.free = free;
    render.mockRestore();
    archive.mockRestore();
    plan.mockRestore();
    cleanup();
  }
});

test("a Mac with room exports several at once, and the rest wait for room", async () => {
  const most = process.env.EDIT_LOCAL_EXPORTS;
  process.env.EDIT_LOCAL_EXPORTS = "2";
  const size = capacity.machine.totalBytes;
  capacity.machine.totalBytes = 24 * 1024 ** 3;
  const free = spyOn(capacity.machine, "availablePercent").mockReturnValue(70);
  const load = spyOn(capacity.machine, "load").mockReturnValue(1);
  const { dir, home, store, app, native, cleanup } = fixtureHome("parallel-exports");
  const registry = new ExportRegistry(home);
  app.exports = registry;
  const started: string[] = [];
  const releases = new Map<string, () => void>();
  const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 30, width: 64, height: 36, audio: false }, fps: 30 });
  const archive = spyOn(exportCloud, "enabled").mockReturnValue(false);
  const render = spyOn(native.ExportJob, "start").mockImplementation((job) => {
    const name = JSON.parse(job.project.json).name as string;
    started.push(name);
    let release!: () => void;
    const wait = new Promise<void>(resolve => { release = resolve; });
    releases.set(name, release);
    return { cancel: () => release(), wait: async () => { await wait; fs.writeFileSync(job.output, "export"); return { seconds: 1, bytes: 6 }; } };
  });
  try {
    const projects: Project[] = [];
    for (const name of ["one", "two", "three"]) {
      const id = store.create(name, { width: 64, height: 36, fps: 30 }).project.id;
      await store.update(id, "test", p => p.clips.push(clip({ id: "solid", track: p.tracks[0]!.id, start: 0, duration: 30, type: "solid" })));
      projects.push(structuredClone(store.get(id)!.project));
    }
    const options = native.exportDefaults();
    for (const project of projects) await registry.start(store, app.library, project, options, `${dir}/${project.name}.mp4`, { drive: false, keepLocal: true });
    // Two at once (its most), the third in line.
    for (let tries = 0; started.length < 2 && tries < 100; tries++) await Bun.sleep(1);
    expect(started).toEqual(["one", "two"]);
    expect(registry.activity().find(one => one.name === "three")?.state).toBe("queued");
    releases.get("one")!();
    for (let tries = 0; !releases.has("three") && tries < 100; tries++) await Bun.sleep(1);
    expect(started).toEqual(["one", "two", "three"]);
    // Short of memory, one at a time again: nothing starts beside a running export.
    free.mockReturnValue(20);
    expect(capacity.noRoom(1)).toContain("waiting for memory");
    expect(capacity.noRoom(0)).toBeNull();
    releases.get("two")!();
    releases.get("three")!();
    for (let tries = 0; registry.running() && tries < 100; tries++) await Bun.sleep(1);
    expect(registry.running()).toBe(false);
  } finally {
    for (const release of releases.values()) release();
    render.mockRestore();
    plan.mockRestore();
    archive.mockRestore();
    free.mockRestore();
    load.mockRestore();
    capacity.machine.totalBytes = size;
    if (most === undefined) delete process.env.EDIT_LOCAL_EXPORTS;
    else process.env.EDIT_LOCAL_EXPORTS = most;
    cleanup();
  }
});

test("how many exports a Mac runs at once (one per encode engine), and when there's room for another", () => {
  const mac = (chip: string, gb: number, percent: number | null, load = 1, cores = 12): capacity.Machine => ({ chip, totalBytes: gb * 1024 ** 3, cores, availablePercent: () => percent, load: () => load });
  expect(capacity.mostAtOnce(mac("Apple M1", 8, 50), {})).toBe(1);
  // JJ's: 24 GB, but one encoder (Nov 2, two exports there stalled it).
  expect(capacity.mostAtOnce(mac("Apple M4 Pro", 24, 50), {})).toBe(1);
  expect(capacity.mostAtOnce(mac("Apple M3 Max", 64, 50), {})).toBe(2);
  expect(capacity.mostAtOnce(mac("Apple M2 Ultra", 128, 50), {})).toBe(4);
  expect(capacity.mostAtOnce(mac("Intel(R) Xeon(R)", 64, 50), {})).toBe(1);
  expect(capacity.mostAtOnce(mac("Apple M1", 8, 50), { EDIT_LOCAL_EXPORTS: "2" })).toBe(2);
  expect(capacity.noRoom(0, mac("Apple M1", 8, 5), {})).toBeNull();
  expect(capacity.noRoom(1, mac("Apple M4 Pro", 24, 90), {})).toBe(`waiting for the encoder (${THIS_MACHINE} has one)`);
  expect(capacity.noRoom(1, mac("Apple M3 Max", 64, 60), {})).toBeNull();
  expect(capacity.noRoom(2, mac("Apple M3 Max", 64, 60), {})).toBe(`waiting for an encoder (${THIS_MACHINE} has 2)`);
  expect(capacity.noRoom(1, mac("Apple M3 Max", 64, 30), {})).toContain("waiting for memory");
  expect(capacity.noRoom(1, mac("Apple M3 Max", 64, 60, 10), {})).toContain("less busy");
  expect(capacity.noRoom(1, mac("Apple M3 Max", 64, null), {})).toContain("can't be read");
});

test("a finished export's upload is a job of its own: a restart meanwhile sends the file again, never exports it again", async () => {
  const { dir, home, store, app, native, cleanup } = fixtureHome("archive-job");
  const registry = new ExportRegistry(home);
  app.exports = registry;
  const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 30, width: 64, height: 36, audio: false }, fps: 30 });
  const render = spyOn(native.ExportJob, "start").mockImplementation((job) => ({ cancel: () => {}, wait: async () => { fs.writeFileSync(job.output, "export"); return { seconds: 1, bytes: 6 }; } }));
  let release!: () => void;
  const held = new Promise<void>((resolve) => { release = resolve; });
  const uploaded: string[] = [];
  const enabled = spyOn(exportCloud, "enabled").mockReturnValue(true);
  const upload = spyOn(exportCloud, "upload").mockImplementation(async (path, key) => { uploaded.push(key); await held; void path; });
  const head = spyOn(exportCloud, "head").mockResolvedValue({ size: 6 });
  const wanted = spyOn(seams.drive, "wanted").mockReturnValue(false);
  try {
    const id = store.create("archived", { width: 64, height: 36, fps: 30 }).project.id;
    await store.update(id, "test", (p) => p.clips.push(clip({ id: "solid", track: p.tracks[0]!.id, start: 0, duration: 30, type: "solid" })));
    const output = `${dir}/archived.mp4`;
    await registry.start(store, app.library, structuredClone(store.get(id)!.project), native.exportDefaults(), output, { drive: false });
    for (let tries = 0; uploaded.length === 0 && tries < 500; tries++) await Bun.sleep(5);
    // Uploading: the export's job is over, the archive's is on the list.
    const listed = (JSON.parse(fs.readFileSync(`${home}/jobs.json`, "utf8")) as { key: string; kind: string; args: { output?: string } }[]);
    expect(listed.map((job) => job.kind)).toEqual(["archive"]);
    expect(listed[0]!.args.output).toBe(output);
    release();
    for (let tries = 0; registry.archiving() && tries < 500; tries++) await Bun.sleep(5);
    for (let tries = 0; JSON.parse(fs.readFileSync(`${home}/jobs.json`, "utf8")).length > 0 && tries < 100; tries++) await Bun.sleep(5);
    expect(JSON.parse(fs.readFileSync(`${home}/jobs.json`, "utf8"))).toEqual([]);
    // What a restart does with that job: the file goes up again and is listed, nothing renders.
    fs.writeFileSync(output, "export");
    const renders = render.mock.calls.length;
    await archiveFinished(home, id, output, "edit/exports/x/archived.mp4", { path: output, name: "archived.mp4", finished_ms: 1, seconds: 1, bytes: 6, frames: 30, whole: true, format: "h264", cloudKey: "edit/exports/x/archived.mp4" });
    expect(uploaded.at(-1)).toBe("edit/exports/x/archived.mp4");
    expect(render.mock.calls.length).toBe(renders);
    expect(listExports(home, id).some((one) => one.cloudKey === "edit/exports/x/archived.mp4")).toBe(true);
  } finally {
    release();
    render.mockRestore(); plan.mockRestore(); enabled.mockRestore(); upload.mockRestore(); head.mockRestore(); wanted.mockRestore(); cleanup();
  }
});

test("smooth playback's render gives its place to an export someone asks for, waits behind the ones in line, and isn't an export itself", async () => {
  // Sphe, Nov 3: with three exports queued, the edit open here got no smooth playback until all were done ("cut the line").
  // Nov 20: on a one-encoder Mac the export then sat at 0% behind the render for minutes (for ever when it hung), and
  // the render, given the place before an export in line, was only told to give way to it at once: an export goes first.
  const most = process.env.EDIT_LOCAL_EXPORTS;
  process.env.EDIT_LOCAL_EXPORTS = "1";
  const { dir, home, store, app, native, cleanup } = fixtureHome("playback-turn");
  const registry = new ExportRegistry(home);
  app.exports = registry;
  const started: string[] = [];
  const releases = new Map<string, () => void>();
  const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 30, width: 64, height: 36, audio: false }, fps: 30 });
  const archive = spyOn(exportCloud, "enabled").mockReturnValue(false);
  const render = spyOn(native.ExportJob, "start").mockImplementation((job) => {
    const name = JSON.parse(job.project.json).name as string;
    started.push(name);
    let release!: () => void;
    const wait = new Promise<void>(resolve => { release = resolve; });
    releases.set(name, release);
    return { cancel: () => release(), wait: async () => { await wait; fs.writeFileSync(job.output, "export"); return { seconds: 1, bytes: 6 }; } };
  });
  const events: { id?: string; state?: string; waiting?: string; phase?: string }[] = [];
  const unsubscribe = store.subscribe((event) => { if (event.type === "export") events.push(event as never); });
  try {
    // Nothing exporting: a place at once, and nothing waits on it as on an export.
    let gaveWay = 0;
    const alone = registry.takeTurn(() => { throw new Error("given at once"); }, () => { gaveWay += 1; setTimeout(() => alone.release!(), 5); });
    expect(alone.release).not.toBeNull();
    expect(registry.localRunning()).toBe(false);
    expect(registry.running()).toBe(false);
    const projects: Project[] = [];
    for (const name of ["one", "two", "three"]) {
      const id = store.create(name, { width: 64, height: 36, fps: 30 }).project.id;
      await store.update(id, "test", p => p.clips.push(clip({ id: "solid", track: p.tracks[0]!.id, start: 0, duration: 30, type: "solid" })));
      projects.push(structuredClone(store.get(id)!.project));
    }
    const options = native.exportDefaults();
    // An export asked for meanwhile: the render is told to give way, and the export starts as it lets go (within a second).
    const asked = Date.now();
    await registry.start(store, app.library, projects[0]!, options, `${dir}/one.mp4`, { drive: false, keepLocal: true });
    expect(gaveWay).toBe(1);
    expect(registry.activity().find(one => one.name === "one")).toMatchObject({ state: "queued", waiting: "#1 · waiting for smooth playback's render to stop" });
    for (let tries = 0; started.length < 1 && tries < 200; tries++) await Bun.sleep(5);
    expect(started).toEqual(["one"]);
    expect(Date.now() - asked).toBeLessThan(1000);
    expect(registry.localRunning()).toBe(true);
    alone.release!();
    // "two" in line behind "one"; playback asks after it and waits behind it now.
    await registry.start(store, app.library, projects[1]!, options, `${dir}/two.mp4`, { drive: false, keepLocal: true });
    expect(registry.activity().find(one => one.name === "two")).toMatchObject({ state: "queued", waiting: `#2 behind one export · waiting for the encoder (${THIS_MACHINE} has one)` });
    // Its place is said first (#2 behind one export), then what it waits for beside it.
    expect(events.filter(one => one.id === projects[1]!.id && one.state === "queued").map(one => one.waiting)).toContain(`#2 behind one export · waiting for the encoder (${THIS_MACHINE} has one)`);
    expect(events.some(one => one.id === projects[0]!.id && one.phase === "starting the export")).toBe(true);
    let given: (() => void) | null = null;
    const turn = registry.takeTurn((release) => { given = release; }, () => {});
    expect(turn.release).toBeNull();
    // A wait dropped is never served.
    const dropped = registry.takeTurn(() => { throw new Error("dropped"); });
    dropped.cancel();
    releases.get("one")!();
    for (let tries = 0; started.length < 2 && tries < 100; tries++) await Bun.sleep(1);
    expect(started).toEqual(["one", "two"]);
    expect(given).toBeNull();
    releases.get("two")!();
    for (let tries = 0; given === null && tries < 100; tries++) await Bun.sleep(1);
    expect(given).not.toBeNull();
    // A render that can't give way (no way to stop it) is waited for, saying so.
    given!();
    const stuck = registry.takeTurn(() => { throw new Error("given at once"); });
    expect(stuck.release).not.toBeNull();
    await registry.start(store, app.library, projects[2]!, options, `${dir}/three.mp4`, { drive: false, keepLocal: true });
    expect(registry.activity().find(one => one.name === "three")).toMatchObject({ state: "queued", waiting: "#1 · waiting for smooth playback's render to finish" });
    // Its release lets the export go.
    stuck.release!();
    for (let tries = 0; started.length < 3 && tries < 100; tries++) await Bun.sleep(1);
    expect(started).toEqual(["one", "two", "three"]);
    releases.get("three")!();
    for (let tries = 0; registry.running() && tries < 100; tries++) await Bun.sleep(1);
    expect(registry.running()).toBe(false);
  } finally {
    unsubscribe();
    for (const release of releases.values()) release();
    render.mockRestore(); archive.mockRestore(); plan.mockRestore();
    if (most === undefined) delete process.env.EDIT_LOCAL_EXPORTS;
    else process.env.EDIT_LOCAL_EXPORTS = most;
    cleanup();
  }
});

test("a share's export keeps for a restart the edit without its watermark, the watermark, and the share", async () => {
  // The audit, Nov 3: a share's export cut by a restart came back a plain export, and its next Share exported the edit again.
  const most = process.env.EDIT_LOCAL_EXPORTS;
  process.env.EDIT_LOCAL_EXPORTS = "1";
  const { dir, home, store, app, native, cleanup } = fixtureHome("share-resume");
  const registry = new ExportRegistry(home);
  app.exports = registry;
  const { timelineHash, withWatermarkKey, optionsKey } = await import("../src/exports.ts");
  const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 30, width: 64, height: 36, audio: false }, fps: 30 });
  const archive = spyOn(exportCloud, "enabled").mockReturnValue(false);
  const marked = spyOn(seams.channelMarks, "addWatermark").mockImplementation(async (_app, _cache, project) => ({ ...project, media: [...project.media, { id: "watermark-sx", name: "SX watermark", path: "/tmp/logo.png", kind: "image", duration: 1, width: 64, height: 64, fps: 0, has_audio: false }] }) as Project);
  let release!: () => void;
  const render = spyOn(native.ExportJob, "start").mockImplementation((job) => {
    const wait = new Promise<void>(resolve => { release = resolve; });
    expect(JSON.parse(job.project.json).media.some((one: { id: string }) => one.id === "watermark-sx")).toBe(true);
    return { cancel: () => release(), wait: async () => { await wait; fs.writeFileSync(job.output, "export"); return { seconds: 1, bytes: 6 }; } };
  });
  try {
    const id = store.create("shared", { width: 64, height: 36, fps: 30 }).project.id;
    await store.update(id, "test", p => p.clips.push(clip({ id: "solid", track: p.tracks[0]!.id, start: 0, duration: 30, type: "solid" })));
    const edit = structuredClone(store.get(id)!.project);
    const options = native.exportDefaults();
    await registry.start(store, app.library, edit, options, `${dir}/shared.mp4`, { share: true, replace: true, note: "Fixes", watermark: "logo-1" });
    const job = (JSON.parse(fs.readFileSync(`${home}/jobs.json`, "utf8")) as { kind: string; args: Record<string, unknown> }[]).find(one => one.kind === "export")!;
    expect(job.args).toMatchObject({ share: true, replace: true, note: "Fixes", watermark: "logo-1" });
    // The edit itself is kept: a restart puts the watermark on again, so the share that asked follows it.
    const kept = resumeSnapshot(home, id, job.args)!;
    expect(kept.media.some(one => one.id === "watermark-sx")).toBe(false);
    expect(registry.runningFor(id)).toMatchObject({ timeline: timelineHash(kept), options: withWatermarkKey(optionsKey(options), "logo-1") });
  } finally {
    release?.();
    for (let tries = 0; registry.running() && tries < 100; tries++) await Bun.sleep(1);
    render.mockRestore(); archive.mockRestore(); plan.mockRestore(); marked.mockRestore();
    if (most === undefined) delete process.env.EDIT_LOCAL_EXPORTS;
    else process.env.EDIT_LOCAL_EXPORTS = most;
    cleanup();
  }
});

test("short of room, kept copies go older first: each project's newest stays while 20 GB is free", () => {
  // Sphe, Nov 3: "keep newest per project"; at 60 GB every re-export on a 256 GB Mac fetched its last export back first.
  const home = fs.mkdtempSync(`${os.tmpdir()}/edit-kept-`);
  try {
    const file = (name: string) => {
      const path = `${home}/${name}.mp4`;
      fs.writeFileSync(path, Buffer.alloc(10));
      return path;
    };
    const record = (name: string, at: number, cloud = true) => ({ path: file(name), name: `${name}.mp4`, finished_ms: at, seconds: 1, bytes: 10, frames: 30, whole: true, format: "h264", ...(cloud ? { cloudKey: `edit/exports/${name}.mp4` } : {}) });
    const write = () => fs.writeFileSync(`${home}/exports.json`, JSON.stringify({
      a: [record("a1", 1), record("a2", 5)],
      b: [record("b1", 2), record("b2", 3)],
      c: [record("c1", 4, false)],
      d: [record("d1", 6)],
    }));
    write();
    const there = () => ["a1", "a2", "b1", "b2", "c1", "d1"].filter((name) => fs.existsSync(`${home}/${name}.mp4`));
    // Room to spare: nothing goes.
    expect(dropKept(home, `${home}/d1.mp4`, () => 100e9)).toBe(0);
    expect(there()).toEqual(["a1", "a2", "b1", "b2", "c1", "d1"]);
    // 26 GB free: the older copies go, each project's newest stays (c1 was never archived: always kept).
    expect(dropKept(home, `${home}/d1.mp4`, () => 26e9)).toBe(20);
    expect(there()).toEqual(["a2", "b2", "c1", "d1"]);
    // Under 20 GB: other projects' newest go too, the oldest first, until there's room.
    let free = 15e9;
    const rm = fs.rmSync;
    const removed = spyOn(fs, "rmSync").mockImplementation(((path: fs.PathLike, options?: fs.RmOptions) => { free += 6e9; rm(path, options); }) as typeof fs.rmSync);
    try {
      dropKept(home, `${home}/d1.mp4`, () => free);
    } finally { removed.mockRestore(); }
    expect(there()).toEqual(["a2", "c1", "d1"]);
  } finally { fs.rmSync(home, { recursive: true, force: true }); }
});

test("short of room, a kept copy another export is copying its chunks out of stays (the Nov 21 audit)", async () => {
  const filePins = await import("../src/file_pins.ts");
  const home = fs.mkdtempSync(`${os.tmpdir()}/edit-kept-pinned-`);
  try {
    const record = (name: string, at: number) => {
      const path = `${home}/${name}.mp4`;
      fs.writeFileSync(path, Buffer.alloc(10));
      return { path, name: `${name}.mp4`, finished_ms: at, seconds: 1, bytes: 10, frames: 30, whole: true, format: "h264", cloudKey: `edit/exports/${name}.mp4` };
    };
    fs.writeFileSync(`${home}/exports.json`, JSON.stringify({ a: [record("a1", 1), record("a2", 5)], d: [record("d1", 6)] }));
    // An export of a reads its unchanged chunks out of a1 (its manifest names it): held.
    const release = filePins.pin([`${home}/a1.mp4`]);
    expect(dropKept(home, `${home}/d1.mp4`, () => 26e9)).toBe(0);
    expect(fs.existsSync(`${home}/a1.mp4`)).toBe(true);
    // Let go: it goes as before.
    release();
    expect(dropKept(home, `${home}/d1.mp4`, () => 26e9)).toBe(10);
  } finally { fs.rmSync(home, { recursive: true, force: true }); }
});

test("a report's memory is the share macOS calls available, not the free pages", () => {
  const given = { chip: "Apple M4 Pro", totalBytes: 25.8e9, cores: 12, availablePercent: () => 46, load: () => 1 };
  expect(capacity.memorySummary(given)).toBe("46% available of 25.8 GB");
  expect(capacity.memorySummary({ ...given, availablePercent: () => null })).toBe("? available of 25.8 GB");
});

test("cancelling a running export while forExport is in flight aborts prep, releases the slot, and starts the next queued export", async () => {
  const most = process.env.EDIT_LOCAL_EXPORTS;
  process.env.EDIT_LOCAL_EXPORTS = "1";
  const { dir, home, store, app, native, cleanup } = fixtureHome("cancel-in-prep");
  const registry = new ExportRegistry(home);
  app.exports = registry;
  const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 30, width: 64, height: 36, audio: false }, fps: 30 });
  const archive = spyOn(exportCloud, "enabled").mockReturnValue(false);
  const started: string[] = [];
  const render = spyOn(native.ExportJob, "start").mockImplementation((job) => {
    const name = JSON.parse(job.project.json).name as string;
    started.push(name);
    return {
      cancel: () => {},
      wait: async () => {
        fs.writeFileSync(job.output, "export");
        return { seconds: 1, bytes: 6 };
      },
    };
  });
  let inPrep!: () => void;
  const entered = new Promise<void>((resolve) => { inPrep = resolve; });
  let firstSignal: AbortSignal | undefined;
  const firstId = store.create("First", { width: 64, height: 36, fps: 30 }).project.id;
  const secondId = store.create("Second", { width: 64, height: 36, fps: 30 }).project.id;
  await store.update(firstId, "test", (p) => p.clips.push(clip({ id: "s1", track: p.tracks[0]!.id, start: 0, duration: 30, type: "solid" })));
  await store.update(secondId, "test", (p) => p.clips.push(clip({ id: "s2", track: p.tracks[0]!.id, start: 0, duration: 30, type: "solid" })));
  const prep = spyOn(seams.cloudMedia, "forExport").mockImplementation(async (project, _start, _end, _cache, _cancelled, _onPrep, signal) => {
    if (project.id === firstId) {
      firstSignal = signal;
      inPrep();
      await new Promise<void>((resolve) => {
        if (signal?.aborted) return resolve();
        signal?.addEventListener("abort", () => resolve(), { once: true });
      });
      throw new Error("cancelled");
    }
    return [project, { release: () => {} }];
  });
  try {
    const options = native.exportDefaults();
    await registry.start(store, app.library, structuredClone(store.get(firstId)!.project), options, `${dir}/first.mp4`, { drive: false, keepLocal: true });
    await entered;
    await registry.start(store, app.library, structuredClone(store.get(secondId)!.project), options, `${dir}/second.mp4`, { drive: false, keepLocal: true });
    expect(registry.activity().find((one) => one.id === secondId)?.state).toBe("queued");

    expect(registry.cancel(firstId)).toBe(true);
    expect(firstSignal?.aborted).toBe(true);

    for (let tries = 0; (registry.running() || registry.activity().find((one) => one.id === secondId)?.state !== "done") && tries < 200; tries++) await Bun.sleep(5);
    expect(started).toEqual(["Second"]);
    expect(registry.activity().find((one) => one.id === firstId)?.state).toBe("cancelled");
    expect(registry.activity().find((one) => one.id === secondId)?.state).toBe("done");
  } finally {
    prep.mockRestore();
    render.mockRestore();
    archive.mockRestore();
    plan.mockRestore();
    if (most === undefined) delete process.env.EDIT_LOCAL_EXPORTS;
    else process.env.EDIT_LOCAL_EXPORTS = most;
    cleanup();
  }
});

test("signed out, an export of footage only the cloud has waits for a sign-in before anything renders, never run through its chunks, the chunks again and the whole export into the refusal (Dec 1, #23)", async () => {
  const token = process.env.EDIT_RELAY_TOKEN;
  delete process.env.EDIT_RELAY_TOKEN;
  const { dir, home, store, app, native, cleanup } = fixtureHome("export-signed-out");
  const registry = new ExportRegistry(home);
  app.exports = registry;
  const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 30, width: 64, height: 36, audio: false }, fps: 30 });
  const archive = spyOn(exportCloud, "enabled").mockReturnValue(false);
  const render = spyOn(native.ExportJob, "start").mockImplementation(() => ({ cancel: () => {}, wait: async () => { throw new Error("could not decode <url> failed to fill whole buffer"); } }));
  const free = room.free;
  room.free = () => 1e15;
  try {
    const id = store.create("SMART Cops", { width: 64, height: 36, fps: 30 }).project.id;
    await store.update(id, "test", (p) => {
      p.media.push({ id: "m", name: "tape", path: "http://127.0.0.1:7700/api/cloud/preview/edit/proxies/x.mp4", kind: "video", duration: 60, width: 64, height: 36, fps: 30, has_audio: false, cloud: { source: "sha256:abc", original: "edit/originals/sha256/abc.mp4", proxy: "edit/proxies/x.mp4", size: 1 } });
      p.clips.push(clip({ id: "c", track: p.tracks[0]!.id, start: 0, duration: 30, type: "video", media: "m" }));
    });
    await registry.start(store, app.library, store.get(id)!.project, native.exportDefaults(), `${dir}/out.mp4`, { drive: false, keepLocal: true });
    for (let tries = 0; registry.runningFor(id) !== null && tries < 200; tries++) await Bun.sleep(5);
    expect(render).not.toHaveBeenCalled();
    // Waiting for the sign-in (woken by it: jobs.ts `wakePassing` takes "signin"), not failed with a Retry to press.
    const job = jobs.get(home, jobs.keyOf("export", id));
    expect(job).toMatchObject({ state: "waiting" });
    expect(job!.why).toMatch(/^Sign in to Edit/);
  } finally {
    if (token !== undefined) process.env.EDIT_RELAY_TOKEN = token;
    room.free = free;
    render.mockRestore();
    archive.mockRestore();
    plan.mockRestore();
    cleanup();
  }
});

// #37, kenobi Dec 1: a 47-minute share was asked for 7.4 GB at its start, passed at 7.9 GB free, then asked for 8.6 GB
// as it began (its review copy counted only there) and failed three times in seconds with "free about 1 GB".
test("an export's room is one sum at its start, as it begins and when the disk runs out: what it says it needs is what lets it go (#37)", async () => {
  const { exportBytes, exportNeed, expectedBytes, reviewBytes, roomFor, roomShort } = await import("../src/exports.ts");
  const oneDisk = () => 1;
  const plan = { start: 0, end: 85_725, width: 1920, height: 1080, audio: true };
  const high = { format: "h264", quality: "high", target_mb: null } as never;
  const bytes = exportBytes(high, plan, 30);
  const review = reviewBytes(85_725 / 30);
  // The old pair, as kenobi met it: the start's check passed at 7.9 GB free, the one as it began didn't.
  expect(roomFor(bytes, "/cache", "/out", () => 7.9e9, oneDisk)).toBeNull();
  expect(roomShort(bytes, review, "/cache", "/out", () => 7.9e9, oneDisk)).toBeGreaterThan(0);
  // Now one sum: at every free space, the start's line and the check as it begins agree, and having what the line
  // says is enough.
  const sizes = { bytes, review, restore: 0 };
  for (let free = 0; free <= 20e9; free += 0.1e9) {
    const line = roomFor(sizes, "/cache", "/out", () => free, oneDisk);
    expect([free, line === null]).toEqual([free, roomShort(sizes, 0, "/cache", "/out", () => free, oneDisk) <= 0]);
    if (line === null) continue;
    const needs = Number(/needs about ([\d.]+) GB free/u.exec(line)?.[1]) * 1e9;
    expect([free, roomFor(sizes, "/cache", "/out", () => needs + 0.05e9, oneDisk)]).toEqual([free, null]);
  }
  // The chunks a run cut short left are written: only the rest is asked for again; the last export fetched back to
  // copy its chunks from is asked for on the export folder's disk.
  expect(roomShort({ ...sizes, made: 0.5 }, 0, "/cache", "/out", () => 5e9, oneDisk)).toBeLessThan(roomShort(sizes, 0, "/cache", "/out", () => 5e9, oneDisk));
  const twoDisks = (path: string) => (path === "/cache" ? 1 : 2);
  expect(exportNeed({ ...sizes, restore: 2e9 }, "/cache", "/out", twoDisks).find((one) => one.path === "/out")!.bytes).toBe(exportNeed(sizes, "/cache", "/out", twoDisks).find((one) => one.path === "/out")!.bytes + 2e9);
  // Its size by the last export of it here when that came out smaller than the reckoning by pixels (a quarter more for
  // what changed), never more than the reckoning.
  const last = { size: 1.5e9, fps: 30, chunks: [{ frames: 85_725 }] };
  expect(expectedBytes(high, plan, 30, last)).toBe(Math.ceil(1.5e9 * 1.25));
  expect(expectedBytes(high, plan, 30, { ...last, size: 9e9 })).toBe(bytes);
  expect(expectedBytes(high, plan, 30, null)).toBe(bytes);
  expect(expectedBytes(high, { ...plan, end: 85_725 / 2 }, 30, last)).toBe(Math.ceil(0.75e9 * 1.25));
  // Only for an export like the last: a size asked for is that size, and a ProRes .mov after an MP4 is reckoned anew.
  const sized = { format: "h264", quality: "high", target_mb: 10_000_000 } as never;
  expect(expectedBytes(sized, plan, 30, last)).toBe(exportBytes(sized, plan, 30));
  const prores = { format: "prores", quality: "high", target_mb: null } as never;
  expect(expectedBytes(prores, plan, 30, { ...last, output: "/x/last.mp4" })).toBe(exportBytes(prores, plan, 30));
  expect(expectedBytes(high, plan, 30, { ...last, output: "/x/last.mp4" })).toBe(Math.ceil(1.5e9 * 1.25));
});

test("signed out, an export of footage on this computer keeps its own failure: an engine given up on goes again by itself, never waiting for a sign-in it doesn't need (the Dec 1 review of #23)", async () => {
  const token = process.env.EDIT_RELAY_TOKEN;
  delete process.env.EDIT_RELAY_TOKEN;
  const { dir, home, store, app, native, cleanup } = fixtureHome("export-signed-out-local");
  const registry = new ExportRegistry(home);
  app.exports = registry;
  const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 30, width: 64, height: 36, audio: false }, fps: 30 });
  const archive = spyOn(exportCloud, "enabled").mockReturnValue(false);
  const render = spyOn(native.ExportJob, "start").mockImplementation(() => ({ cancel: () => {}, wait: async () => { throw new EngineAbandoned("the video's render", 60_000); } }));
  const free = room.free;
  room.free = () => 1e15;
  try {
    const tape = `${dir}/tape.mp4`;
    fs.writeFileSync(tape, "");
    const id = store.create("Local tape", { width: 64, height: 36, fps: 30 }).project.id;
    await store.update(id, "test", (p) => {
      p.media.push({ id: "m", name: "tape", path: tape, kind: "video", duration: 60, width: 64, height: 36, fps: 30, has_audio: false });
      p.clips.push(clip({ id: "c", track: p.tracks[0]!.id, start: 0, duration: 30, type: "video", media: "m" }));
    });
    await registry.start(store, app.library, store.get(id)!.project, native.exportDefaults(), `${dir}/out.mp4`, { drive: false, keepLocal: true });
    for (let tries = 0; registry.runningFor(id) !== null && tries < 200; tries++) await Bun.sleep(5);
    expect(render).toHaveBeenCalled();
    const job = jobs.get(home, jobs.keyOf("export", id));
    expect(job).toMatchObject({ state: "waiting" });
    expect(job!.why).not.toMatch(/Sign in/);
    expect(job!.why).toMatch(/made no progress/);
  } finally {
    if (token !== undefined) process.env.EDIT_RELAY_TOKEN = token;
    room.free = free;
    render.mockRestore();
    archive.mockRestore();
    plan.mockRestore();
    cleanup();
  }
});
