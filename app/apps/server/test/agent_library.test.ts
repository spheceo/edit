// Edit V2's cloud (agent_library.ts): an effect's code kept version by version and
// brought back, an effect made elsewhere brought down, templates, and the
// agent's skills a teacher saves, read over the release's in Edit V2;
// through the relay to the cloud mock's library (mamagi's editLibrary).

import { afterAll, afterEach, beforeAll, expect, setSystemTime, test } from "bun:test";
import { createHash } from "node:crypto";
import type { Script } from "@edit/types/writer";
import fs from "node:fs";
import { join } from "node:path";

import * as accounts from "../src/accounts.ts";
import { agentInstructions } from "../src/agent.ts";
import * as channels from "../src/channels.ts";
import * as lanes from "../src/lanes.ts";
import { registerChannelTools } from "../src/channel_tools.ts";
import * as cloud from "../src/cloud.ts";
import * as cloudProjects from "../src/cloud_projects.ts";
import * as diag from "../src/diag.ts";
import { registerEffectTools } from "../src/effect_tools.ts";
import { auditedGently, registerEditingTools } from "../src/edit_tools.ts";
import * as effects from "../src/effects.ts";
import { inFlightAll, stateOf } from "../src/project_state.ts";
import { respond } from "../src/http/server.ts";
import { dispatch } from "../src/mcp/index.ts";
import { buildRouter } from "../src/routes.ts";
import { HOUSE_VOICE } from "../src/voice.ts";
import { hooks as importHooks } from "../src/import.ts";
import * as teachingConflicts from "../src/teaching_conflicts.ts";
import * as teachingQueue from "../src/teaching_queue.ts";
import * as agentLibrary from "../src/agent_library.ts";
import * as lessonNote from "../src/writer/lesson_note.ts";
import * as writerStore from "../src/writer/store.ts";
import { fixtureHome } from "./helpers/home.ts";
import { clip } from "./helpers/model.ts";
import { MockServer } from "./mocks/server.ts";

let mock: MockServer;
let restore: () => void;

beforeAll(() => {
  mock = MockServer.start();
  restore = mock.useEnv({ EDIT_RELAY_TOKEN: "cloud-token" });
  cloud.timing.sleep = async () => {};
  registerEffectTools();
  registerChannelTools();
  registerEditingTools();
});

afterAll(() => {
  restore();
  mock.stop();
});

afterEach(() => {
  accounts.resetForTests();
  agentLibrary.useSkillsForTests([]);
  agentLibrary.forgetHeldForTests();
});

function hq(name: string) {
  const home = fixtureHome(name);
  const id = home.app.store.create("HQ", { width: 1920, height: 1080, fps: 30 }).project.id;
  return { ...home, id };
}

async function call(app: ReturnType<typeof fixtureHome>["app"], project: string, name: string, args: Record<string, unknown>) {
  return ((await dispatch(app, { id: 1, method: "tools/call", params: { name, arguments: args } }, project)) as { result: { content: { text?: string }[]; isError: boolean } }).result;
}

test("an effect's code kept version by version, the same files never twice, and put back to any of them", async () => {
  const { app, cleanup, id } = hq("v2-versions");
  try {
    const dir = effects.folder(app.store, id, "board");
    fs.mkdirSync(join(dir, "img"), { recursive: true });
    fs.writeFileSync(join(dir, "scene.html"), "<p>one</p>");
    fs.writeFileSync(join(dir, "img/a.png"), "picture");
    const key = agentLibrary.effectKey(id, "board");
    expect(await agentLibrary.save(key, "board", dir, { source: "k1", reason: "rendered" })).toMatchObject({ n: 1, made: true });
    // The same files again (saved as it renders once more, or just brought back): no new version.
    expect(await agentLibrary.save(key, "board", dir, { source: "k1b" })).toEqual({ n: 1, made: false });
    fs.writeFileSync(join(dir, "scene.html"), "<p>two</p>");
    fs.rmSync(join(dir, "img/a.png"));
    expect(await agentLibrary.save(key, "board", dir, { source: "k2", reason: "rendered" })).toMatchObject({ n: 2, made: true });
    // The files went up once each, by their content.
    expect([...mock.cloud.objects.keys()].filter((one) => one.startsWith("edit/library/sha256/")).length).toBe(3);

    // The agent's history and undo.
    const listed = await call(app, id, "effect_versions", { name: "board" });
    expect(listed.isError).toBe(false);
    expect(listed.content[0]!.text).toContain("version 2 (in use)");
    expect(listed.content[0]!.text).toContain("version 1:");
    const back = await call(app, id, "restore_effect", { name: "board", version: 1 });
    expect(back.isError).toBe(false);
    expect(fs.readFileSync(join(dir, "scene.html"), "utf8")).toBe("<p>one</p>");
    expect(fs.readFileSync(join(dir, "img/a.png"), "utf8")).toBe("picture");
    expect((await agentLibrary.version(key))?.item.current).toBe(1);
    // Forward again: the newer version was kept.
    await call(app, id, "restore_effect", { name: "board", version: 2 });
    expect(fs.readFileSync(join(dir, "scene.html"), "utf8")).toBe("<p>two</p>");
    expect(fs.existsSync(join(dir, "img/a.png"))).toBe(false);
    expect((await call(app, id, "restore_effect", { name: "board", version: 9 })).content[0]!.text).toContain("has no version 9");

    // Opened on another computer, without the folder: its code comes down at the version in use.
    await app.store.update(id, "test", (project) => {
      project.media.push({ id: "m1", name: "board", path: "/elsewhere/board.mp4", kind: "video", duration: 2, width: 1920, height: 1080, fps: 30, has_audio: false, effect: "board", effect_key: "k2" });
    });
    fs.rmSync(dir, { recursive: true });
    const heard: string[][] = [];
    const stop = app.store.subscribe((event) => {
      if (event.type === "effects") heard.push((event as unknown as { effects: { name: string }[] }).effects.map((one) => one.name));
    });
    expect(await effects.bringDown(app, id)).toEqual(["board"]);
    stop();
    expect(fs.readFileSync(join(dir, "scene.html"), "utf8")).toBe("<p>two</p>");
    // The viewer hears it came, whether or not a watch of the folder did (Nov 16, the M4: no picture until reopened).
    expect(heard).toContainEqual(["board"]);
    // Here already: left as it is.
    expect(await effects.bringDown(app, id)).toEqual([]);
  } finally {
    cleanup();
  }
});

test("an effect of many files goes up and comes down several at a time, whole and in order (Nov 16: 45 pictures took 54 s one by one)", async () => {
  const { app, cleanup, id } = hq("v2-many-files");
  try {
    const dir = effects.folder(app.store, id, "wall");
    fs.mkdirSync(join(dir, "img"), { recursive: true });
    fs.writeFileSync(join(dir, "scene.html"), "<p>wall</p>");
    for (let at = 0; at < 30; at++) fs.writeFileSync(join(dir, `img/t${String(at).padStart(2, "0")}.jpg`), `picture ${at}`);
    const key = agentLibrary.effectKey(id, "wall");
    expect(await agentLibrary.save(key, "wall", dir, { source: "w1" })).toMatchObject({ n: 1, made: true });
    const kept = (await agentLibrary.version(key))!.version.files!;
    expect(kept.map((one) => one.path)).toEqual([...kept.map((one) => one.path)].sort());
    expect(kept.length).toBe(31);
    fs.rmSync(dir, { recursive: true });
    await agentLibrary.fetchInto(key, 1, dir);
    for (let at = 0; at < 30; at++) expect(fs.readFileSync(join(dir, `img/t${String(at).padStart(2, "0")}.jpg`), "utf8")).toBe(`picture ${at}`);
    expect(fs.readdirSync(join(dir, "img")).length).toBe(30);
  } finally {
    cleanup();
  }
});

test("an effect handed over to another computer: its fetched code is the render's version (its key by content), an older copy here is brought up to the render's, and work here that's no version is left alone", async () => {
  // Nov 16 audit: keys of the files' times never matched on the computer the code was fetched onto, and a folder
  // that was there already (older) won over the cloud's newer version.
  const { app, cleanup, id } = hq("v2-hand-over");
  try {
    const dir = effects.folder(app.store, id, "board");
    fs.mkdirSync(dir, { recursive: true });
    const item = agentLibrary.effectKey(id, "board");
    // Made and rendered twice on the first computer: each version kept with its render's key.
    fs.writeFileSync(join(dir, "scene.html"), "<p>one</p><script>window.duration = 2; window.ready = Promise.resolve(); window.seek = () => {};</script>");
    const first = effects.list(app.store, id)[0]!.key;
    await agentLibrary.save(item, "board", dir, { source: first, reason: "rendered" });
    fs.writeFileSync(join(dir, "scene.html"), "<p>two</p><script>window.duration = 2; window.ready = Promise.resolve(); window.seek = () => {};</script>");
    const second = effects.list(app.store, id)[0]!.key;
    await agentLibrary.save(item, "board", dir, { source: second, reason: "rendered" });
    await app.store.update(id, "test", (project) => {
      project.media.push({ id: "m1", name: "board", path: "/elsewhere/board.mp4", kind: "video", duration: 2, width: 1920, height: 1080, fps: 30, has_audio: false, effect: "board", effect_key: second });
      project.tracks.push({ id: "t1", kind: "video", name: "V1" } as unknown as (typeof project.tracks)[number]);
      project.clips.push({ id: "c1", type: "video", track: "t1", start: 0, duration: 60, media: "m1", source_in: 0 } as unknown as (typeof project.clips)[number]);
    });
    // This computer had the first version (fetched before, times of its own).
    await agentLibrary.fetchInto(item, 1, dir);
    fs.utimesSync(join(dir, "scene.html"), new Date(2021, 0, 1), new Date(2021, 0, 1));
    expect(effects.renderLine(app, id, "board")).not.toContain("Its render is of this code");
    // Taken over here: the older copy is the last editor's, brought up to the version in use once.
    effects.tookOver(id);
    expect(await effects.bringDown(app, id)).toEqual(["board"]);
    expect(fs.readFileSync(join(dir, "scene.html"), "utf8")).toContain("<p>two</p>");
    // Fetched, with new times: the same version as the render, so the render plays and exports, nothing drawn again.
    expect(effects.list(app.store, id)[0]!.key).toBe(second);
    expect(effects.renderLine(app, id, "board")).toContain("Its render is of this code");
    expect(effects.notReady(app.store, app.store.get(id)!.project)).toBeNull();
    // The agent's work here, rendered nowhere yet: no version of the cloud's, so it stays.
    fs.writeFileSync(join(dir, "scene.html"), "<p>three, being written</p>");
    expect(await effects.bringDown(app, id)).toEqual([]);
    expect(fs.readFileSync(join(dir, "scene.html"), "utf8")).toBe("<p>three, being written</p>");
    expect(effects.notReady(app.store, app.store.get(id)!.project)).toContain("The board effect is still rendering");
  } finally {
    cleanup();
  }
});

test("an effect's code goes to the cloud once it settles, before any render, and another computer carries on from the version in use (Nov 25: the 1957 murder edit's maps never rendered on the MacBook Air, and their code was on it alone)", async () => {
  const { app, cleanup, id } = hq("v2-settled");
  try {
    const page = (words: string) => `<p>${words}</p><script>window.duration = 2; window.ready = Promise.resolve(); window.seek = () => {};</script>`;
    const dir = effects.folder(app.store, id, "map");
    fs.mkdirSync(dir, { recursive: true });
    const item = agentLibrary.effectKey(id, "map");
    // Rendered once on the first computer.
    fs.writeFileSync(join(dir, "scene.html"), page("one"));
    const first = effects.list(app.store, id)[0]!.key;
    await agentLibrary.save(item, "map", dir, { source: first, reason: "rendered" });
    await app.store.update(id, "test", (project) => {
      project.media.push({ id: "m1", name: "map", path: "/elsewhere/map.mp4", kind: "video", duration: 2, width: 1920, height: 1080, fps: 30, has_audio: false, effect: "map", effect_key: first });
      project.tracks.push({ id: "t1", kind: "video", name: "V1" } as unknown as (typeof project.tracks)[number]);
      project.clips.push({ id: "c1", type: "video", track: "t1", start: 0, duration: 60, media: "m1", source_in: 0 } as unknown as (typeof project.clips)[number]);
    });
    // Its agent changes it: once the code has settled it's kept, whether or not its render ever finishes here.
    fs.writeFileSync(join(dir, "scene.html"), page("two, settled"));
    effects.renderSoon(app, id);
    for (let wait = 0; wait < 200 && (await agentLibrary.versions(item)).length < 2; wait++) await Bun.sleep(50);
    const kept = await agentLibrary.versions(item);
    expect(kept.length).toBe(2);
    expect((await agentLibrary.version(item))!.version).toMatchObject({ reason: "settled", source: effects.list(app.store, id)[0]!.key });
    // Settled here and kept: the code here is the version in use, never put back to the render's.
    expect(await effects.bringDown(app, id)).toEqual([]);
    expect(fs.readFileSync(join(dir, "scene.html"), "utf8")).toBe(page("two, settled"));

    // Another computer without the folder: the version in use comes down, not the older one rendered.
    fs.rmSync(dir, { recursive: true });
    expect(await effects.bringDown(app, id)).toEqual(["map"]);
    expect(fs.readFileSync(join(dir, "scene.html"), "utf8")).toBe(page("two, settled"));
    // One that had the rendered version before: brought up to the version in use.
    await agentLibrary.fetchInto(item, 1, dir);
    expect(fs.readFileSync(join(dir, "scene.html"), "utf8")).toBe(page("one"));
    effects.tookOver(id);
    expect(await effects.bringDown(app, id)).toEqual(["map"]);
    expect(fs.readFileSync(join(dir, "scene.html"), "utf8")).toBe(page("two, settled"));

    // Caught up, and (Edit started again since) its agent puts it back to the rendered version on purpose: that's this
    // computer's code, left as it is.
    effects.forgetCloudForTests();
    fs.writeFileSync(join(dir, "scene.html"), page("one"));
    expect(await effects.bringDown(app, id)).toEqual([]);
    expect(fs.readFileSync(join(dir, "scene.html"), "utf8")).toBe(page("one"));
  } finally {
    cleanup();
  }
}, 30_000);

