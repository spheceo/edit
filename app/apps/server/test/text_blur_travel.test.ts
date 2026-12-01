// Nov 29, Gen Alpha (p1795703164281-65): a project's text blurs must survive a
// move to another computer (and re-cuts on the new computer still place blurs
// accurately via the cloud record), opening a project from the cloud must not
// restart removal that already ran elsewhere, and a Stop must hold across
// in-flight finder reads, in-flight tracks, later edits, and exports.

import { afterEach, expect, test } from "bun:test";
import * as fs from "node:fs";

import * as agentLibrary from "../src/agent_library.ts";
import type { App } from "../src/app.ts";
import * as burned from "../src/burned_subtitles.ts";
import * as cloudProjects from "../src/cloud_projects.ts";
import * as found from "../src/found.ts";
import { respond } from "../src/http/server.ts";
import type { AdjustmentClip, Media, Project, VideoClip } from "../src/model.ts";
import { native, useNative, type Native, type ScreenText } from "../src/native/index.ts";
import { createStub } from "../src/native/stub.ts";
import { join } from "../src/paths.ts";
import * as asks from "../src/removal_asks.ts";
import * as removal from "../src/removal_lesson.ts";
import * as removalSchedule from "../src/removal_schedule.ts";
import { buildRouter } from "../src/routes.ts";
import * as blur from "../src/text_blur.ts";
import * as tr from "../src/text_removal.ts";
import * as wm from "../src/watermark_removal.ts";
import { dispatch } from "../src/mcp/index.ts";
import { fixtureHome } from "./helpers/home.ts";

const ownOpen = blur.reader.open;
let prevNative: Native | null = null;
const prevEnv = { url: process.env.EDIT_RELAY_URL, token: process.env.EDIT_RELAY_TOKEN };

afterEach(async () => {
  await blur.settled();
  await found.settled();
  if (prevNative !== null) useNative(prevNative);
  prevNative = null;
  blur.reader.open = ownOpen;
  found.useFinderForTests(null);
  blur.reset();
  found.reset();
  asks.reset();
  removalSchedule.reset();
  wm.reset();
  agentLibrary.useSkillsForTests([]);
  if (prevEnv.url === undefined) delete process.env.EDIT_RELAY_URL;
  else process.env.EDIT_RELAY_URL = prevEnv.url;
  if (prevEnv.token === undefined) delete process.env.EDIT_RELAY_TOKEN;
  else process.env.EDIT_RELAY_TOKEN = prevEnv.token;
});

const LABEL: ScreenText = { t: "Actual case footage", b: [0.03, 0.05, 0.28, 0.15] };

function installOcrReads(reads: Record<number, ScreenText[]>): void {
  const raw = createStub() as unknown as Record<string, unknown>;
  const current = native() as unknown as Record<string, unknown>;
  for (const key of Object.keys(current)) raw[key] = current[key];
  raw.stub = false;
  raw.screenTextDetect = async (_source: string, _size: [number, number], indexes: number[]) =>
    Object.fromEntries(indexes.map((index) => [index, reads[index] ?? reads[Number(Object.keys(reads)[0])] ?? []]));
  raw.screenTextCached = () => reads;
  prevNative = useNative(raw as unknown as Native);
}

function teachText(remove: Partial<Record<removal.Kind, boolean>> = { text: true }): void {
  const lesson = removal.changed(null, remove, []);
  agentLibrary.useSkillsForTests([{ name: removal.SKILL, key: agentLibrary.ownKey("skill", "ch-taught--edit", removal.SKILL), text: removal.write(lesson) }]);
}

function trackedBlurs(project: Project): AdjustmentClip[] {
  return project.clips.filter((c): c is AdjustmentClip => c.type === "adjustment" && (c.name ?? "").startsWith(`${blur.TRACKED} · `));
}

