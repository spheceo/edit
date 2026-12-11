// What an export waits on is always being done (Nov 23, Sphe's Linux prod Edit). No Chrome, FFmpeg or graphics card:
// Chrome's opening is a fake, so nothing here draws.
import { afterAll, expect, spyOn, test } from "bun:test";
import fs from "node:fs";
import { join } from "node:path";

import * as devtools from "../src/chrome_devtools.ts";
import { beneathInput, beneathKey, beneathRegions } from "../src/effect_inputs.ts";
import * as effects from "../src/effects.ts";
import type { Media, Project } from "../src/model.ts";
import { fixtureHome } from "./helpers/home.ts";

const opening = spyOn(devtools, "open");
afterAll(() => opening.mockRestore());

function code(app: ReturnType<typeof fixtureHome>["app"], project: string, name: string, text: string): void {
  const dir = effects.folder(app.store, project, name);
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(join(dir, "scene.html"), text);
}

test("a render whose code changed and came back to the same version is drawn again, never left waiting on itself", async () => {
  const { app, cleanup } = fixtureHome("effect-render-self-wait");
  const id = app.store.create("Boyfriends", { width: 1920, height: 1080, fps: 30 }).project.id;
  try {
    code(app, id, "holder", "<p>holder</p>");
    code(app, id, "cutin", "<p>one</p>");
    let letGo = (_error: Error) => {};
    const opened: string[] = [];
    opening.mockImplementation((() => {
      opened.push("open");
      // The first holds the slot until it's let go; every later one fails as a page's code would.
      if (opened.length === 1) return new Promise((_resolve, reject) => (letGo = reject));
      return Promise.reject(new Error("its page is broken"));
    }) as unknown as typeof devtools.open);

    const holder = effects.renderNow(app, id, "holder");
    holder.catch(() => {});
    while (opened.length === 0) await Bun.sleep(5);
    // Queued behind it at this version; the code changes while it waits, so it's dropped when the slot comes free.
    const cutin = effects.renderNow(app, id, "cutin");
    cutin.catch(() => {});
    code(app, id, "cutin", "<p>two</p>");
    letGo(new Error("its page is broken"));
    await holder.catch(() => {});
    // Back to the version it was asked for, while it waits for the code to settle.
    await Bun.sleep(100);
    code(app, id, "cutin", "<p>one</p>");

    const ended = await Promise.race([cutin.then(() => "done", () => "failed"), Bun.sleep(20_000).then(() => "still waiting")]);
    expect(ended).toBe("failed");
    expect(opened.length).toBe(2);
    expect(effects.renderingLine(id)).toBeNull();
  } finally {
    cleanup();
  }
}, 30_000);

// ---------------------------------------------------------------------------
// What's beneath a graphic is keyed by what the graphics below it are.

function stack(): Project {
  const track = (id: string) => ({ id, kind: "video", name: id, hidden: false, muted: false, locked: false });
  const clip = (id: string, on: string, media: string, start: number, duration: number) => ({ id, type: "video", track: on, start, duration, media, source_in: 0, speed: 1 });
  const media = (id: string, effect?: string) => ({ id, name: id, path: `/here/${id}.mp4`, kind: "video", duration: 60, width: 1920, height: 1080, fps: 30, has_audio: false, ...(effect === undefined ? {} : { effect, effect_key: `render-of-${effect}` }) });
  return {
    id: "p",
    settings: { width: 1920, height: 1080, fps: 30 },
    tracks: [track("t1"), track("t2"), track("t3")],
    media: [media("footage"), media("m-low", "low"), media("m-top", "top")],
    clips: [clip("c0", "t1", "footage", 0, 900), clip("c1", "t2", "m-low", 0, 300), clip("c2", "t3", "m-top", 0, 300)],
  } as unknown as Project;
}

const codes = (low: string) => (name: string) => (name === "low" ? low : `code-of-${name}`);
const lowOf = (project: Project) => project.media.find((one) => one.id === "m-low")!;