test("a computer watching another's edit asks the cloud again after a minute, and again at once after a question that failed (PR #14's CodeRabbit review)", async () => {
  const { app, cleanup, id, home } = hq("v2-watching");
  const projects = new cloudProjects.Cloud(home, "this-mac");
  projects.attach(app.store);
  const page = (words: string) => `<p>${words}</p><script>window.duration = 2; window.ready = Promise.resolve(); window.seek = () => {};</script>`;
  try {
    projects.projects.set(id, new cloudProjects.Entry({ rev: 1, dirty: false }));
    const dir = effects.folder(app.store, id, "map");
    fs.mkdirSync(dir, { recursive: true });
    const item = agentLibrary.effectKey(id, "map");
    fs.writeFileSync(join(dir, "scene.html"), page("one"));
    const first = effects.list(app.store, id)[0]!.key;
    await agentLibrary.save(item, "map", dir, { source: first, reason: "rendered" });
    await app.store.update(id, "test", (project) => {
      project.media.push({ id: "m1", name: "map", path: "/elsewhere/map.mp4", kind: "video", duration: 2, width: 1920, height: 1080, fps: 30, has_audio: false, effect: "map", effect_key: first });
      project.tracks.push({ id: "t1", kind: "video", name: "V1" } as unknown as (typeof project.tracks)[number]);
      project.clips.push({ id: "c1", type: "video", track: "t1", start: 0, duration: 60, media: "m1", source_in: 0 } as unknown as (typeof project.clips)[number]);
    });
    // Another computer holds the lock: this one only watches.
    projects.projects.get(id)!.lock = { kind: "elsewhere", holder: "marc-mac" };
    expect(await effects.bringDown(app, id)).toEqual([]);
    // The computer editing it settles newer code, not rendered yet: the render's key and the code here stay as they were.
    const there = `${dir}-there`;
    fs.mkdirSync(there);
    fs.writeFileSync(join(there, "scene.html"), page("two, settled there"));
    await agentLibrary.save(item, "map", there, { source: "settled-there", reason: "settled" });
    expect(await effects.bringDown(app, id)).toEqual([]);
    // A minute on it's asked again; its files can't be fetched (the line drops): nothing comes, and nothing's remembered.
    const object = `edit/library/sha256/${createHash("sha256").update(page("two, settled there")).digest("hex")}`;
    const held = mock.cloud.objects.get(object)!;
    mock.cloud.objects.delete(object);
    setSystemTime(new Date(Date.now() + 61_000));
    expect(await effects.bringDown(app, id)).toEqual([]);
    expect(fs.readFileSync(join(dir, "scene.html"), "utf8")).toBe(page("one"));
    // Nothing of the fetch that failed left beside it.
    expect(fs.readdirSync(join(dir, "..")).filter((one) => one.includes(".incoming-"))).toEqual([]);
    // The line back: asked again at once, and the version in use comes down.
    mock.cloud.objects.set(object, held);
    expect(await effects.bringDown(app, id)).toEqual(["map"]);
    expect(fs.readFileSync(join(dir, "scene.html"), "utf8")).toBe(page("two, settled there"));
  } finally {
    setSystemTime();
    cleanup();
  }
}, 30_000);

test("one effect's versions are kept in the order asked, and a save whose code moved on is left to the newer one's (PR #14's CodeRabbit review)", async () => {
  const { app, cleanup, id } = hq("v2-in-order");
  try {
    const page = (words: string) => `<p>${words}</p><script>window.duration = 2; window.ready = Promise.resolve(); window.seek = () => {};</script>`;
    const dir = effects.folder(app.store, id, "board");
    fs.mkdirSync(dir, { recursive: true });
    const item = agentLibrary.effectKey(id, "board");
    fs.writeFileSync(join(dir, "scene.html"), page("one"));
    const one = effects.list(app.store, id)[0]!.key;
    const first = effects.keepVersion(app, id, "board", one, "settled");
    // Changed again before the first went up: the first's files would be the second's code under the first's key.
    fs.writeFileSync(join(dir, "scene.html"), page("two"));
    const two = effects.list(app.store, id)[0]!.key;
    const second = effects.keepVersion(app, id, "board", two, "settled");
    await Promise.all([first, second]);
    const versions = await agentLibrary.versions(item);
    expect(versions.map((one) => one.source)).toEqual([two]);
    expect((await agentLibrary.version(item))!.version.source).toBe(two);
  } finally {
    cleanup();
  }
});

test("a newer save of one effect waits for the one whose files are going up, and the newer stays in use (PR #14's CodeRabbit review)", async () => {
  const { app, cleanup, id } = hq("v2-in-flight");
  try {
    const page = (words: string) => `<p>${words}</p><script>window.duration = 2; window.ready = Promise.resolve(); window.seek = () => {};</script>`;
    const dir = effects.folder(app.store, id, "board");
    fs.mkdirSync(dir, { recursive: true });
    const item = agentLibrary.effectKey(id, "board");
    fs.writeFileSync(join(dir, "scene.html"), page("one, slow to go up"));
    const one = effects.list(app.store, id)[0]!.key;
    // The first save's upload held open once it has started.
    const order: string[] = [];
    let release = () => {};
    const held = new Promise<void>((resolve) => (release = resolve));
    let started = () => {};
    const going = new Promise<void>((resolve) => (started = resolve));
    const shaOf = (text: string) => `edit/library/sha256/${createHash("sha256").update(text).digest("hex")}`;
    mock.cloud.beforePut = async (key) => {
      if (key === shaOf(page("one, slow to go up"))) {
        order.push("one starts");
        started();
        await held;
        order.push("one ends");
      } else if (key === shaOf(page("two, once the first is up"))) order.push("two starts");
    };
    const first = effects.keepVersion(app, id, "board", one, "settled");
    await going;
    // Kept as it was when it started (its copy went up): the agent's next code doesn't change what's being sent.
    fs.writeFileSync(join(dir, "scene.html"), page("two, once the first is up"));
    const two = effects.list(app.store, id)[0]!.key;
    const second = effects.keepVersion(app, id, "board", two, "settled");
    await Bun.sleep(200);
    expect(order).toEqual(["one starts"]);
    release();
    await Promise.all([first, second]);
    expect(order).toEqual(["one starts", "one ends", "two starts"]);
    // Each kept as it was asked for (the first from its copy, made before the code moved on), in that order: the
    // second's is the one in use.
    expect((await agentLibrary.versions(item)).map((one) => one.source)).toEqual([two, one]);
    expect((await agentLibrary.version(item))!.version.source).toBe(two);
    // What went up for the first is the content its key names.
    expect(mock.cloud.text(shaOf(page("one, slow to go up")))).toBe(page("one, slow to go up"));
  } finally {
    mock.cloud.beforePut = null;
    cleanup();
  }
});

test("a save goes up from the copy it judged: its code changing, and changing back, while it goes up keeps that copy's files under its key, never a mix (PR #14's CodeRabbit review)", async () => {
  const { app, cleanup, id } = hq("v2-aba");
  const page = (words: string) => `<p>${words}</p><script>window.duration = 2; window.ready = Promise.resolve(); window.seek = () => {};</script>`;
  const shaOf = (text: string) => `edit/library/sha256/${createHash("sha256").update(text).digest("hex")}`;
  try {
    const dir = effects.folder(app.store, id, "board");
    fs.mkdirSync(dir, { recursive: true });
    const item = agentLibrary.effectKey(id, "board");
    // Eight files ahead of its page (as many as go up at once), held going up.
    const ahead = Array.from({ length: 8 }, (_, at) => `asset ${at} of the A-B-A board`);
    ahead.forEach((text, at) => fs.writeFileSync(join(dir, `a${at}.txt`), text));
    const A = page("A, as asked");
    const B = page("B, for a moment");
    fs.writeFileSync(join(dir, "scene.html"), A);
    const key = effects.list(app.store, id)[0]!.key;
    let release = () => {};
    const gate = new Promise<void>((resolve) => (release = resolve));
    let held = 0;
    let allHeld = () => {};
    const heldAll = new Promise<void>((resolve) => (allHeld = resolve));
    const sent: string[] = [];
    mock.cloud.beforePut = async (object) => {
      sent.push(object);
      if (ahead.some((text) => shaOf(text) === object)) {
        if (++held === ahead.length) allHeld();
        await gate;
      }
    };
    const saving = effects.keepVersion(app, id, "board", key, "settled");
    await heldAll;
    // The agent's page goes B while the save's files go up, and back to A only once it's kept.
    fs.writeFileSync(join(dir, "scene.html"), B);
    release();
    await saving;
    fs.writeFileSync(join(dir, "scene.html"), A);
    const kept = (await agentLibrary.version(item))!.version;
    expect(kept.source).toBe(key);
    expect(kept.files!.find((file) => file.path === "scene.html")!.sha256).toBe(createHash("sha256").update(A).digest("hex"));
    expect(sent).not.toContain(shaOf(B));
  } finally {
    mock.cloud.beforePut = null;
    cleanup();
  }
});

test("a slow library upload is background work: the server answers other work meanwhile, and the copy shows pending (#117)", async () => {
  const { app, cleanup, id } = hq("v2-library-pending");
  try {
    const dir = effects.folder(app.store, id, "board");
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(join(dir, "scene.html"), "<p>slow to keep</p><script>window.duration = 2; window.ready = Promise.resolve(); window.seek = () => {};</script>");
    const key = effects.list(app.store, id)[0]!.key;
    let release = () => {};
    const gate = new Promise<void>((resolve) => (release = resolve));
    let started = () => {};
    const going = new Promise<void>((resolve) => (started = resolve));
    mock.cloud.beforePut = async (object) => {
      if (object.startsWith("edit/library/sha256/")) {
        started();
        await gate;
      }
    };
    const saving = effects.keepVersion(app, id, "board", key, "settled");
    await going;
    expect(effects.librarySaveStates(id)).toMatchObject([{ effect: "board", key, state: "pending", attempt: 1 }]);
    expect((await stateOf(app, id, null))!.library).toEqual(["board's library copy is being saved (try 1 of 4)"]);
    // The cloud's answer hasn't come, but nothing of the server's one thread is waiting on it.
    await app.store.update(id, "test", (project) => {
      project.name = "Answered meanwhile";
    });
    expect(app.store.get(id)!.project.name).toBe("Answered meanwhile");
    release();
    await saving;
    expect(effects.librarySaveStates(id)).toEqual([]);
  } finally {
    mock.cloud.beforePut = null;
    cleanup();
  }
});

test("a settled save that failed is tried again while it's still the code here, nothing else needed (PR #14's CodeRabbit review)", async () => {
  const { app, cleanup, id } = hq("v2-again");
  const before = { ...effects.keepHooks };
  effects.keepHooks.againMs = 20;
  try {
    const dir = effects.folder(app.store, id, "board");
    fs.mkdirSync(dir, { recursive: true });
    const item = agentLibrary.effectKey(id, "board");
    fs.writeFileSync(join(dir, "scene.html"), "<p>kept on the second try</p><script>window.duration = 2; window.ready = Promise.resolve(); window.seek = () => {};</script>");
    const key = effects.list(app.store, id)[0]!.key;
    // Every try of the first save's one PUT refused (the line drops for a while).
    mock.cloud.failPuts = 4;
    await effects.keepVersion(app, id, "board", key, "settled");
    expect(await agentLibrary.versions(item)).toEqual([]);
    expect(effects.librarySaveStates(id)).toMatchObject([{ effect: "board", key, state: "retrying", attempt: 1, tries: 4 }]);
    expect((await stateOf(app, id, null))!.library).toEqual(["board's library copy failed try 1 of 4; trying again"]);
    for (let wait = 0; wait < 100 && (await agentLibrary.versions(item)).length === 0; wait++) await Bun.sleep(20);
    expect((await agentLibrary.versions(item)).map((one) => one.source)).toEqual([key]);
    // Kept in the end: its outcome is in the log, and nothing pending or failed is shown.
    expect(diag.lines(50).some((line) => line.level === "info" && line.message === `${id}: board was kept in the library on try 2 of 4`)).toBe(true);
    expect(effects.librarySaveStates(id)).toEqual([]);
  } finally {
    mock.cloud.failPuts = 0;
    Object.assign(effects.keepHooks, before);
    cleanup();
  }
});

test("a library copy whose retries run out stays visible as failed in the project's state and edit status (#117)", async () => {
  const { app, cleanup, id } = hq("v2-library-failed");
  const before = { ...effects.keepHooks };
  effects.keepHooks.tries = 2;
  effects.keepHooks.againMs = 20;
  try {
    const dir = effects.folder(app.store, id, "board");
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(join(dir, "scene.html"), "<p>never kept</p><script>window.duration = 2; window.ready = Promise.resolve(); window.seek = () => {};</script>");
    const key = effects.list(app.store, id)[0]!.key;
    // Every upload retry of both tries refused: two tries, four upload attempts each.
    mock.cloud.failPuts = 8;
    await effects.keepVersion(app, id, "board", key, "settled");
    for (let wait = 0; wait < 100 && effects.librarySaveStates(id)[0]?.state !== "failed"; wait++) await Bun.sleep(20);
    expect(effects.librarySaveStates(id)).toMatchObject([{ effect: "board", key, state: "failed", attempt: 2, tries: 2 }]);
    expect((await stateOf(app, id, null))!.library).toEqual(["board's library copy couldn't be saved: R2 refused the upload (500): InternalError: We encountered an internal error."]);
    expect(diag.lines(50).some((line) => line.level === "warn" && line.message.includes(`${id}: board wasn't kept in the library (final try 2 of 2)`))).toBe(true);
    expect((await inFlightAll(app)).some((one) => one.id === id)).toBe(true);
  } finally {
    mock.cloud.failPuts = 0;
    Object.assign(effects.keepHooks, before);
    cleanup();
  }
});

test("a save tried again after another computer took the project over keeps nothing (PR #14's Codex review)", async () => {
  const { app, cleanup, id, home } = hq("v2-again-taken");
  const projects = new cloudProjects.Cloud(home, "this-mac");
  projects.attach(app.store);
  const before = { ...effects.keepHooks };
  effects.keepHooks.againMs = 20;
  try {
    projects.projects.set(id, new cloudProjects.Entry({ rev: 1, dirty: false }));
    projects.projects.get(id)!.lock = { kind: "held" };
    const dir = effects.folder(app.store, id, "board");
    fs.mkdirSync(dir, { recursive: true });
    const item = agentLibrary.effectKey(id, "board");
    fs.writeFileSync(join(dir, "scene.html"), "<p>settled here, then taken over</p><script>window.duration = 2; window.ready = Promise.resolve(); window.seek = () => {};</script>");
    const key = effects.list(app.store, id)[0]!.key;
    mock.cloud.failPuts = 4;
    await effects.keepVersion(app, id, "board", key, "settled");
    // Taken over before the next try.
    projects.projects.get(id)!.lock = { kind: "elsewhere", holder: "marc-mac" };
    await Bun.sleep(300);
    expect(await agentLibrary.versions(item)).toEqual([]);
  } finally {
    mock.cloud.failPuts = 0;
    Object.assign(effects.keepHooks, before);
    cleanup();
  }
});

test("just taken over, an effect not caught up with the cloud's newer version keeps nothing of its older code here (PR #14's CodeRabbit review)", async () => {
  const { app, cleanup, id } = hq("v2-not-caught-up");
  const page = (words: string) => `<p>${words}</p><script>window.duration = 2; window.ready = Promise.resolve(); window.seek = () => {};</script>`;
  try {
    const dir = effects.folder(app.store, id, "board");
    fs.mkdirSync(dir, { recursive: true });
    const item = agentLibrary.effectKey(id, "board");
    fs.writeFileSync(join(dir, "scene.html"), page("A, the older"));
    const a = effects.list(app.store, id)[0]!.key;
    await agentLibrary.save(item, "board", dir, { source: a, reason: "rendered" });
    await app.store.update(id, "test", (project) => {
      project.media.push({ id: "m1", name: "board", path: "/elsewhere/board.mp4", kind: "video", duration: 2, width: 1920, height: 1080, fps: 30, has_audio: false, effect: "board", effect_key: a });
    });
    // B settled on the computer that had it.
    const there = `${dir}-there`;
    fs.mkdirSync(there);
    fs.writeFileSync(join(there, "scene.html"), page("B, settled there, not caught up with"));
    await agentLibrary.save(item, "board", there, { source: "b-there", reason: "settled" });
    // Taken over here; its catching up fails (B's page can't be fetched).
    effects.tookOver(id);
    const object = `edit/library/sha256/${createHash("sha256").update(page("B, settled there, not caught up with")).digest("hex")}`;
    const held = mock.cloud.objects.get(object)!;
    mock.cloud.objects.delete(object);
    expect(await effects.bringDown(app, id)).toEqual([]);
    // A settled pass asks to keep A: nothing kept, B stays in use.
    await effects.keepVersion(app, id, "board", a, "settled");
    expect((await agentLibrary.version(item))!.version.source).toBe("b-there");
    // Caught up once B can be fetched.
    mock.cloud.objects.set(object, held);
    expect(await effects.bringDown(app, id)).toEqual(["board"]);
  } finally {
    cleanup();
  }
});

