// A script's cut rendered for the phone (writer/cut_playback.ts; Sphe, Dec 9: a 4-hour script took 22 s to open
// there): its clock, the project it renders, its routes, and when it renders again.

import { afterEach, beforeEach, expect, spyOn, test } from "bun:test";
import * as fs from "node:fs";

import type { Clip, Script } from "@edit/types/writer";

import * as cut from "../../src/writer/cut_playback.ts";
import * as playback from "../../src/playback_render.ts";
import * as store from "../../src/writer/store.ts";
import * as jobs from "../../src/writer/jobs.ts";
import { fixtureHome } from "../helpers/home.ts";
import { stubNative } from "../helpers/model.ts";

const restores: (() => void)[] = [];
// Whatever another file's test left rendering (one render at a time, for the whole process) isn't these tests'.
beforeEach(() => playback.resetForTests());
afterEach(() => {
  for (const undo of restores.splice(0)) undo();
  cut.resetForTests();
});

const PROXY = { path: "/footage/proxy.mp4", width: 854, height: 480, duration: 4 * 3600, has_audio: true };

function footage(id: string, startMs: number, endMs: number): Clip {
  return { id, startMs, endMs };
}

function cutIn(id: string, narration = "Then she left."): Clip {
  return { id, startMs: 0, endMs: 3000, kind: "cut-in", narration };
}

test("the cut's clock: each clip ends on the frame nearest the time before its end, so hundreds of clips never drift", () => {
  const clips = Array.from({ length: 500 }, (_, n) => (n % 5 === 4 ? cutIn(`c${n}`) : footage(`f${n}`, n * 10_000, n * 10_000 + 1001)));
  const clock = cut.cutOf({ clips, revision: 7 });
  const totalMs = clips.reduce((sum, clip) => sum + clip.endMs - clip.startMs, 0);
  expect(clock).toMatchObject({ rev: 7, fps: 30, frames: Math.round((totalMs * 30) / 1000) });
  // In a row, end to start, every clip's end within half a frame of the desktop's milliseconds.
  let ms = 0;
  clock.clips.forEach((one, n) => {
    ms += clips[n]!.endMs - clips[n]!.startMs;
    expect(one.start_frame).toBe(n === 0 ? 0 : clock.clips[n - 1]!.end_frame);
    expect(Math.abs(one.end_frame - (ms * 30) / 1000)).toBeLessThanOrEqual(0.5);
  });
  expect(clock.clips[4]).toEqual({ id: "c4", kind: "cut-in", start_frame: clock.clips[3]!.end_frame, end_frame: clock.clips[3]!.end_frame + 90, source_start_ms: null, source_end_ms: null });
  expect(clock.clips[0]).toMatchObject({ id: "f0", kind: "footage", source_start_ms: 0, source_end_ms: 1001 });
});

test("the cut as a project: each footage clip the proxy's picture and sound from its start, each cut-in a black gap; words and titles change nothing seen", () => {
  stubNative();
  const clips = [footage("a", 60_000, 70_000), cutIn("b"), footage("c", 3_600_000, 3_605_000), cutIn("d")];
  const clock = cut.cutOf({ clips, revision: 1 });
  const project = cut.cutProject("script-x", clock, PROXY);
  expect(project.settings).toEqual({ width: 854, height: 480, fps: 30 });
  expect(project.media).toHaveLength(1);
  const shown = project.clips.map((clip) => ({ type: clip.type, start: clip.start, duration: clip.duration, source: "source_in" in clip ? clip.source_in : null }));
  expect(shown).toEqual([
    { type: "video", start: 0, duration: 300, source: 60 },
    { type: "audio", start: 0, duration: 300, source: 60 },
    { type: "solid", start: 300, duration: 90, source: null },
    { type: "video", start: 390, duration: 150, source: 3600 },
    { type: "audio", start: 390, duration: 150, source: 3600 },
    // The cut ends on a cut-in: it still runs to its end.
    { type: "solid", start: 540, duration: 90, source: null },
  ]);
  expect(project.clips[0]!.link).toBe(project.clips[1]!.link);
  // Without sound, picture only.
  expect(cut.cutProject("script-x", clock, { ...PROXY, has_audio: false }).clips.filter((clip) => clip.type === "audio")).toEqual([]);
  // A cut-in reworded, a note, a new revision: the same picture, so the render stays.
  const before = playback.pictureHash(project);
  const reworded = cut.cutOf({ clips: clips.map((clip) => (clip.id === "b" ? { ...clip, narration: "Then he came back.", notes: [{ id: "n", text: "louder", at: 1 }] } : clip)), revision: 2 });
  expect(playback.pictureHash(cut.cutProject("script-x", reworded, PROXY))).toBe(before);
  // A trim: another picture.
  const trimmed = cut.cutOf({ clips: clips.map((clip) => (clip.id === "a" ? { ...clip, endMs: 69_000 } : clip)), revision: 3 });
  expect(playback.pictureHash(cut.cutProject("script-x", trimmed, PROXY))).not.toBe(before);
});