test("what's beneath a graphic keeps its key when the one below it gets a new media, goes up to the cloud or sits on its placeholder", () => {
  const before = stack();
  const key = beneathKey(before, "top", codes("v1"));
  expect(key).not.toBeNull();

  // The same graphic as a new media.
  const renamed = structuredClone(before);
  lowOf(renamed).id = "m-low-2";
  (renamed.clips.find((one) => one.id === "c1") as unknown as { media: string }).media = "m-low-2";
  expect(beneathKey(renamed, "top", codes("v1"))).toBe(key);

  // Its render's upload lands: a cloud source where there was a path.
  const uploaded = structuredClone(before);
  lowOf(uploaded).cloud = { source: "sha256:0123456789abcdef" } as NonNullable<Media["cloud"]>;
  expect(beneathKey(uploaded, "top", codes("v1"))).toBe(key);

  // Back on its clear still while it's drawn again, then its render of the same code.
  const placeholder = structuredClone(before);
  lowOf(placeholder).path = "/here/effect-stills/low.clear.png";
  lowOf(placeholder).kind = "image";
  delete lowOf(placeholder).effect_key;
  expect(beneathKey(placeholder, "top", codes("v1"))).toBe(key);

  // Its code changing is what changes it.
  expect(beneathKey(before, "top", codes("v2"))).not.toBe(key);
  // And so does the footage under them.
  const recut = structuredClone(before);
  recut.clips.find((one) => one.id === "c0")!.start = 5;
  expect(beneathKey(recut, "top", codes("v1"))).not.toBe(key);
});

test("what's beneath a graphic is rendered from its span's clips, the tracks below and the media they play, not the whole project (Dec 1, #26: serialised whole for each render, a compilation held kenobi's server thread 3 to 5 s a graphic)", () => {
  const project = stack();
  const many = Array.from({ length: 400 }, (_, at) => ({ ...project.media[0]!, id: `other-${at}`, name: `other ${at}`, path: `/here/other-${at}.mp4` }));
  // A strip cleaning the footage below (laid by Edit over its clips), and one cleaning footage elsewhere.
  const strip = { ...project.media[0]!, id: "strip", cleans: { media: "footage", from: 0, to: 10, box: [0, 0, 1, 1], what: "watermark" } } as Media;
  const elsewhere = { ...project.media[0]!, id: "strip-elsewhere", cleans: { media: "other-1", from: 0, to: 10, box: [0, 0, 1, 1], what: "watermark" } } as Media;
  const whole = { ...project, media: [...project.media, ...many, strip, elsewhere], script: { blocks: Array.from({ length: 2000 }, (_, at) => ({ type: "text", text: `line ${at}` })) } } as unknown as Project;
  const sent = beneathInput(whole, "top")!;
  expect(sent.media.map((one) => one.id).sort()).toEqual(["footage", "m-low", "strip"]);
  expect(sent.tracks.map((one) => one.id)).toEqual(["t1", "t2"]);
  expect(sent.clips.map((one) => one.id).sort()).toEqual(["c0", "c1"]);
  expect(sent.script).toBeUndefined();
  expect(JSON.stringify(sent).length).toBeLessThan(JSON.stringify(whole).length / 20);
  // What it's keyed by is as before: nothing renders again for this.
  expect(beneathKey(whole, "top", codes("v1"))).toBe(beneathKey({ ...project, media: [...project.media, strip] } as Project, "top", codes("v1")));
});

test("two graphics over each other's clips count each other without what's beneath them, so neither changes the other's key for ever", () => {
  const crossed = stack();
  // A second clip of the top graphic, under the low one.
  crossed.clips.push({ ...structuredClone(crossed.clips.find((one) => one.id === "c2")!), id: "c3", track: "t1", start: 0, duration: 300 } as (typeof crossed.clips)[number]);
  const asked: [string, boolean][] = [];
  beneathKey(crossed, "low", (name, whole) => {
    asked.push([name, whole]);
    return "code";
  });
  expect(asked).toEqual([["top", false]]);
});

test("graphics are taken lowest lane first, whatever order their media are in", () => {
  const project = stack();
  project.media.reverse();
  expect(effects.lowestFirst(project)).toEqual(["low", "top"]);
});

// ---------------------------------------------------------------------------
// An export of part of the video waits for the graphics of that part.