test("an effect on the timeline twice is brought down once, whole (PR #14's CodeRabbit review)", async () => {
  const { app, cleanup, id } = hq("v2-twice");
  try {
    const dir = effects.folder(app.store, id, "map");
    const there = `${dir}-there`;
    fs.mkdirSync(there, { recursive: true });
    fs.writeFileSync(join(there, "scene.html"), "<p>made elsewhere</p>");
    fs.mkdirSync(join(there, "tiles"));
    for (let at = 0; at < 12; at++) fs.writeFileSync(join(there, "tiles", `${at}.txt`), `tile ${at} of the twice-placed map`);
    await agentLibrary.save(agentLibrary.effectKey(id, "map"), "map", there, { source: "elsewhere", reason: "settled" });
    await app.store.update(id, "test", (project) => {
      for (const media of ["m1", "m2"]) project.media.push({ id: media, name: "map", path: "/elsewhere/map.mp4", kind: "video", duration: 2, width: 1920, height: 1080, fps: 30, has_audio: false, effect: "map", effect_key: "elsewhere" });
    });
    // Each of its files fetched once: two fetches into the one folder at once cleared each other's.
    let fetched = 0;
    mock.cloud.beforeGet = async (key) => {
      if (key.startsWith("edit/library/sha256/")) fetched++;
    };
    expect(await effects.bringDown(app, id)).toEqual(["map"]);
    expect(fetched).toBe(13);
    expect(fs.readdirSync(join(dir, "tiles")).length).toBe(12);
    expect(fs.readdirSync(join(dir, "..")).filter((one) => one.includes(".incoming-") || one.includes(".outgoing-"))).toEqual([]);
  } finally {
    mock.cloud.beforeGet = null;
    cleanup();
  }
});

test("a version fetched into a folder its agent changed meanwhile isn't swapped in over it (PR #14's CodeRabbit review)", async () => {
  const { cleanup, id, app } = hq("v2-changed-meanwhile");
  try {
    const dir = effects.folder(app.store, id, "board");
    fs.mkdirSync(dir, { recursive: true });
    const item = agentLibrary.effectKey(id, "board");
    fs.writeFileSync(join(dir, "scene.html"), "<p>kept</p>");
    await agentLibrary.save(item, "board", dir, { source: "kept", reason: "settled" });
    fs.writeFileSync(join(dir, "scene.html"), "<p>older</p>");
    // Asked just before the swap: the agent wrote meanwhile.
    const came = await agentLibrary.fetchInto(item, null, dir, () => {
      fs.writeFileSync(join(dir, "scene.html"), "<p>the agent's, just written</p>");
      return false;
    });
    expect(came).toBeNull();
    expect(fs.readFileSync(join(dir, "scene.html"), "utf8")).toBe("<p>the agent's, just written</p>");
    expect(fs.readdirSync(join(dir, "..")).filter((one) => one.includes(".incoming-"))).toEqual([]);
    // Unchanged: swapped in.
    expect((await agentLibrary.fetchInto(item, null, dir, () => true))?.source).toBe("kept");
    expect(fs.readFileSync(join(dir, "scene.html"), "utf8")).toBe("<p>kept</p>");
  } finally {
    cleanup();
  }
});

test("a project another computer is editing keeps its renders here: code here that isn't the render's never swaps it for the clear still, takes the lock or writes", async () => {
  const { app, cleanup, id, home } = hq("v2-not-editing");
  const projects = new cloudProjects.Cloud(home, "this-mac");
  projects.attach(app.store);
  try {
    await app.store.update(id, "test", (project) => {
      project.media.push({ id: "m1", name: "board", path: "/elsewhere/board.mp4", kind: "video", duration: 2, width: 1920, height: 1080, fps: 30, has_audio: false, effect: "board", effect_key: "000000000abc", cloud: { original: "edit/exports/x/effect-board-000000000abc.mp4", proxy: "edit/exports/x/effect-board-000000000abc.mp4" } } as never);
      project.tracks.push({ id: "t1", kind: "video", name: "V1" } as unknown as (typeof project.tracks)[number]);
      project.clips.push({ id: "c1", type: "video", track: "t1", start: 0, duration: 60, media: "m1", source_in: 0 } as unknown as (typeof project.clips)[number]);
    });
    // A cloud project this computer hasn't taken (not open here, nobody's asked).
    projects.projects.set(id, new cloudProjects.Entry({ rev: 1, dirty: false }));
    const dir = effects.folder(app.store, id, "board");
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(join(dir, "scene.html"), "<p>an old copy</p>");
    const rev = app.store.get(id)!.rev;
    await effects.bringUpToDate(app, id);
    const media = app.store.get(id)!.project.media.find((one) => one.id === "m1")!;
    expect(media.effect_key).toBe("000000000abc");
    expect(media.cloud).toBeDefined();
    expect(app.store.get(id)!.rev).toBe(rev);
    expect(mock.cloud.convex.locks.has(id)).toBe(false);
  } finally {
    cleanup();
  }
});

test("what's beneath an effect is made again from the timeline, never kept in the library: a version leaves it out, and a restore leaves it as it is here", async () => {
  // Nov 13: beneath.mp4 was 392 of the library's 489 MB, a copy of the footage at every version, in templates too.
  const { app, cleanup, id } = hq("v2-beneath");
  try {
    const dir = effects.folder(app.store, id, "glass");
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(join(dir, "scene.html"), "<p>one</p>");
    fs.writeFileSync(join(dir, ".beneath.json"), JSON.stringify({ key: "k" }));
    fs.writeFileSync(join(dir, "beneath.mp4"), "the footage beneath");
    const key = agentLibrary.effectKey(id, "glass");
    await agentLibrary.save(key, "glass", dir, { source: "k1" });
    fs.writeFileSync(join(dir, "scene.html"), "<p>two</p>");
    await agentLibrary.save(key, "glass", dir, { source: "k2" });
    const kept = (await agentLibrary.version(key))!.version.files!.map((file) => file.path);
    expect(kept).toEqual([".beneath.json", "scene.html"]);
    await agentLibrary.fetchInto(key, 1, dir);
    expect(fs.readFileSync(join(dir, "scene.html"), "utf8")).toBe("<p>one</p>");
    expect(fs.readFileSync(join(dir, "beneath.mp4"), "utf8")).toBe("the footage beneath");
  } finally {
    cleanup();
  }
});

test("the library: effects and sounds kept with a category, a note and a brief, searched, put away and back, brought into a project", async () => {
  const { app, cleanup, id } = hq("v2-library");
  try {
    await app.store.update(id, "test", (project) => {
      project.channel = "lib-ch";
    });
    const dir = effects.folder(app.store, id, "board");
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(join(dir, "scene.html"), "<p>board</p>");
    const keep = { kind: "effect", name: "board", as: "evidence-board", category: "evidence board", note: "A paper board the camera glides across.", brief: "PHOTOS, CAM keys and TEXTS at the top." };
    // Not a teacher: refused, in words to pass on.
    accounts.signedInForTests(["edit.bodycam", "channel.lib-ch"]);
    expect((await call(app, id, "save_to_library", keep)).content[0]!.text).toContain("a teacher's to do");
    accounts.signedInForTests(["edit.bodycam", "agent.teach", "channel.lib-ch"]);
    expect((await call(app, id, "save_to_library", { ...keep, brief: "x".repeat(300) })).content[0]!.text).toContain("brief is at most 240 characters");
    expect((await call(app, id, "save_to_library", keep)).content[0]!.text).toContain("evidence-board is version 1");
    expect(mock.cloud.convex.library.has("template:@lib-ch--edit/evidence-board")).toBe(true);
    const found = await call(app, id, "library", { kind: "effect", query: "board" });
    expect(found.content[0]!.text).toBe("- evidence-board [evidence board; this channel's own]: A paper board the camera glides across. To change it: PHOTOS, CAM keys and TEXTS at the top.");
    expect((await call(app, id, "library", { kind: "effect", query: "whoosh" })).content[0]!.text).toContain('No effects match "whoosh"');
    expect((await call(app, id, "library", { kind: "sound" })).content[0]!.text).toContain("No sounds");
    // Read for how it's made (Sphe, Nov 13: "some inspiration here as to how things are done"): its code, nothing brought in.
    const read = (await call(app, id, "library", { kind: "effect", name: "evidence-board" })).content[0]!.text!;
    expect(read).toContain("To change it: PHOTOS, CAM keys and TEXTS at the top.");
    expect(read).toContain("<p>board</p>");
    expect(fs.existsSync(effects.folder(app.store, id, "evidence-board"))).toBe(false);
    // Brought into a project as its own folder.
    expect((await call(app, id, "use_from_library", { kind: "effect", name: "evidence-board", as: "intro-board" })).isError).toBe(false);
    expect(fs.readFileSync(join(effects.folder(app.store, id, "intro-board"), "scene.html"), "utf8")).toBe("<p>board</p>");
    expect((await call(app, id, "use_from_library", { kind: "effect", name: "evidence-board", as: "intro-board" })).content[0]!.text).toContain("already");
    // Put away ("delete it"): out of the list, unless asked for; back again.
    await call(app, id, "archive_in_library", { kind: "effect", name: "evidence-board" });
    expect((await call(app, id, "library", { kind: "effect" })).content[0]!.text).toContain("No effects");
    expect((await call(app, id, "library", { kind: "effect", archived: true })).content[0]!.text).toContain("evidence-board (put away)");
    await call(app, id, "archive_in_library", { kind: "effect", name: "evidence-board", archived: false });
    expect((await call(app, id, "library", { kind: "effect" })).content[0]!.text).toContain("- evidence-board [");
  } finally {
    cleanup();
  }
});

test("what the agent remembers: a line or two each, the global skill first and never put away, scoped to that channel", async () => {
  const { app, cleanup, id } = hq("v2-memory");
  const place = "mem-ch--edit";
  try {
    await app.store.update(id, "test", (project) => {
      project.channel = "mem-ch";
    });
    accounts.signedInForTests(["edit.bodycam", "channel.mem-ch"]);
    expect((await call(app, id, "remember", { skill: "pins", text: "Pins are red.", reason: "Sphe" })).content[0]!.text).toContain("a teacher's to do");
    accounts.signedInForTests(["edit.bodycam", "agent.teach", "channel.mem-ch"]);
    expect((await call(app, id, "remember", { skill: "pins", text: "x".repeat(401), reason: "Sphe" })).content[0]!.text).toContain("at most 400 characters");
    expect((await call(app, id, "remember", { skill: "global", text: "x", reason: "y" })).content[0]!.text).toContain("Edit's own");
    expect((await call(app, id, "remember", { skill: "pins", text: "Board pins are red.", reason: "Sphe: pins are red" })).content[0]!.text).toContain("Remembered as pins (version 1)");
    // Kept with the project whose chat kept it (#42).
    expect(mock.cloud.convex.libraryVersions.get(`skill:@${place}/pins`)?.[0]?.project).toEqual({ id, name: "HQ" });
    expect(mock.cloud.convex.library.get(`skill:@${place}/pins`)?.project).toEqual({ id, name: "HQ" });
    // The global skill is seeded where Edit is made (the mock stands in for accounts' setGlobalSkill).
    mock.cloud.convex.library.set("skill:global", { key: "skill:global", kind: "skill", name: "global", current: 1, latest: 1, at: Date.now(), by: { name: "Edit" } });
    mock.cloud.convex.libraryVersions.set("skill:global", [{ key: "skill:global", n: 1, text: "- Keep what you remember short.", at: Date.now(), by: { name: "Edit" } }]);
    agentLibrary.forgetSkills();
    await agentLibrary.refreshSkills();
    expect(agentLibrary.memories(place).map((one) => one.name)).toEqual(["global", "pins"]);
    const project = app.store.get(id)!.project;
    const prompt = agentInstructions(project);
    expect(prompt).toContain("WHAT YOU REMEMBER");
    expect(prompt.indexOf("- Keep what you remember short.")).toBeLessThan(prompt.indexOf("[pins] Board pins are red."));
    // None of the house's instructions or skills: its own, short.
    expect(prompt).not.toContain("WORK FAST");
    expect(prompt).not.toContain("- skill(");
    expect((await call(app, id, "archive_in_library", { kind: "skill", name: "global" })).content[0]!.text).toContain("stays");
    await call(app, id, "archive_in_library", { kind: "skill", name: "pins" });
    await agentLibrary.refreshSkills();
    expect(agentLibrary.memories(place).map((one) => one.name)).toEqual(["global"]);
    // A part of the edit's skill: named with when it fits, read when needed, longer than a memory and still short.
    expect((await call(app, id, "remember", { skill: "subtitles", text: "y".repeat(500), reason: "the house's, cut down", note: "Subtitles after the intro." })).content[0]!.text).toContain("version 1");
    expect((await call(app, id, "remember", { skill: "subtitles", text: "y".repeat(12_001), reason: "too long" })).content[0]!.text).toContain("at most 12,000 characters");
    await call(app, id, "remember", { skill: "subtitles", text: "- Locked bottom middle.\n- One line each.", reason: "JJ" });
    await agentLibrary.refreshSkills();
    // One line changed in place, as a diff (Sphe, Nov 20): the rest stays word for word; words not there change nothing.
    expect((await call(app, id, "remember", { skill: "subtitles", change: [{ old: "- One line each.", new: "- Two lines at most." }], reason: "JJ: two lines is fine" })).content[0]!.text).toContain("Changed subtitles");
    expect((await call(app, id, "remember", { skill: "subtitles", change: [{ old: "nowhere in it", new: "x" }], reason: "JJ" })).content[0]!.text).toContain("doesn't have those words");
    expect((await call(app, id, "remember", { skill: "unknown-one", change: [{ old: "a", new: "b" }], reason: "JJ" })).content[0]!.text).toContain("there's no unknown-one to change");
    await call(app, id, "remember", { skill: "subtitles", change: [{ old: "\n- Two lines at most.", new: "" }], reason: "JJ: drop that line" });
    await agentLibrary.refreshSkills();
    expect(agentLibrary.skill("subtitles", place)).toMatchObject({ name: "subtitles", text: "- Locked bottom middle.", note: "Subtitles after the intro." });
    const withParts = agentInstructions(project);
    expect(withParts).toContain("YOUR SKILLS");
    expect(withParts).toContain("- subtitles: Subtitles after the intro.");
    expect(withParts).not.toContain("Locked bottom middle");
    expect((await call(app, id, "read_skill", { name: "subtitles" })).content[0]!.text).toBe("- Locked bottom middle.");
    expect((await call(app, id, "read_skill", { name: "nope" })).content[0]!.text).toContain("no skill nope");
    // A lesson that contradicts one taught already is said, not kept, until the person says which holds (Sphe, Nov 18:
    // Cuffed & Caught kept "a black box with labels" and "no box, no labels" both, and nobody was told).
    const ask = teachingConflicts.hooks.ask;
    const asked: string[] = [];
    teachingConflicts.hooks.ask = async (prompt) => {
      asked.push(prompt);
      return { conflicts: [{ skill: "subtitles", line: "- Locked bottom middle.", why: "top against bottom" }, { skill: "made-up", line: "x", why: "not a lesson here" }] };
    };
    try {
      const refused = (await call(app, id, "remember", { skill: "subtitle-place", text: "Subtitles at the top of the frame.", reason: "JJ: subtitles go up top" })).content[0]!.text;
      expect(refused).toContain('Not kept yet: it contradicts what\'s taught already:\n- subtitles: "- Locked bottom middle." (top against bottom)');
      expect(refused).not.toContain("made-up");
      expect(asked[0]).toContain("Subtitles at the top of the frame.");
      expect(asked[0]).toContain("--- subtitles (Subtitles after the intro.)\n- Locked bottom middle.");
      await agentLibrary.refreshSkills();
      expect(agentLibrary.skill("subtitle-place", place)).toBeUndefined();
      // Their answer kept with it, and nothing asked again.
      expect((await call(app, id, "remember", { skill: "subtitle-place", text: "Subtitles at the top of the frame.", reason: "JJ: subtitles go up top", settled: "JJ: the top wins" })).content[0]!.text).toContain("Remembered as subtitle-place (version 1)");
      expect(asked.length).toBe(1);
      // No model to ask: kept, and the agent told it wasn't checked.
      teachingConflicts.hooks.ask = async () => {
        throw new Error("no model");
      };
      expect((await call(app, id, "remember", { skill: "pins-again", text: "Pins are green.", reason: "Sphe" })).content[0]!.text).toContain("couldn't be checked against what's taught");
      // A clash quoting a line its lesson doesn't have isn't shown as quoted: unchecked, and said.
      teachingConflicts.hooks.ask = async () => ({ conflicts: [{ skill: "subtitles", line: "Subtitles always at the bottom, in a box.", why: "made up" }] });
      expect((await call(app, id, "remember", { skill: "pins-third", text: "Pins are blue.", reason: "Sphe" })).content[0]!.text).toContain("couldn't be checked against what's taught");
    } finally {
      teachingConflicts.hooks.ask = ask;
    }
    // #106 (Dec 6): a change to a memory counts the whole memory after it, and says so with the numbers and what it
    // would read; a dry run says the same, and what it would clash with, keeping nothing; a change's clash check
    // reads its new words in the lesson whole.
    teachingConflicts.hooks.ask = async () => ({ conflicts: [] });
    await call(app, id, "remember", { skill: "title-card", text: `Title card typing ~-40 LUFS. ${"t".repeat(340)}`, reason: "Sphe" });
    await agentLibrary.refreshSkills();
    const longer = (await call(app, id, "remember", { skill: "title-card", change: [{ old: "~-40 LUFS.", new: `~-40 LUFS, ${"u".repeat(60)}.` }], reason: "Sphe" })).content[0]!.text!;
    expect(longer).toContain("at most 400 characters (the whole lesson after a change counts: 369 there now + 62 from this change = 431, over by 31)");
    expect(longer).toContain("As changed it would read:\nTitle card typing ~-40 LUFS, uuu");
    const checked: string[] = [];
    teachingConflicts.hooks.ask = async (prompt) => {
      checked.push(prompt);
      return { conflicts: [{ skill: "subtitles", line: "- Locked bottom middle.", subject: "where subtitles sit", why: "top against bottom" }] };
    };
    try {
      const dry = (await call(app, id, "remember", { skill: "title-card", change: [{ old: "~-40 LUFS.", new: "~-38 LUFS." }], reason: "Sphe", dry_run: true })).content[0]!.text!;
      expect(dry).toContain("Dry run, nothing kept. title-card would read (369 of at most 400 characters; 369 now):\nTitle card typing ~-38 LUFS.");
      expect(dry).toContain("Length: fits");
      expect(dry).toContain('- subtitles: "- Locked bottom middle." (on where subtitles sit: top against bottom)');
      expect(checked[0]).toStartWith('The new lesson, "title-card", as it will read whole after a change:\nTitle card typing ~-38 LUFS.');
      expect(checked[0]).toContain("The words the change puts in it (check these):\n~-38 LUFS.");
      const tooLong = (await call(app, id, "remember", { skill: "pins-dry", text: "p".repeat(420), reason: "Sphe", dry_run: true })).content[0]!.text!;
      expect(tooLong).toContain("Length: refused: at most 400 characters (this is 420, over by 20)");
      await agentLibrary.refreshSkills();
      expect(agentLibrary.skill("title-card", place)!.text).toStartWith("Title card typing ~-40 LUFS.");
      expect(agentLibrary.skill("pins-dry", place)).toBeUndefined();
    } finally {
      teachingConflicts.hooks.ask = ask;
    }
    // An unassigned edit sees the global instructions and no channel lessons.
    const plain = app.store.create("Plain", { width: 1920, height: 1080, fps: 30 }).project;
    expect(agentInstructions(plain)).toContain("VIDEO EDITING");
    expect(agentInstructions(plain)).not.toContain("[pins]");
  } finally {
    cleanup();
  }
});