/** A footage script in the fixture's writer folder, with a proxy file (its probe stubbed) unless `proxy` is false. */
function scriptIn(home: string, id: string, clips: Clip[], extra: Partial<Script> = {}, proxy = true): string {
  const data = store.dataDir(home);
  const dir = store.scriptDir(data, id);
  const now = Date.now();
  const script = { id, title: "Woman Swears", sourceKind: "drive", sourceUrl: "", originalPath: "", status: "ready", stage: "", progress: 100, error: null, durationMs: 4 * 3600_000, words: [], clips, overview: [], parts: [], notes: [], kind: "interrogation", revision: 1, createdAt: now, updatedAt: now, proxyPath: null, ...extra } as unknown as Script;
  store.write(dir, script);
  if (proxy) fs.writeFileSync(store.proxyPath(dir), "joined footage");
  return dir;
}

function stubProbe(): void {
  const was = cut.hooks.probe;
  cut.hooks.probe = async () => ({ width: 854, height: 480, duration: 4 * 3600, has_audio: true });
  restores.push(() => (cut.hooks.probe = was));
}

/** The engine stubbed: a plan of the cut's length, and a render that writes its file at once. */
function stubRender(native: ReturnType<typeof fixtureHome>["native"]): { renders: string[] } {
  const renders: string[] = [];
  const planOf = (input: { json: string } | { ref: unknown }) => {
    const project = JSON.parse("json" in input ? input.json : "{}") as { clips?: { start: number; duration: number }[] };
    const end = Math.max(0, ...(project.clips ?? []).map((clip) => clip.start + clip.duration));
    return { plan: { start: 0, end, width: 854, height: 480, audio: true }, fps: 30 } as never;
  };
  const plans = [spyOn(native, "exportPlan").mockImplementation(planOf)];
  if (typeof native.exportPlanAsync === "function") plans.push(spyOn(native, "exportPlanAsync").mockImplementation(async (input) => planOf(input)) as never);
  const job = spyOn(native.ExportJob, "start").mockImplementation((given) => {
    renders.push(JSON.parse(given.project.json!).id as string);
    fs.writeFileSync(given.output, "rendered cut");
    return { cancel: () => {}, wait: async () => ({ seconds: 1, bytes: 12 }) };
  });
  const hooks = { ...playback.hooks };
  playback.hooks.waitForRest = async () => true;
  restores.push(() => {
    for (const plan of plans) plan.mockRestore();
    job.mockRestore();
    Object.assign(playback.hooks, hooks);
  });
  return { renders };
}

async function until(done: () => boolean, ms = 2000): Promise<void> {
  for (const end = Date.now() + ms; !done() && Date.now() < end; ) await Bun.sleep(5);
}

