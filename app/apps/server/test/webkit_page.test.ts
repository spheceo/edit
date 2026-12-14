// WebKit's helper (webkit_page.ts) seen through a stand-in that speaks its protocol, so it runs anywhere: a share of
// a render's frames ends when no frame comes for its limit, never hangs (#48, Dec 2: a page stalled before its first
// seek, and the render sat still 11 minutes until killed).
import { afterEach, expect, test } from "bun:test";
import fs from "node:fs";
import { join } from "node:path";

import * as devtools from "../src/chrome_devtools.ts";
import * as effects from "../src/effects.ts";
import * as gpuCard from "../src/gpu.ts";
import * as seams from "../src/seams.ts";
import * as webkit from "../src/webkit_page.ts";
import { scratch } from "./helpers/home.ts";

const quiet = webkit.framesHooks.quietMs;
afterEach(() => {
  webkit.framesHooks.quietMs = quiet;
});

/** A stand-in helper: answers `eval` at once; for `frames`, says `frames` frame lines `everyMs` apart, then ok (none: never answers). */
function standIn(dir: string, frames: number | null, everyMs = 0): string {
  const path = join(dir, "edit-webkit");
  fs.writeFileSync(
    path,
    `#!/usr/bin/env bun
const say = (message) => process.stdout.write(JSON.stringify(message) + "\\n");
let rest = "";
for await (const chunk of process.stdin) {
  rest += chunk;
  for (let at = rest.indexOf("\\n"); at >= 0; at = rest.indexOf("\\n")) {
    const command = JSON.parse(rest.slice(0, at));
    rest = rest.slice(at + 1);
    if (command.op === "eval") say({ id: command.id, value: 1 });
    else if (command.op === "frames") {
      const count = ${JSON.stringify(frames)};
      if (count === null) continue;
      for (let n = 0; n < count; n++) {
        await Bun.sleep(${everyMs});
        say({ id: command.id, frame: command.indexes[n] ?? n, bytes: 10 });
      }
      say({ id: command.id, ok: true });
    }
  }
}
`,
  );
  fs.chmodSync(path, 0o755);
  return path;
}

test("a page that never draws a frame of its share is given up on at its limit, its helper closed, said as timed out", async () => {
  const { dir, cleanup } = scratch("webkit-quiet");
  try {
    webkit.framesHooks.quietMs = 300;
    const page = await webkit.open(standIn(dir, null), { profile: "edit-test-", width: 64, height: 36, what: "Rendering an effect" });
    const began = Date.now();
    await expect(page.frames({ indexes: [0, 1, 2], fps: 30, dir, seekMs: 200 }, () => {})).rejects.toThrow(/drew no frame in 1 s \(timed out\)/);
    expect(Date.now() - began).toBeLessThan(3_000);
    expect(page.closed).toBe(true);
  } finally {
    cleanup();
  }
});

test("a page drawing its frames slower than its limit in all, but each within it, goes on to the end", async () => {
  const { dir, cleanup } = scratch("webkit-steady");
  try {
    webkit.framesHooks.quietMs = 200;
    const page = await webkit.open(standIn(dir, 6, 150), { profile: "edit-test-", width: 64, height: 36, what: "Rendering an effect" });
    const landed: number[] = [];
    // 6 frames 150 ms apart: 900 ms in all, past the 300 ms limit, which each frame starts again.
    await page.frames({ indexes: [0, 1, 2, 3, 4, 5], fps: 30, dir, seekMs: 100 }, (index) => landed.push(index));
    expect(landed).toEqual([0, 1, 2, 3, 4, 5]);
    expect(page.closed).toBe(false);
    page.close();
  } finally {
    cleanup();
  }
});