test("a V2 project without a channel is taught the global skill alone and keeps nothing; a place uses its own and the global skill, never the house's or another place's", async () => {
  const items = [
    { key: "skill:global", name: "global" },
    { key: "skill:pins", name: "pins" },
    { key: "skill:@a--edit/pins", name: "pins" },
    { key: "skill:@b--edit/glow", name: "glow" },
    { key: "skill:@bodycam-hq/intro", name: "intro" },
  ];
  expect(agentLibrary.forPlace(items, "a--edit").map((one) => one.key)).toEqual(["skill:global", "skill:@a--edit/pins"]);
  expect(agentLibrary.forPlace(items, null).map((one) => one.key)).toEqual(["skill:global"]);
  expect(agentLibrary.placeOfProject({})).toBeNull();
  const { app, cleanup, id } = hq("v2-no-channel");
  try {
    accounts.signedInForTests(["edit.bodycam", "agent.teach"]);
    agentLibrary.useSkillsForTests([
      { name: "global", text: "Edit's own rules.", key: "skill:global" },
      { name: "pins", text: "The house's pins.", key: "skill:pins" },
      { name: "intro", text: "Edit V2's intro.", key: "skill:@bodycam-hq/intro" },
    ]);
    const prompt = agentInstructions(app.store.get(id)!.project);
    expect(prompt).toContain("Edit's own rules.");
    expect(prompt).not.toContain("The house's pins.");
    expect(prompt).not.toContain("Edit V2's intro.");
    expect(prompt).toContain("This project isn't a channel's, so nothing is kept");
    expect((await call(app, id, "remember", { skill: "pins", text: "Pins are red.", reason: "Sphe" })).content[0]!.text).toContain("This project isn't a channel's");
    const dir = effects.folder(app.store, id, "board");
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(join(dir, "scene.html"), "<p>board</p>");
    expect((await call(app, id, "save_to_library", { kind: "effect", name: "board", category: "board", note: "A board.", brief: "Its texts." })).content[0]!.text).toContain("This project isn't a channel's");
  } finally {
    cleanup();
  }
});

// ---------------------------------------------------------------- channels (Nov 14)

const CHANNEL = {
  key: "drinsanity", youtubeId: "UC" + "a".repeat(22), handle: "drinsanity", title: "Dr Insanity", description: "", avatar: null, banner: null, uploads: null, subscribers: 1, videos: 1, views: 1, country: null, publishedAt: null, fetchedAt: 0,
  narration: { kind: "voice" as const, id: "v123", name: "House" }, compilation: true, lanes: { ideas: "", thumbnails: "", script: "", edit: "bodycam and interrogation mixed into one" }, archived: false, addedBy: null, at: 0,
};
const OTHER = { ...CHANNEL, key: "jcs", youtubeId: "UC" + "b".repeat(22), handle: "jcs", title: "JCS", narration: { kind: "recorded" as const }, compilation: false, lanes: { ...CHANNEL.lanes, edit: "slow and moody" } };

test("a channel's edit lane is its own: it starts empty, none of V2's house comes through but the global skill, and another channel's is never in it", () => {
  const lane = agentLibrary.placeOfProject({ channel: "drinsanity" })!;
  expect(lane).toBe("drinsanity--edit");
  expect(agentLibrary.laneOf(lane)).toEqual({ channel: "drinsanity", lane: "edit" });
  expect(agentLibrary.laneOf("drinsanity")).toBeNull();
  const items = [
    { key: "skill:global", name: "global", niches: null },
    { key: "skill:pins", name: "pins", niches: null },
    { key: "template:board", name: "board", niches: null },
    { key: "skill:@drinsanity--edit/intro", name: "intro" },
    { key: "skill:@jcs--edit/outro", name: "outro" },
    { key: "skill:@drinsanity--ideas/hooks", name: "hooks" },
  ];
  expect(agentLibrary.forPlace(items, lane).map((one) => one.key)).toEqual(["skill:global", "skill:@drinsanity--edit/intro"]);
});

test("a script's, an idea's or a thumbnail's agent is told its channel's lane alone: its style, its own lessons (never the edit's global skill or another lane's), and how it keeps what it's taught", () => {
  channels.useChannelsForTests([{ ...CHANNEL, lanes: { ...CHANNEL.lanes, ideas: "short, punchy titles" } }, OTHER]);
  agentLibrary.useSkillsForTests([
    { name: "global", text: "Edit's own rules.", key: "skill:global" },
    { name: "numbers", text: "Every title has a number in it.", key: "skill:@drinsanity--ideas/numbers" },
    { name: "hooks", text: "The hook pattern, long.", note: "When the person asks for hooks", key: "skill:@drinsanity--ideas/hooks" },
    { name: "intro", text: "The edit's intro.", key: "skill:@drinsanity--edit/intro" },
    { name: "jcs-titles", text: "JCS's way.", key: "skill:@jcs--ideas/jcs-titles" },
  ]);
  const text = lanes.section("drinsanity", "ideas");
  expect(text).toContain("THIS CHANNEL: Dr Insanity (@drinsanity)");
  expect(text).toContain("short, punchy titles");
  expect(text).toContain("- numbers: Every title has a number in it.");
  expect(text).toContain("- hooks: When the person asks for hooks");
  expect(text).not.toContain("Edit's own rules");
  expect(text).not.toContain("The edit's intro");
  expect(text).not.toContain("JCS's way");
  expect(text).toContain("keep it with remember");
  // Said outright, kept; maybe, asked once at the end and kept only on a yes (teaching.ts; Sphe, Nov 14).
  expect(text).toContain("whether to do it on every idea from now on");
  expect(text).toContain("If they go on without answering, it stays this idea's");
  expect(text).toContain("channel_videos");
  // A thumbnail's lane has nothing taught yet; a script's revision keeps lessons in its answer; a build only reads.
  expect(lanes.section("drinsanity", "thumbnails")).toContain("ISN'T TAUGHT YET");
  expect(lanes.section("drinsanity", "script", "lesson")).toContain('goes with scope "channel"');
  expect(lanes.section("drinsanity", "script", "none")).not.toMatch(/remember|send lesson/);
  expect(lanes.section(undefined, "ideas")).toBe("");
  expect(lanes.toolsFor("script").map((one) => one.name)).toEqual(["remember", "forget", "read_skill", "other_channels"]);
  expect(lanes.toolsFor("ideas").map((one) => one.name)).toContain("channel_videos");
});

test("who narrates for whom already, for the voice picker: each niche with its own narrator (bodycam's the house voice), then each channel with a voice, never one recorded", () => {
  const used = channels.usedVoices([CHANNEL, OTHER]);
  expect(used.find((one) => one.label === "Bodycam")?.voice).toBe(HOUSE_VOICE);
  expect(used.filter((one) => one.channel !== undefined)).toEqual([{ voice: "v123", label: "Dr Insanity", channel: "drinsanity" }]);
  expect(used.some((one) => one.label === "Interrogation")).toBe(false);
});

test("a channel's agent is told its channel, its edit style and how its videos are made, and that it isn't taught yet", () => {
  const { app, cleanup } = fixtureHome("v2-channel-prompt");
  try {
    channels.useChannelsForTests([CHANNEL]);
    const project = { ...app.store.create("Case", { width: 1920, height: 1080, fps: 30 }).project, channel: "drinsanity" };
    const prompt = agentInstructions(project);
    expect(prompt).toContain("THIS PROJECT'S CHANNEL: Dr Insanity (@drinsanity), on YouTube. Its edit style, in the team's words: bodycam and interrogation mixed into one.");
    expect(prompt).toContain("narrated by the voice House (voice id v123)");
    expect(prompt).toContain("Its videos are compilations: several cases each.");
    expect(prompt).toContain("THIS CHANNEL ISN'T TAUGHT YET");
    expect(prompt).toContain("other_channels");
    // One case, though the channel's are compilations.
    expect(agentInstructions({ ...project, compilation: false })).toContain("This video is one case, unlike the channel's usual videos.");
  } finally {
    channels.useChannelsForTests([]);
    cleanup();
  }
});

test("teaching not read from the cloud yet is never taken for untaught: the agent's told it didn't load, and a lesson waits locally until it reads", async () => {
  // Nov 16 audit: a turn starting while the first read was still out (or after it failed) was told its channel was
  // untaught and to build its style from scratch, keeping lessons over the team's.
  const { app, cleanup, id } = hq("v2-unread");
  try {
    channels.useChannelsForTests([CHANNEL]);
    agentLibrary.useSkillsForTests([], [], false);
    const project = { ...app.store.get(id)!.project, channel: "drinsanity" };
    const prompt = agentInstructions(project);
    expect(prompt).toContain("THIS CHANNEL'S TEACHING COULDN'T BE READ");
    expect(prompt).not.toContain("THIS CHANNEL ISN'T TAUGHT YET");
    expect(lanes.section("drinsanity", "ideas")).toContain("COULDN'T BE READ");
    await app.store.update(id, "test", (one) => {
      one.channel = "drinsanity";
    });
    accounts.signedInForTests(["edit.bodycam", "agent.teach", "channel.drinsanity"]);
    expect((await call(app, id, "remember", { skill: "pins", text: "Pins are red.", reason: "Sphe" })).content[0]!.text).toBe("kept; it will reach the cloud when it answers");
    expect(fs.existsSync(join(app.store.home, "teaching-queue.json"))).toBe(true);
    expect(mock.cloud.convex.library.has("skill:@drinsanity--edit/pins")).toBe(false);
    // Once it reads, it's as before.
    agentLibrary.useSkillsForTests([]);
    expect(agentInstructions(project)).toContain("THIS CHANNEL ISN'T TAUGHT YET");
  } finally {
    agentLibrary.useSkillsForTests([]);
    channels.useChannelsForTests([]);
    cleanup();
  }
});

