import { expect, test } from "bun:test";

import { pictureHash, replacesKept } from "../src/playback_render.ts";
import { project, stubNative } from "./helpers/model.ts";

test("smooth playback stays for changes nothing on screen shows, and goes for one it does", () => {
  stubNative();
  const p = project("smooth");
  const before = pictureHash(p);
  // The script's notes and words change nothing seen or heard.
  expect(pictureHash({ ...p, script: { source: "doc", blocks: [{ kind: "narration", text: "Then she left." }] } } as typeof p)).toBe(before);
  expect(pictureHash({ ...p, settings: { ...p.settings, fps: 25 } })).not.toBe(before);
});

test("the render a new one replaces is kept for viewers, unless the one kept before is still watched and it isn't", () => {
  const now = 1_000_000;
  // Nothing kept, or what's kept not looked at for minutes: the one replaced is kept.
  expect(replacesKept(5, undefined, undefined, now)).toBe(true);
  expect(replacesKept(5, 3, new Map([[3, now - 10 * 60_000]]), now)).toBe(true);
  // Back-to-back turns, an Edit V2 viewer pinned through both: still on 3, never on 5, so 3 stays.
  expect(replacesKept(5, 3, new Map([[3, now - 6_000]]), now)).toBe(false);
  // It moved on to 5 since: 5 is kept.
  expect(replacesKept(5, 3, new Map([[3, now - 60_000], [5, now - 6_000]]), now)).toBe(true);
});

test("an agent's turn over, its edit is made smooth by itself, here; a turn started again meanwhile waits for that one", async () => {
  // The user, Oct 31: "too many loading frame issues… the biggest issue"; a finished edit was only rendered once someone watched it.
  const { fixtureHome } = await import("./helpers/home.ts");
  const playback = await import("../src/playback_render.ts");
  const { app, store, cleanup } = fixtureHome("playback-after-turn");
  const trials = process.env.EDIT_TRIALS;
  delete process.env.EDIT_TRIALS;
  try {
    // Nothing exporting here (the fixture's exports are a stub).
    Object.assign(app.exports, { localRunning: () => false, running: () => false });
    playback.hooks.afterTurnMs = 30;
    const id = store.create("smooth", { width: 1920, height: 1080, fps: 30 }).project.id;
    playback.start(app);
    const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
    // A turn ends, and another starts before the wait is over: nothing yet.
    store.emit({ type: "agent", project: id, event: "status", running: true } as never);
    store.emit({ type: "agent", project: id, event: "status", running: false } as never);
    store.emit({ type: "agent", project: id, event: "status", running: true } as never);
    await wait(80);
    expect(playback.status(app, id).state).toBe("none");
    // That one ends and stays over: asked for.
    store.emit({ type: "agent", project: id, event: "status", running: false } as never);
    await wait(80);
    expect(playback.status(app, id).state).not.toBe("none");
  } finally {
    if (trials !== undefined) process.env.EDIT_TRIALS = trials;
    cleanup();
  }
});

test("a project drawn by Edit.app's window is never rendered after a turn: it plays live, and the encoder stays the exports'", async () => {
  const { fixtureHome } = await import("./helpers/home.ts");
  const playback = await import("../src/playback_render.ts");
  const player = await import("../src/player.ts");
  const { app, store, cleanup } = fixtureHome("playback-native");
  const trials = process.env.EDIT_TRIALS;
  delete process.env.EDIT_TRIALS;
  try {
    Object.assign(app.exports, { localRunning: () => false, running: () => false });
    playback.hooks.afterTurnMs = 30;
    const id = store.create("native", { width: 1920, height: 1080, fps: 30 }).project.id;
    player.markNative(id);
    playback.start(app);
    store.emit({ type: "agent", project: id, event: "status", running: true } as never);
    store.emit({ type: "agent", project: id, event: "status", running: false } as never);
    await new Promise((resolve) => setTimeout(resolve, 80));
    expect(playback.status(app, id).state).toBe("none");
  } finally {
    player.reset();
    if (trials !== undefined) process.env.EDIT_TRIALS = trials;
    cleanup();
  }
});