function makeBlur(id: string, owner: string, start: number, duration: number, track = "v2"): AdjustmentClip {
  return {
    id,
    track,
    start,
    duration,
    color: "blue",
    name: `${blur.TRACKED} · ${owner}`,
    fade_in: 0,
    fade_out: 0,
    type: "adjustment",
    grade: { exposure: 0, contrast: 0, saturation: 0, temperature: 0, vignette: 0 },
    blur: { radius: 28, x: -600, y: -400, width: 520, height: 140, feather: 8, shape: "rect" },
    opacity: 1,
  } as AdjustmentClip;
}

/** Tiny in-memory mock relay supporting R2 presigned GET/PUT + Convex edit:getProject for cloud_projects.download. */
function mockRelay(projectsById: Map<string, { project: Project; rev: number; updatedBy: string }>) {
  const r2 = new Map<string, { body: Uint8Array; etag: string }>();
  let etagSeq = 1;
  const server = Bun.serve({
    port: 0,
    async fetch(request) {
      const url = new URL(request.url);
      if (url.pathname === "/v1/cloud/r2/url" && request.method === "POST") {
        const body = (await request.json()) as { key: string; method: string };
        return Response.json({ url: `${url.origin}/r2/${encodeURIComponent(body.key)}` });
      }
      if (url.pathname === "/v1/cloud/r2/head" && request.method === "POST") {
        const body = (await request.json()) as { key: string };
        const hit = r2.get(body.key);
        if (hit === undefined) return Response.json({ exists: false });
        return Response.json({ exists: true, size: hit.body.byteLength, etag: hit.etag, contentType: "application/json" });
      }
      if (url.pathname === "/v1/cloud/r2/list" && request.method === "POST") {
        const body = (await request.json()) as { prefix?: string };
        const prefix = body.prefix ?? "";
        const objects = [...r2.entries()].filter(([k]) => k.startsWith(prefix)).map(([key, v]) => ({ key, size: v.body.byteLength }));
        return Response.json({ objects });
      }
      if (url.pathname.startsWith("/r2/")) {
        const key = decodeURIComponent(url.pathname.slice("/r2/".length));
        if (request.method === "GET") {
          const hit = r2.get(key);
          if (hit === undefined) return new Response("not found", { status: 404 });
          return new Response(Buffer.from(hit.body), { status: 200, headers: { etag: hit.etag, "content-type": "application/json" } });
        }
        if (request.method === "PUT") {
          const ifNone = request.headers.get("if-none-match");
          const ifMatch = request.headers.get("if-match");
          const existing = r2.get(key);
          if (ifNone === "*" && existing !== undefined) return new Response("precondition", { status: 412 });
          if (ifMatch !== null && existing?.etag !== ifMatch) return new Response("precondition", { status: 412 });
          const bytes = new Uint8Array(await request.arrayBuffer());
          const etag = `"e${etagSeq++}"`;
          r2.set(key, { body: bytes, etag });
          return new Response("", { status: 200, headers: { etag } });
        }
        if (request.method === "HEAD") {
          const hit = r2.get(key);
          return hit === undefined ? new Response(null, { status: 404 }) : new Response(null, { status: 200, headers: { "content-length": String(hit.body.byteLength) } });
        }
      }
      if (url.pathname === "/v1/cloud/convex" && request.method === "POST") {
        const body = (await request.json()) as { path: string; args?: Record<string, unknown> };
        if (body.path === "edit:getProject") {
          const id = String(body.args?.projectId ?? "");
          const entry = projectsById.get(id);
          if (entry === undefined) return Response.json({ status: "success", value: null });
          return Response.json({
            status: "success",
            value: {
              projectId: id,
              name: entry.project.name,
              rev: entry.rev,
              bodyUrl: `${url.origin}/body/${encodeURIComponent(id)}`,
              updatedBy: entry.updatedBy,
              updatedAt: Date.now(),
              summary: { clips: entry.project.clips.length },
              lock: null,
            },
          });
        }
        if (body.path === "edit:acquireLock") {
          return Response.json({ status: "success", value: { acquired: true, token: "lock-1" } });
        }
        if (body.path === "edit:renewLock") {
          return Response.json({ status: "success", value: { renewed: true } });
        }
        if (body.path === "edit:releaseLock") {
          return Response.json({ status: "success", value: {} });
        }
        if (body.path === "channels:listChannels" || body.path === "groups:listGroups") {
          return Response.json({ status: "success", value: [] });
        }
        return Response.json({ status: "success", value: null });
      }
      if (url.pathname.startsWith("/body/")) {
        const id = decodeURIComponent(url.pathname.slice("/body/".length));
        const entry = projectsById.get(id);
        if (entry === undefined) return new Response("not found", { status: 404 });
        return Response.json(entry.project);
      }
      return new Response("not found", { status: 404 });
    },
  });
  process.env.EDIT_RELAY_URL = `http://127.0.0.1:${server.port}`;
  process.env.EDIT_RELAY_TOKEN = "test-token";
  return { server, r2 };
}

