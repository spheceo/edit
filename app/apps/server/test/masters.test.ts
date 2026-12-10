// Masters (masters.ts): the rules on synthetic sources made here, through the real FFmpeg and encoders.

import { afterEach, beforeAll, expect, test } from "bun:test";

import * as fs from "node:fs";
import * as os from "node:os";

import * as masters from "../src/masters.ts";
import { join } from "../src/paths.ts";
import * as tools from "../src/tools.ts";

const ffmpeg = Bun.which("ffmpeg");
let dir: string;

beforeAll(() => {
  dir = fs.mkdtempSync(join(os.tmpdir(), "masters-"));
  tools.forget();
});

const hardware = masters.hooks.hardware;
const preset = masters.QUALITY.nvencPreset;
const stall = masters.STALL.ms;
afterEach(() => {
  masters.hooks.hardware = hardware;
  masters.QUALITY.nvencPreset = preset;
  masters.STALL.ms = stall;
});

/** A source made with FFmpeg: `video` its picture's options, `audio` whether it has a sine tone. */
function source(name: string, video: string[], seconds: number, audio = true, codec: string[] = ["-c:v", "libx264", "-preset", "ultrafast"]): string {
  const out = join(dir, name);
  const args = [ffmpeg!, "-v", "error", "-y", ...video.slice(0, -1), "-t", String(seconds), "-i", video.at(-1)!];
  if (audio) args.push("-f", "lavfi", "-t", String(seconds), "-i", "sine=frequency=440:sample_rate=48000");
  args.push(...codec, "-pix_fmt", "yuv420p");
  if (audio) args.push("-c:a", "aac", "-b:a", "128k");
  args.push(out);
  const done = Bun.spawnSync(args, { stderr: "pipe" });
  if (done.exitCode !== 0) throw new Error(new TextDecoder().decode(done.stderr));
  return out;
}

async function master(input: string): Promise<{ info: masters.Info; made: masters.Made | null; plan: masters.Plan }> {
  const info = await masters.inspect(input);
  const plan = masters.plan(info);
  if ("skip" in plan) return { info, made: null, plan };
  const made = await masters.make(input, info, `${input}${masters.MASTER_SUFFIX}`, plan, { what: input });
  return { info, made, plan };
}

test("the rate rules: 30 or below kept exactly, above it halved to a standard rate, else 30", () => {
  const r = (num: number, den = 1) => ({ rate: { num, den }, average: { num, den }, variable: false });
  expect(masters.masterRate(r(30000, 1001))).toEqual({ num: 30000, den: 1001 });
  expect(masters.masterRate(r(25))).toEqual({ num: 25, den: 1 });
  expect(masters.masterRate(r(24))).toEqual({ num: 24, den: 1 });
  expect(masters.masterRate(r(24000, 1001))).toEqual({ num: 24000, den: 1001 });
  expect(masters.masterRate(r(15))).toEqual({ num: 15, den: 1 });
  expect(masters.masterRate(r(60000, 1001))).toEqual({ num: 30000, den: 1001 });
  expect(masters.masterRate(r(60))).toEqual({ num: 30, den: 1 });
  expect(masters.masterRate(r(50))).toEqual({ num: 25, den: 1 });
  expect(masters.masterRate(r(48))).toEqual({ num: 24, den: 1 });
  expect(masters.masterRate(r(120))).toEqual({ num: 30, den: 1 });
  expect(masters.masterRate(r(100))).toEqual({ num: 25, den: 1 });
  expect(masters.masterRate(r(90))).toEqual({ num: 30, den: 1 });
  // A phone's: stream rate 30, frames averaging 29.87: constant at 30. One with only a timebase for a rate: its average's.
  expect(masters.masterRate({ rate: { num: 30, den: 1 }, average: { num: 2987, den: 100 }, variable: true })).toEqual({ num: 30, den: 1 });
  expect(masters.masterRate({ rate: { num: 90000, den: 1 }, average: { num: 5994, den: 100 }, variable: true })).toEqual({ num: 30000, den: 1001 });
});