test("an export of a range waits for and starts only the graphics it shows, and those they're drawn over; a whole export all of them", async () => {
  const { app, cleanup } = fixtureHome("effect-render-range");
  const id = app.store.create("Boyfriends", { width: 1920, height: 1080, fps: 30 }).project.id;
  try {
    const clip = (clipId: string, track: string, media: string, start: number, duration: number) => ({ id: clipId, type: "video", track, start, duration, media, source_in: 0, speed: 1 });
    const media = (mediaId: string, effect: string) => ({ id: mediaId, name: effect, path: `/nowhere/${effect}.png`, kind: "image", duration: 10, width: 1920, height: 1080, fps: 0, has_audio: false, effect });
    await app.store.update(id, "test", (project) => {
      for (const track of ["t1", "t2"]) project.tracks.push({ id: track, kind: "video", name: track, hidden: false, muted: false, locked: false } as unknown as (typeof project.tracks)[number]);
      project.media.push(media("m1", "under") as never, media("m2", "over") as never, media("m3", "later") as never);
      project.clips.push(clip("c1", "t1", "m1", 500, 300) as never, clip("c2", "t2", "m2", 0, 900) as never, clip("c3", "t1", "m3", 17_592, 300) as never);
    });
    for (const name of ["under", "over", "later"]) code(app, id, name, `<p>${name}</p>`);
    // `over` draws what's beneath it, over a span `under` is in, though `under` isn't in the range asked for.
    fs.writeFileSync(join(effects.folder(app.store, id, "over"), effects.BENEATH_MARK), JSON.stringify({ key: "x" }));
    fs.writeFileSync(join(effects.folder(app.store, id, "over"), "beneath.mp4"), "");

    effects.noteWait(app, id, [0, 400]);
    expect(effects.graphicsOf(app, id).map((one) => one.name).sort()).toEqual(["over", "under"]);

    // Nothing in the range to wait for: at once, with `later` not drawn.
    const opened: string[] = [];
    opening.mockImplementation((() => {
      opened.push("open");
      return Promise.reject(new Error("its page is broken"));
    }) as unknown as typeof devtools.open);
    await effects.waitForRenders(app, id, 5_000, undefined, [10_000, 10_100]);
    // The same empty moments on either side of "later" must not start its render.
    await effects.waitForRenders(app, id, 5_000, undefined, { frames: [19_000, 10_000] });
    expect(opened.length).toBe(0);
    expect(effects.pendingAt(app, id, [0, 19_000]).map((one) => one.effect).sort()).toEqual(["over", "under"]);

    // In the range: the graphic under it goes first, and `later`, after its range, is never asked for.
    await expect(effects.waitForRenders(app, id, 5_000, undefined, [0, 400])).rejects.toThrow("The under effect didn't render");
    expect(opened.length).toBe(1);

    // The whole video waits on `later` too.
    effects.noteWait(app, id);
    expect(effects.graphicsOf(app, id).map((one) => one.name).sort()).toEqual(["later", "over", "under"]);
  } finally {
    cleanup();
  }
}, 30_000);

test("a project held on another computer has nothing made ready for its graphics here, while one held here does (Nov 28, the Mac: BERSERK, held by nobody there, kept its graphics' footage exporting for hours beside Gen Alpha's export)", async () => {
  const { Cloud } = await import("../src/cloud_projects.ts");
  const { app, cleanup } = fixtureHome("effect-render-elsewhere");
  const id = app.store.create("BERSERK", { width: 1920, height: 1080, fps: 30 }).project.id;
  let lock = "elsewhere";
  const cloud = Object.assign(Object.create(Cloud.prototype) as InstanceType<typeof Cloud>, {
    status: () => ({ cloud: true, on: true, lock }),
    holdsHere: () => lock === "held",
    mayWrite: async () => {},
    wrote: () => {},
    created: () => {},
  });
  // The fixture's own hook (if any) stands aside for one whose lock is said here.
  (app.store as unknown as { cloudHook: unknown }).cloudHook = cloud;
  const made: string[] = [];
  // Only its own: an earlier test's project may still be settling.
  effects.beforeRenders.set("test", async (_app, project) => void (project === id && made.push(project)));
  try {
    effects.renderSoon(app, id);
    await Bun.sleep(6_500);
    expect(made).toEqual([]);
    lock = "held";
    effects.renderSoon(app, id);
    for (let wait = 0; wait < 40 && made.length === 0; wait++) await Bun.sleep(250);
    expect(made).toEqual([id]);
  } finally {
    effects.beforeRenders.delete("test");
    cleanup();
  }
}, 30_000);