// The real helper (the Mac's scripts/edit-webkit.swift, or Linux's scripts/edit-webkit-linux.c on WebKitGTK), run where
// it's built and there's a display to draw on: one protocol on both, and on Linux what it sets right of WebKitGTK's
// drawing (Dec 3).
const realHelper = process.platform === "linux" || process.platform === "darwin" ? await webkit.helper().catch(() => null) : null;
const FONT = join(import.meta.dir, "../../../crates/edit-render/fonts/Geist-Bold.ttf");
const PAGE = `<!doctype html><style>@font-face { font-family: Probe; src: url(probe.ttf); }</style>
<body style="margin:0"><canvas id="c" width="64" height="36"></canvas><script>
const out = document.getElementById("c").getContext("2d");
window.__edit = {
  errors: [],
  seek: async (t) => {
    if (t >= 1) return { error: "drawn wrong at " + t };
    out.clearRect(0, 0, 64, 36);
    out.fillStyle = "rgba(255, 0, 0, 0.5)";
    out.fillRect(0, 0, 32, 36);
    return {};
  },
};
window.middle = document.fonts.load("100px Probe").then(() => {
  const x = document.createElement("canvas").getContext("2d");
  x.font = "100px Probe";
  x.textBaseline = "alphabetic";
  const alphabetic = x.measureText("H").actualBoundingBoxAscent;
  x.textBaseline = "middle";
  return alphabetic - x.measureText("H").actualBoundingBoxAscent;
});
</script></body>`;

/** The pixel at `x, y` of PNG `path` (straight RGBA). */
function pixel(path: string, x: number, y: number): number[] {
  return [...Bun.spawnSync(["ffmpeg", "-v", "error", "-i", path, "-vf", `crop=1:1:${x}:${y}`, "-f", "rawvideo", "-pix_fmt", "rgba", "-"]).stdout];
}

