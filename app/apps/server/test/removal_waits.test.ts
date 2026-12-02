// removal_schedule.ts's waits (Dec 1, #23 and #35): a restarted kenobi, signed out, ran every resumed piece of its
// removal into the relay's refusal and kept each failed ("its watermark stays", "couldn't be tracked"), and Edit's own
// work took a cloud project's lock from the machine exporting it. Now a removal waits for a sign-in, or for this
// computer to be the one editing the project, says so in `edit jobs`, and goes on by itself once that's over.

import { afterEach, expect, test } from "bun:test";
import * as fs from "node:fs";

import * as agentLibrary from "../src/agent_library.ts";
import { Cloud, Entry } from "../src/cloud_projects.ts";
import * as failure from "../src/failure.ts";
import * as jobs from "../src/jobs.ts";
import type { Media, Project } from "../src/model.ts";
import * as asks from "../src/removal_asks.ts";
import * as removal from "../src/removal_lesson.ts";
import * as schedule from "../src/removal_schedule.ts";
import type { WatermarkPiece } from "../src/native/index.ts";
import { join } from "../src/paths.ts";
import * as wm from "../src/watermark_removal.ts";
import { fixtureHome } from "./helpers/home.ts";

const token = process.env.EDIT_RELAY_TOKEN;
afterEach(() => {
  if (token === undefined) delete process.env.EDIT_RELAY_TOKEN;
  else process.env.EDIT_RELAY_TOKEN = token;
  schedule.reset();
  agentLibrary.useSkillsForTests([]);
});

/** A channel taught to take their text out by itself (removal_lesson.ts), as its projects are. */
function teachText(): void {
  agentLibrary.useSkillsForTests([{ name: removal.SKILL, key: agentLibrary.ownKey("skill", "ch-taught--edit", removal.SKILL), text: removal.write(removal.changed(null, { text: true }, [])) }]);
}

/** Footage whose original is only in the cloud (no copy of it here). */
const inCloud = (): Media => ({ id: "m", name: "tape", path: "http://127.0.0.1:7700/api/cloud/preview/edit/proxies/x.mp4", kind: "video", duration: 60, width: 1280, height: 720, fps: 30, has_audio: false, cloud: { source: "sha256:abc", original: "edit/originals/sha256/abc.mp4", proxy: "edit/proxies/x.mp4", size: 1 } }) as Media;

test("signed out, a removal of footage only the cloud has waits for a sign-in, is listed so, and holds an export for one; a cloud project this computer doesn't hold waits for it to edit it", async () => {
  delete process.env.EDIT_RELAY_TOKEN;
  const { app, home, store, cleanup } = fixtureHome("removal-waits");
  const cloud = new Cloud(home, "kenobi");
  cloud.attach(store);
  const stop = schedule.start(app);
  teachText();
  try {
    // Only here, its footage only in the cloud: signed out, it waits for a sign-in.
    const local = store.create("Local", { width: 1920, height: 1080, fps: 30 }).project;
    const withFootage = structuredClone(local) as Project;
    withFootage.media = [inCloud()];
    withFootage.channel = "ch-taught";
    await store.replace(local.id, null, withFootage, "test");
    expect(schedule.heldBack(app, local.id)?.why).toBe("signin");
    // Footage here: nothing to wait for.
    const plain = store.create("Plain", { width: 1920, height: 1080, fps: 30 }).project;
    expect(schedule.heldBack(app, plain.id)).toBeNull();
    // A cloud project (SMART Cops on kenobi): signed out, it waits for a sign-in.
    const shared = store.create("SMART Cops", { width: 1920, height: 1080, fps: 30 }).project;
    cloud.projects.set(shared.id, new Entry({ rev: 7, dirty: false }));
    expect(schedule.heldBack(app, shared.id)?.why).toBe("signin");
    await schedule.ensure(app, local.id);
    const listed = jobs.shownNow().find((one) => one.project === local.id);
    expect(listed).toMatchObject({ kind: "removal", state: "waiting", why: "waiting for a sign-in" });
    // An export of it waits for the sign-in too (failure.ts "signin": woken by it), never goes out uncleaned.
    const waited = await schedule.waitForPieces(app, local.id, 1_000).then(() => null, (error: unknown) => error);
    expect(waited).toBeInstanceOf(failure.SignedOut);
    expect(failure.kindOf(waited)).toBe("signin");
    // Stopped by the person: nothing of it waits on a sign-in, and its export goes as it is (CI, Dec 2: the Stop
    // scenario's export was held "Sign in to Edit" for removal that wasn't going to run).
    schedule.stop(app, local.id);
    await schedule.ensure(app, local.id);
    expect(jobs.shownNow().find((one) => one.project === local.id)).toBeUndefined();
    expect(await schedule.waitForPieces(app, local.id, 1_000).then(() => null, (error: unknown) => error)).toBeNull();
    // Nor does one with nothing to take out (no channel taught it).
    const untaught = structuredClone(withFootage) as Project;
    untaught.id = store.create("Untaught", { width: 1920, height: 1080, fps: 30 }).project.id;
    delete untaught.channel;
    await store.replace(untaught.id, null, untaught, "test");
    await schedule.ensure(app, untaught.id);
    expect(await schedule.waitForPieces(app, untaught.id, 1_000).then(() => null, (error: unknown) => error)).toBeNull();
    asks.setStopped(app.store.home, local.id, false);
    // Signed in: the cloud project nobody here has taken waits for this computer to edit it (never taking its lock),
    // and goes on once this computer holds it (its lock taken or renewed since Edit started) and someone works on it here.
    process.env.EDIT_RELAY_TOKEN = "test";
    expect(schedule.heldBack(app, local.id)).toBeNull();
    expect(schedule.heldBack(app, shared.id)?.why).toBe("project");
    const held = new Entry({ rev: 7, dirty: false, token: "t" });
    cloud.projects.set(shared.id, held);
    expect(schedule.heldBack(app, shared.id)?.why).toBe("project");
    held.renewedAt = performance.now();
    // Held, but only open here to look (Dec 2, #43): its footage is cleaned once someone works on it here.
    expect(schedule.heldBack(app, shared.id)?.said).toContain("only open here");
    held.workedOn();
    expect(schedule.heldBack(app, shared.id)).toBeNull();
  } finally {
    stop();
    cleanup();
  }
});

