// Edit's pictures with an effect drawn live where its render isn't of its code yet (effect_frames.ts, #48).

import { afterAll, expect, spyOn, test } from "bun:test";
import fs from "node:fs";
import os from "node:os";
import { join } from "node:path";

import * as effectFrames from "../src/effect_frames.ts";
import * as effects from "../src/effects.ts";
import { registerEffectTools } from "../src/effect_tools.ts";
import { EFFECTS_WAIT, registerEditingTools } from "../src/edit_tools.ts";
import { findAddon, native, useNative, wrap, type Native } from "../src/native/index.ts";
import * as tools from "../src/tools.ts";
import { dispatch } from "../src/mcp/index.ts";
import { respond } from "../src/http/server.ts";
import { buildRouter } from "../src/routes.ts";
import * as seams from "../src/seams.ts";
import * as trace from "../src/trace.ts";
import * as traceRead from "../src/trace_read.ts";
import { fixtureHome } from "./helpers/home.ts";

registerEffectTools();
registerEditingTools();
afterAll(() => effects.closeChrome());

/** A see-through page: a red bar crossing the frame in two seconds, nothing painted around it. */
const BAR = `<!doctype html>
<html><body style="margin:0;overflow:hidden">
<div id="bar" style="position:absolute;top:500px;left:0;width:80px;height:80px;background:#ff0000"></div>
<script>
window.duration = 2;
window.ready = Promise.resolve();
window.seek = (t) => { document.getElementById("bar").style.transform = "translateX(" + Math.round((t / 2) * 1840) + "px)"; };
</script></body></html>`;

function pixel(picture: Uint8Array, x: number, y: number): number[] {
  const kind = picture[0] === 0xff && picture[1] === 0xd8 ? "jpg" : "png";
  const path = join(os.tmpdir(), `edit-pixel-${process.pid}-${Math.random().toString(36).slice(2)}.${kind}`);
  fs.writeFileSync(path, picture);
  try {
    return [...Bun.spawnSync(["ffmpeg", "-v", "error", "-i", path, "-vf", `format=rgb24,crop=1:1:${x}:${y}`, "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]).stdout];
  } finally {
    fs.rmSync(path, { force: true });
  }
}

type Answer = { result: { content: { type: string; data?: string; text?: string }[] } };

const chrome = seams.broll.chrome();
const addon = findAddon();

test.skipIf(chrome === null || addon === null)("a frame with an effect whose render isn't done draws it live from its code, as its render then does", async () => {
  const home = fixtureHome("effect-frames-live");
  const { app, cleanup } = home;
  const id = app.store.create("Welfare check", { width: 1920, height: 1080, fps: 30 }).project.id;
  const router = buildRouter();
  const server = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch: async (request) => (await respond(app, router, request, null)) ?? new Response(null, { status: 404 }) });
  const before = useNative(wrap(require(addon!) as Native));
  trace.openFile(app.store.home);
  // A frame asked doesn't wait the render out here (it would on a fast Mac, then show the render, never LIVE).
  const brief = EFFECTS_WAIT.briefMs;
  EFFECTS_WAIT.briefMs = 0;
  try {
    app.port = server.port!;
    (require(addon!) as Native).init({ home: app.store.home, cacheDir: app.store.cacheDir(), ffmpeg: tools.ffmpeg(), ffprobe: tools.ffprobe(), log: () => {} });
    const dir = effects.folder(app.store, id, "bar");
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(join(dir, "scene.html"), BAR);
    const added = await effects.add(app, id, "bar");
    await app.store.update(id, "test", (project) => {
      project.tracks.push({ id: "t1", kind: "video", name: "V1", hidden: false, muted: false, locked: false } as unknown as (typeof project.tracks)[number]);
      project.tracks.push({ id: "t2", kind: "video", name: "V2", hidden: false, muted: false, locked: false } as unknown as (typeof project.tracks)[number]);
      project.clips.push({ id: "c0", type: "solid", track: "t1", start: 0, duration: 60, fill: [0, 0, 1, 1], opacity: 1 } as unknown as (typeof project.clips)[number]);
      // Placed 15 frames in, from half a second of it: timeline frame 30 is its frame 30, one second in (the bar at 920 px).
      project.clips.push({ id: "c1", type: "video", track: "t2", start: 15, duration: 45, media: added.media, source_in: 0.5, speed: 1 } as unknown as (typeof project.clips)[number]);
    });
    expect(app.store.get(id)!.project.media.find((one) => one.id === added.media)!.kind).toBe("image");
    const call = async (name: string, args: Record<string, unknown>) => ((await dispatch(app, { id: 1, method: "tools/call", params: { name, arguments: args } }, id)) as Answer).result;
    const live = await call("render_frame", { frame: 30, max_size: 1920 });
    expect(live.content.map((part) => part.text ?? "").join("\n")).toMatch(/LIVE: bar( \(its render: [^)]*\))? drawn now from its current code/u);
    const drawn = Buffer.from(live.content.find((part) => part.type === "image")!.data!, "base64");
    // The bar where its frame 30 has it, over the blue beneath; blue where the page paints nothing.
    const [r1, g1, b1] = pixel(drawn, 960, 540);
    expect(r1).toBeGreaterThan(220);
    expect(g1! + b1!).toBeLessThan(40);
    const [r2, , b2] = pixel(drawn, 400, 540);
    expect(b2).toBeGreaterThan(220);
    expect(r2).toBeLessThan(30);
    // Each picture drawn live a job in the timings, under the tool call that asked: the effect's frames drawn (none of
    // them drawn before, on the page its still was drawn on), each frame's seek and screenshot, and the engine's picture.
    await trace.flush();
    const first = traceRead.timeline(await traceRead.read(join(app.store.home, "logs")), id)!;
    const frames = first.spans.find((span) => span.name === "live frames")!;
    expect(frames.outcome).toBe("ok");
    expect(frames.attrs).toMatchObject({ frames: 1, effects: 1, live: 1 });
    const drawnLive = first.spans.find((span) => span.name === "effect drawn live" && span.job === frames.id)!;
    expect(drawnLive.attrs).toMatchObject({ effect: "bar", cached: 0, drawn: 1, engine: "Chrome", warm: true });
    expect(frames.parent?.startsWith("tool-")).toBe(true);
    for (const name of ["seek", "screenshot", "pictures"]) expect(first.spans.some((span) => span.job === frames.id && span.name === name)).toBe(true);
    // A sheet of it: its cells drawn live and composed.
    const sheet = await call("contact_sheet", { times: [0.5, 1, 1.5] });
    expect(sheet.content.some((part) => part.type === "image")).toBe(true);
    expect(sheet.content.map((part) => part.text ?? "").join("\n")).toContain("LIVE: bar");
    // Making the picture with it failing (here the sheet's composing): the picture as ever, the effect said not drawn.
    const composing = spyOn(native(), "composeSheet").mockRejectedValue(new Error("no memory for the sheet"));
    try {
      const plain = await call("contact_sheet", { times: [0.5, 1.25] });
      expect(plain.content.some((part) => part.type === "image")).toBe(true);
      expect(plain.content.map((part) => part.text ?? "").join("\n")).toContain("NOT DRAWN: bar (couldn't be drawn from its code here: no memory for the sheet)");
    } finally {
      composing.mockRestore();
    }
    // Its render, once made, shows the same frame.
    await seams.broll.waitForMaps(app, id, 90_000);
    expect(app.store.get(id)!.project.media.find((one) => one.id === added.media)!.kind).toBe("video");
    const rendered = await call("render_frame", { frame: 30, max_size: 1920 });
    expect(rendered.content.map((part) => part.text ?? "").join("\n")).not.toContain("LIVE");
    const after = Buffer.from(rendered.content.find((part) => part.type === "image")!.data!, "base64");
    for (const [x, y] of [[960, 540], [400, 540], [1000, 540], [880, 520]] as const) {
      const [a, b] = [pixel(drawn, x, y), pixel(after, x, y)];
      for (let channel = 0; channel < 3; channel++) expect(Math.abs(a[channel]! - b[channel]!)).toBeLessThan(24);
    }
  } finally {
    EFFECTS_WAIT.briefMs = brief;
    useNative(before);
    trace.resetForTests();
    await server.stop(true);
    cleanup();
  }
}, 120_000);