test("a phone asks for a script's playback: it renders as an edit's does, under the script's routes, with the cut's clock for that revision", async () => {
  const { app, native, cleanup } = fixtureHome("cut-playback-routes");
  const { respond } = await import("../../src/http/server.ts");
  const { buildRouter } = await import("../../src/routes.ts");
  try {
    Object.assign(app.exports, { localRunning: () => false, running: () => false });
    stubProbe();
    const { renders } = stubRender(native);
    const id = "0bad-cafe-1001";
    scriptIn(app.store.home, id, [footage("a", 60_000, 70_000), cutIn("b"), footage("c", 3_600_000, 3_605_000)]);
    const router = buildRouter();
    const ask = async (method: string, path: string, body?: unknown, door = true) => {
      const answer = (await respond(app, router, new Request(`http://127.0.0.1/api/writer/scripts/${id}${path}`, { method, headers: { host: "127.0.0.1" }, ...(body === undefined ? {} : { body: JSON.stringify(body) }) }), null, door))!;
      return { status: answer.status, body: answer.headers.get("content-type")?.includes("json") ? await answer.json() : await answer.text() };
    };
    // Not rendered yet: the status says so, with the script's revision.
    expect(await ask("GET", "/playback")).toEqual({ status: 200, body: { state: "none", rev: null, progress: 0, url: null, error: null, stream: false, note: null, hls: null, hls_start_frame: null, project_rev: 1 } });
    // Asked for from a frame of the cut: rendered, that frame first.
    await ask("POST", "/playback", { frame: 400 });
    await until(() => playback.status(app, cut.keyOf(id)).state === "ready");
    expect(renders).toEqual([`script-${id}.playback`]);
    const ready = (await ask("GET", "/playback")).body as playback.Status;
    expect(ready).toMatchObject({ state: "ready", rev: 1, project_rev: 1 });
    expect(ready.url).toMatch(new RegExp(`^/api/writer/scripts/${id}/playback/file\\?v=`));
    expect(await ask("GET", ready.url!.slice(`/api/writer/scripts/${id}`.length))).toEqual({ status: 200, body: "rendered cut" });
    // The address a phone held before the move off `.mp4` still answers.
    expect(await ask("GET", ready.url!.slice(`/api/writer/scripts/${id}`.length).replace("/playback/file", "/playback.mp4"))).toEqual({ status: 200, body: "rendered cut" });
    // The cut's clock for the revision it shows.
    expect(await ask("GET", "/cut?rev=1")).toEqual({ status: 200, body: { rev: 1, fps: 30, frames: 540, clips: [
      { id: "a", kind: "footage", start_frame: 0, end_frame: 300, source_start_ms: 60_000, source_end_ms: 70_000 },
      { id: "b", kind: "cut-in", start_frame: 300, end_frame: 390, source_start_ms: null, source_end_ms: null },
      { id: "c", kind: "footage", start_frame: 390, end_frame: 540, source_start_ms: 3_600_000, source_end_ms: 3_605_000 },
    ] } });
    expect((await ask("GET", "/cut?rev=9")).status).toBe(410);
  } finally {
    cleanup();
  }
});

test("a commentary, or a script with nothing cut, isn't rendered: said, so the phone plays it as before", async () => {
  const { app, cleanup } = fixtureHome("cut-playback-refused");
  const { respond } = await import("../../src/http/server.ts");
  const { buildRouter } = await import("../../src/routes.ts");
  try {
    stubProbe();
    scriptIn(app.store.home, "0bad-cafe-1002", [cutIn("b")]);
    scriptIn(app.store.home, "0bad-cafe-1003", [footage("a", 0, 1000)], { sourceKind: "commentary", commentary: { sources: [] } });
    const router = buildRouter();
    for (const [id, said] of [["0bad-cafe-1002", "no cut yet"], ["0bad-cafe-1003", "commentary"]] as const) {
      const answer = (await respond(app, router, new Request(`http://127.0.0.1/api/writer/scripts/${id}/playback`, { method: "POST", headers: { host: "127.0.0.1" } }), null, true))!;
      expect(answer.status).toBe(400);
      expect(await answer.text()).toContain(said);
    }
  } finally {
    cleanup();
  }
});

