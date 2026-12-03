// Run on Linux and by hand only: the Check's Macs are VMs whose headless shell plays no video, so an effect reading
// footage's pixels can't be tested there.
import { afterAll, expect, test } from "bun:test";
import fs from "node:fs";
import { join } from "node:path";

import * as effectKept from "../src/effect_kept.ts";
import * as effects from "../src/effects.ts";
import { registerEffectTools } from "../src/effect_tools.ts";
import { registerEditingTools } from "../src/edit_tools.ts";
import { respond } from "../src/http/server.ts";
import { buildRouter } from "../src/routes.ts";
import * as seams from "../src/seams.ts";
import { fixtureHome } from "./helpers/home.ts";

registerEffectTools();
registerEditingTools();
afterAll(() => effects.closeChrome());

const chrome = seams.broll.chrome();

/**
 * A page that reads its footage's pixels `how` (a 2D canvas's getImageData, WebGL's texImage2D, a VideoFrame) and
 * paints the pixel it read over the whole frame, blue if the read threw; its video in its markup or made by its code
 * and never put on the page, neither asking for CORS (the page doesn't know it has no origin).
 */
const reader = (how: string, made: boolean) => `<!doctype html><body style="margin:0;background:#000">
${made ? "" : '<video id="v" src="shot.mp4" muted playsinline style="display:none"></video>'}
<canvas id="c" width="1920" height="1080" style="position:absolute;inset:0"></canvas><script>
let v = document.getElementById("v");
if (!v) { v = document.createElement("video"); v.muted = true; v.src = "shot.mp4"; }
const out = document.getElementById("c").getContext("2d");
window.duration = 1;
window.ready = new Promise((resolve) => v.addEventListener("loadeddata", resolve, { once: true }));
async function read() {
  if (${JSON.stringify(how)} === "2d") { const c = document.createElement("canvas"); c.width = 64; c.height = 36; const x = c.getContext("2d", { willReadFrequently: true }); x.drawImage(v, 0, 0, 64, 36); return [...x.getImageData(32, 18, 1, 1).data]; }
  if (${JSON.stringify(how)} === "webgl") { const c = document.createElement("canvas"); const g = c.getContext("webgl2"); const t = g.createTexture(); g.bindTexture(g.TEXTURE_2D, t); g.texImage2D(g.TEXTURE_2D, 0, g.RGBA, g.RGBA, g.UNSIGNED_BYTE, v); const f = g.createFramebuffer(); g.bindFramebuffer(g.FRAMEBUFFER, f); g.framebufferTexture2D(g.FRAMEBUFFER, g.COLOR_ATTACHMENT0, g.TEXTURE_2D, t, 0); const o = new Uint8Array(4); g.readPixels(320, 180, 1, 1, g.RGBA, g.UNSIGNED_BYTE, o); return [...o]; }
  const frame = new VideoFrame(v); const b = new Uint8Array(frame.allocationSize({ format: "RGBA" })); await frame.copyTo(b, { format: "RGBA" }); const at = (180 * 640 + 320) * 4; frame.close(); return [...b.slice(at, at + 4)];
}
window.seek = (t) => new Promise((resolve) => { v.addEventListener("seeked", async () => { let p; try { p = await read(); } catch (e) { p = [0, 0, 255]; } out.fillStyle = "rgb(" + p[0] + "," + p[1] + "," + p[2] + ")"; out.fillRect(0, 0, 1920, 1080); resolve(); }, { once: true }); v.currentTime = 0.5 + t * 0.1; });
</script></body>`;