test("a sheet's cells are drawn at least as big as the sheet shows them, never past the frame or the sheet's edge", () => {
  // Twelve 16:9 frames in 1,300 tokens: cells of about 360 px (sheet.rs).
  const twelve = effectFrames.cellSide(1920, 1080, 12, { labels: [], budget: 1300 });
  expect(twelve).toBeGreaterThanOrEqual(360);
  expect(twelve).toBeLessThan(480);
  expect(effectFrames.cellSide(1920, 1080, 1, { labels: [], budget: 4784 })).toBe(1920);
  expect(effectFrames.cellSide(3840, 2160, 1, { labels: [], budget: 4784 })).toBe(1988);
});

test("what the picture says of its effects: drawn live, or not drawn and why", () => {
  expect(effectFrames.note(null)).toBeNull();
  expect(effectFrames.note({ live: [], missing: [] })).toBeNull();
  expect(effectFrames.note({ live: [{ effect: "court-a", frames: [30], render: "rendering, 12 of 180 frames" }], missing: [] })).toBe(
    "LIVE: court-a (its render: rendering, 12 of 180 frames) drawn now from its current code, its render not done yet: the same page, size and inputs its render draws, so this is what the export will show.",
  );
  // A render that failed is said, and the picture isn't passed off as the export's.
  const failed = effectFrames.note({ live: [{ effect: "court-b", frames: [30], render: "its render failed: its page threw at 1.00 s", failed: true }], missing: [] })!;
  expect(failed).toContain("court-b drawn now from its current code, but its render failed: its page threw at 1.00 s");
  expect(failed).not.toContain("what the export will show");
  expect(effectFrames.note({ live: [], missing: [{ effect: "map", why: "couldn't be drawn from its code here: no WebGL" }] })).toContain("NOT DRAWN: map (couldn't be drawn from its code here: no WebGL)");
});