test("a lesson another teacher changed since this conversation read it isn't saved over: the agent gets it as it is now, to put its change into", async () => {
  // Nov 16 audit: remember wrote the lesson whole from text read at the turn's start, so another Mac's newer save was lost, unseen.
  const { app, cleanup, id } = hq("v2-conflict");
  try {
    await app.store.update(id, "test", (project) => {
      project.channel = "conf-ch";
    });
    accounts.signedInForTests(["edit.bodycam", "agent.teach", "channel.conf-ch"]);
    expect((await call(app, id, "remember", { skill: "pins", text: "Board pins are red.", reason: "Sphe" })).content[0]!.text).toContain("version 1");
    agentLibrary.forgetSkills();
    await agentLibrary.refreshSkills();
    // Another Mac's teacher, meanwhile.
    const key = "skill:@conf-ch--edit/pins";
    const item = mock.cloud.convex.library.get(key)!;
    mock.cloud.convex.libraryVersions.get(key)!.push({ key, n: 2, text: "Board pins are red, with a soft shadow.", at: Date.now(), by: { name: "Marc" } });
    item.latest = 2;
    item.current = 2;
    const said = (await call(app, id, "remember", { skill: "pins", text: "Board pins are blue.", reason: "Sphe" })).content[0]!.text;
    expect(said).toContain("Someone else changed pins since this conversation read it");
    expect(said).toContain("with a soft shadow");
    expect(mock.cloud.convex.libraryVersions.get(key)!.length).toBe(2);
    // Read again, it saves.
    await agentLibrary.refreshSkills();
    expect((await call(app, id, "remember", { skill: "pins", text: "Board pins are blue, with a soft shadow.", reason: "Sphe" })).content[0]!.text).toContain("version 3");
  } finally {
    cleanup();
  }
});

test("a channel that's put away or not given is said in words, never by its key, and a script's edit is never quietly made without its channel", async () => {
  // Nov 16 audit: channelFor said "There's no channel ch-…", and Start edit on a channel's script fell back to today's
  // kind of edit (not V2, and not movable onto the channel afterwards) on any failure.
  const { app, cleanup } = fixtureHome("v2-channel-words");
  try {
    fs.writeFileSync(join(app.store.home, "beta.json"), JSON.stringify({ v2: true }));
    accounts.signedInForTests(["edit.bodycam", "channel.drinsanity"]);
    mock.cloud.convex.channels = [{ ...CHANNEL, archived: true }];
    await expect(channels.channelFor("drinsanity")).rejects.toThrow("Dr Insanity was put away: an admin can bring it back");
    mock.cloud.convex.channels = [];
    const missing = channels.channelFor("ch-0123456789");
    await expect(missing).rejects.toThrow("isn't in Edit, or isn't shown to your account");
    await expect(channels.channelFor("ch-0123456789")).rejects.not.toThrow("ch-0123456789");
  } finally {
    mock.cloud.convex.channels = [];
    cleanup();
  }
});

test("with Edit V2 on, a script revision's lesson goes to its channel's Script lane whatever its scope; a script without a channel keeps none", async () => {
  // Sphe, Nov 16: "once you've enabled Edit V2, things don't go into a Teams lessons inbox".
  const { app, cleanup } = fixtureHome("v2-script-lessons");
  try {
    fs.writeFileSync(join(app.store.home, "beta.json"), JSON.stringify({ v2: true }));
    accounts.signedInForTests(["edit.bodycam", "agent.teach", "channel.lessons-ch"]);
    const data = writerStore.dataDir(app.store.home);
    const said = await lessonNote.keep({ id: "s1", title: "A case", kind: "interrogation", channel: "lessons-ch" } as Script, { lesson: "Cut-ins are short and blunt, no rhetorical questions.", quote: "remember this for the future", scope: "house" }, data);
    expect(said).toContain("This channel's next scripts have it");
    expect([...mock.cloud.convex.library.keys()].some((key) => key.startsWith("skill:@lessons-ch--script/"))).toBe(true);
    const none = await lessonNote.keep({ id: "s2", title: "No channel", kind: "interrogation" } as Script, { lesson: "Always open cold.", quote: "always", scope: "house" }, data);
    expect(none).toContain("isn't a channel's");
  } finally {
    cleanup();
  }
});

test("a placeholder channel (Sphe, Nov 15): its agents know it isn't on YouTube yet, and its videos aren't asked of YouTube", () => {
  const { app, cleanup } = fixtureHome("v2-channel-placeholder");
  try {
    const PLACEHOLDER = { ...OTHER, key: "gta-6-channel", youtubeId: null, handle: null, title: "GTA 6 channel", subscribers: null, videos: null, views: null };
    channels.useChannelsForTests([PLACEHOLDER]);
    const project = { ...app.store.create("Case", { width: 1920, height: 1080, fps: 30 }).project, channel: "gta-6-channel" };
    expect(agentInstructions(project)).toContain("THIS PROJECT'S CHANNEL: GTA 6 channel (a new channel, not on YouTube yet).");
    expect(lanes.section("gta-6-channel", "ideas")).toContain("THIS CHANNEL: GTA 6 channel (a new channel, not on YouTube yet).");
  } finally {
    channels.useChannelsForTests([]);
    cleanup();
  }
});

test("a channel seen by its label alone (Sphe, Nov 15): its agents have the label for its name and don't read its videos", async () => {
  const { app, cleanup } = fixtureHome("v2-channel-masked");
  try {
    const MASKED = { ...CHANNEL, youtubeId: null, handle: null, title: "Bodycam Channel 1", label: "Bodycam Channel 1", masked: true, subscribers: null, videos: null, views: null };
    channels.useChannelsForTests([MASKED]);
    expect(channels.placeholder(MASKED)).toBe(false);
    const project = { ...app.store.create("Case", { width: 1920, height: 1080, fps: 30 }).project, channel: "drinsanity" };
    const prompt = agentInstructions(project);
    expect(prompt).toContain("THIS PROJECT'S CHANNEL: Bodycam Channel 1, on YouTube.");
    expect(prompt).not.toContain("Dr Insanity");
    expect(lanes.section("drinsanity", "ideas")).toContain("THIS CHANNEL: Bodycam Channel 1, on YouTube.");
    expect(await lanes.call("channel_videos", {}, { channel: "drinsanity", lane: "ideas" })).toContain("aren't shown to this account");
  } finally {
    channels.useChannelsForTests([]);
    cleanup();
  }
});

test("other_channels: the rest listed only when asked, one's edit style shown, and a piece of it (or all of it) brought in as this channel's own, never over what it has", async () => {
  const { app, cleanup, id } = hq("v2-other-channels");
  try {
    await app.store.update(id, "test", (project) => {
      project.channel = "drinsanity";
    });
    accounts.signedInForTests(["edit.bodycam", "agent.teach", "channel.drinsanity"]);
    mock.cloud.convex.channels = [CHANNEL, OTHER];
    const seed = (key: string, name: string, text: string, note: string) => {
      mock.cloud.convex.library.set(key, { key, kind: "skill", name, current: 1, latest: 1, note, niches: [key.slice(key.indexOf("@") + 1, key.indexOf("/"))], at: Date.now(), by: { name: "Sphe" } });
      mock.cloud.convex.libraryVersions.set(key, [{ key, n: 1, text, at: Date.now(), by: { name: "Sphe" } }]);
    };
    seed("skill:@jcs--edit/pacing", "pacing", "Hold on faces.", "How long a shot holds.");
    seed("skill:@jcs--edit/intro", "intro", "Cold open.", "The first minute.");
    seed("skill:@drinsanity--edit/intro", "intro", "Our own intro.", "The first minute.");
    const listed = (await call(app, id, "other_channels", {})).content[0]!.text!;
    expect(listed).toContain("- JCS (@jcs): 2 lessons, effects and sounds. Its edit style: slow and moody");
    expect(listed).not.toContain("Dr Insanity");
    expect((await call(app, id, "other_channels", { channel: "@jcs" })).content[0]!.text).toContain("- lesson pacing: How long a shot holds.");
    const brought = (await call(app, id, "other_channels", { channel: "JCS", bring: "all" })).content[0]!.text!;
    expect(brought).toContain("Brought into this channel's own edit style, to change here: lesson pacing.");
    expect(brought).toContain("This channel has its own intro already");
    expect(mock.cloud.convex.libraryVersions.get("skill:@drinsanity--edit/pacing")?.[0]).toMatchObject({ text: "Hold on faces.", from: { key: "skill:@jcs--edit/pacing", n: 1 } });
    expect(mock.cloud.convex.libraryVersions.get("skill:@drinsanity--edit/intro")).toHaveLength(1);
    // Brought whole again: what came from it before is the one asked for; only this channel's own intro is held (Codex on #10).
    const again = await lanes.otherChannelsOutcome("drinsanity", "edit", { channel: "JCS", bring: "all" });
    expect(again).toMatchObject({ brought: [], here: ["pacing"], held: ["intro"] });
    // A sound brought before is theirs as it is there, until either side changes it (CodeRabbit on #10).
    mock.cloud.convex.library.set("sound:@jcs--edit/whoosh", { key: "sound:@jcs--edit/whoosh", kind: "sound", name: "whoosh", current: 1, latest: 1, note: "A whoosh.", niches: ["jcs--edit"], at: Date.now(), by: { name: "Sphe" } });
    mock.cloud.convex.libraryVersions.set("sound:@jcs--edit/whoosh", [{ key: "sound:@jcs--edit/whoosh", n: 1, files: [], at: Date.now(), by: { name: "Sphe" } }]);
    await agentLibrary.refreshSkills();
    expect((await lanes.otherChannelsOutcome("drinsanity", "edit", { channel: "JCS", bring: "whoosh" })).brought).toEqual(["sound whoosh"]);
    expect(await lanes.otherChannelsOutcome("drinsanity", "edit", { channel: "JCS", bring: "whoosh" })).toMatchObject({ brought: [], here: ["whoosh"], held: [] });
    const mineWhoosh = mock.cloud.convex.libraryVersions.get("sound:@drinsanity--edit/whoosh")!;
    mineWhoosh.push({ ...mineWhoosh[0]!, n: 2, from: null });
    mock.cloud.convex.library.set("sound:@drinsanity--edit/whoosh", { ...mock.cloud.convex.library.get("sound:@drinsanity--edit/whoosh")!, current: 2, latest: 2 });
    expect(await lanes.otherChannelsOutcome("drinsanity", "edit", { channel: "JCS", bring: "whoosh" })).toMatchObject({ here: [], held: ["whoosh"] });
    // One whose version can't be read to copy isn't here, and is held (CodeRabbit on #10).
    mock.cloud.convex.library.set("sound:@jcs--edit/thud", { key: "sound:@jcs--edit/thud", kind: "sound", name: "thud", current: 1, latest: 1, note: "A thud.", niches: ["jcs--edit"], at: Date.now(), by: { name: "Sphe" } });
    await agentLibrary.refreshSkills();
    const unreadable = await lanes.otherChannelsOutcome("drinsanity", "edit", { channel: "JCS", bring: "thud" });
    expect(unreadable).toMatchObject({ brought: [], here: [], held: ["thud"], unread: ["thud"] });
    expect(unreadable.said).toContain("thud couldn't be read from JCS's just now");
    expect(again.said).toContain("pacing came from it before, as it is there.");
    expect((await call(app, id, "other_channels", { channel: "nobody" })).content[0]!.text).toContain('no channel "nobody"');
    // One that contradicts this channel's is left, said, until the person says which holds (Nov 18).
    seed("skill:@jcs--edit/music", "music", "No music under the footage.", "Music.");
    await agentLibrary.refreshSkills();
    const ask = teachingConflicts.hooks.ask;
    teachingConflicts.hooks.ask = async (prompt) => (prompt.includes("No music under the footage.") ? { conflicts: [{ skill: "intro", line: "Our own intro.", why: "stand-in clash" }] } : { conflicts: [] });
    try {
      const left = (await call(app, id, "other_channels", { channel: "JCS", bring: "music" })).content[0]!.text!;
      expect(left).toContain("Nothing new brought.");
      expect(left).toContain('- intro: "Our own intro." (music: stand-in clash)');
      expect(mock.cloud.convex.libraryVersions.get("skill:@drinsanity--edit/music")).toBeUndefined();
      // All of what's asked clashes: nothing brought, and it's held, so the writer is never told it came (CodeRabbit on #10).
      expect(await lanes.otherChannelsOutcome("drinsanity", "edit", { channel: "JCS", bring: "music" })).toMatchObject({ brought: [], here: [], held: ["music"] });
      expect((await call(app, id, "other_channels", { channel: "JCS", bring: "music", settled: "Sphe: bring it" })).content[0]!.text).toContain("to change here: lesson music.");
      // Two brought together from one channel are checked against what's here, never against each other: they stand together there (Nov 25).
      seed("skill:@jcs--edit/beds", "beds", "Music under every stretch of footage.", "Music beds.");
      seed("skill:@jcs--edit/quiet", "quiet", "Footage plays with its own sound only.", "Quiet footage.");
      await agentLibrary.refreshSkills();
      const asked: string[] = [];
      teachingConflicts.hooks.ask = async (prompt) => {
        asked.push(prompt);
        return prompt.includes("Music under every stretch of footage.") && !prompt.startsWith('The new lesson, "beds"') ? { conflicts: [{ skill: "beds", line: "Music under every stretch of footage.", why: "music against none" }] } : { conflicts: [] };
      };
      const both = (await call(app, id, "other_channels", { channel: "JCS", bring: "all" })).content[0]!.text!;
      expect(both).toContain("lesson beds, lesson quiet.");
      expect(both).not.toContain("music against none");
      expect(asked.some((prompt) => prompt.startsWith('The new lesson, "quiet"') && prompt.includes("Music under every stretch of footage."))).toBe(false);
      expect(mock.cloud.convex.libraryVersions.get("skill:@drinsanity--edit/quiet")).toHaveLength(1);
      seed("skill:@jcs--edit/hum", "hum", "Room tone under every cut.", "Room tone.");
      await agentLibrary.refreshSkills();
      // Couldn't be checked: brought, and said.
      teachingConflicts.hooks.ask = async () => {
        throw new Error("no model");
      };
      const unsure = (await call(app, id, "other_channels", { channel: "JCS", bring: "hum" })).content[0]!.text!;
      expect(unsure).toContain("lesson hum.");
      expect(unsure).toContain("hum couldn't be checked against what's taught here just now");
    } finally {
      teachingConflicts.hooks.ask = ask;
    }
  } finally {
    mock.cloud.convex.channels = [];
    cleanup();
  }
});

// Channel groups (Nov 15; mamagi's groups.ts): channels sharing one style, taught once, each keeping its exceptions.
const BODYCAM = { ...CHANNEL, key: "ch-sambodycam", handle: "samsbodycam", title: "Sam's Bodycam", compilation: false, group: "gr-0123456789", lanes: { ...CHANNEL.lanes, edit: "a red pin on every name" } };
const COMPILATIONS = { ...CHANNEL, key: "ch-samcompila", youtubeId: "UC" + "c".repeat(22), handle: "samscompilations", title: "Sam's Compilations", compilation: true, group: "gr-0123456789", lanes: { ...CHANNEL.lanes, edit: "" } };
const GROUP = { key: "gr-0123456789", lanes: { ideas: "", thumbnails: "", script: "", edit: "fast cuts, captions in yellow" }, channels: ["ch-sambodycam", "ch-samcompila"] };