test("while a changed edit renders, the old render is never offered as it", async () => {
  // JJ, Nov 2: "I've made changes to the window screen rather than the paper, but on the screen, it still shows the paper thing."
  const fs = await import("node:fs");
  const { fixtureHome } = await import("./helpers/home.ts");
  const playback = await import("../src/playback_render.ts");
  const { app, store, cleanup } = fixtureHome("playback-stale");
  playback.hooks.waitMs = 10;
  try {
    Object.assign(app.exports, { localRunning: () => false, running: () => false });
    const id = store.create("stale", { width: 1920, height: 1080, fps: 30 }).project.id;
    const live = store.get(id)!;
    const mp4 = playback.file(app, id);
    fs.mkdirSync(mp4.replace(/\/[^/]+$/u, ""), { recursive: true });
    fs.writeFileSync(mp4, "old picture");
    fs.writeFileSync(mp4.replace(/\.mp4$/u, ".json"), JSON.stringify({ rev: live.rev, hash: playback.pictureHash(live.project), stamp: "old" }));
    expect(playback.status(app, id)).toMatchObject({ state: "ready", rev: live.rev });
    expect(playback.status(app, id).url).not.toBeNull();
    // The picture changes; its render waits (here, for ever).
    await store.update(id, "test", (p) => {
      p.settings.fps = 25;
    });
    // Its render waits behind an export.
    Object.assign(app.exports, { localRunning: () => true, running: () => true });
    const asked = playback.request(app, id);
    expect(asked.rev).toBe(store.get(id)!.rev);
    expect(asked.url).toBeNull();
    for (let tries = 0; playback.status(app, id).state !== "waiting" && tries < 200; tries++) await Bun.sleep(5);
    expect(playback.status(app, id)).toMatchObject({ state: "waiting", url: null });
    // The export over: it goes on (and ends, the stub having no renderer) before this test's app goes.
    Object.assign(app.exports, { localRunning: () => false, running: () => false });
    for (let tries = 0; ["waiting", "rendering"].includes(playback.status(app, id).state) && tries < 400; tries++) await Bun.sleep(5);
  } finally {
    playback.hooks.waitMs = 10_000;
    cleanup();
  }
});

test("no render starts until the preview rests: it waits, saying so, and a rest that never comes starts nothing", async () => {
  const { fixtureHome } = await import("./helpers/home.ts");
  const playback = await import("../src/playback_render.ts");
  const { app, store, cleanup } = fixtureHome("playback-rest");
  const { waitForRest, inCloud } = playback.hooks;
  try {
    Object.assign(app.exports, { localRunning: () => false, running: () => false });
    const id = store.create("resting", { width: 1920, height: 1080, fps: 30 }).project.id;
    playback.hooks.inCloud = async () => false;
    let release: ((rested: boolean) => void) | undefined;
    playback.hooks.waitForRest = () => new Promise<boolean>((resolve) => { release = resolve; });
    playback.request(app, id);
    for (let tries = 0; playback.status(app, id).note !== "preview" && tries < 200; tries++) await Bun.sleep(5);
    expect(playback.status(app, id)).toMatchObject({ state: "waiting", note: "preview" });
    release!(false);
    for (let tries = 0; playback.status(app, id).state !== "none" && tries < 200; tries++) await Bun.sleep(5);
    expect(playback.status(app, id).state).toBe("none");
  } finally {
    playback.hooks.waitForRest = waitForRest;
    playback.hooks.inCloud = inCloud;
    cleanup();
  }
});

test("a render of the same picture any Mac put in R2 is played at once; one not there is made here", async () => {
  // Sphe, Nov 2: "open up the project on a new Mac … instantly start playing it".
  const { fixtureHome } = await import("./helpers/home.ts");
  const playback = await import("../src/playback_render.ts");
  const { spyOn } = await import("bun:test");
  const { app, store, native, cleanup } = fixtureHome("playback-shared");
  const { inCloud } = playback.hooks;
  const looked: string[] = [];
  try {
    Object.assign(app.exports, { localRunning: () => false, running: () => false });
    const id = store.create("shared", { width: 1920, height: 1080, fps: 30 }).project.id;
    const hash = playback.pictureHash(store.get(id)!.project);
    playback.hooks.inCloud = async (key) => {
      looked.push(key);
      return true;
    };
    const rendered = spyOn(native.ExportJob, "start");
    playback.request(app, id);
    for (let tries = 0; playback.status(app, id).state !== "ready" && tries < 200; tries++) await Bun.sleep(5);
    expect(looked).toEqual([playback.cloudKey(id, hash)]);
    expect(playback.status(app, id).state).toBe("ready");
    expect(rendered).not.toHaveBeenCalled();
    rendered.mockRestore();

    // Another picture, none in R2: made here.
    await store.update(id, "test", (p) => {
      p.settings.fps = 25;
    });
    playback.hooks.inCloud = async () => false;
    const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 30, width: 1920, height: 1080, audio: true }, fps: 25 } as never);
    const here = spyOn(native.ExportJob, "start").mockImplementation((job) => {
      (require("node:fs") as typeof import("node:fs")).writeFileSync(job.output, "picture");
      return { cancel: () => {}, wait: async () => ({ seconds: 1, bytes: 7 }) };
    });
    playback.request(app, id);
    const rev = store.get(id)!.rev;
    for (let tries = 0; !(playback.status(app, id).state === "ready" && playback.status(app, id).rev === rev) && tries < 200; tries++) await Bun.sleep(5);
    expect(here).toHaveBeenCalled();
    expect(playback.status(app, id)).toMatchObject({ state: "ready", rev });
    plan.mockRestore();
    here.mockRestore();
  } finally {
    playback.hooks.inCloud = inCloud;
    cleanup();
  }
});