async function seedProject(app: App, id: string, clips: Project["clips"], mediaList: Media[]): Promise<Project> {
  const project: Project = {
    version: 1,
    id,
    name: "Gen Alpha",
    style: "bodycam",
    channel: "ch-taught",
    settings: { width: 1920, height: 1080, fps: 30 },
    tracks: [
      { id: "v1", kind: "video", hidden: false, muted: false, locked: false },
      { id: "v2", kind: "video", hidden: false, muted: false, locked: false },
    ],
    media: mediaList,
    clips,
    next_id: 20,
  } as unknown as Project;
  app.store.putFromCloud(project, "test");
  return app.store.get(id)!.project;
}

test("switching projects and saving metadata keep old slow-motion footage and its tracked blurs", async () => {
  const { app, store, dir, cleanup } = fixtureHome("blur-open");
  const priorRest = removalSchedule.timing.restMs;
  removalSchedule.timing.restMs = 10;
  const off = removalSchedule.start(app);
  teachText({ subtitles: true });
  let finderReads = 0;
  found.useFinderForTests({
    find: async () => {
      finderReads += 1;
      return { ask: [], sheets: [] };
    },
    finish: async () => ({ version: 1, width: 1920, height: 1080, fps: 30, covered: [[0, 20]], masks: [] }),
  });
  try {
    const original: Media = { id: "m1", name: "tape.mp4", path: join(dir, "tape.mp4"), kind: "video", duration: 20, width: 1920, height: 1080, fps: 30, has_audio: false };
    const slowed: Media = { ...original, id: "m2", name: "tape-0.80x-aaaa11.mp4", path: join(dir, "tape-slowed.mp4") };
    fs.writeFileSync(original.path, "original-footage");
    fs.writeFileSync(slowed.path, "slowed-footage");
    app.media.ensure = () => {};
    const clip: VideoClip = { id: "c1", track: "v1", start: 0, duration: 300, color: "blue", fade_in: 0, fade_out: 0, type: "video", media: slowed.id, source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1 };
    const id = "p1795703164281-66";
    const other = "p1795703164281-67";
    await seedProject(app, id, [clip, makeBlur("b1", clip.id, 0, 300)], [original, slowed]);
    await seedProject(app, other, [], []);
    app.native.smoothSupported = () => true;
    fs.writeFileSync(join(store.home, "smooth-renders.json"), JSON.stringify({ [slowed.name]: { smoother: "vt-frame-rate-conversion-v1", source: original.id, source_in: 2, speed: 0.8 } }));
    const router = buildRouter();
    const open = (id: string) => respond(app, router, new Request(`http://localhost:7700/api/projects/${id}`, { headers: { host: "localhost:7700" } }), null);
    const before = store.get(id)!;
    for (const project of [id, other, id]) expect((await open(project))?.status).toBe(200);
    await Bun.sleep(40);
    expect(store.get(id)?.rev).toBe(before.rev);
    await store.update(id, "test", (project) => { project.name = "Renamed"; });
    await Bun.sleep(40);
    await found.settled();
    expect(store.get(id)?.rev).toBe(before.rev + 1);
    expect(store.get(id)?.project.clips).toEqual(before.project.clips);
    expect(finderReads).toBe(0);
    expect(removalSchedule.progressOf(id).out).toBe(0);
    await store.update(id, "test", (project) => { project.clips[0]!.duration -= 30; });
    const deadline = Date.now() + 1500;
    while (finderReads === 0 && Date.now() < deadline) await Bun.sleep(20);
    expect(finderReads).toBeGreaterThan(0);
  } finally {
    off();
    await found.settled();
    removalSchedule.timing.restMs = priorRest;
    cleanup();
  }
});