test.skipIf(realHelper === null)("the WebKit helper loads a page, answers its scripts, draws a render's frames and streams them raw", async () => {
  const { dir, cleanup } = scratch("webkit-linux");
  const server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    fetch: (request) => (new URL(request.url).pathname === "/probe.ttf" ? new Response(Bun.file(FONT)) : new Response(PAGE, { headers: { "content-type": "text/html" } })),
  });
  let page: webkit.WebKitPage | null = null;
  try {
    // On the card, through the machine's budget (gpu.ts): it draws there whatever it's asked.
    gpuCard.allow(true);
    const card = gpuCard.card("test: the WebKit helper");
    gpuCard.allow(false);
    if (card === null) {
      console.warn("webkit_page: the graphics card is full or not responding here");
      return;
    }
    try {
      page = await webkit.open(realHelper!, { profile: "edit-test-", width: 64, height: 36, what: "Rendering an effect" }, card);
    } catch (error) {
      // Built, but no display to draw on here (a machine with no desktop session): renders are Chrome's there.
      console.warn(`webkit_page: the helper didn't start here (${String(error)})`);
      return;
    }
    const loaded = new Promise<void>((resolve) => page!.on("Page.loadEventFired", () => resolve()));
    await page.call("Page.navigate", { url: `http://127.0.0.1:${server.port}/` });
    await loaded;
    expect(await page.evaluate("1 + 1")).toBe(2);
    expect(await page.evaluate("({ a: [1, 'é'], b: null })")).toEqual({ a: [1, "é"], b: null });
    // A thrown error's words come back (Chrome's say "Error: boom" too).
    await expect(page.evaluate("(() => { throw new Error('boom'); })()")).rejects.toThrow("boom");
    // Both Linux and macOS shims: canvas text on its middle baseline sits where Chrome puts it (Geist Bold at 100 px:
    // 27.31 px over the alphabetic one; unshimmed WebKit puts it at 36).
    expect(Math.abs((await page.evaluate<number>("window.middle")) - 27.31)).toBeLessThan(0.1);
    if (process.platform === "linux") {
      // A generic family is Chrome's face for it.
      expect(await page.evaluate("(() => { const x = document.createElement('canvas').getContext('2d'); const w = (f) => { x.font = '40px ' + f; return x.measureText('Hamburgefontsiv').width; }; return w('serif') === w('\"Times New Roman\"') && w('sans-serif') === w('Arial'); })()")).toBe(true);
    }
    // Its frames: written whole with their alpha, each told with its times.
    const landed: number[] = [];
    await page.frames({ indexes: [0, 2], fps: 3, dir, seekMs: 10_000 }, (index, bytes, times) => {
      landed.push(index);
      expect(bytes).toBeGreaterThan(0);
      expect(typeof times.seek_ms).toBe("number");
    });
    expect(landed.sort()).toEqual([0, 2]);
    expect(fs.readdirSync(dir).filter((name) => name.endsWith(".partial"))).toEqual([]);
    const drawn = join(dir, "frame-00002.png");
    expect(pixel(drawn, 8, 8)).toEqual([255, 0, 0, 128]);
    expect(pixel(drawn, 48, 8)).toEqual([0, 0, 0, 0]);
    // Raw premultiplied BGRA streaming into a POSIX FIFO: zero PNGs, same premultiplied pixels & alpha reporting.
    expect(await page.probeAlpha!()).toBe(true);
    const fifo = join(dir, "frames.bgra");
    expect(Bun.spawnSync(["mkfifo", fifo]).exitCode).toBe(0);
    const rawOut = join(dir, "raw.bgra");
    const reader = Bun.spawn(["cat", fifo], { stdout: Bun.file(rawOut) });
    const streamed: Array<{ index: number; alpha: boolean | undefined; bytes: number }> = [];
    await page.stream!({ indexes: [0, 2], fps: 3, fifo, seekMs: 10_000 }, (index, bytes, _times, alpha) => {
      streamed.push({ index, alpha, bytes });
    });
    expect(await reader.exited).toBe(0);
    expect(streamed).toEqual([
      { index: 0, alpha: true, bytes: 64 * 36 * 4 },
      { index: 2, alpha: true, bytes: 64 * 36 * 4 },
    ]);
    const raw = new Uint8Array(await Bun.file(rawOut).arrayBuffer());
    expect(raw.byteLength).toBe(2 * 64 * 36 * 4);
    // Frame 1 (index 2), pixel (8, 8): rgba(255, 0, 0, 0.5) premultiplied BGRA -> [B=0, G=0, R=128, A=128].
    const p1 = 64 * 36 * 4 + (8 * 64 + 8) * 4;
    expect([raw[p1], raw[p1 + 1], raw[p1 + 2], raw[p1 + 3]]).toEqual([0, 0, 128, 128]);
    // Pixel (48, 8): fully transparent -> [0, 0, 0, 0].
    const p2 = 64 * 36 * 4 + (8 * 64 + 48) * 4;
    expect([raw[p2], raw[p2 + 1], raw[p2 + 2], raw[p2 + 3]]).toEqual([0, 0, 0, 0]);
    if (process.platform === "darwin" && !process.env.CI) {
      // A WebGL canvas is in the frame on real Apple GPUs (edit-webkit.swift: with WebGL in the GPU process and canvas
      // in the page's, it was drawn but came out fully transparent, Dec 14; skipped on paravirtualized macOS CI VMs).
      const renderer = await page.evaluate<string | null>(
        "new Promise((resolve) => { const c = document.createElement('canvas'); c.width = 16; c.height = 16; c.style.cssText = 'position:absolute;left:40px;top:0'; document.body.appendChild(c); const gl = c.getContext('webgl2', { preserveDrawingBuffer: true }); if (!gl) return resolve(null); gl.clearColor(0, 1, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT); gl.finish(); const r = gl.getParameter(gl.RENDERER); requestAnimationFrame(() => requestAnimationFrame(() => resolve(String(r)))); })",
      );
      if (renderer !== null && !/Paravirtual|Software/i.test(renderer)) {
        const shot = (await page.call("Page.captureScreenshot", { format: "png", clip: { x: 0, y: 0, width: 64, height: 36, scale: 1 } })) as { data: string };
        const png = join(dir, "webgl.png");
        fs.writeFileSync(png, Buffer.from(shot.data, "base64"));
        expect(pixel(png, 48, 8)).toEqual([0, 255, 0, 255]);
      }
    }
    // What a seek says went wrong ends the frames with it.
    await expect(page.frames({ indexes: [3], fps: 3, dir, seekMs: 10_000 }, () => {})).rejects.toThrow("its page threw at 1.00 s: drawn wrong at 1");
    // A page that won't load says why (a port nothing listens on; one WebKit bars, as 9, loads a blank page instead).
    const closed = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch: () => new Response() });
    const port = closed.port;
    void closed.stop(true);
    await expect(page.call("Page.navigate", { url: `http://127.0.0.1:${port}/` })).rejects.toThrow(/connect/i);
  } finally {
    page?.close();
    void server.stop(true);
    cleanup();
  }
}, 60_000);