test("a grouped channel reads its group's teaching and its own, its own winning by name; an ungrouped one only its own", () => {
  channels.useChannelsForTests([BODYCAM, COMPILATIONS, OTHER], [GROUP]);
  try {
    expect(channels.placesOf("ch-sambodycam", "edit")).toEqual(["ch-sambodycam--edit", "gr-0123456789--edit"]);
    expect(channels.placesOf("jcs", "edit")).toEqual(["jcs--edit"]);
    const items = [
      { key: "skill:global", name: "global" },
      { key: "skill:@gr-0123456789--edit/pins", name: "pins" },
      { key: "skill:@gr-0123456789--edit/captions", name: "captions" },
      { key: "skill:@ch-sambodycam--edit/pins", name: "pins" },
      { key: "skill:@ch-samcompila--edit/cards", name: "cards" },
      { key: "skill:@jcs--edit/outro", name: "outro" },
    ];
    expect(agentLibrary.forPlace(items, channels.placesOf("ch-sambodycam", "edit")).map((one) => one.key)).toEqual(["skill:global", "skill:@gr-0123456789--edit/captions", "skill:@ch-sambodycam--edit/pins"]);
    expect(agentLibrary.forPlace(items, channels.placesOf("ch-samcompila", "edit")).map((one) => one.key)).toEqual(["skill:global", "skill:@gr-0123456789--edit/pins", "skill:@gr-0123456789--edit/captions", "skill:@ch-samcompila--edit/cards"]);
    expect(agentLibrary.originOf(items[1]!, channels.placesOf("ch-sambodycam", "edit"))).toBe("its group's");
    expect(agentLibrary.originOf(items[3]!, channels.placesOf("ch-sambodycam", "edit"))).toBe("this channel's own");
  } finally {
    channels.useChannelsForTests([]);
  }
});