test("two projects that queue the same footage stretch share one blur track", async () => {
  const { app, store, dir, cleanup } = fixtureHome("blur-shared-read");
  let opens = 0;
  const { promise: release, resolve } = Promise.withResolvers<void>();
  blur.reader.open = () => {
    opens += 1;
    return { read: async (times) => { await release; return times.map(() => [LABEL]); }, close: () => {} };
  };
  try {
    const file = join(dir, "tape.mp4");
    fs.writeFileSync(file, "video-bytes");
    const media: Media = { id: "m1", name: "tape.mp4", path: file, kind: "video", duration: 20, width: 1920, height: 1080, fps: 30, has_audio: false };
    const clip: VideoClip = { id: "c1", track: "v1", start: 0, duration: 240, color: "blue", fade_in: 0, fade_out: 0, type: "video", media: media.id, source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1 };
    const ids = ["p1795703164281-68", "p1795703164281-69"];
    for (const id of ids) await seedProject(app, id, [clip], [media]);
    const given: blur.BlurPlan[] = [{ media, source: "test:shared-track", spans: [[0, 8]], band: null, labels: [LABEL.b], avoid: [], subtitles: false, text: true }];
    await Promise.all(ids.map((id) => blur.ensure(app, id, given)));
    resolve();
    await blur.settled();
    expect(opens).toBe(1);
    for (const id of ids) expect(trackedBlurs(store.get(id)!.project).length).toBeGreaterThan(0);
  } finally {
    resolve();
    await blur.settled();
    cleanup();
  }
});