/** The same for a picture (`shot.png`): through a 2D canvas or WebGL, the picture in the markup or made by the page's code. */
const pictureReader = (how: string, made: boolean) => `<!doctype html><body style="margin:0;background:#000">
${made ? "" : '<img id="i" src="shot.png" style="display:none">'}
<canvas id="c" width="1920" height="1080" style="position:absolute;inset:0"></canvas><script>
let i = document.getElementById("i");
if (!i) { i = new Image(); i.src = "shot.png"; }
const out = document.getElementById("c").getContext("2d");
window.duration = 1;
window.ready = i.decode();
function read() {
  if (${JSON.stringify(how)} === "2d") { const c = document.createElement("canvas"); c.width = 64; c.height = 36; const x = c.getContext("2d", { willReadFrequently: true }); x.drawImage(i, 0, 0, 64, 36); return [...x.getImageData(32, 18, 1, 1).data]; }
  const c = document.createElement("canvas"); const g = c.getContext("webgl2"); const t = g.createTexture(); g.bindTexture(g.TEXTURE_2D, t); g.texImage2D(g.TEXTURE_2D, 0, g.RGBA, g.RGBA, g.UNSIGNED_BYTE, i);
  const f = g.createFramebuffer(); g.bindFramebuffer(g.FRAMEBUFFER, f); g.framebufferTexture2D(g.FRAMEBUFFER, g.COLOR_ATTACHMENT0, g.TEXTURE_2D, t, 0);
  const b = new Uint8Array(4); g.readPixels(i.naturalWidth >> 1, i.naturalHeight >> 1, 1, 1, g.RGBA, g.UNSIGNED_BYTE, b); return [...b];
}
window.seek = async () => { let p; try { p = read(); } catch (e) { p = [0, 0, 255]; } out.fillStyle = "rgb(" + p[0] + "," + p[1] + "," + p[2] + ")"; out.fillRect(0, 0, 1920, 1080); };
</script></body>`;

/**
 * Green when this browser plays the footage (a frame seeked to within 8 s and read back as the footage's red), magenta
 * when it doesn't: the Check's Mac, a VM, mostly never loads a video, and sometimes loads it and decodes black frames
 * (Nov 24: #4's and main's Checks failed "Expected < 10, Received 200" on red).
 */
const PLAYS = `<!doctype html><body style="margin:0;background:#000"><video id="v" src="shot.mp4" muted playsinline style="display:none"></video>
<canvas id="c" width="1920" height="1080" style="position:absolute;inset:0"></canvas><script>
let ok = false; const v = document.getElementById("v");
window.duration = 1;
window.ready = new Promise((resolve) => {
  v.addEventListener("loadeddata", () => {
    v.addEventListener("seeked", () => {
      try { const c = document.createElement("canvas"); c.width = 64; c.height = 36; const x = c.getContext("2d", { willReadFrequently: true }); x.drawImage(v, 0, 0, 64, 36); const p = x.getImageData(32, 18, 1, 1).data; ok = p[0] > 150 && p[1] < 100; } catch (e) {}
      resolve();
    }, { once: true });
    v.currentTime = 0.5;
  }, { once: true });
  setTimeout(resolve, 8000);
});
window.seek = async () => { const out = document.getElementById("c").getContext("2d"); out.fillStyle = ok ? "rgb(0,255,0)" : "rgb(255,0,255)"; out.fillRect(0, 0, 1920, 1080); };
</script></body>`;

function write(app: ReturnType<typeof fixtureHome>["app"], project: string, name: string, files: Record<string, string>): void {
  const dir = effects.folder(app.store, project, name);
  fs.mkdirSync(dir, { recursive: true });
  for (const [file, text] of Object.entries(files)) fs.writeFileSync(join(dir, file), text);
}