test("a person's Export takes smooth playback's place at once, even from a render stuck in the engine, and the render is asked again for after", async () => {
  // Nov 20: on a one-encoder Mac Export sat at 0% behind smooth playback's render for minutes, for ever when it hung.
  const fs = await import("node:fs");
  const { spyOn } = await import("bun:test");
  const { fixtureHome } = await import("./helpers/home.ts");
  const { clip } = await import("./helpers/model.ts");
  const playback = await import("../src/playback_render.ts");
  const { ExportRegistry, exportCloud, abandon, stall, resetAbandoned } = await import("../src/exports.ts");
  const { app, store, native, home, dir, cleanup } = fixtureHome("playback-gives-way");
  const most = process.env.EDIT_LOCAL_EXPORTS;
  process.env.EDIT_LOCAL_EXPORTS = "1";
  const was = { stall: { ...stall }, abandon: { ...abandon }, hooks: { ...playback.hooks } };
  Object.assign(stall, { ms: 60_000, everyMs: 10 });
  Object.assign(abandon, { ms: 60 });
  const registry = new ExportRegistry(home);
  app.exports = registry;
  playback.hooks.inCloud = async () => false;
  playback.hooks.waitForRest = async () => true;
  const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 30, width: 64, height: 36, audio: false }, fps: 30 });
  const archive = spyOn(exportCloud, "enabled").mockReturnValue(false);
  const renders: string[] = [];
  const render = spyOn(native.ExportJob, "start").mockImplementation((job, progress) => {
    const id = JSON.parse(job.project.json).id as string;
    renders.push(id);
    // Smooth playback's render: stuck in the engine, its cancel does nothing.
    if (id.endsWith(".playback")) {
      progress(0.1);
      return { cancel: () => {}, wait: () => new Promise<never>(() => {}) };
    }
    return { cancel: () => {}, wait: async () => { fs.writeFileSync(job.output, "export"); return { seconds: 1, bytes: 6 }; } };
  });
  try {
    const id = store.create("watched", { width: 64, height: 36, fps: 30 }).project.id;
    await store.update(id, "test", (p) => p.clips.push(clip({ id: "solid", track: p.tracks[0]!.id, start: 0, duration: 30, type: "solid" })));
    playback.request(app, id);
    for (let tries = 0; !renders.includes(`${id}.playback`) && tries < 400; tries++) await Bun.sleep(5);
    expect(playback.status(app, id).state).toBe("rendering");
    const asked = Date.now();
    await registry.start(store, app.library, structuredClone(store.get(id)!.project), native.exportDefaults(), `${dir}/watched.mp4`, { drive: false, keepLocal: true });
    for (let tries = 0; registry.activity().find((one) => one.id === id)?.state !== "done" && tries < 400; tries++) await Bun.sleep(5);
    expect(registry.activity().find((one) => one.id === id)?.state).toBe("done");
    expect(Date.now() - asked).toBeLessThan(1000);
    // Asked again: it renders once the export is done (stuck again here, so cancelled at the end).
    for (let tries = 0; renders.filter((one) => one === `${id}.playback`).length < 2 && tries < 400; tries++) await Bun.sleep(5);
    expect(renders.filter((one) => one === `${id}.playback`).length).toBe(2);
  } finally {
    playback.request(app, store.create("elsewhere", { width: 64, height: 36, fps: 30 }).project.id);
    await Bun.sleep(150);
    Object.assign(stall, was.stall);
    Object.assign(abandon, was.abandon);
    Object.assign(playback.hooks, was.hooks);
    resetAbandoned();
    if (most === undefined) delete process.env.EDIT_LOCAL_EXPORTS;
    else process.env.EDIT_LOCAL_EXPORTS = most;
    render.mockRestore(); archive.mockRestore(); plan.mockRestore();
    cleanup();
  }
});