test("the size rules: within 1080p either way up, the aspect kept, even sides, never larger", () => {
  expect(masters.masterSize(3840, 2160)).toEqual({ width: 1920, height: 1080 });
  expect(masters.masterSize(1920, 1080)).toEqual({ width: 1920, height: 1080 });
  expect(masters.masterSize(1280, 720)).toEqual({ width: 1280, height: 720 });
  expect(masters.masterSize(2160, 3840)).toEqual({ width: 1080, height: 1920 });
  expect(masters.masterSize(4096, 2160)).toEqual({ width: 1920, height: 1012 });
  expect(masters.masterSize(1279, 719)).toEqual({ width: 1278, height: 718 });
  expect(masters.masterSize(2560, 1600)).toEqual({ width: 1728, height: 1080 });
});

test("keys: the master beside where the source would have been, the source kept in a folder of its own", () => {
  const key = "edit/originals/sha256/ab12/clip 1.MOV";
  expect(masters.masterKeyOf(key)).toBe("edit/originals/sha256/ab12/clip 1.master.mp4");
  expect(masters.isMasterKey(masters.masterKeyOf(key))).toBe(true);
  expect(masters.isMasterKey(key)).toBe(false);
  expect(masters.sourceKeyOf(key)).toBe("edit/originals/sha256/ab12/source/clip 1.MOV");
  expect(masters.isSourceCopy("/c", "/c/cloud/originals/sha256/ab12/source/clip 1.MOV")).toBe(true);
  expect(masters.isSourceCopy("/c", "/c/cloud/originals/sha256/ab12/clip 1.master.mp4")).toBe(false);
  expect(masters.isSourceCopy("/c", "/c/cloud/proxies/source/x.mp4")).toBe(false);
});

test.skipIf(ffmpeg === null)("a 4K 60 fps source becomes 1080p 30 fps H.265, its sound in sync", async () => {
  const input = source("uhd60.mp4", ["-f", "lavfi", "testsrc2=size=3840x2160:rate=60"], 2);
  const { info, made, plan } = await master(input);
  expect(info.rate).toEqual({ num: 60, den: 1 });
  expect("skip" in plan).toBe(false);
  const out = made!.info;
  expect([out.codec, out.width, out.height]).toEqual(["hevc", 1920, 1080]);
  expect(out.rate).toEqual({ num: 30, den: 1 });
  expect(out.frames).toBe(60);
  expect(Math.abs(out.duration - info.duration)).toBeLessThanOrEqual(1 / 30);
  expect(Math.abs(out.audio!.duration - info.audio!.duration)).toBeLessThan(0.022);
  expect(Math.abs(out.audio!.start - out.videoStart - (info.audio!.start - info.videoStart))).toBeLessThan(1 / 30);
  // Its sound copied (it was AAC), the hvc1 tag Apple plays.
  const tag = Bun.spawnSync([tools.ffprobe(), "-v", "error", "-select_streams", "v:0", "-show_entries", "stream=pix_fmt,codec_tag_string", "-of", "csv=p=0", `${input}${masters.MASTER_SUFFIX}`]);
  expect(new TextDecoder().decode(tag.stdout).trim().split(",").sort()).toEqual(["hvc1", "yuv420p"]);
}, 120_000);

test.skipIf(ffmpeg === null)("a 29.97 fps source keeps 30000/1001 exactly, every frame", async () => {
  const input = source("ntsc.mp4", ["-f", "lavfi", "testsrc2=size=640x360:rate=30000/1001"], 3);
  const { info, made } = await master(input);
  expect(info.rate).toEqual({ num: 30000, den: 1001 });
  expect(made!.info.rate).toEqual({ num: 30000, den: 1001 });
  expect([made!.info.width, made!.info.height]).toEqual([640, 360]);
  const counted = await masters.inspect(input, true);
  expect(made!.info.frames).toBe(counted.frames);
}, 60_000);

test.skipIf(ffmpeg === null)("a variable-rate source becomes constant at its nominal rate", async () => {
  // Three frames of every ten dropped, kept at their own times: r 30, average 21.
  const input = source("vfr.mp4", ["-f", "lavfi", "testsrc2=size=640x360:rate=30"], 3, true, ["-vf", "select='lt(mod(n\\,10)\\,7)'", "-fps_mode", "vfr", "-c:v", "libx264", "-preset", "ultrafast"]);
  const { info, made, plan } = await master(input);
  expect(info.variable).toBe(true);
  expect("skip" in plan).toBe(false);
  expect(made!.info.variable).toBe(false);
  expect(made!.info.rate).toEqual({ num: 30, den: 1 });
  expect(made!.info.frames).toBe(Math.round(made!.info.duration * 30));
}, 60_000);