test("a grouped channel's agents are told the group, its other channels (which are compilations), the shared style and the channel's exceptions; labels when that's all they see", () => {
  const { app, cleanup } = fixtureHome("v2-channel-group");
  try {
    channels.useChannelsForTests([BODYCAM, COMPILATIONS], [GROUP]);
    agentLibrary.useSkillsForTests([
      { name: "global", text: "Edit's own rules.", key: "skill:global" },
      { name: "numbers", text: "Every title has a number.", key: "skill:@gr-0123456789--ideas/numbers" },
      { name: "single", text: "One case in each title.", key: "skill:@ch-sambodycam--ideas/single" },
      { name: "pins", text: "Pins are red.", key: "skill:@gr-0123456789--edit/pins" },
      { name: "cards", text: "A card between cases.", key: "skill:@ch-samcompila--edit/cards" },
    ]);
    accounts.signedInForTests(["edit.bodycam", "agent.teach", "channel.ch-sambodycam", "channel.ch-samcompila"]);
    const project = { ...app.store.create("Case", { width: 1920, height: 1080, fps: 30 }).project, channel: "ch-samcompila" };
    const prompt = agentInstructions(project);
    expect(prompt).toContain("It's in a group with Sam's Bodycam: they share one edit style, the group's, taught once for all of them; this channel's videos are compilations.");
    expect(prompt).toContain("The group's edit style, in the team's words: fast cuts, captions in yellow.");
    expect(prompt).toContain("[pins] Pins are red.");
    expect(prompt).toContain("[cards (this channel only)] A card between cases.");
    expect(prompt).toContain('"I\'ll remember this for the group: …", or "I\'ll remember this for this channel only: …"');
    expect(prompt).toContain('a lesson is the group\'s by default (for: "group")');
    expect(prompt).not.toContain("THIS CHANNEL ISN'T TAUGHT YET");
    const ideas = lanes.section("ch-sambodycam", "ideas");
    expect(ideas).toContain("It's in a group with Sam's Compilations (compilations): they share one ideas style");
    expect(ideas).toContain("What the team has taught you for the group's ideas (always):\n- numbers: Every title has a number.");
    expect(ideas).toContain("For Sam's Bodycam alone, its exceptions (always; they win over the group's):\n- single: One case in each title.");
    expect(lanes.section("ch-sambodycam", "script", "lesson")).toContain('It\'s this channel\'s alone (for: "channel")');
    // Someone given only labels: labels, never names.
    channels.useChannelsForTests([{ ...BODYCAM, title: "Bodycam 1", masked: true, youtubeId: null, handle: null }, { ...COMPILATIONS, title: "Bodycam 2", masked: true, youtubeId: null, handle: null }], [GROUP]);
    const masked = agentInstructions(project) + lanes.section("ch-sambodycam", "ideas");
    expect(masked).toContain("It's in a group with Bodycam 1");
    expect(masked).toContain("with Bodycam 2 (compilations)");
    expect(masked).not.toMatch(/Sam's/);
  } finally {
    channels.useChannelsForTests([]);
    cleanup();
  }
});

test("in a grouped channel a lesson goes to the group by default and to the channel alone when told; an ungrouped channel's to its own", async () => {
  const { app, cleanup, id } = hq("v2-group-remember");
  try {
    await app.store.update(id, "test", (project) => {
      project.channel = "ch-sambodycam";
    });
    channels.useChannelsForTests([BODYCAM, COMPILATIONS, OTHER], [GROUP]);
    accounts.signedInForTests(["edit.bodycam", "agent.teach", "channel.ch-sambodycam", "channel.ch-samcompila", "channel.jcs"]);
    expect((await call(app, id, "remember", { skill: "pins", text: "Pins are red.", reason: "Sphe: always" })).content[0]!.text).toContain("in this channel's edit style for the group (Sam's Bodycam & Sam's Compilations)");
    expect(mock.cloud.convex.libraryVersions.get("skill:@gr-0123456789--edit/pins")?.[0]).toMatchObject({ text: "Pins are red." });
    expect((await call(app, id, "remember", { skill: "pins", text: "Pins are blue here.", reason: "Sphe: for this channel", for: "channel" })).content[0]!.text).toContain("for this channel only");
    expect(mock.cloud.convex.libraryVersions.get("skill:@ch-sambodycam--edit/pins")?.[0]).toMatchObject({ text: "Pins are blue here." });
    await agentLibrary.refreshSkills();
    // Kept for the group again while this channel has its own: said so.
    expect((await call(app, id, "remember", { skill: "pins", text: "Pins are dark red.", reason: "Sphe" })).content[0]!.text).toContain("This channel's own pins still wins here");
    expect((await call(app, id, "remember", { skill: "x", text: "y", reason: "z", for: "everyone" })).content[0]!.text).toContain('for is "group" or "channel"');
    // A lane's agent the same way; Script mode's lesson too (lesson_note.ts passes its `for`).
    expect(await lanes.call("remember", { skill: "numbers", text: "A number in each title.", reason: "Sphe" }, { channel: "ch-samcompila", lane: "ideas" })).toContain("for the group (Sam's Bodycam & Sam's Compilations)");
    expect(mock.cloud.convex.library.has("skill:@gr-0123456789--ideas/numbers")).toBe(true);
    expect(await lanes.keepLesson({ channel: "ch-samcompila", lane: "script" }, "cases", "A card between cases.", "said", "channel")).toContain("for this channel only");
    expect(mock.cloud.convex.library.has("skill:@ch-samcompila--script/cases")).toBe(true);
    // Ungrouped: its own, said as before.
    expect(await lanes.call("remember", { skill: "slow", text: "Slow titles.", reason: "Sphe" }, { channel: "jcs", lane: "ideas" })).toBe("Kept as slow (version 1) in JCS (@jcs)'s ideas style: its agents have it from their next turn.");
    // Put away again by a lane's agent (Nov 25: "this video only", and the script's agent had no way to drop the lesson it had just kept).
    await agentLibrary.refreshSkills();
    expect(await lanes.call("forget", { skill: "slow", reason: "Sphe: this video only" }, { channel: "jcs", lane: "ideas" })).toBe("Put away slow from JCS (@jcs)'s ideas style: its agents don't have it from their next turn (its versions are kept).");
    expect(mock.cloud.convex.library.get("skill:@jcs--ideas/slow")?.archived).toBe(true);
    // Out of what the agents are told at once, before any read.
    expect(lanes.lessonsOf({ channel: "jcs", lane: "ideas" }).some((one) => one.name === "slow")).toBe(false);
    await agentLibrary.refreshSkills();
    expect(lanes.lessonsOf({ channel: "jcs", lane: "ideas" }).some((one) => one.name === "slow")).toBe(false);
    await expect(lanes.call("forget", { skill: "slow", reason: "Sphe" }, { channel: "jcs", lane: "ideas" })).rejects.toThrow("no lesson slow");
    // This channel's own over its group's of that name: the group's still applies, and is said (CodeRabbit on #11).
    expect(await lanes.keepLesson({ channel: "ch-samcompila", lane: "ideas" }, "numbers", "Two numbers in each title.", "said", "channel")).toContain("for this channel only");
    await agentLibrary.refreshSkills();
    expect(await lanes.call("forget", { skill: "numbers", reason: "Sphe" }, { channel: "ch-samcompila", lane: "ideas" })).toContain("but its group's numbers still applies here");
    await agentLibrary.refreshSkills();
    // The group's goes only when that's meant, never by asking again.
    await expect(lanes.call("forget", { skill: "numbers", reason: "Sphe" }, { channel: "ch-samcompila", lane: "ideas" })).rejects.toThrow("with group: true only if");
    expect(await lanes.call("forget", { skill: "numbers", reason: "Sphe", group: true }, { channel: "ch-samcompila", lane: "ideas" })).toContain("its group's, so every channel in the group");
    // A read already out when a lesson is put away doesn't bring it back as fresh (CodeRabbit on #11).
    expect(await lanes.call("remember", { skill: "brief", text: "Brief titles.", reason: "Sphe" }, { channel: "jcs", lane: "ideas" })).toContain("Kept as brief");
    const convex = mock.cloud.convex;
    const served = convex.call.bind(convex);
    let armed = true;
    convex.call = (name: string, args: Record<string, unknown>, base: string) => {
      const answer = served(name, args, base);
      if (armed && name.endsWith("listLibrary") && args.kind === "skill") {
        armed = false;
        convex.library.get("skill:@jcs--ideas/brief")!.archived = true;
        agentLibrary.forgetSkills();
      }
      return answer;
    };
    try {
      agentLibrary.forgetSkills();
      await agentLibrary.refreshSkills();
    } finally {
      convex.call = served;
    }
    expect(armed).toBe(false);
    expect(lanes.lessonsOf({ channel: "jcs", lane: "ideas" }).some((one) => one.name === "brief")).toBe(false);
    // Every retry made stale, or one failing: the stale reads are never shown, and the next read shows what's there.
    const jcs = { channel: "jcs", lane: "ideas" as const };
    expect(await lanes.call("remember", { skill: "fresh", text: "Fresh titles.", reason: "Sphe" }, jcs)).toContain("Kept as fresh");
    const shown = () => lanes.lessonsOf(jcs).some((one) => one.name === "fresh");
    for (const failing of [false, true]) {
      let reads = 0;
      convex.call = (name: string, args: Record<string, unknown>, base: string) => {
        if (name.endsWith("listLibrary") && args.kind === "skill") {
          reads++;
          if (failing && reads === 2) return { status: "error", errorMessage: "the cloud is busy" };
          const answer = served(name, args, base);
          agentLibrary.forgetSkills();
          return answer;
        }
        return served(name, args, base);
      };
      try {
        await agentLibrary.refreshSkills();
      } finally {
        convex.call = served;
      }
      expect(reads).toBe(failing ? 2 : 3);
      expect(shown()).toBe(false);
    }
    agentLibrary.forgetSkills();
    await agentLibrary.refreshSkills();
    expect(shown()).toBe(true);
    // A first read made stale every time leaves what's taught unknown, until one that isn't.
    agentLibrary.useSkillsForTests([], [], false);
    agentLibrary.forgetSkills();
    convex.call = (name: string, args: Record<string, unknown>, base: string) => {
      const answer = served(name, args, base);
      if (name.endsWith("listLibrary") && args.kind === "skill") agentLibrary.forgetSkills();
      return answer;
    };
    try {
      await agentLibrary.refreshSkills();
    } finally {
      convex.call = served;
    }
    expect(agentLibrary.teachingKnown()).toBe(false);
    expect(shown()).toBe(false);
    await agentLibrary.refreshSkills();
    expect(agentLibrary.teachingKnown()).toBe(true);
    expect(shown()).toBe(true);
  } finally {
    channels.useChannelsForTests([]);
    cleanup();
  }
});

test("a whole guide is kept through the app, as long as its lane's longest (Nov 21: the courtroom script guides were saved from a script), never a transcript, and a guide isn't written over by a short lesson", async () => {
  const { cleanup } = hq("v2-guide-length");
  const ask = teachingConflicts.hooks.ask;
  teachingConflicts.hooks.ask = async () => ({ conflicts: [] });
  try {
    accounts.signedInForTests(["edit.bodycam", "agent.teach", "channel.court-ch"]);
    agentLibrary.useSkillsForTests([{ name: agentLibrary.GLOBAL, text: "Edit's own workings.", key: agentLibrary.skillKey(agentLibrary.GLOBAL) }]);
    const place = { channel: "court-ch", lane: "script" as const };
    const guide = Array.from({ length: 240 }, (_, i) => `## Rule ${i + 1}\nKeep every narrator transition concrete, grounded in the hearing record, and paced so the viewer follows each turn of the case without filler.`).join("\n\n");
    expect(guide.length).toBeGreaterThan(30_000);
    expect(await lanes.call("remember", { skill: "courtroom-guide", text: guide, note: "How a courtroom script is written.", reason: "Sphe: keep the courtroom guide" }, place)).toContain("Kept as courtroom-guide (version 1)");
    expect(mock.cloud.convex.libraryVersions.get("skill:@court-ch--script/courtroom-guide")?.[0]).toMatchObject({ text: guide.trim() });
    await agentLibrary.refreshSkills();
    // Not written over by a line of its own name; kept whole again, it is.
    await expect(lanes.call("remember", { skill: "courtroom-guide", text: "Short.", reason: "Sphe" }, place)).rejects.toThrow("is a guide");
    expect(await lanes.call("remember", { skill: "courtroom-guide", text: `${guide}\n- One more rule.`, reason: "Sphe" }, place)).toContain("version 2");
    // Past the lane's longest; a memory with no note stays a line or two.
    await expect(lanes.call("remember", { skill: "too-long", text: "x".repeat(40_001), note: "n", reason: "Sphe" }, place)).rejects.toThrow("at most 40,000 characters");
    await expect(lanes.call("remember", { skill: "no-note", text: "x".repeat(401), reason: "Sphe" }, place)).rejects.toThrow("at most 400 characters");
    // A transcript dumped as a lesson: refused, whatever its length.
    const transcript = Array.from({ length: 80 }, (_, at) => `${String(Math.floor(at / 6)).padStart(2, "0")}:${String((at * 10) % 60).padStart(2, "0")} OFFICER: Step out of the car, sir, and keep your hands where I can see them.`).join("\n");
    await expect(lanes.call("remember", { skill: "case-transcript", text: transcript, note: "The case.", reason: "Sphe" }, place)).rejects.toThrow("reads as a transcript");
    const spoken = Array.from({ length: 60 }, (_, at) => `${at % 2 === 0 ? "JUDGE" : "DEFENDANT"}: I understand, your honour, and I would like to say something about the night in question.`).join("\n");
    await expect(lanes.call("remember", { skill: "case-words", text: spoken, note: "The case.", reason: "Sphe" }, place)).rejects.toThrow("reads as a transcript");
  } finally {
    teachingConflicts.hooks.ask = ask;
    cleanup();
  }
});

test("a put-away channel's projects keep its group's teaching, and it's never listed; it's brought back by an admin or who sees it in full", async () => {
  // Nov 16 audit: the lists left put-away channels out, so groupOf said none for their projects (no group teaching,
  // lessons kept in the channel's own lane, the agent given the raw key).
  const { app, cleanup } = fixtureHome("v2-channel-put-away");
  const router = buildRouter();
  const ask = async (method: string, path: string) => {
    const response = (await respond(app, router, new Request(`http://localhost:7700${path}`, { method, headers: { host: "localhost:7700", "content-type": "application/json" } }), null))!;
    return { status: response.status, body: (await response.json()) as Record<string, unknown> };
  };
  try {
    mock.cloud.convex.channels = [{ ...BODYCAM, archived: true }, { ...COMPILATIONS }];
    mock.cloud.convex.groups = [GROUP];
    expect((await channels.list()).map((one) => one.key)).toEqual(["ch-samcompila"]);
    expect(channels.knownGroups()).toEqual([{ ...GROUP, channels: ["ch-samcompila"] }]);
    expect((await ask("GET", "/api/channels")).body).toMatchObject({ channels: [{ key: "ch-samcompila" }], groups: [{ key: GROUP.key, channels: ["ch-samcompila"] }] });
    // Its projects: still its own, still in its group.
    expect(channels.channelOf({ channel: "ch-sambodycam" })?.title).toBe("Sam's Bodycam");
    expect(channels.placesOfProject({ channel: "ch-sambodycam" })).toEqual(["ch-sambodycam--edit", "gr-0123456789--edit"]);
    expect(channels.keptIn("ch-sambodycam", "edit", undefined)).toEqual({ place: "gr-0123456789--edit", words: "for the group (Sam's Compilations)" });
    expect(channels.groupText("ch-samcompila", "edit")).not.toContain("Sam's Bodycam");
    // Brought back.
    expect((await ask("POST", "/api/channels/ch-nobody/restore")).status).toBe(404);
    mock.cloud.convex.channels.push({ ...OTHER, key: "ch-labelonly", title: "Channel 3", masked: true, archived: true });
    const refused = await ask("POST", "/api/channels/ch-labelonly/restore");
    expect(refused).toMatchObject({ status: 403, body: { error: "Only someone who sees Channel 3 in full can bring it back: ask an admin." } });
    expect((await ask("POST", "/api/channels/ch-sambodycam/restore")).body).toMatchObject({ channel: { key: "ch-sambodycam", archived: false } });
    expect(mock.cloud.convex.channels[0]).toMatchObject({ key: "ch-sambodycam", archived: false });
    expect((await channels.list()).map((one) => one.key)).toEqual(["ch-sambodycam", "ch-samcompila"]);
    expect(channels.knownGroups()).toEqual([GROUP]);
  } finally {
    mock.cloud.convex.channels = [];
    mock.cloud.convex.groups = [];
    channels.useChannelsForTests([]);
    cleanup();
  }
});

test("a teacher links a channel to its watermark's picture on its page, and takes it off; a channel's export offer follows it", async () => {
  const { app, cleanup } = fixtureHome("v2-channel-watermark");
  const router = buildRouter();
  const ask = async (method: string, path: string, body?: unknown) => {
    const response = (await respond(app, router, new Request(`http://localhost:7700${path}`, { method, headers: { host: "localhost:7700", "content-type": "application/json" }, ...(body === undefined ? {} : { body: JSON.stringify(body) }) }), null))!;
    return { status: response.status, body: (await response.json()) as Record<string, unknown> };
  };
  try {
    mock.cloud.convex.channels = [{ ...COMPILATIONS }];
    expect((await ask("PUT", "/api/channels/ch-samcompila", { watermark: "pic-sc" })).body).toMatchObject({ channel: { key: "ch-samcompila", watermark: "pic-sc" } });
    expect(mock.cloud.convex.channels[0]).toMatchObject({ watermark: "pic-sc", compilation: true });
    // Read again at the next ask (it was just changed here).
    await channels.refresh();
    expect(channels.watermarkFor({ channel: "ch-samcompila" }, channels.OWN_MARK)).toBe("pic-sc");
    expect((await ask("PUT", "/api/channels/ch-samcompila", { watermark: 3 })).status).toBe(400);
    expect((await ask("PUT", "/api/channels/ch-samcompila", { watermark: null })).body).toMatchObject({ channel: { watermark: null } });
    await channels.refresh();
    expect(channels.watermarkFor({ channel: "ch-samcompila" }, channels.OWN_MARK)).toBeUndefined();
    // Not a teacher: refused before the cloud is asked.
    accounts.signedInForTests(["edit.bodycam", "channel.ch-samcompila"]);
    expect((await ask("PUT", "/api/channels/ch-samcompila", { watermark: "pic-sc" })).status).toBe(403);
  } finally {
    mock.cloud.convex.channels = [];
    channels.useChannelsForTests([]);
    cleanup();
  }
});

test("a watermark uploaded on a channel's page goes to Edit's cloud under the channel's key, by its content, and the channel points at it; its look is saved and read back", async () => {
  const { app, cleanup } = fixtureHome("v2-channel-watermark-upload");
  const router = buildRouter();
  const ask = async (method: string, path: string, body?: Uint8Array | unknown, type = "application/json") => {
    const sent = body instanceof Uint8Array ? body : body === undefined ? undefined : JSON.stringify(body);
    const response = (await respond(app, router, new Request(`http://localhost:7700${path}`, { method, headers: { host: "localhost:7700", "content-type": type }, ...(sent === undefined ? {} : { body: sent }) }), null))!;
    return { status: response.status, response };
  };
  const png = new Uint8Array(fs.readFileSync(join(import.meta.dir, "fixtures", "logo.png")));
  try {
    mock.cloud.convex.channels = [{ ...CHANNEL, key: "ch-0123456789", watermark: "1AbC_dEf-GhIjKlMnOpQrStUvWxYz0" }];
    // Not a teacher: refused.
    accounts.signedInForTests(["edit.bodycam", "channel.ch-0123456789"]);
    expect((await ask("POST", "/api/channels/ch-0123456789/watermark", png, "image/png")).status).toBe(403);
    accounts.signedInForTests(["edit.bodycam", "agent.teach", "channel.ch-0123456789"]);
    expect((await ask("POST", "/api/channels/ch-0123456789/watermark", new TextEncoder().encode("<svg/>"), "image/svg+xml")).status).toBe(400);
    const uploaded = await ask("POST", "/api/channels/ch-0123456789/watermark", png, "image/png");
    expect(uploaded.status).toBe(200);
    const sha = new Bun.CryptoHasher("sha256").update(png).digest("hex");
    expect(((await uploaded.response.json()) as { channel: Record<string, unknown> }).channel).toMatchObject({ watermark: null, watermarkUpload: { sha256: sha, ext: "png" } });
    expect(mock.cloud.objects.has(`edit/channels/ch-0123456789/watermark/${sha}.png`)).toBe(true);
    // The page's preview reads it back.
    const picture = await ask("GET", "/api/channels/ch-0123456789/watermark");
    expect(picture.status).toBe(200);
    expect(new Uint8Array(await picture.response.arrayBuffer())).toEqual(png);
    // Its look: saved in range, the house's as none.
    expect((await ask("PUT", "/api/channels/ch-0123456789", { watermarkLook: { opacity: 0.2, size: 0.1, speed: 0, motion: false } })).status).toBe(200);
    expect(mock.cloud.convex.channels[0]).toMatchObject({ watermarkLook: { opacity: 0.2, size: 0.1, speed: 0, motion: false } });
    expect((await ask("PUT", "/api/channels/ch-0123456789", { watermarkLook: { opacity: 0.1, size: 0.14, speed: 0.04, motion: true } })).status).toBe(200);
    expect(mock.cloud.convex.channels[0]).toMatchObject({ watermarkLook: null });
    expect((await ask("PUT", "/api/channels/ch-0123456789", { watermarkLook: { opacity: 9, size: 0.1, speed: 0, motion: false } })).status).toBe(400);
  } finally {
    mock.cloud.convex.channels = [];
    cleanup();
  }
});

// Dec 5: refreshSkills asked edit:libraryVersion once a skill at every turn's start, project open and channel page, at
// most every 30 s on every Edit: 2.6M of Convex's 3.8M calls that month.
test("what's taught is asked for once: a skill's words only when its version in use isn't held, and again when its numbers start over", async () => {
  agentLibrary.forgetHeldForTests();
  const library = mock.cloud.convex;
  const asked = () => mock.calls("/v1/cloud/convex").filter((one) => one.json<{ path: string }>().path === "edit:libraryVersion").length;
  const put = (name: string, texts: string[], current: number, at: number) => {
    const key = `skill:${name}`;
    library.libraryVersions.set(key, texts.map((text, n) => ({ key, n: n + 1, text, at, by: { name: "Sphe" } })));
    library.library.set(key, { key, kind: "skill", name, current, latest: texts.length, at, by: { name: "Sphe" } });
  };
  const read = async () => {
    agentLibrary.forgetSkills();
    await agentLibrary.refreshSkills();
    return [agentLibrary.skillText("skill:held-a"), agentLibrary.skillText("skill:held-b")];
  };
  put("held-a", ["A one", "A two"], 2, 1_000);
  put("held-b", ["B one"], 1, 1_000);
  try {
    const before = asked();
    expect(await read()).toEqual(["A two", "B one"]);
    const first = asked() - before;
    expect(first).toBeGreaterThanOrEqual(2);
    // Read again and again: the lists are asked, never the words again.
    for (let round = 0; round < 3; round++) expect(await read()).toEqual(["A two", "B one"]);
    expect(asked() - before).toBe(first);
    // A teacher's new version: only it is asked for.
    put("held-a", ["A one", "A two", "A three"], 3, 2_000);
    expect(await read()).toEqual(["A three", "B one"]);
    expect(asked() - before).toBe(first + 1);
    // Brought back to version 2: the version in use, whatever was held.
    library.library.get("skill:held-a")!.current = 2;
    library.library.get("skill:held-a")!.at = 3_000;
    expect(await read()).toEqual(["A two", "B one"]);
    // The library emptied where Edit is made and the key saved again: version 1 is other words now.
    put("held-b", ["B anew"], 1, 4_000);
    expect(await read()).toEqual(["A two", "B anew"]);
    // No longer in the person's list (put away, or not theirs to read): not taught, and not held.
    library.library.get("skill:held-b")!.archived = true;
    expect(await read()).toEqual(["A two", null]);
  } finally {
    library.library.delete("skill:held-a");
    library.library.delete("skill:held-b");
  }
});

test("an item's versions: only those past the newest held are asked for; from an older mamagi, the whole list", async () => {
  agentLibrary.forgetHeldForTests();
  const library = mock.cloud.convex;
  const key = agentLibrary.effectKey("held-project", "board");
  const files = [{ path: "scene.html", sha256: "a".repeat(64), size: 1 }];
  const add = (n: number) => {
    library.libraryVersions.set(key, [...(library.libraryVersions.get(key) ?? []), { key, n, files, source: `k${n}`, at: n, by: { name: "Sphe" } }]);
    library.library.set(key, { key, kind: "effect", projectId: "held-project", name: "board", current: n, latest: n, at: n, by: { name: "Sphe" } });
  };
  const sent = () =>
    mock
      .calls("/v1/cloud/convex")
      .map((one) => one.json<{ path: string; args: { after?: number } }>())
      .filter((one) => one.path === "edit:libraryVersions" || one.path === "edit:libraryVersionsSince")
      .map((one) => one.args.after ?? "all");
  add(1);
  add(2);
  const before = sent().length;
  const numbers = async () => (await agentLibrary.versions(key)).map((one) => one.n);
  try {
    expect(await numbers()).toEqual([2, 1]);
    add(3);
    expect(await numbers()).toEqual([3, 2, 1]);
    expect(await numbers()).toEqual([3, 2, 1]);
    expect(sent().slice(before)).toEqual(["all", 2, 3]);
    // An older mamagi or relay hasn't libraryVersionsSince: the whole list, and it isn't asked again for a while.
    library.libraryAfterUnknown = true;
    add(4);
    expect(await numbers()).toEqual([4, 3, 2, 1]);
    expect(await numbers()).toEqual([4, 3, 2, 1]);
    expect(sent().slice(before + 3)).toEqual([3, "all", "all"]);
  } finally {
    library.libraryAfterUnknown = false;
    library.library.delete(key);
    library.libraryVersions.delete(key);
  }
});

/** An audio media file and one clip that uses it, in the project's first audio track. */
async function giveAudio(app: ReturnType<typeof fixtureHome>["app"], id: string, path: string, name: string, sha: string): Promise<void> {
  await app.store.update(id, "test", (project) => {
    project.channel = "ch-samcompila";
    project.media.push({
      id: "m90",
      name,
      path,
      kind: "audio",
      duration: 1.5,
      width: 0,
      height: 0,
      fps: 0,
      has_audio: true,
      markers: [{ time: 0.5, name: "peak", note: "the hit" }],
      cloud: { source: `sha256:${sha}`, original: `edit/originals/sha256/${sha}/${name}`, size: fs.statSync(path).size },
    });
    project.clips.push(clip({ id: "c90", track: project.tracks.find((track) => track.kind === "audio")!.id, start: 0, duration: 45, type: "audio", media: "m90", source_in: 0.25, speed: 1, volume_db: -12.5 }));
  });
}

/** importLocal's cloud answer for a small test sound: bytes kept locally, but the registry identity their real sha256. */
function fakeCloudImports(fixture: ReturnType<typeof fixtureHome>): () => void {
  const before = importHooks.importLocal;
  let count = 0;
  importHooks.importLocal = async (_cache, path, probe, name) => {
    const bytes = fs.readFileSync(path);
    const sha = createHash("sha256").update(bytes).digest("hex");
    const kept = join(fixture.dir, `imported-${count++}-${name}`);
    fs.copyFileSync(path, kept);
    return { path: kept, name, probe, cloud: { source: `sha256:${sha}`, original: `edit/originals/sha256/${sha}/${name}`, size: bytes.length } };
  };
  return () => {
    importHooks.importLocal = before;
  };
}

test("an audio media file is saved to a group library with its metadata and used as media in another project of the group", async () => {
  const fixture = hq("v2-library-audio");
  const { app, id } = fixture;
  const restoreImport = fakeCloudImports(fixture);
  try {
    channels.useChannelsForTests([BODYCAM, COMPILATIONS], [GROUP]);
    accounts.signedInForTests(["edit.bodycam", "agent.teach", "channel.ch-sambodycam", "channel.ch-samcompila"]);
    agentLibrary.useSkillsForTests([]);
    const bytes = new Uint8Array([82, 73, 70, 70, 1, 2, 3, 4, 5, 6, 7, 8]);
    const sha = createHash("sha256").update(bytes).digest("hex");
    const wav = join(fixture.dir, "Build-Up Riser 1s.wav");
    fs.writeFileSync(wav, bytes);
    fixture.native.probe = (async () => ({ kind: "audio", duration: 1.5, width: 0, height: 0, fps: 0, has_audio: true })) as never;
    await giveAudio(app, id, wav, "Build-Up Riser 1s.wav", sha);

    const saved = await call(app, id, "save_to_library", { kind: "sound", media_id: "m90", as: "build-up-riser", category: "riser", note: "The intro build-up before the title.", reason: "Sphe: use this riser" });
    expect(saved.isError).toBe(false);
    expect(saved.content[0]!.text).toContain("build-up-riser is version 1");
    expect(saved.content[0]!.text).toContain("source_in 0.25 s");
    expect(saved.content[0]!.text).toContain("volume_db -12.5 dB");
    const key = "sound:@gr-0123456789--edit/build-up-riser";
    expect(mock.cloud.convex.library.has(key)).toBe(true);
    const version = (await agentLibrary.version(key))!.version;
    expect(version.files!.map((file) => file.path).sort()).toEqual(["audio.wav", "library-sound.json"]);
    const audioEntry = version.files!.find((file) => file.path === "audio.wav")!;
    const metaEntry = version.files!.find((file) => file.path === "library-sound.json")!;
    expect(audioEntry.sha256).toBe(sha);
    expect(mock.cloud.objects.get(`edit/library/sha256/${audioEntry.sha256}`)).toEqual(bytes);
    const meta = JSON.parse(mock.cloud.text(`edit/library/sha256/${metaEntry.sha256}`)!) as Record<string, unknown>;
    expect(meta).toMatchObject({
      type: "edit-library-sound",
      audio: "audio.wav",
      filename: "Build-Up Riser 1s.wav",
      extension: "wav",
      duration: 1.5,
      source_in: 0.25,
      sha256: sha,
    });
    expect(meta.volume_db).toBeCloseTo(-12.5);
    expect(meta.cloud).toMatchObject({ source: `sha256:${sha}` });
    const shown = await call(app, id, "library", { kind: "sound", name: "build-up-riser" });
    expect(shown.isError).toBe(false);
    expect(shown.content[0]!.text).toContain("Audio file: Build-Up Riser 1s.wav, 1.50 s");
    expect(shown.content[0]!.text).toContain("volume_db -12.5 dB");

    // Another project in the same group gets the real file as media: no Drive step, no effects/ folder.
    const other = app.store.create("Other case", { width: 1920, height: 1080, fps: 30 }).project.id;
    await app.store.update(other, "test", (project) => {
      project.channel = "ch-sambodycam";
    });
    const used = await call(app, other, "use_from_library", { kind: "sound", name: "build-up-riser" });
    expect(used.isError).toBe(false);
    expect(used.content[0]!.text).toContain("is media m6");
    expect(used.content[0]!.text).toContain("source_in 0.25 s");
    expect(fs.existsSync(effects.folder(app.store, other, "build-up-riser"))).toBe(false);
    const project = app.store.get(other)!.project;
    expect(project.media).toHaveLength(1);
    expect(project.media[0]).toMatchObject({ name: "Build-Up Riser 1s.wav", kind: "audio", duration: 1.5, library: "sfx", markers: [{ time: 0.5, name: "peak", note: "the hit" }] });
    expect(project.media[0]!.cloud?.source).toBe(`sha256:${sha}`);
    expect(fs.readFileSync(project.media[0]!.path)).toEqual(Buffer.from(bytes));

    const again = await call(app, other, "use_from_library", { kind: "sound", name: "build-up-riser" });
    expect(again.content[0]!.text).toContain("already here as the same file");
    expect(app.store.get(other)!.project.media).toHaveLength(1);
  } finally {
    restoreImport();
    agentLibrary.useSkillsForTests([]);
    channels.useChannelsForTests([]);
    fixture.cleanup();
  }
});

test("a lesson attaches required intro sounds, read_skill makes them project media, and the brief surfaces them", async () => {
  const fixture = hq("v2-lesson-sounds");
  const { app, id } = fixture;
  const restoreImport = fakeCloudImports(fixture);
  try {
    channels.useChannelsForTests([BODYCAM, COMPILATIONS], [GROUP]);
    accounts.signedInForTests(["edit.bodycam", "agent.teach", "channel.ch-sambodycam", "channel.ch-samcompila"]);
    agentLibrary.useSkillsForTests([]);
    const bytes = new Uint8Array([9, 8, 7, 6, 5, 4, 3, 2, 1]);
    const sha = createHash("sha256").update(bytes).digest("hex");
    const wav = join(fixture.dir, "Swoosh Behind Whooshes.wav");
    fs.writeFileSync(wav, bytes);
    fixture.native.probe = (async () => ({ kind: "audio", duration: 1.5, width: 0, height: 0, fps: 0, has_audio: true })) as never;
    await giveAudio(app, id, wav, "Swoosh Behind Whooshes.wav", sha);
    await call(app, id, "save_to_library", { kind: "sound", media_id: "m90", as: "lesson-swoosh", category: "swoosh", note: "The swoosh under the title.", reason: "Sphe" });

    expect((await call(app, id, "remember", { skill: "intro-missing-test", text: "Open on the title.", reason: "Sphe", intro_sounds: ["not-there"] })).content[0]!.text).toContain("not-there isn't in this channel/group library");
    const remembered = await call(app, id, "remember", { skill: "intro-sound-test", text: "Open on the title.", reason: "Sphe: this is the intro sound", note: "When composing the intro", intro_sounds: ["lesson-swoosh"] });
    expect(remembered.isError).toBe(false);
    expect(remembered.content[0]!.text).toContain("Required intro sounds attached: lesson-swoosh");
    const skillText = mock.cloud.convex.libraryVersions.get("skill:@gr-0123456789--edit/intro-sound-test")?.[0]?.text ?? "";
    expect(skillText).toContain("Open on the title.");
    expect(skillText).toContain("[requires-intro-sounds: lesson-swoosh]");
    const reworded = await call(app, id, "remember", { skill: "intro-sound-test", reason: "Sphe: plainer", change: [{ old: "Open on the title.", new: "Open on the title at once." }] });
    expect(reworded.isError).toBe(false);
    const changedText = mock.cloud.convex.libraryVersions.get("skill:@gr-0123456789--edit/intro-sound-test")?.at(-1)?.text ?? "";
    expect(changedText).toContain("Open on the title at once.");
    expect(changedText).toContain("[requires-intro-sounds: lesson-swoosh]");

    // A fresh project of the other channel in the group: reading the lesson makes the file media there.
    const other = app.store.create("Fresh case", { width: 1920, height: 1080, fps: 30 }).project.id;
    await app.store.update(other, "test", (project) => {
      project.channel = "ch-sambodycam";
    });
    const read = await call(app, other, "read_skill", { name: "intro-sound-test" });
    expect(read.isError).toBe(false);
    expect(read.content[0]!.text).toContain("[requires-intro-sounds: lesson-swoosh]");
    expect(read.content[0]!.text).toContain("Required intro sounds for this project:");
    expect(read.content[0]!.text).toContain("lesson-swoosh: media m6");
    expect(read.content[0]!.text).toContain("volume_db -12.5 dB");
    expect(app.store.get(other)!.project.media[0]?.cloud?.source).toBe(`sha256:${sha}`);

    const brief = JSON.parse((await call(app, other, "get_project_brief", {})).content[0]!.text!) as { required_intro_sounds?: Record<string, unknown>[] };
    expect(brief.required_intro_sounds?.[0]).toMatchObject({ lesson: "intro-sound-test", name: "lesson-swoosh", filename: "Swoosh Behind Whooshes.wav", media_id: "m6", sha256: sha });

    const context = JSON.parse((await call(app, other, "get_edit_context", {})).content[0]!.text!) as { required_intro_sounds?: Record<string, unknown>[] };
    expect(context.required_intro_sounds?.[0]).toMatchObject({ name: "lesson-swoosh", media_id: "m6" });
  } finally {
    restoreImport();
    agentLibrary.useSkillsForTests([]);
    channels.useChannelsForTests([]);
    fixture.cleanup();
  }
});

test("the audit flags an intro missing a lesson-required library sound until that file plays in the intro", async () => {
  const fixture = hq("v2-audit-required-sound");
  const { app, id } = fixture;
  try {
    channels.useChannelsForTests([BODYCAM, COMPILATIONS], [GROUP]);
    accounts.signedInForTests(["edit.bodycam", "agent.teach", "channel.ch-sambodycam", "channel.ch-samcompila"]);
    agentLibrary.useSkillsForTests([]);
    const bytes = new Uint8Array([21, 22, 23, 24, 25]);
    const sha = createHash("sha256").update(bytes).digest("hex");
    const wav = join(fixture.dir, "Audit Riser.wav");
    fs.writeFileSync(wav, bytes);
    fixture.native.probe = (async () => ({ kind: "audio", duration: 1.5, width: 0, height: 0, fps: 0, has_audio: true })) as never;
    fixture.native.sections = (() => ({ intro: [0, 300], intro_splits: 1, outro: null, parts: [{ kind: "intro", start: 0, end: 300, label: "Intro" }, { kind: "story", start: 300, end: 600, label: "Story" }] })) as never;
    await giveAudio(app, id, wav, "Audit Riser.wav", sha);
    await call(app, id, "save_to_library", { kind: "sound", media_id: "m90", as: "audit-riser", category: "riser", note: "The intro riser.", reason: "Sphe" });
    await call(app, id, "remember", { skill: "audit-intro-sound", text: "The intro takes its riser.", reason: "Sphe", note: "When composing the intro", intro_sounds: ["audit-riser"] });
    await agentLibrary.refreshSkills();

    const target = app.store.create("Audit target", { width: 1920, height: 1080, fps: 30 }).project.id;
    await app.store.update(target, "test", (project) => {
      project.channel = "ch-samcompila";
    });
    let live = app.store.get(target)!;
    const missing = await auditedGently(app, live.project, live.rev);
    const flagged = (missing.issues as Record<string, unknown>[]).filter((issue) => issue.kind === "intro_required_sound_missing" && issue.sound === "audit-riser");
    expect(flagged).toHaveLength(1);
    expect(flagged[0]).toMatchObject({ sound: "audit-riser", lesson: "audit-intro-sound", start: 0, end: 300, file: "Audit Riser.wav" });
    expect(String(flagged[0]!.fix)).toContain("use_from_library kind sound name audit-riser");

    // The same bytes outside the intro do not count.
    await app.store.update(target, "test", (project) => {
      project.media.push({ id: "m91", name: "Audit Riser.wav", path: wav, kind: "audio", duration: 1.5, width: 0, height: 0, fps: 0, has_audio: true, cloud: { source: `sha256:${sha}`, original: `edit/originals/sha256/${sha}/Audit Riser.wav`, size: bytes.length } });
      project.clips.push(clip({ id: "c91", track: project.tracks.find((track) => track.kind === "audio")!.id, start: 300, duration: 45, type: "audio", media: "m91", source_in: 0, speed: 1, volume_db: -12.5 }));
    });
    live = app.store.get(target)!;
    const outside = await auditedGently(app, live.project, live.rev);
    expect((outside.issues as Record<string, unknown>[]).some((issue) => issue.kind === "intro_required_sound_missing" && issue.sound === "audit-riser")).toBe(true);

    // In the intro, it counts by content hash even though it was never brought in through use_from_library.
    await app.store.update(target, "test", (project) => {
      project.clips.find((one) => one.id === "c91")!.start = 0;
    });
    live = app.store.get(target)!;
    const present = await auditedGently(app, live.project, live.rev);
    expect((present.issues as Record<string, unknown>[]).some((issue) => issue.kind === "intro_required_sound_missing" && issue.sound === "audit-riser")).toBe(false);
  } finally {
    agentLibrary.useSkillsForTests([]);
    channels.useChannelsForTests([]);
    fixture.cleanup();
  }
});


test("a lesson whose save landed but whose answer was lost is queued and still saved once (#173)", async () => {
  const fixture = hq("v2-remember-lost-answer");
  const { app, id } = fixture;
  const savedConflicts = teachingConflicts.hooks.ask;
  teachingConflicts.hooks.ask = async () => ({ conflicts: [], scope_problems: [] });
  try {
    channels.useChannelsForTests([BODYCAM, COMPILATIONS], [GROUP]);
    accounts.signedInForTests(["edit.bodycam", "agent.teach", "channel.ch-sambodycam"]);
    await app.store.update(id, "test", (project) => {
      project.channel = "ch-sambodycam";
    });
    agentLibrary.useSkillsForTests([], [], true);
    mock.cloud.convex.loseNextAnswer("saveLibraryVersion");
    const args = { skill: "lost-answer-lesson", text: "Name the case in the first line.", reason: "Sphe: name the case first" };
    const queued = await call(app, id, "remember", args);
    expect(queued.content[0]!.text).toBe("kept; it will reach the cloud when it answers");
    // The mutation itself had already landed; only its answer was lost. The queued retry is the same source, so no v2.
    expect(mock.cloud.convex.libraryVersions.get("skill:@gr-0123456789--edit/lost-answer-lesson") ?? []).toHaveLength(1);
    await teachingQueue.flushForTests();
    const versions = mock.cloud.convex.libraryVersions.get("skill:@gr-0123456789--edit/lost-answer-lesson") ?? [];
    expect(versions).toHaveLength(1);
    expect(versions[0]).toMatchObject({ text: "Name the case in the first line." });
    const held = JSON.parse(fs.readFileSync(join(app.store.home, "teaching-queue.json"), "utf8")) as Record<string, unknown>[];
    expect(held[0]).toMatchObject({ state: "done" });
  } finally {
    teachingQueue.resetForTests();
    teachingConflicts.hooks.ask = savedConflicts;
    agentLibrary.useSkillsForTests([]);
    channels.useChannelsForTests([]);
    fixture.cleanup();
  }
});

test("a lesson remembered before the cloud's first read is queued durably, then saved once when it answers (#173)", async () => {
  const fixture = hq("v2-remember-queue");
  const { app, id } = fixture;
  const savedConflicts = teachingConflicts.hooks.ask;
  teachingConflicts.hooks.ask = async () => ({ conflicts: [], scope_problems: [] });
  try {
    channels.useChannelsForTests([BODYCAM, COMPILATIONS], [GROUP]);
    accounts.signedInForTests(["edit.bodycam", "agent.teach", "channel.ch-sambodycam"]);
    await app.store.update(id, "test", (project) => {
      project.channel = "ch-sambodycam";
    });
    agentLibrary.useSkillsForTests([], [], false);
    const queued = await call(app, id, "remember", { skill: "queued-lesson", text: "Open on the case number.", reason: "Sphe: always open on the case number" });
    expect(queued.isError).toBe(false);
    expect(queued.content[0]!.text).toBe("kept; it will reach the cloud when it answers");
    expect(mock.cloud.convex.libraryVersions.get("skill:@gr-0123456789--edit/queued-lesson") ?? []).toEqual([]);
    const file = join(app.store.home, "teaching-queue.json");
    const held = JSON.parse(fs.readFileSync(file, "utf8")) as Record<string, unknown>[];
    expect(held).toHaveLength(1);
    expect(held[0]).toMatchObject({ project: id, state: "waiting" });

    // A restart before the cloud answers keeps the entry; reading it again makes no second one.
    teachingQueue.resetForTests();
    const repeated = await call(app, id, "remember", { skill: "queued-lesson", text: "Open on the case number.", reason: "Sphe: always open on the case number" });
    expect(repeated.content[0]!.text).toBe("kept; it will reach the cloud when it answers");
    expect(JSON.parse(fs.readFileSync(file, "utf8")) as unknown[]).toHaveLength(1);

    // Once what's taught is known, the queue's flush runs the real remember path. Its id is the version source:
    // a repeat after a crash between the cloud write and the local mark is the relay's `made: false`, not a v2.
    agentLibrary.useSkillsForTests([], [], true);
    teachingQueue.start(app);
    await teachingQueue.flushForTests();
    const done = JSON.parse(fs.readFileSync(file, "utf8")) as Record<string, unknown>[];
    expect(done[0]).toMatchObject({ state: "done" });
    const versions = mock.cloud.convex.libraryVersions.get("skill:@gr-0123456789--edit/queued-lesson") ?? [];
    expect(versions).toHaveLength(1);
    expect(versions[0]).toMatchObject({ text: "Open on the case number.", source: `teaching-queue:${held[0]!.id}` });
  } finally {
    teachingQueue.resetForTests();
    teachingConflicts.hooks.ask = savedConflicts;
    agentLibrary.useSkillsForTests([]);
    channels.useChannelsForTests([]);
    fixture.cleanup();
  }
});