test("Scenario 1: project moved to another computer keeps its blurs, and a re-cut places blurs accurately from the cloud record without re-tracking", async () => {
  const cloudStore = new Map<string, { project: Project; rev: number; updatedBy: string }>();
  const mock = mockRelay(cloudStore);
  const homeA = fixtureHome("blur-travel-a");
  const homeB = fixtureHome("blur-travel-b");
  installOcrReads({ 1: [LABEL], 3: [LABEL], 5: [LABEL], 7: [LABEL], 9: [LABEL] });
  teachText({ text: true });
  let ocrReadsA = 0;
  let ocrReadsB = 0;
  let activeComputer: "A" | "B" = "A";
  blur.reader.open = () => ({
    read: async (times) => {
      if (activeComputer === "A") ocrReadsA += 1;
      else ocrReadsB += 1;
      return times.map(() => [LABEL]);
    },
    close: () => {},
  });
  let cloudB: cloudProjects.Cloud | null = null;
  try {
    const fileA = join(homeA.dir, "tape.mp4");
    const fileB = join(homeB.dir, "tape.mp4");
    fs.writeFileSync(fileA, "video-bytes");
    fs.writeFileSync(fileB, "video-bytes");
    const source = "youtube:genalpha1";
    const mediaA: Media = { id: "m1", name: "tape.mp4", path: fileA, kind: "video", duration: 20, width: 1920, height: 1080, fps: 30, has_audio: false, cloud: { source, original: "edit/originals/tape.mp4", proxy: "edit/proxies/tape.mp4", size: 11 } };
    const id = "p1795703164281-65";
    const clip1: VideoClip = { id: "c1", track: "v1", start: 0, duration: 240, color: "blue", fade_in: 0, fade_out: 0, type: "video", media: "m1", source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1 };
    await seedProject(homeA.app, id, [clip1], [mediaA]);
    await burned.warm(homeA.app.media, mediaA);
    asks.add(homeA.app.store.home, id, { at: Date.now(), kinds: ["text"], media: "all", mark: "add" });

    // Computer A runs removal and lays tracked blurs.
    await removalSchedule.ensure(homeA.app, id);
    await blur.settled();
    // Allow async cloud track/state uploads to settle.
    await Bun.sleep(150);
    const projectAfterA = homeA.app.store.get(id)!.project;
    const blursOnA = trackedBlurs(projectAfterA);
    expect(blursOnA.length).toBeGreaterThan(0);
    expect(ocrReadsA).toBeGreaterThan(0);

    // Push project from A into mock cloud, pointing media path to B's disk for B's open.
    const pushed = structuredClone(projectAfterA);
    pushed.media[0]!.path = fileB;
    cloudStore.set(id, { project: pushed, rev: 1, updatedBy: "kenobi#aaaa" });

    // Switch to Computer B (fresh memory, fresh cache, fresh asks!).
    activeComputer = "B";
    blur.reset();
    asks.reset();
    removalSchedule.reset();
    cloudB = cloudProjects.Cloud.open(homeB.app.store.home, "mandalorian");
    cloudB.attach(homeB.app.store);
    (homeB.app as unknown as { cloud: cloudProjects.Cloud }).cloud = cloudB;

    // Computer B downloads the project from cloud.
    await cloudProjects.fetchHere(homeB.app, id);
    await Bun.sleep(150);
    const blursAfterDownload = trackedBlurs(homeB.app.store.get(id)!.project);
    expect(blursAfterDownload.map((c) => c.id)).toEqual(blursOnA.map((c) => c.id));

    // Re-cut on Computer B: move c1 from frame 0 to frame 300 and trim source_in from 0 to 2 s (duration 180).
    await homeB.app.store.update(id, "editor", (p) => {
      const c = p.clips.find((one) => one.id === "c1") as VideoClip;
      c.start = 300;
      c.source_in = 2;
      c.duration = 180;
    });
    await removalSchedule.ensure(homeB.app, id);
    await blur.settled();

    const blursAfterRecut = trackedBlurs(homeB.app.store.get(id)!.project);
    expect(blursAfterRecut.length).toBeGreaterThan(0);
    // The re-cut blur sits over c1's new position (frame 300..480), NOT the old position (frame 0..240)!
    expect(blursAfterRecut.every((b) => b.start >= 300 && b.start + b.duration <= 480)).toBe(true);
    // Zero OCR re-reads on Computer B: came straight from the cloud record!
    expect(ocrReadsB).toBe(0);
  } finally {
    if (cloudB !== null) cloudProjects.stop(cloudB);
    void mock.server.stop(true);
    homeA.cleanup();
    homeB.cleanup();
  }
}, 60_000);