/** A picture's average colour, as RGB. */
function colour(path: string): number[] {
  return [...Bun.spawnSync(["ffmpeg", "-v", "error", "-i", path, "-frames:v", "1", "-vf", "scale=1:1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]).stdout];
}

function near(got: number[], want: number[]): void {
  expect(got.length).toBe(3);
  for (const [at, value] of want.entries()) expect(Math.abs(got[at]! - value)).toBeLessThan(10);
}

test.skipIf(chrome === null)("an effect reads the pixels of a picture and of footage it's given: through a 2D canvas, WebGL and a VideoFrame, in a look and a render", async () => {
  const home = fixtureHome("effect-pixels");
  const { app, cleanup, dir: scratch } = home;
  const id = app.store.create("Pixels", { width: 1920, height: 1080, fps: 30 }).project.id;
  const router = buildRouter();
  const server = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch: async (request) => (await respond(app, router, request, null)) ?? new Response(null, { status: 404 }) });
  try {
    app.port = server.port!;
    // Footage of one known colour.
    const clip = join(scratch, "clip.mp4");
    expect(Bun.spawnSync(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "color=c=0xC83214:s=640x360:r=30:d=3", "-c:v", "libx264", "-pix_fmt", "yuv420p", clip]).exitCode).toBe(0);
    await app.store.update(id, "test", (project) => {
      project.media.push({ id: "m9", name: "clip.mp4", path: clip, kind: "video", duration: 3, width: 640, height: 360, fps: 30, has_audio: false });
    });
    const red = [0xc8, 0x32, 0x14];
    // A picture's pixels, which every browser reads (the same rule taints a canvas for a picture as for a video).
    const png = join(scratch, "shot.png");
    expect(Bun.spawnSync(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "color=c=0xC83214:s=640x360", "-frames:v", "1", png]).exitCode).toBe(0);
    for (const how of ["2d", "webgl"]) {
      for (const made of [false, true]) {
        const name = `picture-${how}${made ? "-made" : ""}`;
        write(app, id, name, { "scene.html": pictureReader(how, made) });
        fs.copyFileSync(png, join(effects.folder(app.store, id, name), "shot.png"));
        const look = await effects.look(app, id, name, [0.2]);
        expect(look.errors).toEqual([]);
        const still = join(scratch, `${name}.still`);
        fs.writeFileSync(still, look.stills[0]!.picture);
        near(colour(still), red);
      }
    }
    // Footage: only where this browser plays it at all (the Check's Mac is a VM whose headless shell never loads a video).
    await effects.giveFootage(app, id, "plays", "m9", 0, 3, "shot");
    fs.writeFileSync(join(effects.folder(app.store, id, "plays"), "scene.html"), PLAYS);
    const probe = await effects.look(app, id, "plays", [0.2]);
    const probed = join(scratch, "plays.still");
    fs.writeFileSync(probed, probe.stills[0]!.picture);
    const plays = (colour(probed)[1] ?? 0) > 200;
    if (!plays) console.warn("effect_pixels: this browser plays no video, so reading a video's pixels wasn't tested here (a picture's was)");
    for (const how of plays ? ["2d", "webgl", "frame"] : []) {
      for (const made of [false, true]) {
        const name = `read-${how}${made ? "-made" : ""}`;
        await effects.giveFootage(app, id, name, "m9", 0, 3, "shot");
        fs.writeFileSync(join(effects.folder(app.store, id, name), "scene.html"), reader(how, made));
        const look = await effects.look(app, id, name, [0.2]);
        expect(look.errors).toEqual([]);
        const still = join(scratch, `${name}.still`);
        fs.writeFileSync(still, look.stills[0]!.picture);
        near(colour(still), red);
      }
    }
    // And rendered: every frame of it the footage's colour (the picture's, where no video plays). Brought in from the library as another name, its media says which.
    const drawn = plays ? "read-webgl" : "picture-webgl";
    effectKept.noteFrom(effects.folder(app.store, id, drawn), "v1-analog-look");
    const added = await effects.add(app, id, drawn);
    expect(app.store.get(id)!.project.media.find((one) => one.id === added.media)!.effect_from).toBe("v1-analog-look");
    await app.store.update(id, "test", (project) => {
      project.tracks.push({ id: "t1", kind: "video", name: "V1", hidden: false, muted: false, locked: false } as unknown as (typeof project.tracks)[number]);
      project.clips.push({ id: "c1", type: "video", track: "t1", start: 0, duration: 30, media: added.media, source_in: 0 } as unknown as (typeof project.clips)[number]);
    });
    await seams.broll.waitForMaps(app, id, 90_000);
    const rendered = app.store.get(id)!.project.media.find((one) => one.id === added.media)!;
    expect(rendered.kind).toBe("video");
    near(colour(rendered.path), red);
    // A seek whose promise never settles, its handler having thrown: said with what the page said, the code's to fix.
    effects.waits.seekMs = 2_000;
    try {
      write(app, id, "stuck", {
        "scene.html": `<!doctype html><body><script>window.duration = 1; window.ready = Promise.resolve();
          window.seek = () => new Promise(() => { setTimeout(() => { throw new Error("The canvas has been tainted"); }); });</script></body>`,
      });
      const error = await effects.look(app, id, "stuck", [0.2]).then(() => null, (thrown: unknown) => thrown);
      expect(String(error)).toContain("seek(0.20) never finished in 2 s, after it said: Uncaught Error: The canvas has been tainted");
      expect(effects.failureKind(error)).toBe("code");
    } finally {
      effects.waits.seekMs = 60_000;
    }
  } finally {
    await server.stop(true);
    cleanup();
  }
}, 240_000);