test.skipIf(ffmpeg === null)("an H.265 1080p30 source is stored as it came", async () => {
  const input = source("hevc.mp4", ["-f", "lavfi", "testsrc2=size=1920x1080:rate=30"], 1, true, ["-c:v", "libx265", "-preset", "ultrafast", "-x265-params", "log-level=error", "-tag:v", "hvc1"]);
  const { plan, made } = await master(input);
  expect("skip" in plan).toBe(true);
  expect(made).toBeNull();
}, 60_000);

test.skipIf(ffmpeg === null)("a hardware encode that fails is made again on libx265", async () => {
  // NVENC said to be here with a preset it doesn't have: it fails to open wherever it runs (or isn't there at all).
  masters.hooks.hardware = () => "nvenc";
  masters.QUALITY.nvencPreset = "p99";
  const input = source("fallback.mp4", ["-f", "lavfi", "testsrc2=size=640x360:rate=60"], 1);
  const { made } = await master(input);
  expect(made!.encoder).toBe("libx265");
  expect(made!.info.rate).toEqual({ num: 30, den: 1 });
}, 60_000);

test.skipIf(ffmpeg === null || process.platform === "win32")("an encode that makes no frame is stopped and the next encoder tried, never waited on for ever", async () => {
  // Its input a pipe nothing writes to: FFmpeg waits on it as a hung hardware encoder would, on every encoder.
  const real = source("stall-look.mp4", ["-f", "lavfi", "testsrc2=size=640x360:rate=60"], 1);
  const info = await masters.inspect(real);
  const plan = masters.plan(info);
  if ("skip" in plan) throw new Error("expected a plan");
  const pipe = join(dir, "stalled.fifo");
  expect(Bun.spawnSync(["mkfifo", pipe]).exitCode).toBe(0);
  masters.hooks.hardware = () => "nvenc";
  masters.STALL.ms = 300;
  const began = Date.now();
  await expect(masters.make(pipe, info, join(dir, "stalled.master.mp4"), plan, { what: "stalled" })).rejects.toThrow("it made no frame for 0 s, so it was stopped");
  // Both encoders tried, each stopped soon after its stall.
  expect(Date.now() - began).toBeLessThan(10_000);
  expect(fs.existsSync(join(dir, "stalled.master.mp4.partial.mp4"))).toBe(false);
}, 30_000);

test.skipIf(ffmpeg === null)("a .ts excerpt whose picture starts after its sound makes a master that passes, its picture not padded", async () => {
  // A WatchGuard recording's shape (Dec 10, JJ): sound 0.2 s before the picture, cut as excerpts are (picture copied, sound AAC).
  const made = source("watchguard.ts", ["-f", "lavfi", "testsrc2=size=1280x720:rate=60"], 12, true, ["-c:v", "libx264", "-preset", "ultrafast", "-g", "60"]);
  const shifted = join(dir, "shifted.ts");
  const cut = join(dir, "excerpt.ts");
  const run = (args: string[]) => expect(Bun.spawnSync([ffmpeg!, "-v", "error", "-y", ...args], { stderr: "pipe" }).exitCode).toBe(0);
  run(["-itsoffset", "0.2", "-i", made, "-i", made, "-map", "0:v", "-map", "1:a", "-c", "copy", "-f", "mpegts", shifted]);
  run(["-nostdin", "-ss", "0", "-i", shifted, "-t", "10", "-map", "0:v:0?", "-map", "0:a?", "-c:v", "copy", "-c:a", "aac", "-b:a", "192k", cut]);
  const info = await masters.inspect(cut);
  expect(info.videoStart - info.audio!.start).toBeGreaterThan(0.15);
  const out = await masters.shrink(cut, join(dir, "excerpt.master.mp4"), "excerpt");
  expect(out).not.toBeNull();
  // Its picture starts where the source's does, not filled from 0 with copies of its first frame.
  expect(out!.videoStart - out!.audio!.start).toBeGreaterThan(0.15);
  expect(Math.abs(out!.duration - info.duration)).toBeLessThanOrEqual(1 / 30 + 1e-6);
}, 60_000);