test("Scenario 1b: lay() never removes existing tracked blurs for a file this computer has no record for (legacy project with no cloud record)", async () => {
  const home = fixtureHome("blur-legacy-preserve");
  teachText({ text: true });
  let findCalls = 0;
  let releaseGate = () => {};
  const gate = new Promise<void>((resolve) => (releaseGate = resolve));
  // Finder available on this Linux computer, but neither m1 nor m2 has been read yet.
  found.useFinderForTests({
    find: async () => {
      findCalls += 1;
      await gate;
      return { ask: [], sheets: [] };
    },
    finish: async () => ({ version: 1, width: 1920, height: 1080, fps: 30, covered: [[0, 20]], masks: [] }),
  });
  try {
    const id = "p1795703164281-legacy";
    const m1: Media = { id: "m1", name: "a.mp4", path: join(home.dir, "a.mp4"), kind: "video", duration: 20, width: 1920, height: 1080, fps: 30, has_audio: false, cloud: { source: "youtube:legacy1", original: "edit/originals/a.mp4", proxy: "edit/proxies/a.mp4", size: 1 } };
    const m2: Media = { id: "m2", name: "b.mp4", path: join(home.dir, "b.mp4"), kind: "video", duration: 20, width: 1920, height: 1080, fps: 30, has_audio: false, cloud: { source: "youtube:legacy2", original: "edit/originals/b.mp4", proxy: "edit/proxies/b.mp4", size: 1 } };
    const c1: VideoClip = { id: "c1", track: "v1", start: 0, duration: 300, color: "blue", fade_in: 0, fade_out: 0, type: "video", media: "m1", source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1 };
    const c2: VideoClip = { id: "c2", track: "v1", start: 300, duration: 300, color: "blue", fade_in: 0, fade_out: 0, type: "video", media: "m2", source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1 };
    const b1 = makeBlur("b1", "c1", 0, 120);
    const b2 = makeBlur("b2", "c2", 300, 120);
    await seedProject(home.app, id, [c1, c2, b1, b2], [m1, m2]);

    // Trigger textRemoval.ensure while neither file has a local record yet.
    await tr.ensure(home.app, id);
    // Existing blurs on m1 and m2 MUST NOT be wiped to 0!
    const kept = trackedBlurs(home.app.store.get(id)!.project);
    expect(kept.map((c) => c.id).sort()).toEqual(["b1", "b2"]);
    expect(findCalls).toBeGreaterThanOrEqual(0);
    found.stop(id);
  } finally {
    found.stop("p1795703164281-legacy");
    releaseGate();
    home.cleanup();
  }
}, 30_000);

test("Scenario 2: opening a project from the cloud doesn't restart removal that already ran elsewhere (resume and export stay quiet)", async () => {
  const cloudStore = new Map<string, { project: Project; rev: number; updatedBy: string }>();
  const mock = mockRelay(cloudStore);
  const homeB = fixtureHome("blur-cloud-no-restart");
  teachText({ text: true });
  let findCalls = 0;
  found.useFinderForTests({
    find: async () => {
      findCalls += 1;
      return { ask: [], sheets: [] };
    },
    finish: async () => ({ version: 1, width: 1920, height: 1080, fps: 30, covered: [[0, 20]], masks: [] }),
  });
  let cloudB: cloudProjects.Cloud | null = null;
  try {
    const id = "p1795703164281-65";
    const m1: Media = { id: "m1", name: "a.mp4", path: join(homeB.dir, "a.mp4"), kind: "video", duration: 20, width: 1920, height: 1080, fps: 30, has_audio: false, cloud: { source: "youtube:genalpha2", original: "edit/originals/a.mp4", proxy: "edit/proxies/a.mp4", size: 1 } };
    const c1: VideoClip = { id: "c1", track: "v1", start: 0, duration: 300, color: "blue", fade_in: 0, fade_out: 0, type: "video", media: "m1", source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1 };
    const b1 = makeBlur("b1", "c1", 0, 150);
    const b2 = makeBlur("b2", "c1", 150, 150);
    const remoteProject: Project = {
      version: 1,
      id,
      name: "Gen Alpha",
      style: "bodycam",
      channel: "ch-taught",
      settings: { width: 1920, height: 1080, fps: 30 },
      tracks: [
        { id: "v1", kind: "video", hidden: false, muted: false, locked: false },
        { id: "v2", kind: "video", hidden: false, muted: false, locked: false },
      ],
      media: [m1],
      clips: [c1, b1, b2],
      next_id: 20,
    } as unknown as Project;
    cloudStore.set(id, { project: remoteProject, rev: 5, updatedBy: "kenobi#1111" });

    cloudB = cloudProjects.Cloud.open(homeB.app.store.home, "mandalorian");
    cloudB.attach(homeB.app.store);
    (homeB.app as unknown as { cloud: cloudProjects.Cloud }).cloud = cloudB;

    await cloudProjects.fetchHere(homeB.app, id);
    // Restart / resume on mandalorian must NOT restart removal on this cloud-opened project.
    const resumed = await removalSchedule.resume(homeB.app);
    expect(resumed).toBe(0);
    expect(findCalls).toBe(0);
    // Export wait must NOT restart removal or drop blurs either.
    await removalSchedule.waitForPieces(homeB.app, id, 5_000);
    await found.settled();
    expect(findCalls).toBe(0);
    expect(trackedBlurs(homeB.app.store.get(id)!.project).map((c) => c.id).sort()).toEqual(["b1", "b2"]);
  } finally {
    if (cloudB !== null) cloudProjects.stop(cloudB);
    void mock.server.stop(true);
    homeB.cleanup();
  }
}, 30_000);