/** A page for `encode`: half its width red at half strength, over a slate ground (`plain`) or over nothing. */
const ENCODED = (plain: boolean) => `<!doctype html><body style="margin:0;${plain ? "background:#203040" : ""}"><canvas id="c" width="320" height="180"></canvas><script>
const out = document.getElementById("c").getContext("2d");
window.__edit = { errors: [], seek(t) { out.clearRect(0, 0, 320, 180); out.fillStyle = "rgba(255, 0, 0, 0.5)"; out.fillRect(0, 0, 160, 180); return {}; } };
</script></body>`;

/** The pixel at `x, y` of frame `n` of video `path`, as Edit reads its BT.709 video range (RGB). */
function videoPixel(path: string, n: number, x: number, y: number): number[] {
  return [...Bun.spawnSync(["ffmpeg", "-v", "error", "-i", path, "-vf", `select=eq(n\\,${n}),scale=in_color_matrix=bt709:in_range=tv:out_range=pc,format=rgb24,crop=1:1:${x}:${y}`, "-frames:v", "1", "-f", "rawvideo", "-"]).stdout];
}

function near(got: number[], want: number[], within = 6): void {
  expect(got.length).toBe(want.length);
  for (const [at, value] of want.entries()) expect(Math.abs(got[at]! - value)).toBeLessThanOrEqual(within);
}

test.skipIf(realHelper === null || process.platform !== "darwin")("on a Mac the helper makes a render's chunk into its video itself: plain, stacked over its alpha, and stopped to be made stacked once a plain one is see-through", async () => {
  const { dir, cleanup } = scratch("webkit-encode");
  const server = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch: (request) => new Response(ENCODED(new URL(request.url).pathname === "/plain"), { headers: { "content-type": "text/html" } }) });
  let page: webkit.WebKitPage | null = null;
  try {
    page = await webkit.open(realHelper!, { profile: "edit-test-", width: 320, height: 180, what: "Rendering an effect" });
    const indexes = Array.from({ length: 15 }, (_, n) => n);
    const probe = (path: string) =>
      Bun.spawnSync(["ffprobe", "-v", "error", "-select_streams", "v", "-show_entries", "stream=width,height,has_b_frames,pix_fmt,color_range,color_space,color_transfer,color_primaries,time_base,duration,nb_frames", "-of", "csv=p=0", path]).stdout.toString().trim();
    for (const plain of [true, false]) {
      await page.call("Page.navigate", { url: `http://127.0.0.1:${server.port}/${plain ? "plain" : "clear"}` });
      const out = join(dir, `${plain ? "plain" : "stacked"}.mp4`);
      const landed: number[] = [];
      const made = await page.encode!({ indexes, fps: 30, rate: "30", out, stacked: !plain, bitrate: 2_000_000, gop: 15, seekMs: 10_000 }, (index, times) => {
        landed.push(index);
        expect(typeof times.write_ms).toBe("number");
      });
      expect(made).toEqual({ restack: false });
      expect(landed).toEqual(indexes);
      // As FFmpeg's chunks are (effects.ts `encodeArgs`): BT.709 video range, every frame, a frame 512 of 1/15360 s, no B-frames.
      expect(probe(out)).toBe(`320,${plain ? 180 : 360},0,yuv420p,tv,bt709,bt709,bt709,1/15360,0.500000,15`);
    }
    // Plain: the red over the slate. Stacked: the red as drawn over black, its alpha's grey below it (what edit-engine reads).
    near(videoPixel(join(dir, "plain.mp4"), 7, 80, 90), [143, 24, 32]);
    near(videoPixel(join(dir, "plain.mp4"), 7, 240, 90), [32, 48, 64]);
    near(videoPixel(join(dir, "stacked.mp4"), 7, 80, 90), [128, 0, 0]);
    near(videoPixel(join(dir, "stacked.mp4"), 7, 80, 270), [128, 128, 128]);
    near(videoPixel(join(dir, "stacked.mp4"), 7, 240, 90), [0, 0, 0]);
    near(videoPixel(join(dir, "stacked.mp4"), 7, 240, 270), [0, 0, 0]);
    // A plain chunk that turns out see-through stops there, nothing of it kept: it's made again stacked.
    const turned = join(dir, "turned.mp4");
    expect(await page.encode!({ indexes, fps: 30, rate: "30", out: turned, stacked: false, bitrate: 2_000_000, gop: 15, seekMs: 10_000 }, () => {})).toEqual({ restack: true });
    expect(fs.existsSync(turned)).toBe(false);
    // NTSC's rate as FFmpeg's MP4 keeps it.
    const ntsc = join(dir, "ntsc.mp4");
    await page.encode!({ indexes: [0, 1, 2], fps: 30000 / 1001, rate: "30000/1001", out: ntsc, stacked: true, bitrate: 2_000_000, gop: 15, seekMs: 10_000 }, () => {});
    expect(probe(ntsc)).toBe("320,360,0,yuv420p,tv,bt709,bt709,bt709,1/30000,0.100100,3");
  } finally {
    page?.close();
    void server.stop(true);
    cleanup();
  }
}, 60_000);

