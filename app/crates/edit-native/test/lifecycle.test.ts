import { describe, expect, test } from "bun:test";
import { closeSync, constants, mkdtempSync, openSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { cache, home, native } from "./native";

describe("cache keys", () => {
  test("a file's key is its name, size and mtime", () => {
    const file = join(home, "a.mp4");
    writeFileSync(file, "one");
    const key = native.mediaKey(file);
    expect(key).toMatch(/^[0-9a-f]{16}$/);
    expect(native.mediaKey(file)).toBe(key);
    expect(native.keyOf(file, file)).toBe(key);
    // A changed file is another key.
    writeFileSync(file, "two!");
    expect(native.mediaKey(file)).not.toBe(key);
    expect(native.mediaCache(file)).toBe(join(cache, native.mediaKey(file)));
  });

  test("no light preview until one is made", () => {
    expect(native.lightPreview(join(home, "nothing.mp4"))).toBeNull();
  });
});

describe("the data folder's lock", () => {
  test("held here, it's locked for another process", async () => {
    const lock = join(home, "server.lock");
    expect(native.holdLock(lock)).toBe(true);
    expect(native.holdLock(lock)).toBe(true);
    const other = Bun.spawn(
      [
        process.execPath,
        "-e",
        `const n = require(${JSON.stringify(join(import.meta.dir, "..", "edit-native.node"))});
         console.log(JSON.stringify(n.holdLock(${JSON.stringify(lock)})));`,
      ],
      { stdout: "pipe" },
    );
    const answer = JSON.parse((await new Response(other.stdout).text()).trim());
    expect(answer).toBe(false);
  });
});

describe("quitting", () => {
  /**
   * A process that starts an export, waits on it and exits 300 ms later (after `shutdown` and `exportsEnded` when
   * `shutdown`): its exit code and what it printed. The export's sound is read from a FIFO nothing writes to, so it
   * waits there for good, before any picture or GPU. It decodes with FFmpeg (EDIT_FFMPEG_AUDIO): a Mac's own sound
   * reader opens the file in the process, and on a FIFO that open never returns, cancel or not, so no thread of an
   * export waiting there ends (the first CI run on a Mac, "ended false"); FFmpeg's is killed by the cancel. In a
   * folder of its own, removed after: an export the process quit under leaves its partial files (the next run of
   * that export removes them, render.rs `remove_stale_partials`), which the export tests' folder mustn't have.
   */
  async function quitMidExport(name: string, shutdown: boolean): Promise<{ code: number; said: string }> {
    const dir = mkdtempSync(join(tmpdir(), "edit-native-quit-"));
    const fifo = join(dir, `${name}.wav`);
    try {
      expect(Bun.spawnSync(["mkfifo", fifo]).exitCode).toBe(0);
      const child = Bun.spawn(
        [
          process.execPath,
          "-e",
          `const n = require(${JSON.stringify(join(import.meta.dir, "..", "edit-native.node"))});
           n.init({ home: ${JSON.stringify(dir)}, cacheDir: ${JSON.stringify(cache)}, ffmpeg: ${JSON.stringify(process.env.EDIT_FFMPEG || "ffmpeg")}, ffprobe: ${JSON.stringify(process.env.EDIT_FFPROBE || "ffprobe")}, log: () => {} });
           const project = { version: 1, id: ${JSON.stringify(name)}, name: "quit", settings: { width: 320, height: 180, fps: 30 },
             media: [{ id: "a", name: "a", path: ${JSON.stringify(fifo)}, kind: "audio", duration: 600, has_audio: true }],
             tracks: [{ id: "a1", kind: "audio" }],
             clips: [{ id: "s", track: "a1", type: "audio", media: "a", start: 0, duration: 18000 }] };
           const options = { ...n.exportDefaults(), format: "mp3" };
           const { plan } = n.exportPlan({ json: JSON.stringify(project) }, options);
           const job = n.ExportJob.start({ project: { json: JSON.stringify(project) }, options, plan, output: ${JSON.stringify(join(dir, `${name}.mp3`))}, cacheDir: ${JSON.stringify(cache)} }, () => {});
           job.wait().then(() => console.log("finished"), (error) => console.log(error.message));
           setTimeout(() => {
             if (${shutdown}) { n.shutdown(); console.log("ended " + n.exportsEnded(5000)); }
             process.exit(0);
           }, 300);`,
        ],
        { stdout: "pipe", stderr: "pipe", env: { ...process.env, EDIT_FFMPEG_AUDIO: "1" } },
      );
      const code = await child.exited;
      // An FFmpeg left waiting for the FIFO (the process quit under it) reads its end and goes.
      try {
        closeSync(openSync(fifo, constants.O_WRONLY | constants.O_NONBLOCK));
      } catch {
        // Nothing reading it.
      }
      return { code, said: (await new Response(child.stdout).text()).trim() };
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  }

  // #22: a quit with an export running aborted the process (SIGABRT) as napi's runtime shut down, every `edit stop`.
  test("a process that exits with an export's wait pending exits cleanly", async () => {
    if (process.platform === "win32") return;
    expect(await quitMidExport("p-quit", false)).toEqual({ code: 0, said: "" });
  }, 30_000);

  test("shutdown cancels the exports running and exportsEnded waits for them", async () => {
    if (process.platform === "win32") return;
    expect(await quitMidExport("p-quit-shutdown", true)).toEqual({ code: 0, said: "ended true" });
  }, 30_000);
});

describe("constants", () => {
  test("as the engine has them", () => {
    expect(native.SHEET_CELL).toBe(360);
    expect(native.FACES_RATE).toBe(2);
    expect(native.cloudProxyBitrate(1920, 1080)).toBe(4_000_000);
    expect(native.cloudProxyBitrate(320, 180)).toBe(800_000);
  });

  test("bundled fonts", () => {
    const font = native.bundledFont("Geist-Regular.ttf");
    expect(font).toBeInstanceOf(Buffer);
    expect(font!.length).toBeGreaterThan(10_000);
    expect(native.bundledFont("Nope.ttf")).toBeNull();
  });

  test("text measures as the renderer lays it out", () => {
    const [one, height] = native.textBlock("- Aggravated burglary", 42, 400, 1.76);
    const [two, taller] = native.textBlock(
      "- Aggravated burglary\n- Aggravated assault",
      42,
      400,
      1.76,
    );
    expect(one).toBeGreaterThan(300);
    expect(Math.abs(one - two)).toBeLessThan(1e-6);
    expect(taller).toBeGreaterThan(height * 1.8);
  });
});