test("Scenario 3: a Stop holds — in-flight finder reads (even shared with another project) and in-flight tracks are dropped, and later edits, exports, or partial asks never wipe blurs that were there at the Stop", async () => {
  const home = fixtureHome("blur-stop-holds");
  teachText({ text: true });
  let releaseFinder = () => {};
  const finderGate = new Promise<void>((resolve) => (releaseFinder = resolve));
  let finderStarted = 0;
  found.useFinderForTests({
    find: async () => {
      finderStarted += 1;
      await finderGate;
      return { ask: [], sheets: [] };
    },
    finish: async () => ({ version: 1, width: 1920, height: 1080, fps: 30, covered: [[0, 20]], masks: [] }),
  });

  const beforeRest = removalSchedule.timing.restMs;
  const beforeResume = removalSchedule.timing.resumeMs;
  removalSchedule.timing.restMs = 30;
  removalSchedule.timing.resumeMs = 600_000;
  removalSchedule.start(home.app);

  try {
    const sharedSource = "youtube:shared1";
    const m1: Media = { id: "m1", name: "a.mp4", path: join(home.dir, "a.mp4"), kind: "video", duration: 20, width: 1920, height: 1080, fps: 30, has_audio: false, cloud: { source: sharedSource, original: "edit/originals/a.mp4", proxy: "edit/proxies/a.mp4", size: 1 } };
    const c1: VideoClip = { id: "c1", track: "v1", start: 0, duration: 300, color: "blue", fade_in: 0, fade_out: 0, type: "video", media: "m1", source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1 };

    const id = "p1795703164281-stop";
    const otherId = "p1795703164281-other";
    await seedProject(home.app, id, [c1], [m1]);
    await seedProject(home.app, otherId, [c1], [m1]);

    // Both projects start removal on the same shared source file (so stopping `id` leaves `otherId` still watching the finder read!).
    await tr.ensure(home.app, id);
    await tr.ensure(home.app, otherId);
    while (finderStarted === 0) await Bun.sleep(10);

    // Stop `id`, then put the 2 blurs back (as the team did on Nov 29).
    removalSchedule.stop(home.app, id);
    await home.app.store.update(id, "restore", (p) => {
      p.clips.push(makeBlur("b1", "c1", 0, 120), makeBlur("b2", "c1", 180, 120));
    });
    expect(trackedBlurs(home.app.store.get(id)!.project).map((c) => c.id).sort()).toEqual(["b1", "b2"]);

    // In-flight finder read finishes (6 minutes later in prod!). Wait past whenFound's 500 ms debounce.
    releaseFinder();
    await found.settled();
    await Bun.sleep(700);
    expect(trackedBlurs(home.app.store.get(id)!.project).map((c) => c.id).sort()).toEqual(["b1", "b2"]);

    // A later edit happens (store subscription -> restMs -> ensure).
    await home.app.store.update(id, "editor", (p) => {
      p.name = "Gen Alpha (renamed)";
    });
    await Bun.sleep(150);
    expect(trackedBlurs(home.app.store.get(id)!.project).map((c) => c.id).sort()).toEqual(["b1", "b2"]);

    // Direct textRemoval.ensure (as any listener might call) MUST NOT wipe blurs on a stopped project.
    await tr.ensure(home.app, id);
    expect(trackedBlurs(home.app.store.get(id)!.project).map((c) => c.id).sort()).toEqual(["b1", "b2"]);

    // An export runs (`waitForPieces` -> `ensure`): MUST NOT wipe blurs.
    await removalSchedule.waitForPieces(home.app, id, 5_000);
    expect(trackedBlurs(home.app.store.get(id)!.project).map((c) => c.id).sort()).toEqual(["b1", "b2"]);

    // A partial ask after the Stop (`from: 0, to: 2`): blurs outside 0..2 (b2 at frame 180..300 = 6..10 s) stay untouched!
    await Bun.sleep(5);
    const said = (await dispatch(home.app, { id: 1, method: "tools/call", params: { name: "start_removal", arguments: { project_id: id, kinds: ["text"], from: 0, to: 2 } } }, null)) as { result: { isError: boolean } };
    expect(said.result.isError).toBe(false);
    await blur.settled();
    expect(trackedBlurs(home.app.store.get(id)!.project).some((c) => c.id === "b2")).toBe(true);
  } finally {
    releaseFinder();
    removalSchedule.timing.restMs = beforeRest;
    removalSchedule.timing.resumeMs = beforeResume;
    home.cleanup();
  }
}, 60_000);

