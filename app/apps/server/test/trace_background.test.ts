// trace.ts adopted by removal and the cache (Sphe, Dec 2: know exactly how long each stage takes): a project's removal
// reads back as one job, `edit timeline removal:<project>`, begun with the plan that queued its first piece, its look
// for the mark and each cell under it, ended once nothing is out with its pieces counted (a plan that queues nothing is
// no job); room asked of the cache is a wait of whatever asked, with the cleaner's pass a job under it.

import { afterEach, expect, test } from "bun:test";
import * as fs from "node:fs";

import * as agentLibrary from "../src/agent_library.ts";
import { makeRoomAsync } from "../src/cache_cleanup.ts";
import type { Project } from "../src/model.ts";
import { join } from "../src/paths.ts";
import * as asks from "../src/removal_asks.ts";
import * as removal from "../src/removal_lesson.ts";
import * as schedule from "../src/removal_schedule.ts";
import * as storage from "../src/storage.ts";
import * as trace from "../src/trace.ts";
import * as traceRead from "../src/trace_read.ts";
import * as wm from "../src/watermark_removal.ts";
import { fixtureHome } from "./helpers/home.ts";

const watchMs = schedule.timing.watchMs;
afterEach(() => {
  schedule.timing.watchMs = watchMs;
  schedule.reset();
  wm.useEngine(null);
  wm.useShelf(null);
  wm.reset();
  asks.reset();
  agentLibrary.useSkillsForTests([]);
  trace.resetForTests();
});

test("a project's removal is one job: its plan, the look for its mark and each cell under it, its pieces counted; a plan with nothing to do is none", async () => {
  const { app, dir, home, store, cleanup } = fixtureHome("trace-removal");
  // The agent told when the run is done (never a real Claude here).
  const told: string[] = [];
  (app as unknown as { agents: unknown }).agents = { chat: () => ({ running: false }), send: async (_project: string, text: string) => void told.push(text) };
  trace.openFile(home);
  schedule.timing.watchMs = 50;
  const stop = schedule.start(app);
  agentLibrary.useSkillsForTests([{ name: removal.SKILL, key: agentLibrary.ownKey("skill", "ch-marks--edit", removal.SKILL), text: removal.write(removal.changed(null, { watermarks: true }, [])) }]);
  wm.useEngine({
    learn: async () => {
      await Bun.sleep(30);
      return JSON.stringify({ version: 1 });
    },
    remove: async (piece) => {
      await Bun.sleep(20);
      // The first cell has no mark in it; the others' come out with too much of it left (done once more, then left).
      return piece.from === 0 ? null : { left: 0.6, filled: 0.1, region: [0.1, 0.1, 0.2, 0.2], frames: 300, marked: 300, took: 0.02 };
    },
  });
  wm.useShelf(wm.shelfIn(join(dir, "shelf"), () => false));
  try {
    const tape = join(dir, "tape.mp4");
    fs.writeFileSync(tape, "a stand-in tape with a mark");
    const live = store.create("Gen Alpha", { width: 1920, height: 1080, fps: 30 }).project;
    const project = structuredClone(live) as Project;
    project.media = [{ id: "m", name: "tape", path: tape, kind: "video", duration: 70, width: 1280, height: 720, fps: 30, has_audio: false }];
    project.clips = [{ id: "c", track: "v1", start: 0, duration: 70 * 30, color: "blue", fade_in: 0, fade_out: 0, type: "video", media: "m", source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1 }];
    project.channel = "ch-marks";
    await store.replace(live.id, null, project, "test");
    await schedule.ensure(app, live.id);
    await wm.settled();
    // Done once more (left over 35%): planned again and run again, then given up on.
    for (let round = 0; round < 3; round++) {
      await schedule.ensure(app, live.id);
      await wm.settled();
    }
    const until = Date.now() + 5_000;
    while (trace.find("removal", live.id) !== null && Date.now() < until) await Bun.sleep(20);
    expect(trace.find("removal", live.id)).toBeNull();
    await trace.flush();
    const spans = await traceRead.read(join(home, "logs"));
    const line = traceRead.timeline(spans, `removal:${live.id}`);
    expect(line).not.toBeNull();
    const job = line!.job;
    expect(job).toMatchObject({ kind: "removal", name: "removal", key: `removal:${live.id}`, subject: live.id, title: "Gen Alpha", outcome: "ok" });
    const under = line!.spans.filter((one) => one.job === job.id && one.id !== job.id);
    const names = under.map((one) => one.name);
    // The plan that opened it starts with it; the look and the cells are its stages.
    const plan = under.find((one) => one.name === "plan")!;
    expect(Math.abs(plan.start - job.start)).toBeLessThanOrEqual(2);
    expect(names).toContain("look for its mark");
    expect(under.find((one) => one.name === "look for its mark")?.attrs).toMatchObject({ media: "m", mark: "found" });
    expect(names).toContain("learn its mark");
    const cells = under.filter((one) => one.name === "watermark cell");
    expect(cells.length).toBeGreaterThanOrEqual(3);
    expect(cells.find((one) => one.attrs?.from === 0)).toMatchObject({ outcome: "ok", attrs: { result: "no mark there" } });
    expect(cells.find((one) => one.attrs?.from === 30)).toMatchObject({ outcome: "failed", reason: "60% of the mark still found" });
    expect(cells.every((one) => typeof one.attrs?.queued_ms === "number")).toBe(true);
    expect(names).toContain("clean");
    expect(job.attrs).toMatchObject({ no_mark: 1, failed: 2, watermark_pieces: 3, blur_pieces: 0 });
    expect(traceRead.timelineText(line!, 120)).toContain("watermark cell");
    expect(told.length).toBe(1);
    // A plan with nothing to do (all of it done): no job of its own.
    const jobs = spans.filter((one) => one.id === one.job && one.kind === "removal").length;
    await schedule.ensure(app, live.id);
    await wm.settled();
    await Bun.sleep(150);
    await trace.flush();
    expect((await traceRead.read(join(home, "logs"))).filter((one) => one.id === one.job && one.kind === "removal").length).toBe(jobs);
  } finally {
    stop();
    cleanup();
  }
});

test("room asked of the cache is a wait of whatever asked, the cleaner's pass for it a job under that wait with what it freed", async () => {
  const { app, home, cleanup } = fixtureHome("trace-room");
  trace.openFile(home);
  const before = storage.diskHooks.makeRoomAsync;
  storage.diskHooks.makeRoomAsync = (wanted) => makeRoomAsync(app, wanted);
  try {
    const asker = trace.job("render", "effect render", { subject: "p1" });
    // More than the disk has: the pass runs and can't make it.
    const wanted = storage.freeBytes(app.store.cacheDir()) + 1e15;
    await trace.within(asker, () => storage.askForRoomAsync(wanted, Date.now() + 3_600_000));
    asker.end();
    await trace.flush();
    const line = traceRead.timeline(await traceRead.read(join(home, "logs")), asker.id)!;
    const wait = line.spans.find((one) => one.name === "room on the disk")!;
    expect(wait).toMatchObject({ wait: true, parent: asker.id, attrs: { wanted_bytes: wanted } });
    const pass = line.spans.find((one) => one.id === one.job && one.kind === "cache")!;
    expect(pass).toMatchObject({ name: "room for work", parent: wait.id, outcome: "ok", key: "cache:room" });
    expect(typeof pass.attrs?.freed_bytes).toBe("number");
    expect(line.spans.some((one) => one.job === pass.id && one.name === "the cache")).toBe(true);
  } finally {
    storage.diskHooks.makeRoomAsync = before;
    cleanup();
  }
});