test("the person's Stop holds across a restart: nothing of a stopped project is queued, run or counted as work when its removal resumes; an ask since runs, and says so (Dec 2, Gen Alpha)", async () => {
  const { app, dir, store, cleanup } = fixtureHome("removal-stop-restart");
  agentLibrary.useSkillsForTests([{ name: removal.SKILL, key: agentLibrary.ownKey("skill", "ch-marks--edit", removal.SKILL), text: removal.write(removal.changed(null, { watermarks: true }, [])) }]);
  const calls: WatermarkPiece[] = [];
  wm.useEngine({
    learn: async () => JSON.stringify({ version: 1 }),
    remove: async (piece) => {
      calls.push(piece);
      return null;
    },
  });
  wm.useShelf(wm.shelfIn(join(dir, "shelf"), () => false));
  /** A restart: everything in memory gone, what's kept on disk read again. */
  const restart = () => {
    schedule.reset();
    wm.reset();
    asks.reset();
  };
  try {
    const tape = join(dir, "tape.mp4");
    fs.writeFileSync(tape, "a stand-in tape with a mark");
    const live = store.create("Gen Alpha", { width: 1920, height: 1080, fps: 30 }).project;
    const project = structuredClone(live) as Project;
    project.media = [{ id: "m", name: "tape", path: tape, kind: "video", duration: 70, width: 1280, height: 720, fps: 30, has_audio: false }];
    project.clips = [{ id: "c", track: "v1", start: 0, duration: 70 * 30, color: "blue", fade_in: 0, fade_out: 0, type: "video", media: "m", source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1 }];
    project.channel = "ch-marks";
    await store.replace(live.id, null, project, "test");
    const id = live.id;
    expect(schedule.runsOf(app, id)).toEqual(["watermarks"]);
    // The person stops its watermarks (as on Nov 30 at 20:19), and Edit restarts.
    schedule.stop(app, id, ["watermarks"]);
    restart();
    expect(await schedule.resume(app)).toBe(0);
    await schedule.ensure(app, id);
    await wm.settled();
    expect(calls).toEqual([]);
    expect([wm.outOf(id), wm.lookingAt(id), schedule.progressOf(id).out]).toEqual([0, 0, 0]);
    expect(schedule.runsOf(app, id)).toEqual([]);
    // The whole Stop, and another restart: still nothing.
    schedule.stop(app, id);
    restart();
    expect(await schedule.resume(app)).toBe(0);
    await wm.settled();
    expect(calls).toEqual([]);
    expect(asks.isStopped(app.store.home, id)).toBe(true);
    // Asked for again since (start_removal whole, as at 20:57 that night): its cells run after a restart too, and the
    // route says so beside the Stop it keeps.
    await Bun.sleep(2);
    asks.add(app.store.home, id, { at: Date.now(), kinds: ["watermarks"], media: "all" });
    restart();
    expect(await schedule.resume(app)).toBe(1);
    await wm.settled();
    expect(calls.map((piece) => piece.from).sort((a, b) => a - b)).toEqual([0, 30, 60]);
    expect(asks.isStopped(app.store.home, id)).toBe(true);
    expect(schedule.runsOf(app, id)).toEqual(["watermarks"]);
  } finally {
    wm.useEngine(null);
    wm.useShelf(null);
    wm.reset();
    asks.reset();
    cleanup();
  }
});