test.skipIf(ffmpeg === null)("a .ts whose sound has gaps (a recorder's) makes a master that passes: its length read to its last packet", async () => {
  const input = join(dir, "gaps.ts");
  const made = Bun.spawnSync([ffmpeg!, "-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=30", "-f", "lavfi", "-i", "sine=sample_rate=48000", "-t", "10", "-af", "aselect='not(between(t,4,5))'", "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac", "-f", "mpegts", input]);
  expect(made.exitCode).toBe(0);
  const info = await masters.inspect(input);
  expect(info.audio!.duration).toBeCloseTo(10.027, 2);
  expect(await masters.shrink(input, join(dir, "gaps.master.mp4"), "gaps")).not.toBeNull();
}, 60_000);

test.skipIf(ffmpeg === null)("a master that can't be made leaves the footage stored as it came, never failing its import", async () => {
  const input = source("unmade.mp4", ["-f", "lavfi", "testsrc2=size=640x360:rate=60"], 1);
  masters.hooks.hardware = () => null;
  const original = masters.QUALITY.x265Preset;
  // libx265 given a preset it hasn't: the only encoder fails.
  masters.QUALITY.x265Preset = "nope";
  try {
    expect(await masters.shrink(input, join(dir, "unmade.master.mp4"), "unmade")).toBeNull();
  } finally {
    masters.QUALITY.x265Preset = original;
  }
}, 60_000);

test("VideoToolbox is given its ceiling times VT_LIMIT, as it holds every second to its -maxrate and averages 2/3 of it", () => {
  masters.hooks.hardware = () => "videotoolbox";
  const vt = masters.encoders()[0]!;
  expect(vt.name).toBe("hevc_videotoolbox");
  const made = { width: 1920, height: 1080, rate: { num: 30, den: 1 }, retimed: true, shrunk: false, audio: "copy" as const, maxrate: 4_000_000 };
  const args = vt.args(made);
  expect(args[args.indexOf("-maxrate") + 1]).toBe(String(4_000_000 * masters.VT_LIMIT));
  expect(args).not.toContain("-bufsize");
  expect(vt.args({ ...made, maxrate: null })).not.toContain("-maxrate");
});

test.skipIf(ffmpeg === null)("non-AAC sound becomes AAC, as long as the source's", async () => {
  const input = join(dir, "pcm.mov");
  const made = Bun.spawnSync([ffmpeg!, "-v", "error", "-y", "-f", "lavfi", "-t", "2", "-i", "testsrc2=size=640x360:rate=50", "-f", "lavfi", "-t", "2", "-i", "sine=sample_rate=48000", "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-c:a", "pcm_s16le", input]);
  expect(made.exitCode).toBe(0);
  const { info, made: master_, plan } = await master(input);
  expect("skip" in plan ? null : plan.audio).toBe("aac");
  expect(master_!.info.audio!.codec).toBe("aac");
  expect(master_!.info.rate).toEqual({ num: 25, den: 1 });
  expect(Math.abs(master_!.info.audio!.duration - info.audio!.duration)).toBeLessThan(0.022);
}, 60_000);

test.skipIf(ffmpeg === null)("a master's keyframes are at most 5 s apart, so a cut copied from the one before its range stays short", async () => {
  // A source with one keyframe in 20 s: its master's still come every 5 s.
  const input = source("sparse.mp4", ["-f", "lavfi", "testsrc2=size=160x90:rate=60"], 12, false, ["-c:v", "libx264", "-preset", "ultrafast", "-g", "1200"]);
  const { made } = await master(input);
  // Read from its packets' key flags, not by decoding its keyframes (Dec 6: VideoToolbox's master read that way gave no times on the Macs).
  const read = Bun.spawnSync([tools.ffprobe(), "-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pts_time,flags", "-of", "csv=p=0", `${input}${masters.MASTER_SUFFIX}`]);
  expect(made).not.toBeNull();
  const packets = new TextDecoder().decode(read.stdout).trim().split("\n").map((line) => line.split(","));
  const times = packets.filter(([, flags]) => flags?.includes("K")).map(([at]) => Number(at)).sort((a, b) => a - b);
  expect(times[0]).toBe(0);
  const gaps = times.slice(1).map((at, i) => at - times[i]!);
  expect(Math.max(...gaps, 12 - times.at(-1)!)).toBeLessThanOrEqual(masters.KEYFRAME_SECONDS + 0.01);
}, 60_000);