test("a render's address plays that render only: the one before while it's kept, older ones refused, so a player reading ranges never gets another file's bytes (the phone's AVPlayer, Dec 9)", async () => {
  const fs = await import("node:fs");
  const { fixtureHome } = await import("./helpers/home.ts");
  const playback = await import("../src/playback_render.ts");
  const { respond } = await import("../src/http/server.ts");
  const { buildRouter } = await import("../src/routes.ts");
  const { app, store, cleanup } = fixtureHome("playback-pinned");
  try {
    const id = store.create("pinned", { width: 1920, height: 1080, fps: 30 }).project.id;
    const live = store.get(id)!;
    const mp4 = playback.file(app, id);
    fs.mkdirSync(mp4.replace(/\/[^/]+$/u, ""), { recursive: true });
    fs.writeFileSync(mp4, "new picture");
    fs.writeFileSync(mp4.replace(/\.mp4$/u, ".json"), JSON.stringify({ rev: live.rev, hash: playback.pictureHash(live.project), stamp: "new" }));
    const previous = mp4.replace(/\.mp4$/u, ".previous.mp4");
    fs.writeFileSync(previous, "old picture");
    fs.writeFileSync(previous.replace(/\.mp4$/u, ".json"), JSON.stringify({ rev: live.rev - 1, hash: "before", stamp: "old" }));
    const router = buildRouter();
    const ask = async (v: string | null, range?: string) => {
      const answer = (await respond(app, router, new Request(`http://127.0.0.1/api/projects/${id}/playback/file${v === null ? "" : `?v=${v}`}`, { headers: { host: "127.0.0.1", ...(range ? { range } : {}) } }), null))!;
      return { status: answer.status, text: await answer.text() };
    };
    expect(await ask("new")).toEqual({ status: 200, text: "new picture" });
    expect(await ask(null)).toEqual({ status: 200, text: "new picture" });
    // A player still on the one before reads it, range by range.
    expect(await ask("old")).toEqual({ status: 200, text: "old picture" });
    expect(await ask("old", "bytes=0-2")).toEqual({ status: 206, text: "old" });
    // Older than that: said, so it asks for the status again.
    expect((await ask("older")).status).toBe(410);
  } finally {
    cleanup();
  }
});

test("a phone's player is told the edit's sections as the desktop's band shows them, on the timeline's frames", async () => {
  const { fixtureHome } = await import("./helpers/home.ts");
  const { respond } = await import("../src/http/server.ts");
  const { buildRouter } = await import("../src/routes.ts");
  const { app, store, cleanup } = fixtureHome("playback-sections");
  try {
    const id = store.create("sections", { width: 1920, height: 1080, fps: 30 }).project.id;
    const router = buildRouter();
    const answer = (await respond(app, router, new Request(`http://127.0.0.1/api/projects/${id}/sections`, { headers: { host: "127.0.0.1" } }), null))!;
    expect(answer.status).toBe(200);
    // No script, nothing on the timeline: no sections, said with its revision and frame rate.
    expect(await answer.json()).toEqual({ rev: store.get(id)!.rev, fps: 30, render_start_frame: 0, sections: [] });
    const missing = (await respond(app, router, new Request("http://127.0.0.1/api/projects/nope/sections", { headers: { host: "127.0.0.1" } }), null))!;
    expect(missing.status).toBe(404);
  } finally {
    cleanup();
  }
});