test("a render for a cloud project this computer doesn't hold is never saved into it, nor counted failed; once held it goes up first and is saved with its cloud key, never a file here alone (Dec 1, #35: kenobi's leftover render swapped SMART Cops' zoom join for a file on kenobi while mandalorian exported it)", async () => {
  const { Cloud } = await import("../src/cloud_projects.ts");
  const seams = await import("../src/seams.ts");
  const tools = await import("../src/tools.ts");
  const { app, cleanup } = fixtureHome("effect-render-not-held");
  const id = app.store.create("SMART Cops", { width: 320, height: 180, fps: 30 }).project.id;
  let held = false;
  const writes: boolean[] = [];
  const cloud = Object.assign(Object.create(Cloud.prototype) as InstanceType<typeof Cloud>, {
    status: () => ({ cloud: true, on: true, lock: held ? "held" : "unknown" }),
    holdsHere: () => held,
    mayWrite: async (_id: string, background?: boolean) => void writes.push(background === true),
    wrote: () => {},
    created: () => {},
  });
  (app.store as unknown as { cloudHook: unknown }).cloudHook = cloud;
  const cloudCopy = { source: "sha256:ab", original: `edit/exports/${id}/effect-zoomjoin-000000000000.mp4`, proxy: `edit/exports/${id}/effect-zoomjoin-000000000000.mp4`, size: 1 };
  const up = spyOn(seams.cloudMedia, "renderUp").mockImplementation(async (_app, _id, _path, probe, name) => ({ path: "/cache/cloud/exports/zoomjoin.mp4", name, probe, cloud: cloudCopy }));
  const placed = spyOn(seams.cloudMedia, "renderPlaced").mockImplementation(async () => {});
  try {
    code(app, id, "zoomjoin", "<p>zoom</p>");
    const still = join(app.store.uploadsDir(id), "zoomjoin.png");
    fs.mkdirSync(app.store.uploadsDir(id), { recursive: true });
    fs.writeFileSync(still, "");
    const before: Media = { id: "m1", name: "zoomjoin", path: still, kind: "image", duration: 0.5, width: 320, height: 180, fps: 30, has_audio: false, effect: "zoomjoin", cloud: { source: "sha256:old", original: `edit/exports/${id}/effect-zoomjoin-111111111111.mp4`, proxy: `edit/exports/${id}/effect-zoomjoin-111111111111.mp4`, size: 1 } };
    await app.store.update(id, "test", (project) => void project.media.push(before));
    // Drawn already (its video in the renders' folder): the render goes straight to being placed.
    const key = effects.list(app.store, id).find((one) => one.name === "zoomjoin")!.key;
    const out = join(app.store.uploadsDir(id), "effect-renders", `zoomjoin-${key}.mp4`);
    fs.mkdirSync(join(app.store.uploadsDir(id), "effect-renders"), { recursive: true });
    await tools.run([tools.ffmpeg(), "-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "color=c=red:s=320x180:r=30:d=0.5", "-c:v", "libx264", "-pix_fmt", "yuv420p", out]);
    writes.length = 0;

    // Not held here: nothing saved, nothing uploaded, no failure to say.
    await expect(effects.renderNow(app, id, "zoomjoin")).rejects.toThrow("goes into the edit once it's open on this computer");
    expect(app.store.get(id)!.project.media.find((one) => one.id === "m1")).toMatchObject({ path: still, cloud: before.cloud });
    expect(writes).toEqual([]);
    expect(up).not.toHaveBeenCalled();
    expect(effects.renderState(id, "zoomjoin", key)).toBeNull();
    expect(fs.existsSync(out)).toBe(true);

    // Held: up first, then saved with its cloud key, as Edit's own write (it never takes the lock itself).
    held = true;
    await effects.renderNow(app, id, "zoomjoin");
    const now = app.store.get(id)!.project.media.find((one) => one.id === "m1")!;
    expect(now).toMatchObject({ path: "/cache/cloud/exports/zoomjoin.mp4", cloud: cloudCopy, effect_key: key, kind: "video" });
    expect(up).toHaveBeenCalledTimes(1);
    expect(placed).toHaveBeenCalledTimes(1);
    expect(writes).toEqual([true]);
  } finally {
    up.mockRestore();
    placed.mockRestore();
    cleanup();
  }
}, 30_000);

test("an export of a cloud project nobody holds, asked with no window open, takes its lock and puts its drawn render into the edit; the lock is kept while it waits (Dec 4, nightly-112: 5z2se's review link waited on `edit open`)", async () => {
  const { Cloud } = await import("../src/cloud_projects.ts");
  const seams = await import("../src/seams.ts");
  const tools = await import("../src/tools.ts");
  const { app, cleanup } = fixtureHome("effect-render-headless-export");
  const id = app.store.create("5z2se", { width: 320, height: 180, fps: 30 }).project.id;
  let held = false;
  const waitingWhenTaken: boolean[] = [];
  const cloud = Object.assign(Object.create(Cloud.prototype) as InstanceType<typeof Cloud>, {
    status: () => ({ cloud: true, on: true, lock: held ? "held" : "unknown" }),
    holdsHere: () => held,
    // The export asks here: the lock nobody holds is taken for it (cloud_projects.test.ts has the real one).
    askedHere: async () => {
      waitingWhenTaken.push(effects.waitingHere(id));
      held = true;
    },
    mayWrite: async () => {},
    wrote: () => {},
    created: () => {},
  });
  (app.store as unknown as { cloudHook: unknown }).cloudHook = cloud;
  const cloudCopy = { source: "sha256:ab", original: `edit/exports/${id}/effect-key-37-000000000000.mp4`, proxy: `edit/exports/${id}/effect-key-37-000000000000.mp4`, size: 1 };
  const up = spyOn(seams.cloudMedia, "renderUp").mockImplementation(async (_app, _id, _path, probe, name) => ({ path: "/cache/cloud/exports/key-37.mp4", name, probe, cloud: cloudCopy }));
  const placed = spyOn(seams.cloudMedia, "renderPlaced").mockImplementation(async () => {});
  try {
    code(app, id, "key-37", "<p>key</p>");
    const still = join(app.store.uploadsDir(id), "key-37.png");
    fs.mkdirSync(app.store.uploadsDir(id), { recursive: true });
    fs.writeFileSync(still, "");
    await app.store.update(id, "test", (project) => {
      project.tracks.push({ id: "v9", kind: "video", name: "v9", hidden: false, muted: false, locked: false } as unknown as Project["tracks"][number]);
      project.media.push({ id: "m1", name: "key-37", path: still, kind: "image", duration: 0.5, width: 320, height: 180, fps: 30, has_audio: false, effect: "key-37" } as Media);
      project.clips.push({ id: "c1", type: "video", track: "v9", start: 0, duration: 15, media: "m1", source_in: 0, speed: 1 } as Project["clips"][number]);
    });
    // Rendered already (its video in the renders' folder), the project never opened here.
    const key = effects.list(app.store, id).find((one) => one.name === "key-37")!.key;
    const out = join(app.store.uploadsDir(id), "effect-renders", `key-37-${key}.mp4`);
    fs.mkdirSync(join(app.store.uploadsDir(id), "effect-renders"), { recursive: true });
    await tools.run([tools.ffmpeg(), "-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "color=c=red:s=320x180:r=30:d=0.5", "-c:v", "libx264", "-pix_fmt", "yuv420p", out]);

    await effects.waitForRenders(app, id, 20_000);
    expect(app.store.get(id)!.project.media.find((one) => one.id === "m1")).toMatchObject({ path: "/cache/cloud/exports/key-37.mp4", cloud: cloudCopy, effect_key: key, kind: "video" });
    expect(effects.notReady(app.store, app.store.get(id)!.project)).toBeNull();
    // Kept while it waited (busy.ts `keepsLock` reads it, serve.ts), not after.
    expect(waitingWhenTaken[0]).toBe(true);
    expect(effects.waitingHere(id)).toBe(false);
  } finally {
    up.mockRestore();
    placed.mockRestore();
    cleanup();
  }
}, 30_000);

test("edit render counts as waiting on the graphics while it takes the project's lock, so a just-finished export can't release it in the gap (#122)", async () => {
  const { Cloud } = await import("../src/cloud_projects.ts");
  const { app, cleanup } = fixtureHome("effect-render-lock-gap");
  const id = app.store.create("7wixd", { width: 320, height: 180, fps: 30 }).project.id;
  let held = false;
  const waitingWhenTaken: boolean[] = [];
  const cloud = Object.assign(Object.create(Cloud.prototype) as InstanceType<typeof Cloud>, {
    status: () => ({ cloud: true, on: true, lock: held ? "held" : "unknown" }),
    holdsHere: () => held,
    askedHere: async () => {
      waitingWhenTaken.push(effects.waitingHere(id));
      // The cloud loop's release after the export can interleave here while the lock answer is awaited.
      await Bun.sleep(10);
      held = true;
    },
    mayWrite: async () => {},
    wrote: () => {},
    created: () => {},
  });
  (app.store as unknown as { cloudHook: unknown }).cloudHook = cloud;
  opening.mockImplementation((() => Promise.reject(new Error("no Chrome in this test"))) as unknown as typeof devtools.open);
  try {
    code(app, id, "map-webster", "<p>map</p>");
    await app.store.update(id, "test", (project) => {
      project.tracks.push({ id: "v9", kind: "video", name: "v9", hidden: false, muted: false, locked: false } as unknown as Project["tracks"][number]);
      project.media.push({ id: "m1", name: "map-webster", path: "/nowhere/map-webster.png", kind: "image", duration: 0.5, width: 320, height: 180, fps: 30, has_audio: false, effect: "map-webster" } as Media);
      project.clips.push({ id: "c1", type: "video", track: "v9", start: 0, duration: 15, media: "m1", source_in: 0, speed: 1 } as Project["clips"][number]);
    });

    const started = await effects.startRenders(app, id, "map-webster", { force: true });
    expect(started.started).toEqual(["map-webster"]);
    expect(waitingWhenTaken.length).toBeGreaterThan(0);
    expect(waitingWhenTaken.every(Boolean)).toBe(true);
    expect(effects.waitingHere(id)).toBe(false);
    expect(effects.cancelRender(id, "map-webster")).toBe(1);
    await Bun.sleep(20);
  } finally {
    opening.mockReset();
    cleanup();
  }
}, 30_000);

test("edit render's answer says plainly when another computer's lock keeps the renders out of the edit (#146)", async () => {
  const { Cloud } = await import("../src/cloud_projects.ts");
  const { app, cleanup } = fixtureHome("effect-render-placement");
  const id = app.store.create("Held Elsewhere", { width: 320, height: 180, fps: 30 }).project.id;
  const cloud = Object.assign(Object.create(Cloud.prototype) as InstanceType<typeof Cloud>, {
    status: () => ({ cloud: true, on: true, lock: "held elsewhere" }),
    holdsHere: () => false,
    askedHere: async () => {},
    mayWrite: async () => {},
    wrote: () => {},
    created: () => {},
  });
  (app.store as unknown as { cloudHook: unknown }).cloudHook = cloud;
  opening.mockImplementation((() => Promise.reject(new Error("no Chrome in this test"))) as unknown as typeof devtools.open);
  try {
    code(app, id, "map-webster", "<p>map</p>");
    await app.store.update(id, "test", (project) => {
      project.tracks.push({ id: "v9", kind: "video", name: "v9", hidden: false, muted: false, locked: false } as unknown as Project["tracks"][number]);
      project.media.push({ id: "m1", name: "map-webster", path: "/nowhere/map-webster.png", kind: "image", duration: 0.5, width: 320, height: 180, fps: 30, has_audio: false, effect: "map-webster" } as Media);
      project.clips.push({ id: "c1", type: "video", track: "v9", start: 0, duration: 15, media: "m1", source_in: 0, speed: 1 } as Project["clips"][number]);
    });

    const started = await effects.startRenders(app, id, "map-webster");
    expect(started.placed_here).toBe(false);
    expect(started.placement).toContain("can't be saved into the edit while another computer holds its lock");
    expect(started.placement).toContain("edit take <project> --lock");
    expect(effects.cancelRender(id, "map-webster")).toBe(1);
    await Bun.sleep(20);
  } finally {
    opening.mockReset();
    cleanup();
  }
}, 30_000);

test("a frame showing an effect whose render isn't of its code says so with the picture, with how far its render is; one elsewhere on the timeline isn't named (Dec 1, #31: frames silently showed case-papers' cut-ins without it for 25 minutes)", async () => {
  const { app, cleanup } = fixtureHome("effect-pending-at");
  const id = app.store.create("Woman Swears", { width: 1920, height: 1080, fps: 30 }).project.id;
  let letGo = (_error: Error) => {};
  opening.mockImplementation((() => new Promise((_resolve, reject) => (letGo = reject))) as unknown as typeof devtools.open);
  try {
    code(app, id, "case-papers", "<p>papers</p>");
    await app.store.update(id, "test", (project) => {
      project.tracks.push({ id: "v9", kind: "video", name: "V9", hidden: false, muted: false, locked: false } as Project["tracks"][number]);
      project.media.push({ id: "m1", name: "case-papers", path: "/nowhere/case-papers.png", kind: "image", duration: 10, width: 1920, height: 1080, fps: 30, has_audio: false, effect: "case-papers" } as Media);
      project.clips.push({ id: "c1", type: "video", track: "v9", start: 300, duration: 300, media: "m1", source_in: 0, speed: 1 } as Project["clips"][number]);
    });
    expect(effects.pendingAt(app, id, [10])).toEqual([]);
    expect(effects.pendingLine([])).toBeNull();
    const waiting = effects.pendingAt(app, id, [10, 400]);
    expect(waiting.map((one) => one.effect)).toEqual(["case-papers"]);
    expect(effects.pendingLine(waiting)).toContain("NOT DRAWN YET: case-papers");
    expect(effects.pendingLine(waiting)).toContain("wait_for_effects: true");
    // Its render under way: said as rendering.
    const render = effects.renderNow(app, id, "case-papers");
    render.catch(() => {});
    for (let wait = 0; wait < 100 && effects.pendingAt(app, id, [400])[0]?.state !== "preparing (opening its pages and reading what it needs)"; wait++) await Bun.sleep(20);
    expect(effects.pendingAt(app, id, [400])[0]).toMatchObject({ effect: "case-papers", state: "preparing (opening its pages and reading what it needs)" });
    letGo(new Error("its page is broken"));
    await render.catch(() => {});
  } finally {
    opening.mockReset();
    cleanup();
  }
}, 30_000);


test("a declared beneath region ignores a pure blur moved outside it, but not one overlapping it", () => {
  const project = stack();
  const blur = {
    id: "blur", type: "adjustment", track: "t1", start: 0, duration: 300, color: "blue", fade_in: 0, fade_out: 0,
    opacity: 1,
    grade: { exposure: 0, contrast: 0, saturation: 0, temperature: 0, vignette: 0 },
    blur: { radius: 20, x: -700, y: 0, width: 180, height: 180, feather: 0 },
  };
  project.clips.push(blur as unknown as (typeof project.clips)[number]);
  const region = [{ x: 500, y: 0, width: 500, height: 400 }];
  const key = beneathKey(project, "top", codes("v1"), region);
  expect(key).not.toBeNull();

  // Moving the face blur farther left never reaches what the key line reads on the right.
  const farther = structuredClone(project);
  (farther.clips.find((one) => one.id === "blur") as { blur: { x: number } }).blur.x = -850;
  expect(beneathKey(farther, "top", codes("v1"), region)).toBe(key);

  // Moving it into the key line's region does.
  const over = structuredClone(project);
  (over.clips.find((one) => one.id === "blur") as { blur: { x: number } }).blur.x = 430;
  expect(beneathKey(over, "top", codes("v1"), region)).not.toBe(key);

  // Without the declaration the same move is still a change, as before.
  expect(beneathKey(farther, "top", codes("v1"))).not.toBe(beneathKey(project, "top", codes("v1")));
});

test("beneathRegions reads one declared region or a list, project pixels centred", () => {
  const { app, cleanup } = fixtureHome("effect-beneath-region");
  const id = app.store.create("Regions", { width: 1920, height: 1080, fps: 30 }).project.id;
  try {
    code(app, id, "glass", "<p>glass</p>");
    const dir = effects.folder(app.store, id, "glass");
    expect(beneathRegions(dir)).toBeNull();
    fs.writeFileSync(join(dir, "beneath-region.json"), JSON.stringify({ x: 100, y: -20, width: 300, height: 200 }));
    expect(beneathRegions(dir)).toEqual([{ x: 100, y: -20, width: 300, height: 200 }]);
    fs.writeFileSync(join(dir, "beneath-region.json"), JSON.stringify({ regions: [{ x: 0, y: 0, width: 0, height: 0 }] }));
    expect(beneathRegions(dir)).toEqual([{ x: 0, y: 0, width: 0, height: 0 }]);
  } finally {
    cleanup();
  }
});