test("Scenario 3b: an in-flight blur track that finishes after Stop is dropped instead of laid", async () => {
  const home = fixtureHome("blur-stop-inflight-track");
  installOcrReads({ 1: [LABEL], 3: [LABEL], 5: [LABEL], 7: [LABEL] });
  teachText({ text: true });
  let releaseTrack = () => {};
  const trackGate = new Promise<void>((resolve) => (releaseTrack = resolve));
  let started = false;
  blur.reader.open = () => ({
    read: async (times) => {
      started = true;
      await trackGate;
      return times.map(() => [LABEL]);
    },
    close: () => {},
  });
  try {
    const file = join(home.dir, "tape.mp4");
    fs.writeFileSync(file, "bytes");
    const m1: Media = { id: "m1", name: "tape.mp4", path: file, kind: "video", duration: 10, width: 1920, height: 1080, fps: 30, has_audio: false };
    const c1: VideoClip = { id: "c1", track: "v1", start: 0, duration: 240, color: "blue", fade_in: 0, fade_out: 0, type: "video", media: "m1", source_in: 0, speed: 1, transform: { x: 0, y: 0, scale: 1, rotation: 0 }, opacity: 1 };
    const id = "p1795703164281-track";
    await seedProject(home.app, id, [c1], [m1]);
    await burned.warm(home.app.media, m1);
    asks.add(home.app.store.home, id, { at: Date.now(), kinds: ["text"], media: "all", mark: "add" });

    // Start tracking `m1`; once OCR read is in-flight, Stop the project!
    await removalSchedule.ensure(home.app, id);
    while (!started) await Bun.sleep(10);
    removalSchedule.stop(home.app, id);
    expect(blur.outOf(id)).toBe(0);

    // Let the in-flight OCR read finish after the Stop.
    releaseTrack();
    await blur.settled();
    await Bun.sleep(100);
    // Nothing may be laid onto the timeline after the Stop!
    expect(trackedBlurs(home.app.store.get(id)!.project)).toEqual([]);
  } finally {
    releaseTrack();
    home.cleanup();
  }
}, 30_000);