test("each save says the project's revision beside the render's, in a few bytes, so a phone hears an edit made while it plays", async () => {
  const { fixtureHome } = await import("./helpers/home.ts");
  const playback = await import("../src/playback_render.ts");
  const { app, store, cleanup } = fixtureHome("playback-project-rev");
  try {
    const created = store.create("rev", { width: 1920, height: 1080, fps: 30 });
    const id = created.project.id;
    playback.start(app);
    const heard: { project_rev: number | null; state: string }[] = [];
    const stop = store.subscribe((event) => {
      if (event.type === "playback" && event.id === id) heard.push(event.status as never);
    });
    const saved = await store.commit(id, created.rev, { ...structuredClone(created.project), name: "rev 2" } as never, "test");
    stop();
    expect(heard.at(-1)).toMatchObject({ state: "none", project_rev: saved.rev });
    expect(playback.status(app, id).project_rev).toBe(saved.rev);
  } finally {
    cleanup();
  }
});

test("a viewer's ask waits behind a render someone else is watching, and stops one only its own viewer left", async () => {
  // Dec 9: a phone watching a script's cut while this computer opens an edit; one render at a time.
  const { spyOn } = await import("bun:test");
  const { fixtureHome } = await import("./helpers/home.ts");
  const { clip } = await import("./helpers/model.ts");
  const playback = await import("../src/playback_render.ts");
  const { respond } = await import("../src/http/server.ts");
  const { buildRouter } = await import("../src/routes.ts");
  const { app, store, native, cleanup } = fixtureHome("playback-watched");
  // Whatever a test before left rendering (one stuck in the engine) isn't this one's.
  playback.resetForTests();
  const was = { ...playback.hooks };
  playback.hooks.inCloud = async () => false;
  playback.hooks.waitForRest = async () => true;
  const plan = spyOn(native, "exportPlan").mockReturnValue({ plan: { start: 0, end: 30, width: 64, height: 36, audio: false }, fps: 30 });
  const renders: string[] = [];
  const cancelled: string[] = [];
  // Every render runs until it's stopped.
  const render = spyOn(native.ExportJob, "start").mockImplementation((job) => {
    const id = JSON.parse(job.project.json!).id as string;
    renders.push(id);
    let stop: (() => void) | undefined;
    const ended = new Promise<never>((_resolve, reject) => (stop = () => reject(new Error("cancelled"))));
    ended.catch(() => {});
    return { cancel: () => { cancelled.push(id); stop!(); }, wait: () => ended };
  });
  try {
    Object.assign(app.exports, { localRunning: () => false, running: () => false });
    const made = async (name: string) => {
      const id = store.create(name, { width: 64, height: 36, fps: 30 }).project.id;
      await store.update(id, "test", (p) => p.clips.push(clip({ id: "solid", track: p.tracks[0]!.id, start: 0, duration: 30, type: "solid" })));
      return id;
    };
    const [a, b, c] = [await made("a"), await made("b"), await made("c")];
    const router = buildRouter();
    // The phone asks for a, and plays it as it renders.
    playback.request(app, a, undefined, "remote");
    for (let tries = 0; !renders.includes(`${a}.playback`) && tries < 400; tries++) await Bun.sleep(5);
    const read = await respond(app, router, new Request(`http://127.0.0.1/api/projects/${a}/playback/stream?rev=${store.get(a)!.rev}`, { headers: { host: "127.0.0.1" } }), null, true);
    expect(read!.status).toBe(200);
    // This computer opens b: it waits behind a, which renders on.
    expect(playback.request(app, b, undefined, "here")).toMatchObject({ state: "waiting" });
    await Bun.sleep(30);
    expect(cancelled).toEqual([]);
    expect(playback.status(app, a).state).toBe("rendering");
    // The phone moves on to c: a stops, b (waiting longest) renders next, c after it.
    playback.request(app, c, undefined, "remote");
    for (let tries = 0; !renders.includes(`${b}.playback`) && tries < 400; tries++) await Bun.sleep(5);
    expect(cancelled).toEqual([`${a}.playback`]);
    expect(renders).toEqual([`${a}.playback`, `${b}.playback`]);
    expect(playback.status(app, c).state).toBe("waiting");
    // The same viewer asking for another, with nobody else watching: what it left stops at once (as before).
    playback.request(app, a, undefined, "here");
    for (let tries = 0; renders.length < 3 && tries < 400; tries++) await Bun.sleep(5);
    expect(cancelled).toEqual([`${a}.playback`, `${b}.playback`]);
  } finally {
    playback.request(app, store.create("elsewhere", { width: 64, height: 36, fps: 30 }).project.id);
    await Bun.sleep(100);
    Object.assign(playback.hooks, was);
    render.mockRestore();
    plan.mockRestore();
    cleanup();
  }
});