test("a script whose proxy is only in the cloud has it brought here first, preparing meanwhile, then renders as asked", async () => {
  const { app, native, cleanup } = fixtureHome("cut-playback-cloud");
  const { respond } = await import("../../src/http/server.ts");
  const { buildRouter } = await import("../../src/routes.ts");
  try {
    Object.assign(app.exports, { localRunning: () => false, running: () => false });
    stubProbe();
    const { renders } = stubRender(native);
    const id = "0bad-cafe-1004";
    const dir = scriptIn(app.store.home, id, [footage("a", 0, 10_000)], {}, false);
    let arrive: (() => void) | undefined;
    const fetch = cut.hooks.fetch;
    cut.hooks.fetch = (_app, _data, _id, onProgress) => {
      onProgress(50, 200);
      return new Promise<string>((resolve) => {
        arrive = () => {
          fs.writeFileSync(store.proxyPath(dir), "joined footage");
          resolve(store.proxyPath(dir));
        };
      });
    };
    restores.push(() => (cut.hooks.fetch = fetch));
    const heard: playback.Status[] = [];
    const stop = app.store.subscribe((event) => {
      if (event.type === "script-playback" && event.id === id) heard.push(event.status as playback.Status);
    });
    restores.push(stop);
    const router = buildRouter();
    const asked = (await respond(app, router, new Request(`http://127.0.0.1/api/writer/scripts/${id}/playback`, { method: "POST", headers: { host: "127.0.0.1" }, body: JSON.stringify({ frame: 0 }) }), null, true))!;
    expect(await asked.json()).toMatchObject({ state: "waiting", note: "preparing", progress: 0.025, url: null });
    expect(renders).toEqual([]);
    arrive!();
    await until(() => playback.status(app, cut.keyOf(id)).state === "ready");
    expect(renders).toEqual([`script-${id}.playback`]);
    expect(heard.at(-1)).toMatchObject({ state: "ready", rev: 1 });

    // One whose proxy isn't in the cloud either: failed, said once, and tried again only when asked again.
    const gone = "0bad-cafe-1007";
    scriptIn(app.store.home, gone, [footage("a", 0, 10_000)], {}, false);
    let tries = 0;
    cut.hooks.fetch = async () => {
      tries++;
      throw new Error("proxy.mp4 isn't in the cloud.");
    };
    const status = async (method: string) => (await (await respond(app, router, new Request(`http://127.0.0.1/api/writer/scripts/${gone}/playback`, { method, headers: { host: "127.0.0.1" } }), null, true))!.json()) as playback.Status;
    await status("POST");
    await until(() => heard.length > 0 && tries === 1);
    expect(await status("GET")).toMatchObject({ state: "failed", rev: 1, project_rev: 1, error: "Its footage couldn't come here from the cloud: proxy.mp4 isn't in the cloud." });
    expect(await status("GET")).toMatchObject({ state: "failed" });
    expect(tries).toBe(1);
    await status("POST");
    expect(tries).toBe(2);
  } finally {
    cleanup();
  }
});

test("a watched script renders again after a person's change settles, and after a writer job's saves once the job ends; an unwatched one never", async () => {
  const { app, native, cleanup } = fixtureHome("cut-playback-saves");
  const { respond } = await import("../../src/http/server.ts");
  const { buildRouter } = await import("../../src/routes.ts");
  try {
    Object.assign(app.exports, { localRunning: () => false, running: () => false });
    stubProbe();
    const { renders } = stubRender(native);
    const settle = cut.hooks.settleMs;
    cut.hooks.settleMs = 20;
    restores.push(() => (cut.hooks.settleMs = settle));
    cut.start(app);
    const id = "0bad-cafe-1005";
    const other = "0bad-cafe-1006";
    const dir = scriptIn(app.store.home, id, [footage("a", 0, 10_000)]);
    const otherDir = scriptIn(app.store.home, other, [footage("a", 0, 10_000)]);
    const router = buildRouter();
    await respond(app, router, new Request(`http://127.0.0.1/api/writer/scripts/${id}/playback`, { method: "POST", headers: { host: "127.0.0.1" } }), null, true);
    await until(() => playback.status(app, cut.keyOf(id)).state === "ready");
    expect(renders).toHaveLength(1);
    // A trim on the desktop: rendered again once it settles.
    store.update(dir, (script) => void (script.clips[0]!.endMs = 9_000));
    await until(() => renders.length === 2);
    expect(renders).toHaveLength(2);
    await until(() => playback.status(app, cut.keyOf(id)).state === "ready");
    // A writer job's saves: nothing while it runs, then one render when it ends.
    let finish: (() => void) | undefined;
    jobs.start(store.dataDir(app.store.home), id, "Woman Swears", { kind: "revise", request: "tighten", focus: { selected: [], picked: null, playheadMs: null } } as never, async () => {
      store.update(dir, (script) => void (script.clips[0]!.endMs = 8_000));
      store.update(dir, (script) => void (script.clips[0]!.endMs = 7_000));
      await new Promise<void>((resolve) => (finish = resolve));
      return ["done", 0] as never;
    });
    await until(() => finish !== undefined);
    await Bun.sleep(60);
    expect(renders).toHaveLength(2);
    finish!();
    await until(() => renders.length === 3);
    expect(renders).toHaveLength(3);
    // Another script nobody watches: saved, never rendered.
    store.update(otherDir, (script) => void (script.clips[0]!.endMs = 5_000));
    await Bun.sleep(60);
    expect(renders).toHaveLength(3);
  } finally {
    store.savedListeners.clear();
    jobs.endedListeners.clear();
    jobs.resetForTests();
    cleanup();
  }
});