test("on Linux an effect that plays footage is drawn in Chrome, a map everywhere, the rest in WebKit", () => {
  const { dir, cleanup } = scratch("webkit-draws");
  try {
    fs.writeFileSync(join(dir, "scene.html"), "<!doctype html>");
    expect(effects.webkitDraws(dir, false)).toBe(true);
    expect(effects.webkitDraws(dir, true)).toBe(true);
    fs.mkdirSync(join(dir, "clips"));
    fs.writeFileSync(join(dir, "clips", "ref.mp4"), "");
    // Unreferenced reference/audio clips do not disqualify WebKit on Linux.
    expect(effects.webkitDraws(dir, false)).toBe(true);
    fs.writeFileSync(join(dir, "clips", "beneath.mp4"), "");
    fs.writeFileSync(join(dir, "scene.html"), '<!doctype html><video src="clips/beneath.mp4"></video>');
    expect(effects.webkitDraws(dir, false)).toBe(process.platform !== "linux");
  } finally {
    cleanup();
  }
});

test.skipIf(seams.broll.chrome() === null)("a page asked of WebKit whose helper won't start, or isn't here, is drawn in Chrome", async () => {
  const { dir, cleanup } = scratch("webkit-fallback");
  const wanted = devtools.webkitHooks.wanted;
  try {
    devtools.webkitHooks.wanted = true;
    const broken = join(dir, "edit-webkit");
    fs.writeFileSync(broken, "#!/bin/sh\necho 'edit-webkit: no display to draw on' >&2\nexit 1\n");
    fs.chmodSync(broken, 0o755);
    for (const helper of [broken, null]) {
      webkit.hooks.helper = helper;
      const page = await devtools.open({ profile: "edit-test-webkit-", width: 64, height: 36, what: "Rendering an effect", webkit: true });
      try {
        expect(webkit.isWebKit(page)).toBe(false);
        expect(await page.evaluate("1 + 1")).toBe(2);
      } finally {
        page.close();
      }
    }
  } finally {
    webkit.hooks.helper = undefined;
    devtools.webkitHooks.wanted = wanted;
    cleanup();
  }
}, 60_000);
